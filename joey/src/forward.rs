// `joey forward`: the ports of a workspace's sidecars on the workspace's own loopback. It runs in
// the work container's network namespace, so a client in the workspace dials 127.0.0.1:<port> and
// reaches the sidecar that serves it.
use std::process::ExitCode;

use tokio::net::{TcpListener, TcpStream};

const USAGE: &str = "usage: joey forward <port>:<host>:<port>...";

// A loopback port and where its connections go
#[derive(Debug, Clone, PartialEq)]
pub struct Forward {
    pub listen: u16,
    pub host: String,
    pub port: u16,
}

impl Forward {
    pub fn parse(spec: &str) -> Result<Self, String> {
        let invalid = || format!("'{}' is not <port>:<host>:<port>", spec);
        let port = |p: &str| {
            p.parse::<u16>()
                .ok()
                .filter(|p| *p != 0)
                .ok_or_else(invalid)
        };
        match *spec.split(':').collect::<Vec<_>>().as_slice() {
            [listen, host, to] if !host.is_empty() => Ok(Self {
                listen: port(listen)?,
                host: host.to_string(),
                port: port(to)?,
            }),
            _ => Err(invalid()),
        }
    }
}

impl std::fmt::Display for Forward {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} -> {}:{}", self.listen, self.host, self.port)
    }
}

pub fn main(args: &[String]) -> ExitCode {
    if args.is_empty() {
        eprintln!("{}", USAGE);
        return ExitCode::from(2);
    }
    let forwards = match args
        .iter()
        .map(|a| Forward::parse(a))
        .collect::<Result<Vec<_>, _>>()
    {
        Ok(f) => f,
        Err(e) => {
            eprintln!("joey forward: {}\n{}", e, USAGE);
            return ExitCode::from(2);
        }
    };
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("joey forward: {}", e);
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(run(forwards)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("joey forward: {}", e);
            ExitCode::FAILURE
        }
    }
}

// Every port is bound before any is served: a port already taken stops the lot, loudly
async fn run(forwards: Vec<Forward>) -> Result<(), String> {
    let mut bound = vec![];
    for f in forwards {
        for listener in bind(f.listen).await? {
            println!(
                "joey forward listening on {} -> {}:{}",
                listener.local_addr().map_err(|e| e.to_string())?,
                f.host,
                f.port
            );
            bound.push((listener, f.clone()));
        }
    }
    let serving = bound
        .into_iter()
        .map(|(listener, f)| tokio::spawn(serve(listener, f)))
        .collect::<Vec<_>>();
    for s in serving {
        s.await.map_err(|e| e.to_string())?;
    }
    Ok(())
}

// 127.0.0.1, and ::1 where the namespace has IPv6: a client that resolves 'localhost' to ::1 first
// gets there too
pub async fn bind(port: u16) -> Result<Vec<TcpListener>, String> {
    let v4 = TcpListener::bind(("127.0.0.1", port))
        .await
        .map_err(|e| format!("127.0.0.1:{}: {}", port, e))?;
    // port 0 is the tests': the kernel picks it, and ::1 takes the same one
    let port = v4.local_addr().map_err(|e| e.to_string())?.port();
    let mut listeners = vec![v4];
    match TcpListener::bind(("::1", port)).await {
        Ok(v6) => listeners.push(v6),
        // no IPv6 in this network namespace
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::AddrNotAvailable | std::io::ErrorKind::Unsupported
            ) || e.raw_os_error() == Some(97) => {}
        Err(e) => return Err(format!("[::1]:{}: {}", port, e)),
    }
    Ok(listeners)
}

pub async fn serve(listener: TcpListener, to: Forward) {
    loop {
        let (client, _) = match listener.accept().await {
            Ok(c) => c,
            Err(e) => {
                eprintln!("joey forward {}: accept: {}", to, e);
                continue;
            }
        };
        let to = to.clone();
        tokio::spawn(async move {
            // resolved for each connection: a sidecar that was recreated has another address
            match TcpStream::connect((to.host.as_str(), to.port)).await {
                Ok(mut upstream) => {
                    let mut client = client;
                    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
                }
                Err(e) => eprintln!("joey forward {}: {}", to, e),
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn a_forward_is_a_port_a_host_and_a_port() {
        assert_eq!(
            Forward::parse("1433:dkr:1433"),
            Ok(Forward {
                listen: 1433,
                host: "dkr".into(),
                port: 1433
            })
        );
        for bad in [
            "",
            "1433",
            "1433:dkr",
            "0:dkr:1",
            "1:dkr:0",
            "x:dkr:1",
            "1::1",
            "70000:d:1",
            "1:a:b:2",
        ] {
            assert!(Forward::parse(bad).is_err(), "{}", bad);
        }
    }

    #[tokio::test]
    async fn a_client_on_loopback_talks_to_the_target() {
        // the target answers what it reads, upper-cased
        let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_port = target.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut s, _) = target.accept().await.unwrap();
            let mut buf = [0u8; 5];
            s.read_exact(&mut buf).await.unwrap();
            s.write_all(&buf.to_ascii_uppercase()).await.unwrap();
        });

        let listeners = bind(0).await.unwrap();
        let port = listeners[0].local_addr().unwrap().port();
        for l in listeners {
            tokio::spawn(serve(
                l,
                Forward {
                    listen: port,
                    host: "localhost".into(),
                    port: target_port,
                },
            ));
        }

        let mut client = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        client.write_all(b"hello").await.unwrap();
        let mut got = [0u8; 5];
        client.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"HELLO");
    }

    #[tokio::test]
    async fn a_target_that_is_down_closes_the_client() {
        let unused = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead = unused.local_addr().unwrap().port();
        drop(unused);

        let listeners = bind(0).await.unwrap();
        let port = listeners[0].local_addr().unwrap().port();
        for l in listeners {
            tokio::spawn(serve(
                l,
                Forward {
                    listen: port,
                    host: "127.0.0.1".into(),
                    port: dead,
                },
            ));
        }
        let mut client = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let mut buf = vec![];
        assert_eq!(client.read_to_end(&mut buf).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn a_taken_port_is_an_error() {
        let taken = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = taken.local_addr().unwrap().port();
        assert!(bind(port).await.unwrap_err().contains(&port.to_string()));
    }
}
