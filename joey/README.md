# joey

rooz's helper: a small static binary for the containers rooz starts.

## `joey egress-proxy --config <file>`

The only way out for the containers that peer with it. It speaks HTTP `CONNECT` and nothing else.

* With `auth` set, it acts only for a client sending that exact `Proxy-Authorization` value; any
  other gets `407` before anything else is decided. It holds credentials its client must not, so
  reaching its port must not be enough to use them.

* A `CONNECT` is decided on its host and port before anything is resolved or dialled: a host or
  port outside the lists gets `403`.
* An `allow` host is reached as it is: the TLS session is the client's and the server's. The
  ClientHello must ask for the host the `CONNECT` named, so an allowed tunnel cannot carry another
  server name.
* An `inject` host is intercepted: the proxy presents a certificate from `ca` (which the clients
  trust) and applies the first matching rule's header changes before passing the request on over
  verified TLS. The request goes in origin-form with its `Host` header set to that host, whatever
  target or `Host` the client sent. Its path must already be canonical - no `.` or `..` segments,
  repeated `/`, encoded dots or separators, backslashes, or `;` path parameters - or it is answered
  `400` and goes nowhere, so a rule matches the path the upstream will route.
* Plain HTTP requests are refused.
* A config it cannot read, including a `ca` it cannot load, stops it at startup: it never runs
  open. Every decision is a line of JSON on stdout - `decision` (`pass`, `deny`, `inject`, `learn`,
  `fail`), and as they apply `host`, `port`, `method`, `path`, `rule`, `reason` and the client's
  `ua` - with client-supplied values cut short and reduced to printable ASCII.

```json
{
  "listen": "0.0.0.0:9124",
  "auth": "Basic cm9vejo8dG9rZW4+",
  "allow": ["github.com", "*.githubusercontent.com", "crates.io"],
  "ports": [443],
  "ca": {"cert": "/etc/joey/ca.pem", "key": "/etc/joey/ca.key"},
  "upstream_roots": [],
  "inject": [
    {
      "host": "api.anthropic.com",
      "rules": [
        {
          "methods": ["POST"],
          "paths": ["/v1/*"],
          "when_header": "x-cc-req",
          "set": {"authorization": "Bearer <token>"},
          "remove": ["x-cc-req"]
        }
      ]
    }
  ]
}
```

* `allow`: host names, or `*.` followed by one for the hosts under it (not the name itself).
* `ports`: `[443]` unless set.
* `inject`: exact host names, none of them also in `allow` by name; one an `allow` wildcard covers
  (`*.github.com` and `nuget.pkg.github.com`) is intercepted. A rule matches on `methods` (any
  when empty), `paths` (any when empty; `/v1/*` is a prefix, which ends at a `/`, anything else
  the exact path) and `when_header` (a header the request must carry - the client sets it, so it
  selects requests but restricts no one). A request no rule matches goes on unchanged. `paths`
  narrows where a credential goes; it is no substitute for the upstream's own authorization.
* `upstream_roots`: PEM files trusted for upstream servers on top of the built-in web roots.
* `learn`: let through, logged as `learn`, what `allow` and `ports` would refuse: to find out what a
  client needs. The server-name check still applies, plain HTTP is still refused, and an `inject`
  host on a port outside `ports` is still refused: learning never sends a credential somewhere new.

## `joey forward <port>:<host>:<port>...`

Ports of other containers on this one's loopback. rooz runs it in a container of its own in the work
container's network namespace, for a sidecar's `forward:`, so a client in the workspace dials
`127.0.0.1:<port>` (or `[::1]:<port>` where the namespace has IPv6) and reaches `<host>:<port>`.

```sh
joey forward 5432:db:5432 6379:cache:6379
```

* Every port is bound before any is served: a port already taken stops it, with nothing served.
* `<host>` is resolved for each connection, so a sidecar that was recreated with another address is
  still reached. A connection it cannot reach is closed and logged to stderr.
* Each listener is a line on stdout at startup: `joey forward listening on 127.0.0.1:5432 -> db:5432`.
* A spec that isn't `<port>:<host>:<port>` with ports `1`-`65535` exits `2` with the usage.
