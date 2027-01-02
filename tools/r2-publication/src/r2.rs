//! The few requests of the S3 protocol that a publication needs, for Cloudflare R2.

use std::time::Duration;

use reqwest::blocking::Response;
use reqwest::{Method, StatusCode, redirect};
use time::OffsetDateTime;

use crate::error::Error;
use crate::publish::{Store, Stored, Upload};
use crate::sign::{self, Headers, Request, encode_path, sha256_hex};

const TIMEOUT: Duration = Duration::from_secs(120);
/// How much of an error's answer is shown.
const DETAIL_CHARS: usize = 500;

/// Has no `Debug`, so that the keys cannot end up in a message.
pub(crate) struct Credentials {
    account_id: String,
    access_key_id: String,
    secret_access_key: String,
}

impl Credentials {
    pub(crate) fn new(
        account_id: String,
        access_key_id: String,
        secret_access_key: String,
    ) -> Result<Self, Error> {
        let is_account = account_id.len() == 32
            && account_id
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
        if !is_account {
            Err(Error::Account)
        } else if access_key_id.is_empty() || secret_access_key.is_empty() {
            Err(Error::Keys)
        } else {
            Ok(Self {
                account_id,
                access_key_id,
                secret_access_key,
            })
        }
    }

    pub(crate) fn from_env() -> Result<Self, Error> {
        let value = |name| std::env::var(name).unwrap_or_default();
        Self::new(
            value("CLOUDFLARE_ACCOUNT_ID"),
            value("R2_ACCESS_KEY_ID"),
            value("R2_SECRET_ACCESS_KEY"),
        )
    }
}

pub(crate) struct Client {
    http: reqwest::blocking::Client,
    credentials: Credentials,
    host: String,
    endpoint: String,
}

impl Client {
    pub(crate) fn new(credentials: Credentials) -> Result<Self, Error> {
        let host = format!("{}.r2.cloudflarestorage.com", credentials.account_id);
        Ok(Self {
            // A signature is for one address, so a redirect is an error.
            http: reqwest::blocking::Client::builder()
                .timeout(TIMEOUT)
                .redirect(redirect::Policy::none())
                .build()?,
            endpoint: format!("https://{host}"),
            credentials,
            host,
        })
    }

    /// Nothing there is `None`. Every other answer but a success is an error.
    fn send(
        &self,
        method: &'static str,
        path: &str,
        more: Headers,
        body: Vec<u8>,
    ) -> Result<Option<Response>, Error> {
        let now = OffsetDateTime::now_utc();
        let encoded = encode_path(path);
        let payload_sha256 = sha256_hex(&body);
        let fixed = [
            ("host", self.host.clone()),
            ("x-amz-content-sha256", payload_sha256.clone()),
            ("x-amz-date", sign::moment(now)?),
        ];
        let headers = more
            .into_iter()
            .chain(fixed.map(|(name, value)| (name.to_owned(), value)))
            .collect::<Headers>();
        let request = Request {
            method,
            path: &encoded,
            headers: &headers,
            payload_sha256: &payload_sha256,
        };
        let keys = &self.credentials;
        let authorization =
            sign::authorization(&request, &keys.access_key_id, &keys.secret_access_key, now)?;
        let verb = if method == "PUT" {
            Method::PUT
        } else {
            Method::HEAD
        };
        let unsent = self
            .http
            .request(verb, format!("{}{encoded}", self.endpoint))
            .header("authorization", authorization);
        let unsent = headers
            .iter()
            .fold(unsent, |unsent, (name, value)| unsent.header(name, value));
        let unsent = if method == "PUT" {
            unsent.body(body)
        } else {
            unsent
        };
        let response = unsent.send()?;
        match response.status() {
            StatusCode::NOT_FOUND => Ok(None),
            status if status.is_success() => Ok(Some(response)),
            status => Err(Error::Status {
                method,
                path: path.to_owned(),
                status: status.as_u16(),
                detail: response
                    .text()
                    .unwrap_or_default()
                    .chars()
                    .take(DETAIL_CHARS)
                    .collect(),
            }),
        }
    }

    fn put_or_fail(&self, path: &str, headers: Headers, body: Vec<u8>) -> Result<(), Error> {
        self.send("PUT", path, headers, body)?
            .map(drop)
            .ok_or_else(|| Error::Status {
                method: "PUT",
                path: path.to_owned(),
                status: StatusCode::NOT_FOUND.as_u16(),
                detail: String::new(),
            })
    }
}

fn header<'a>(response: &'a Response, name: &str) -> Option<&'a str> {
    response.headers().get(name)?.to_str().ok()
}

impl Store for Client {
    fn bucket_exists(&mut self, bucket: &str) -> Result<bool, Error> {
        Ok(self
            .send("HEAD", &format!("/{bucket}"), Headers::new(), Vec::new())?
            .is_some())
    }

    fn create_bucket(&mut self, bucket: &str) -> Result<(), Error> {
        self.put_or_fail(&format!("/{bucket}"), Headers::new(), Vec::new())
    }

    fn head(&mut self, bucket: &str, key: &str) -> Result<Option<Stored>, Error> {
        let found = self.send(
            "HEAD",
            &format!("/{bucket}/{key}"),
            Headers::new(),
            Vec::new(),
        )?;
        Ok(found.map(|response| Stored {
            size: header(&response, "content-length")
                .and_then(|size| size.parse().ok())
                .unwrap_or(0),
            sha256: header(&response, "x-amz-meta-sha256").map(str::to_owned),
        }))
    }

    fn put(&mut self, upload: Upload<'_>) -> Result<(), Error> {
        let plain = [
            ("content-type", upload.content_type),
            ("cache-control", upload.cache_control),
        ]
        .map(|(name, value)| (name.to_owned(), value.to_owned()));
        let metadata = upload
            .metadata
            .map(|(name, value)| (format!("x-amz-meta-{name}"), value.to_owned()));
        let headers = plain.into_iter().chain(metadata).collect();
        self.put_or_fail(
            &format!("/{}/{}", upload.bucket, upload.key),
            headers,
            upload.body,
        )
    }
}

#[cfg(test)]
#[path = "r2_tests.rs"]
mod tests;
