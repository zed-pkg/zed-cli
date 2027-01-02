//! The client against a small HTTP server that checks what really arrives.

use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpListener;

use time::PrimitiveDateTime;
use time::macros::format_description;

use super::{Client, Credentials, Error};
use crate::publish::{Policy, publish};
use crate::report::{Source, Status};
use crate::sign::{self, Headers, Request, sha256_hex};

const ACCOUNT: &str = "0123456789abcdef0123456789abcdef";

#[derive(Debug, thiserror::Error)]
enum Problem {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Publication(#[from] Error),
    #[error("the server stopped")]
    Server,
    #[error("the object did not arrive")]
    Missing,
}

fn credentials() -> Result<Credentials, Error> {
    Credentials::new(ACCOUNT.to_owned(), "KEY".to_owned(), "SECRET".to_owned())
}

struct Arrived {
    method: String,
    path: String,
    headers: Headers,
    body: Vec<u8>,
}

fn read(reader: &mut impl BufRead) -> io::Result<Arrived> {
    let lines = reader
        .by_ref()
        .lines()
        .take_while(|line| line.as_ref().map_or(true, |line| !line.is_empty()))
        .collect::<io::Result<Vec<_>>>()?;
    let headers = lines
        .iter()
        .filter_map(|line| line.split_once(": "))
        .map(|(name, value)| (name.to_ascii_lowercase(), value.to_owned()))
        .collect::<Headers>();
    let size = headers
        .get("content-length")
        .and_then(|size| size.parse().ok())
        .unwrap_or(0);
    let body = reader
        .by_ref()
        .take(size)
        .bytes()
        .collect::<io::Result<Vec<_>>>()?;
    let word = |at| {
        lines
            .first()
            .and_then(|line| line.split(' ').nth(at))
            .unwrap_or_default()
            .to_owned()
    };
    Ok(Arrived {
        method: word(0),
        path: word(1),
        headers,
        body,
    })
}

/// Signs again what arrived, as R2 does.
fn is_signed(arrived: &Arrived) -> Option<bool> {
    let given = arrived.headers.get("authorization")?;
    let names = given.split_once("SignedHeaders=")?.1.split_once(',')?.0;
    let headers = names
        .split(';')
        .map(|name| Some((name.to_owned(), arrived.headers.get(name)?.clone())))
        .collect::<Option<Headers>>()?;
    let moment = format_description!("[year][month][day]T[hour][minute][second]Z");
    let now = PrimitiveDateTime::parse(headers.get("x-amz-date")?, moment)
        .ok()?
        .assume_utc();
    let payload_sha256 = sha256_hex(&arrived.body);
    let request = Request {
        method: &arrived.method,
        path: &arrived.path,
        headers: &headers,
        payload_sha256: &payload_sha256,
    };
    let host = format!("{ACCOUNT}.r2.cloudflarestorage.com");
    Some(
        headers.get("host") == Some(&host)
            && headers.get("x-amz-content-sha256") == Some(&payload_sha256)
            && sign::authorization(&request, "KEY", "SECRET", now)
                .ok()
                .as_ref()
                == Some(given),
    )
}

/// An R2 without a bucket, for this many requests. Gives back what it stored.
fn serve(listener: &TcpListener, requests: usize) -> io::Result<BTreeMap<String, Arrived>> {
    (0..requests).try_fold(BTreeMap::new(), |stored, _| {
        let (stream, _) = listener.accept()?;
        let arrived = read(&mut BufReader::new(&stream))?;
        let signed = is_signed(&arrived) == Some(true);
        let accepted = signed && arrived.method == "PUT";
        let answer = if !signed {
            "403 Forbidden\r\ncontent-length: 0".to_owned()
        } else if accepted {
            "200 OK\r\ncontent-length: 0".to_owned()
        } else {
            stored.get(&arrived.path).map_or_else(
                || "404 Not Found\r\ncontent-length: 0".to_owned(),
                |found: &Arrived| {
                    let sha256 = found
                        .headers
                        .get("x-amz-meta-sha256")
                        .map_or("", String::as_str);
                    format!(
                        "200 OK\r\ncontent-length: {}\r\nx-amz-meta-sha256: {sha256}",
                        found.body.len()
                    )
                },
            )
        };
        (&stream)
            .write_all(format!("HTTP/1.1 {answer}\r\nconnection: close\r\n\r\n").as_bytes())?;
        let new = accepted.then(|| (arrived.path.clone(), arrived));
        Ok(stored.into_iter().chain(new).collect())
    })
}

#[test]
fn a_release_arrives_signed_and_complete() -> Result<(), Problem> {
    let root = tempfile::tempdir()?;
    std::fs::write(root.path().join("zed linux+1.tar.gz"), "linux")?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let client = &mut Client {
        endpoint: format!("http://{}", listener.local_addr()?),
        ..Client::new(credentials()?)?
    };
    let source = Source {
        bucket: "zed-pkg-releases".to_owned(),
        prefix: "zed-cli/v1".to_owned(),
        release: "v1".to_owned(),
        source_repository: "zed-pkg/zed-cli".to_owned(),
        source_run_id: "123".to_owned(),
    };
    // No bucket, create it, there it is; no object, upload it, there it is.
    let server = std::thread::spawn(move || serve(&listener, 6));
    let policy = Policy {
        create_bucket: true,
        ..Policy::default()
    };
    let report = publish(client, source, root.path(), policy)?;
    let stored = server.join().map_err(|_| Problem::Server)??;

    assert_eq!(
        report
            .objects
            .iter()
            .map(|object| object.status)
            .collect::<Vec<_>>(),
        [Status::Uploaded]
    );
    assert!(stored.contains_key("/zed-pkg-releases"));
    let object = stored
        .get("/zed-pkg-releases/zed-cli/v1/zed%20linux%2B1.tar.gz")
        .ok_or(Problem::Missing)?;
    assert_eq!(object.body, b"linux");
    let expected = [
        ("content-type", "application/x-tar"),
        ("cache-control", "private, max-age=31536000, immutable"),
        ("x-amz-meta-release", "v1"),
        ("x-amz-meta-source-repository", "zed-pkg/zed-cli"),
        ("x-amz-meta-source-run-id", "123"),
    ];
    for (name, value) in expected {
        assert_eq!(
            object.headers.get(name).map(String::as_str),
            Some(value),
            "{name}"
        );
    }
    Ok(())
}

#[test]
fn wrong_keys_stop_it_and_are_not_shown() -> Result<(), Problem> {
    let root = tempfile::tempdir()?;
    std::fs::write(root.path().join("zed.zip"), "windows")?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let wrong = Credentials::new(
        ACCOUNT.to_owned(),
        "KEY".to_owned(),
        "WRONG-SECRET".to_owned(),
    )?;
    let client = &mut Client {
        endpoint: format!("http://{}", listener.local_addr()?),
        ..Client::new(wrong)?
    };
    let server = std::thread::spawn(move || serve(&listener, 1));
    let source = Source {
        bucket: "zed-pkg-releases".to_owned(),
        prefix: "zed-cli/v1".to_owned(),
        release: "v1".to_owned(),
        source_repository: "zed-pkg/zed-cli".to_owned(),
        source_run_id: "123".to_owned(),
    };
    let message = publish(client, source, root.path(), Policy::default())
        .err()
        .map(|error| error.to_string());
    let stored = server.join().map_err(|_| Problem::Server)??;
    assert_eq!(
        message.as_deref(),
        Some("R2 HEAD /zed-pkg-releases failed with HTTP 403: ")
    );
    assert!(stored.is_empty());
    Ok(())
}

#[test]
fn credentials_have_to_be_complete() {
    let given = |account: &str, key: &str, secret: &str| {
        Credentials::new(account.to_owned(), key.to_owned(), secret.to_owned()).err()
    };
    assert!(given(ACCOUNT, "KEY", "SECRET").is_none());
    for account in ["", "0123", &ACCOUNT.to_uppercase(), &format!("{ACCOUNT}0")] {
        assert!(
            matches!(given(account, "KEY", "SECRET"), Some(Error::Account)),
            "{account}"
        );
    }
    assert!(matches!(given(ACCOUNT, "", "SECRET"), Some(Error::Keys)));
    assert!(matches!(given(ACCOUNT, "KEY", ""), Some(Error::Keys)));
}
