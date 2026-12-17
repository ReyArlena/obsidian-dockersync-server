use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    /// Wrong key or passphrase, or the data was changed.
    #[error("could not decrypt: wrong key or damaged data")]
    Decrypt,
    #[error("not a Docker Sync blob")]
    BadMagic,
    #[error("blob is cut short or malformed")]
    Malformed,
    #[error("unsupported format version {0}")]
    UnsupportedVersion(u32),
    #[error("unsupported algorithm {0}")]
    UnsupportedAlgorithm(String),
    #[error("invalid key derivation parameters")]
    BadKdfParams,
    #[error("invalid id, expected 32 hex characters")]
    BadId,
    #[error("invalid base64")]
    BadBase64,
    #[error("invalid metadata: {0}")]
    BadMeta(String),
}
