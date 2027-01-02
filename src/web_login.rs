//! `zed auth web`: get a registry token that its person allows in the browser.
//!
//! The website does the asking: it shows what the token may do, and takes a
//! passkey or a code from an authenticator app. Here we only show the same
//! short code, wait, and keep the token. This is the device flow of RFC 8628.

use std::io::{IsTerminal as _, Read as _};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use reqwest::Url;
use reqwest::blocking::Client;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::config::{Config, Credentials};

const PUBLIC_SITE: &str = "https://app.zpkg.net";
const MAX_ANSWER_BYTES: u64 = 64 * 1024;
const MAX_WAIT: Duration = Duration::from_secs(900);

/// What the person is asked to allow.
#[derive(Debug, Serialize)]
pub struct Asked {
    pub name: String,
    pub org: Option<String>,
    pub scopes: Vec<String>,
    pub days: u32,
}

/// What to do with the address and the token.
#[derive(Debug, Clone, Copy)]
pub struct Options {
    pub open_browser: bool,
    /// Print the token and keep nothing, for a secret store.
    pub print_token: bool,
}

#[derive(Deserialize)]
struct Started {
    device_code: String,
    user_code: String,
    expires_in: u64,
    interval: u64,
}

#[derive(Deserialize)]
struct Refused {
    error: Reason,
    detail: Option<String>,
}

/// The names of RFC 8628, and some of the website's own.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Reason {
    AuthorizationPending,
    SlowDown,
    TemporarilyUnavailable,
    AccessDenied,
    ExpiredToken,
    TooManyTokens,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct Allowed {
    token: String,
}

/// An answer of the website: what we asked for, or why not.
enum Answer<T> {
    Yes(T),
    No(Refused),
}

