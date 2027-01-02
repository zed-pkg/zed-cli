//! AWS Signature Version 4, as far as R2 needs it: region `auto`, no query.

use std::collections::BTreeMap;

use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use time::format_description::BorrowedFormatItem;
use time::macros::format_description;

use crate::error::Error;

const DAY: &[BorrowedFormatItem<'_>] = format_description!("[year][month][day]");
const MOMENT: &[BorrowedFormatItem<'_>] =
    format_description!("[year][month][day]T[hour][minute][second]Z");

/// The headers of a request by lowercase name, in the order in which they are signed.
pub(crate) type Headers = BTreeMap<String, String>;

pub(crate) struct Request<'a> {
    pub(crate) method: &'a str,
    /// Already encoded by [`encode_path`].
    pub(crate) path: &'a str,
    pub(crate) headers: &'a Headers,
    pub(crate) payload_sha256: &'a str,
}

pub(crate) fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// Encodes everything but letters, digits and `-_.~`, and keeps the slashes.
pub(crate) fn encode_path(path: &str) -> String {
    path.bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-_.~/".contains(&byte) {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

/// The value of `x-amz-date`.
pub(crate) fn moment(now: OffsetDateTime) -> Result<String, Error> {
    now.format(MOMENT)
        .map_err(|_| Error::Sign("the time has no such form"))
}

fn mac(key: &[u8], text: &str) -> Result<Vec<u8>, Error> {
    Hmac::<Sha256>::new_from_slice(key)
        .map(|mac| mac.chain_update(text).finalize().into_bytes().to_vec())
        .map_err(|_| Error::Sign("the key has a wrong length"))
}

/// The value of `authorization`. `now` is in UTC.
pub(crate) fn authorization(
    request: &Request<'_>,
    access_key_id: &str,
    secret_access_key: &str,
    now: OffsetDateTime,
) -> Result<String, Error> {
    let lines = request
        .headers
        .iter()
        .map(|(name, value)| {
            let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
            format!("{name}:{value}\n")
        })
        .collect::<String>();
    let names = request
        .headers
        .keys()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(";");
    let canonical = [
        request.method,
        request.path,
        "",
        &lines,
        &names,
        request.payload_sha256,
    ]
    .join("\n");
    let day = now
        .format(DAY)
        .map_err(|_| Error::Sign("the time has no such form"))?;
    let scope = format!("{day}/auto/s3/aws4_request");
    let to_sign = [
        "AWS4-HMAC-SHA256",
        &moment(now)?,
        &scope,
        &sha256_hex(canonical.as_bytes()),
    ]
    .join("\n");
    let signature = [day.as_str(), "auto", "s3", "aws4_request", to_sign.as_str()]
        .into_iter()
        .try_fold(
            format!("AWS4{secret_access_key}").into_bytes(),
            |key, text| mac(&key, text),
        )?;
    Ok(format!(
        "AWS4-HMAC-SHA256 Credential={access_key_id}/{scope},SignedHeaders={names},Signature={}",
        hex::encode(signature)
    ))
}

#[cfg(test)]
mod tests {
    use time::OffsetDateTime;
    use time::macros::datetime;

    use super::{Headers, Request, authorization, encode_path, sha256_hex};

    // The expected values come from the Python script that this program replaced.

    struct Case<'a> {
        account: String,
        keys: (&'a str, &'a str),
        now: OffsetDateTime,
        method: &'a str,
        path: String,
        body: &'a [u8],
        more: &'a [(&'a str, &'a str)],
    }

    fn signed(case: &Case<'_>) -> Option<String> {
        let payload_sha256 = sha256_hex(case.body);
        let fixed = [
            ("host", format!("{}.r2.cloudflarestorage.com", case.account)),
            ("x-amz-content-sha256", payload_sha256.clone()),
            ("x-amz-date", super::moment(case.now).ok()?),
        ];
        let more = case
            .more
            .iter()
            .map(|&(name, value)| (name, value.to_owned()));
        let headers = fixed
            .into_iter()
            .chain(more)
            .map(|(name, value)| (name.to_owned(), value))
            .collect::<Headers>();
        let request = Request {
            method: case.method,
            path: &case.path,
            headers: &headers,
            payload_sha256: &payload_sha256,
        };
        authorization(&request, case.keys.0, case.keys.1, case.now).ok()
    }

    #[test]
    fn an_upload_is_signed() {
        let sha256 = sha256_hex(b"payload");
        let found = signed(&Case {
            account: "0".repeat(32),
            keys: ("ACCESS", "SECRET"),
            now: datetime!(2026-08-08 12:34:56 UTC),
            method: "PUT",
            path: "/bucket/a%20b.tar.gz".to_owned(),
            body: b"payload",
            more: &[
                ("content-type", "application/octet-stream"),
                ("x-amz-meta-sha256", &sha256),
            ],
        });
        assert_eq!(
            found.as_deref(),
            Some(
                "AWS4-HMAC-SHA256 Credential=ACCESS/20260808/auto/s3/aws4_request,\
                 SignedHeaders=content-type;host;x-amz-content-sha256;x-amz-date;x-amz-meta-sha256,\
                 Signature=b67d84d9009a3c795169e093c59516349e86f7b9c954a2d96ba62ba6e675d16a"
            )
        );
    }

    #[test]
    fn a_question_without_a_body_is_signed() {
        let found = signed(&Case {
            account: "ab".repeat(16),
            keys: ("KEY", "s/e+c=ret"),
            now: datetime!(2027-01-02 03:04:05 UTC),
            method: "HEAD",
            path: encode_path("/zed-pkg-releases"),
            body: b"",
            more: &[],
        });
        assert_eq!(
            found.as_deref(),
            Some(
                "AWS4-HMAC-SHA256 Credential=KEY/20270102/auto/s3/aws4_request,\
                 SignedHeaders=host;x-amz-content-sha256;x-amz-date,\
                 Signature=3e3f61f70a908f2149a0c3b58df6ddf2b899e395fecef0834b0b4a4f7fd2ef89"
            )
        );
    }

    #[test]
    fn unusual_names_and_spaces_are_signed() {
        let path = encode_path("/zed-pkg-releases/zed-cli/v1/a b+ü~(1).tar.gz");
        assert_eq!(
            path,
            "/zed-pkg-releases/zed-cli/v1/a%20b%2B%C3%BC~%281%29.tar.gz"
        );
        let sha256 = sha256_hex(b"payload");
        let found = signed(&Case {
            account: "ab".repeat(16),
            keys: ("KEY", "s/e+c=ret"),
            now: datetime!(2027-01-02 03:04:05 UTC),
            method: "PUT",
            path,
            body: b"payload",
            more: &[
                ("content-type", "application/x-tar"),
                ("cache-control", "private, max-age=31536000, immutable"),
                ("x-amz-meta-sha256", &sha256),
                ("x-amz-meta-release", " v1   two "),
            ],
        });
        assert_eq!(
            found.as_deref(),
            Some(
                "AWS4-HMAC-SHA256 Credential=KEY/20270102/auto/s3/aws4_request,\
                 SignedHeaders=cache-control;content-type;host;x-amz-content-sha256;x-amz-date;\
                 x-amz-meta-release;x-amz-meta-sha256,\
                 Signature=02e94c44f9d92b1fe0949a79b0756dc1d4f2e33ed09607b60126aa43aeadd8ca"
            )
        );
    }
}
