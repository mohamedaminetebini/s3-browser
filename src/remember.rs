//! The last sign-in, kept in the system's encrypted store: Credential Manager on Windows,
//! the keyring (GNOME Keyring, KWallet) on Linux.
use rune::credentials::{CredentialError, Credentials};

const SERVICE: &str = "s3-browser.last-sign-in";

#[derive(Clone, Default, PartialEq)]
pub struct SignIn {
    pub key_id: String,
    pub secret: String,
    pub bucket: String,
    pub region: String,
    pub endpoint: String,
    pub public: bool,
}

pub enum Remembered {
    Nothing,
    /// The user chose not to be remembered.
    Off,
    On(SignIn),
}

/// Replaces what was saved. `None` wipes it and remembers to stay off.
pub fn save(store: &Credentials, sign_in: Option<&SignIn>) -> Result<(), CredentialError> {
    // One field per line; none of them can hold a line break.
    let text = sign_in.map_or("off".into(), |s| {
        [s.key_id.as_str(), &s.secret, &s.bucket, &s.region, &s.endpoint, if s.public { "public" } else { "" }].join("\n")
    });
    store.write(SERVICE, "S3 Browser", text.as_bytes())
}

pub fn load(store: &Credentials) -> Remembered {
    let Ok(Some(found)) = store.read(SERVICE) else { return Remembered::Nothing };
    let Ok(text) = std::str::from_utf8(found.secret()) else { return Remembered::Nothing };
    if text == "off" {
        return Remembered::Off;
    }
    let fields: Vec<&str> = text.split('\n').collect();
    let [key_id, secret, bucket, region, endpoint, public] = fields[..] else { return Remembered::Nothing };
    Remembered::On(SignIn {
        key_id: key_id.into(),
        secret: secret.into(),
        bucket: bucket.into(),
        region: region.into(),
        endpoint: endpoint.into(),
        public: public == "public",
    })
}
