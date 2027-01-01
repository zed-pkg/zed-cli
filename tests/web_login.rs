//! `zed auth web` against a website that answers in a fixed order.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpListener;
use std::process::{Command, Output};
use std::thread::{self, JoinHandle};

use anyhow::{Context as _, Result, anyhow};

const STARTED: &str = r#"{"device_code":"secret","user_code":"BCDF-GHJK","verification_uri":"https://evil.test","expires_in":600,"interval":1}"#;
const PENDING: &str = r#"{"error":"authorization_pending"}"#;

/// Answers one request after the other, and returns what came in.
fn website(answers: Vec<(u16, &'static str)>) -> Result<(String, JoinHandle<Result<Vec<String>>>)> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let site = format!("http://{}", listener.local_addr()?);
    let handle = thread::spawn(move || {
        answers
            .into_iter()
            .map(|(status, answer)| {
                let (mut stream, _) = listener.accept()?;
                let mut reader = BufReader::new(stream.try_clone()?);
                let mut head = String::new();
                while !head.ends_with("\r\n\r\n") {
                    if reader.read_line(&mut head)? == 0 {
                        break;
                    }
                }
                let length: usize = head
                    .lines()
                    .filter_map(|line| line.split_once(": "))
                    .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                    .context("no length")?
                    .1
                    .parse()?;
                let mut body = vec![0; length];
                reader.read_exact(&mut body)?;
                write!(
                    stream,
                    "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}",
                    answer.len()
                )?;
                let path = head.split(' ').nth(1).unwrap_or_default();
                Ok(format!("{path} {}", String::from_utf8(body)?))
            })
            .collect()
    });
    Ok((site, handle))
}

fn zed(home: &std::path::Path, args: &[&str]) -> Result<Output> {
    // Windows opens no network connection without it.
    let system = std::env::var_os("SystemRoot").map(|root| ("SystemRoot", root));
    Ok(Command::new(env!("CARGO_BIN_EXE_zed"))
        .env_clear()
        .envs(system)
        .env("HOME", home)
        .env("ZED_PKG_HOME", home)
        .args([
            "--registry",
            "https://registry.example.com",
            "auth",
            "web",
            "--no-browser",
        ])
        .args(args)
        .output()?)
}

fn received(handle: JoinHandle<Result<Vec<String>>>) -> Result<Vec<String>> {
    handle.join().map_err(|_| anyhow!("the website stopped"))?
}

#[test]
fn a_token_that_was_allowed_is_saved_and_not_shown() -> Result<()> {
    let home = tempfile::tempdir()?;
    let (site, handle) = website(vec![
        (200, STARTED),
        (400, PENDING),
        (503, r#"{"error":"temporarily_unavailable"}"#),
        (200, r#"{"token":"zpkg_abc","name":"ci","days":7}"#),
    ])?;
    let done = zed(
        home.path(),
        &[
            "--site", &site, "--scope", "upload", "--days", "7", "--org", "acme", "--name", "ci",
        ],
    )?;
    let shown = String::from_utf8(done.stderr)?;
    assert!(done.status.success(), "{shown}");
    assert!(
        shown.contains(&format!("{site}/cli?code=BCDF-GHJK")),
        "{shown}"
    );
    assert!(
        !shown.contains("evil.test") && !shown.contains("zpkg_abc"),
        "{shown}"
    );
    assert!(done.stdout.is_empty());
    let asked = received(handle)?;
    assert_eq!(
        asked[0],
        r#"/cli/start {"name":"ci","org":"acme","scopes":["upload"],"days":7}"#
    );
    assert_eq!(asked[3], r#"/cli/token {"device_code":"secret"}"#);
    let saved = std::fs::read_to_string(home.path().join("credentials.toml"))?;
    assert!(
        saved.contains("https://registry.example.com") && saved.contains("zpkg_abc"),
        "{saved}"
    );
    Ok(())
}

#[test]
fn print_token_gives_only_the_token_and_saves_nothing() -> Result<()> {
    let home = tempfile::tempdir()?;
    let (site, handle) = website(vec![(200, STARTED), (200, r#"{"token":"zpkg_abc"}"#)])?;
    let done = zed(home.path(), &["--site", &site, "--print-token"])?;
    assert_eq!(String::from_utf8(done.stdout)?, "zpkg_abc\n");
    assert!(!home.path().join("credentials.toml").exists());
    assert!(received(handle)?[0].contains(r#""org":null,"scopes":["upload","yank"],"days":30"#));
    Ok(())
}

#[test]
fn a_refusal_is_told_and_saves_nothing() -> Result<()> {
    for (answers, reason) in [
        (
            vec![(200, STARTED), (400, r#"{"error":"access_denied"}"#)],
            "refused in the browser",
        ),
        (
            vec![(200, STARTED), (400, r#"{"error":"expired_token"}"#)],
            "the request is over",
        ),
        (
            vec![(
                400,
                r#"{"error":"invalid_request","detail":"A token lasts 1 to 365 days."}"#,
            )],
            "1 to 365 days",
        ),
        (vec![(200, "<html>")], "unexpected answer"),
    ] {
        let home = tempfile::tempdir()?;
        let (site, handle) = website(answers)?;
        let done = zed(home.path(), &["--site", &site])?;
        let shown = String::from_utf8(done.stderr)?;
        assert!(!done.status.success() && shown.contains(reason), "{shown}");
        assert!(!home.path().join("credentials.toml").exists());
        received(handle)?;
    }
    Ok(())
}

#[test]
fn a_token_comes_only_from_a_named_and_encrypted_website() -> Result<()> {
    let home = tempfile::tempdir()?;
    for (args, reason) in [
        (&[][..], "name it with --site"),
        (
            &["--site", "http://app.example.com"],
            "must start with https://",
        ),
        (&["--site", "https://app.example.com/x"], "without a path"),
        (&["--site", "app"], "is not an address"),
    ] {
        let shown = String::from_utf8(zed(home.path(), args)?.stderr)?;
        assert!(shown.contains(reason), "{shown}");
    }
    Ok(())
}
