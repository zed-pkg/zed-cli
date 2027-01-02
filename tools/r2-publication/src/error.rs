//! Everything that can stop a publication. Each of them leaves the rest undone.

use std::path::{Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("invalid R2 bucket name: {0:?}")]
    Bucket(String),
    #[error("unsafe or empty object prefix: {0:?}")]
    Prefix(String),
    #[error("CLOUDFLARE_ACCOUNT_ID must be 32 lowercase hex characters")]
    Account,
    #[error("R2_ACCESS_KEY_ID and R2_SECRET_ACCESS_KEY must not be empty")]
    Keys,
    #[error("publication source is not a directory: {0}")]
    NotADirectory(PathBuf),
    #[error("publication source contains a symlink: {0}")]
    Symlink(PathBuf),
    #[error("publication source contains a special file: {0}")]
    SpecialFile(PathBuf),
    #[error("publication source contains a file name that is not UTF-8: {0}")]
    FileName(PathBuf),
    #[error("publication source is empty: {0}")]
    Empty(PathBuf),
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{0}")]
    Walk(#[from] walkdir::Error),
    #[error("R2 bucket {0:?} does not exist; create it explicitly or pass --create-bucket")]
    NoBucket(String),
    #[error("R2 bucket creation did not become visible: {0:?}")]
    BucketNotVisible(String),
    #[error("refusing to replace non-identical R2 object s3://{bucket}/{key}")]
    Different { bucket: String, key: String },
    #[error("post-upload verification failed for s3://{bucket}/{key}")]
    NotStored { bucket: String, key: String },
    #[error("R2 {method} {path} failed with HTTP {status}: {detail}")]
    Status {
        method: &'static str,
        path: String,
        status: u16,
        detail: String,
    },
    #[error("R2 request failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("could not sign the request: {0}")]
    Sign(&'static str),
    #[error("could not write the report: {0}")]
    Json(#[from] serde_json::Error),
}

pub(crate) fn io_error(path: &Path) -> impl FnOnce(std::io::Error) -> Error {
    let path = path.to_path_buf();
    move |source| Error::Io { path, source }
}