/// What the website says while we wait.
enum Progress {
    Done(String),
    Waiting,
    Over(&'static str),
}

/// Returns the token when `print_token` asks for it, and otherwise saves it.
/// `tell` shows a line to the person.
pub fn login(
    cfg: &Config,
    site: Option<&str>,
    asked: &Asked,
    options: Options,
    tell: impl Fn(&str),
) -> Result<Option<String>> {
    let site = site_for(cfg, site)?;
    let client = crate::registry::client_for(&site)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()
        .context("building the HTTP client")?;
    let started: Started = match post(&client, &site, "cli/start", asked)? {
        Answer::Yes(started) => started,
        Answer::No(why) => bail!(
            "{}",
            why.detail
                .unwrap_or_else(|| format!("{site} did not accept the request"))
        ),
    };
    let address = approval_address(&site, &started.user_code)?;
    tell("Open this address, check that it shows the same code, and allow it:");
    tell(&format!("  {address}\nCode: {}", started.user_code));
    if options.open_browser && cfg.interactive && std::io::stderr().is_terminal() {
        open(&address);
    }
    let token = wait(&client, &site, &started)?;
    if options.print_token {
        return Ok(Some(token));
    }
    Credentials::load(&cfg.home)?
        .with_token(&cfg.registry, token)
        .save(&cfg.home)?;
    tell(&format!(
        "saved a token for {} ({} days)",
        cfg.registry, asked.days
    ));
    if cfg.token.is_some() {
        tell("warning: ZED_PKG_TOKEN is set and is used instead of it");
    } else if crate::auth::has_session(cfg) {
        tell(
            "warning: you are also signed in with `zed login`, which is used instead; run `zed logout` to use this token",
        );
    }
    Ok(None)
}

/// The website that belongs to the registry.
fn site_for(cfg: &Config, site: Option<&str>) -> Result<Url> {
    let text = match site {
        Some(site) => site,
        None if crate::registry::is_public_registry(&cfg.registry) => PUBLIC_SITE,
        None => bail!(
            "zed does not know the website of {}; name it with --site",
            cfg.registry
        ),
    };
    let url = Url::parse(text).with_context(|| format!("`{text}` is not an address"))?;
    if url.scheme() != "https" && !crate::registry::url_is_loopback(&url) {
        bail!("`{text}` must start with https://, because a token comes from it");
    }
    if url.path() != "/" || url.query().is_some() || !url.username().is_empty() {
        bail!("`{text}` must be only the address of the website, without a path");
    }
    Ok(url)
}

/// Built here and not taken from the answer, so it always leads to the website
/// that we asked.
fn approval_address(site: &Url, code: &str) -> Result<Url> {
    let well_formed = code.len() == 9
        && code.bytes().enumerate().all(|(at, byte)| {
            if at == 4 {
                byte == b'-'
            } else {
                byte.is_ascii_uppercase()
            }
        });
    if !well_formed {
        bail!("{site} sent a code that is not one");
    }
    Ok(site.join(&format!("cli?code={code}"))?)
}

fn wait(client: &Client, site: &Url, started: &Started) -> Result<String> {
    let end = Instant::now() + Duration::from_secs(started.expires_in).min(MAX_WAIT);
    let pause = Duration::from_secs(started.interval.clamp(1, 30));
    while Instant::now() < end {
        std::thread::sleep(pause);
        match ask(client, site, &started.device_code) {
            Progress::Done(token) => return Ok(token),
            Progress::Waiting => {}
            Progress::Over(why) => bail!("{why}"),
        }
    }
    bail!("nobody allowed it in time; run the command again")
}

fn ask(client: &Client, site: &Url, device_code: &str) -> Progress {
    let question = serde_json::json!({ "device_code": device_code });
    match post::<Allowed>(client, site, "cli/token", &question) {
        Ok(Answer::Yes(allowed)) => Progress::Done(allowed.token),
        Ok(Answer::No(why)) => match why.error {
            Reason::AuthorizationPending | Reason::SlowDown | Reason::TemporarilyUnavailable => {
                Progress::Waiting
            }
            Reason::AccessDenied => Progress::Over("the request was refused in the browser"),
            Reason::ExpiredToken => Progress::Over("the request is over; run the command again"),
            Reason::TooManyTokens => {
                Progress::Over("you have too many active tokens; revoke one on the website first")
            }
            Reason::Other => Progress::Over("the website made no token; run the command again"),
        },
        // The network may come back before the request ends.
        Err(_) => Progress::Waiting,
    }
}

fn post<T: DeserializeOwned>(
    client: &Client,
    site: &Url,
    path: &str,
    body: &impl Serialize,
) -> Result<Answer<T>> {
    let url = site.join(path)?;
    let response = client
        .post(url)
        .json(body)
        .send()
        .with_context(|| format!("{site} does not answer"))?;
    let status = response.status();
    let text = std::io::read_to_string(response.take(MAX_ANSWER_BYTES))
        .with_context(|| format!("reading the answer of {site}"))?;
    let unexpected = || format!("{site} gave an unexpected answer ({status})");
    if status.is_success() {
        return serde_json::from_str(&text)
            .map(Answer::Yes)
            .with_context(unexpected);
    }
    serde_json::from_str(&text)
        .map(Answer::No)
        .with_context(unexpected)
}

/// Best effort: the address is on the screen in any case.
fn open(address: &Url) {
    let (program, args): (&str, &[&str]) = if cfg!(target_os = "macos") {
        ("open", &[])
    } else if cfg!(windows) {
        ("rundll32", &["url.dll,FileProtocolHandler"])
    } else {
        ("xdg-open", &[])
    };
    let _ = Command::new(program)
        .args(args)
        .arg(address.as_str())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_address_leads_to_the_site_we_asked() -> Result<()> {
        let site = Url::parse("https://app.zpkg.net")?;
        assert_eq!(
            approval_address(&site, "BCDF-GHJK")?.as_str(),
            "https://app.zpkg.net/cli?code=BCDF-GHJK"
        );
        for code in [
            "",
            "BCDFGHJK",
            "bcdf-ghjk",
            "BCDF-GHJ&",
            "//evil.te",
            "BCDF-GHJKL",
        ] {
            assert!(approval_address(&site, code).is_err(), "{code}");
        }
        Ok(())
    }
}
