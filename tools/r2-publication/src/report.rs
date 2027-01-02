//! What was done, as JSON. It has no place for a credential.

use serde::Serialize;

use crate::error::Error;

const SCHEMA: &str = "https://zpkg.net/schemas/r2-publication-report/v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Status {
    Planned,
    Unchanged,
    Uploaded,
}

// The fields of both are in the order of the alphabet, as the reports always had them.
#[derive(Debug, Serialize)]
pub(crate) struct Object {
    pub(crate) key: String,
    pub(crate) sha256: String,
    pub(crate) size: u64,
    pub(crate) status: Status,
}

#[derive(Debug, Serialize)]
pub(crate) struct Report {
    bucket: String,
    pub(crate) objects: Vec<Object>,
    prefix: String,
    release: String,
    schema: &'static str,
    source_repository: String,
    source_run_id: String,
}

/// Where the files go and which build they come from. The names are checked.
#[derive(Debug, Clone)]
pub(crate) struct Source {
    pub(crate) bucket: String,
    pub(crate) prefix: String,
    pub(crate) release: String,
    pub(crate) source_repository: String,
    pub(crate) source_run_id: String,
}

impl Report {
    pub(crate) fn new(source: Source, objects: Vec<Object>) -> Self {
        Self {
            bucket: source.bucket,
            objects,
            prefix: source.prefix,
            release: source.release,
            schema: SCHEMA,
            source_repository: source.source_repository,
            source_run_id: source.source_run_id,
        }
    }

    pub(crate) fn to_json(&self) -> Result<String, Error> {
        Ok(serde_json::to_string_pretty(self)?)
    }
}
