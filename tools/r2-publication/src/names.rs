//! Names that are safe to put into an object's address.

use crate::error::Error;

fn is_bucket(name: &str) -> bool {
    let inner = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    let bytes = name.as_bytes();
    (3..=63).contains(&bytes.len())
        && bytes
            .iter()
            .all(|&byte| inner(byte) || byte == b'.' || byte == b'-')
        && bytes.first().copied().is_some_and(inner)
        && bytes.last().copied().is_some_and(inner)
        && !["..", ".-", "-."].iter().any(|pair| name.contains(pair))
}

pub(crate) fn bucket(name: &str) -> Result<String, Error> {
    if is_bucket(name) {
        Ok(name.to_owned())
    } else {
        Err(Error::Bucket(name.to_owned()))
    }
}

pub(crate) fn prefix(given: &str) -> Result<String, Error> {
    let trimmed = given.trim_matches('/');
    if trimmed
        .split('/')
        .any(|part| matches!(part, "" | "." | ".."))
    {
        Err(Error::Prefix(given.to_owned()))
    } else {
        Ok(trimmed.to_owned())
    }
}

/// The types of the files in a release. R2 only stores them.
pub(crate) fn content_type(file: &str) -> &'static str {
    let name = file.to_ascii_lowercase();
    let ends = |endings: &[&str]| endings.iter().any(|ending| name.ends_with(ending));
    if ends(&[".tar.gz", ".tgz", ".tar.xz", ".tar"]) {
        "application/x-tar"
    } else if ends(&[".zip"]) {
        "application/zip"
    } else if ends(&[".json"]) {
        "application/json"
    } else if ends(&[".txt"]) {
        "text/plain"
    } else {
        "application/octet-stream"
    }
}

#[cfg(test)]
mod tests {
    use super::{bucket, content_type, prefix};

    #[test]
    fn buckets_follow_the_rules_of_r2() {
        let long = "a".repeat(63);
        for good in ["zed-pkg-releases", "a.b", "0-0", long.as_str()] {
            assert!(bucket(good).is_ok(), "{good}");
        }
        let too_long = "a".repeat(64);
        for bad in [
            "",
            "ab",
            "Abc",
            "-ab",
            "ab-",
            "a..b",
            "a.-b",
            "a-.b",
            "a/b",
            "a_b",
            "abc\n",
            too_long.as_str(),
        ] {
            assert!(bucket(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_prefix_never_leaves_its_place() {
        assert_eq!(prefix("/zed-cli/v1/").ok().as_deref(), Some("zed-cli/v1"));
        for bad in ["", "/", "a//b", "a/./b", "a/../b", ".."] {
            assert!(prefix(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn release_files_get_their_type() {
        let types = [
            ("zed-x86_64-apple-darwin.tar.gz", "application/x-tar"),
            ("zed-x86_64-pc-windows-msvc.ZIP", "application/zip"),
            ("SOURCE.json", "application/json"),
            ("SHA256SUMS", "application/octet-stream"),
            ("zed.zip.sha256", "application/octet-stream"),
        ];
        for (file, expected) in types {
            assert_eq!(content_type(file), expected, "{file}");
        }
    }
}
