use crate::api::CryptApi;
use crate::config::config::SystemConfig;
use crate::model::types::AnyError;
use age::secrecy::SecretString;
use std::str::FromStr;

// The operator's age identity: post-quantum for keys made since age 0.13, x25519 for older ones,
// which keep working
pub enum Identity {
    Pq(age::pq::Identity),
    X25519(age::x25519::Identity),
}

impl Identity {
    pub fn generate() -> Self {
        Identity::Pq(age::pq::Identity::generate())
    }

    pub fn to_string(&self) -> SecretString {
        match self {
            Identity::Pq(i) => i.to_string(),
            Identity::X25519(i) => i.to_string(),
        }
    }
}

impl FromStr for Identity {
    type Err = AnyError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim();
        age::pq::Identity::from_str(s)
            .map(Identity::Pq)
            .or_else(|_| age::x25519::Identity::from_str(s).map(Identity::X25519))
            .map_err(|_| {
                "not an age identity (AGE-SECRET-KEY-PQ-1... or AGE-SECRET-KEY-1...)".into()
            })
    }
}

impl SystemConfig {
    pub fn age_identity(&self) -> Result<Identity, AnyError> {
        let key = self.age_key.as_deref().ok_or(format!(
            "No age identity found at {:?}. Run 'rooz system init' to create one, or point \
             {} at an existing identity file.",
            crate::util::identity::key_path()?,
            crate::util::identity::AGE_KEY_FILE_ENV
        ))?;
        Identity::from_str(key)
    }
}

impl CryptApi {
    pub fn encrypt(
        &self,
        plaintext: String,
        recipient: &impl age::Recipient,
    ) -> Result<String, AnyError> {
        Ok(
            age::encrypt_and_armor(recipient, plaintext.into_bytes().as_slice())?
                .replace("\n", "|"),
        )
    }

    // to the identity's own recipient: what it decrypts
    pub fn encrypt_for(&self, plaintext: String, identity: &Identity) -> Result<String, AnyError> {
        match identity {
            Identity::Pq(i) => self.encrypt(plaintext, &i.to_public()),
            Identity::X25519(i) => self.encrypt(plaintext, &i.to_public()),
        }
    }

    //TODO: improve experience when there is no matching decryption key
    pub fn decrypt(&self, identity: &Identity, secret: &str) -> Result<String, AnyError> {
        let formatted = secret.replace("|", "\n");
        let ciphertext = formatted.as_bytes();
        let plaintext = match identity {
            Identity::Pq(i) => age::decrypt(i, ciphertext)?,
            Identity::X25519(i) => age::decrypt(i, ciphertext)?,
        };
        Ok(std::str::from_utf8(plaintext.as_slice())?.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use age::secrecy::ExposeSecret;

    fn round_trip(identity: &Identity) {
        let parsed = Identity::from_str(identity.to_string().expose_secret()).unwrap();
        let encrypted = CryptApi {}
            .encrypt_for("s3cret".to_string(), identity)
            .unwrap();
        assert_eq!(CryptApi {}.decrypt(&parsed, &encrypted).unwrap(), "s3cret");
    }

    #[test]
    fn new_identities_are_post_quantum() {
        let identity = Identity::generate();
        assert!(matches!(identity, Identity::Pq(_)));
        assert!(
            identity
                .to_string()
                .expose_secret()
                .starts_with("AGE-SECRET-KEY-PQ-1")
        );
        round_trip(&identity);
    }

    // keys made before age 0.13 keep decrypting what they encrypted, and encrypting
    #[test]
    #[allow(deprecated)]
    fn x25519_identities_still_work() {
        let old = age::x25519::Identity::generate();
        let encrypted = CryptApi {}
            .encrypt("s3cret".to_string(), &old.to_public())
            .unwrap();
        let identity = Identity::from_str(old.to_string().expose_secret()).unwrap();
        assert!(matches!(identity, Identity::X25519(_)));
        assert_eq!(
            CryptApi {}.decrypt(&identity, &encrypted).unwrap(),
            "s3cret"
        );
        round_trip(&identity);
    }

    #[test]
    fn anything_else_is_refused() {
        for junk in ["", "AGE-SECRET-KEY-1", "age1xyz", "not a key"] {
            assert!(Identity::from_str(junk).is_err(), "{}", junk);
        }
    }

    #[test]
    fn a_key_for_another_identity_does_not_decrypt() {
        let encrypted = CryptApi {}
            .encrypt_for("s3cret".to_string(), &Identity::generate())
            .unwrap();
        assert!(
            CryptApi {}
                .decrypt(&Identity::generate(), &encrypted)
                .is_err()
        );
    }
}
