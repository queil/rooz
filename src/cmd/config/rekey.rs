use std::{fs, str::FromStr};

use indexmap::IndexMap;

use crate::{
    api::{CryptApi, crypt::Identity},
    config::config::{FileFormat, RoozCfg},
    model::types::AnyError,
    util::identity,
};

// An identity file as rooz writes it, or as age-keygen does: the key on the first line that is
// not a comment
fn read_identity(path: &str) -> Result<Identity, AnyError> {
    let body = fs::read_to_string(path).map_err(|e| format!("{}: {}", path, e))?;
    let key = body
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))
        .ok_or_else(|| format!("{}: no age identity in it", path))?;
    Identity::from_str(key).map_err(|e| format!("{}: {}", path, e).into())
}

#[derive(Debug)]
pub struct Rekeyed {
    pub body: String,
    pub rekeyed: usize,
    pub current: usize,
}

fn secrets(body: &str, format: FileFormat) -> Result<IndexMap<String, String>, AnyError> {
    Ok(RoozCfg::deserialize_config(body, format)?
        .secrets
        .unwrap_or_default())
}

// Each secret 'from' decrypts is encrypted again for 'to', in place: its ciphertext is swapped in
// the text, so comments and layout stay. One 'to' already decrypts is left as it is. Nothing is
// returned unless every secret then decrypts with 'to' to what it was.
pub fn rekey(
    body: &str,
    format: FileFormat,
    from: &Identity,
    to: &Identity,
) -> Result<Rekeyed, AnyError> {
    let crypt = CryptApi {};
    let mut out = body.to_string();
    let mut plaintexts = IndexMap::new();
    let (mut rekeyed, mut current) = (0, 0);
    for (name, ciphertext) in secrets(body, format)? {
        if let Ok(plaintext) = crypt.decrypt(to, &ciphertext) {
            plaintexts.insert(name, plaintext);
            current += 1;
            continue;
        }
        let plaintext = crypt.decrypt(from, &ciphertext).map_err(|_| {
            format!(
                "secret '{}': neither the old nor the current identity decrypts it",
                name
            )
        })?;
        if out.matches(ciphertext.as_str()).count() != 1 {
            return Err(format!(
                "secret '{}': its ciphertext is not on one line of the file; save the file with \
                 'rooz config edit' under the old identity first",
                name
            )
            .into());
        }
        out = out.replacen(&ciphertext, &crypt.encrypt_for(plaintext.clone(), to)?, 1);
        plaintexts.insert(name, plaintext);
        rekeyed += 1;
    }
    let after = secrets(&out, format)?;
    if after.len() != plaintexts.len()
        || plaintexts.iter().any(|(name, plaintext)| {
            after
                .get(name)
                .and_then(|c| crypt.decrypt(to, c).ok())
                .as_ref()
                != Some(plaintext)
        })
    {
        return Err(
            "the rekeyed file does not decrypt to the same secrets; nothing written".into(),
        );
    }
    Ok(Rekeyed {
        body: out,
        rekeyed,
        current,
    })
}

// Every file is rekeyed before any is written: one that fails leaves them all as they were
pub fn run(from: &str, config_paths: &[String]) -> Result<(), AnyError> {
    let from = read_identity(from)?;
    let to = Identity::from_str(&identity::read()?.ok_or(format!(
        "No age identity found at {:?}. Run 'rooz system init' to create the new one first.",
        identity::key_path()?
    ))?)?;
    let mut done = Vec::new();
    for path in config_paths {
        let format = FileFormat::from_path(path)?;
        let body = fs::read_to_string(path).map_err(|e| format!("{}: {}", path, e))?;
        let r = rekey(&body, format, &from, &to).map_err(|e| format!("{}: {}", path, e))?;
        done.push((path, r));
    }
    for (path, r) in done {
        if r.rekeyed > 0 {
            fs::write(path, &r.body).map_err(|e| format!("{}: {}", path, e))?;
        }
        println!(
            "{}: {} rekeyed, {} already on the current identity",
            path, r.rekeyed, r.current
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(deprecated)]
    fn old() -> Identity {
        Identity::X25519(age::x25519::Identity::generate())
    }

    fn file(identity: &Identity, secrets: &[(&str, &str)]) -> String {
        let crypt = CryptApi {};
        let mut body = "# my workspace\nimage: alpine\nsecrets:\n".to_string();
        for (name, plaintext) in secrets {
            body.push_str(&format!(
                "  {}: '{}'  # keep me\n",
                name,
                crypt.encrypt_for(plaintext.to_string(), identity).unwrap()
            ));
        }
        body.push_str("env:\n  A: \"{{ a }}\"\n");
        body
    }

    fn decrypted(body: &str, identity: &Identity) -> Vec<(String, String)> {
        secrets(body, FileFormat::Yaml)
            .unwrap()
            .into_iter()
            .map(|(k, v)| (k, CryptApi {}.decrypt(identity, &v).unwrap()))
            .collect()
    }

    #[test]
    fn secrets_move_to_the_new_identity_and_the_rest_stays() {
        let (from, to) = (old(), Identity::generate());
        let body = file(&from, &[("a", "one"), ("b", "two")]);
        let r = rekey(&body, FileFormat::Yaml, &from, &to).unwrap();
        assert_eq!((r.rekeyed, r.current), (2, 0));
        assert_eq!(
            decrypted(&r.body, &to),
            vec![("a".into(), "one".into()), ("b".into(), "two".into())]
        );
        assert!(
            r.body
                .starts_with("# my workspace\nimage: alpine\nsecrets:\n")
        );
        assert_eq!(r.body.matches("# keep me").count(), 2);
        assert!(r.body.ends_with("env:\n  A: \"{{ a }}\"\n"));
    }

    #[test]
    fn running_it_again_changes_nothing() {
        let (from, to) = (old(), Identity::generate());
        let once = rekey(&file(&from, &[("a", "one")]), FileFormat::Yaml, &from, &to).unwrap();
        let twice = rekey(&once.body, FileFormat::Yaml, &from, &to).unwrap();
        assert_eq!((twice.rekeyed, twice.current), (0, 1));
        assert_eq!(twice.body, once.body);
    }

    #[test]
    fn a_secret_neither_identity_decrypts_stops_it() {
        let (from, to) = (old(), Identity::generate());
        let body = file(&Identity::generate(), &[("a", "one")]);
        let err = rekey(&body, FileFormat::Yaml, &from, &to).unwrap_err();
        assert!(err.to_string().contains("secret 'a'"), "{}", err);
    }

    #[test]
    fn a_file_without_secrets_is_left_alone() {
        let r = rekey(
            "image: alpine\n",
            FileFormat::Yaml,
            &old(),
            &Identity::generate(),
        )
        .unwrap();
        assert_eq!(
            (r.rekeyed, r.current, r.body.as_str()),
            (0, 0, "image: alpine\n")
        );
    }

    #[test]
    fn an_identity_file_may_carry_comments() {
        let dir = std::env::temp_dir().join(format!("rooz-rekey-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("old.key");
        let key = Identity::generate();
        use age::secrecy::ExposeSecret;
        fs::write(
            &path,
            format!(
                "# created: 2026-01-01\n# public key: age1...\n{}\n",
                key.to_string().expose_secret()
            ),
        )
        .unwrap();
        assert!(matches!(
            read_identity(path.to_str().unwrap()).unwrap(),
            Identity::Pq(_)
        ));
        fs::remove_dir_all(&dir).unwrap();
    }
}
