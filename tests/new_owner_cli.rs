//! An organization changed hands, and the real binary updates a project that
//! uses one of its packages.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

use sha2::{Digest, Sha256};

struct Site(tempfile::TempDir);

impl Site {
    /// A registry on disk, and a project that wants any 1.x of `@acme.net.http`.
    fn new() -> Self {
        let site = Self(tempfile::tempdir().unwrap());
        fs::create_dir_all(site.path("registry/artifacts")).unwrap();
        fs::create_dir_all(site.path("project")).unwrap();
        fs::write(
            site.path("project/.zpkg.toml"),
            "[package]\norg = \"me\"\nname = \"app\"\nversion = \"0.1.0\"\n\n\
             [package.repository]\nvcs = \"git\"\nurl = \"https://github.com/me/app\"\n\n\
             [dependencies]\n\"acme/http\" = \"^1.0.0\"\n",
        )
        .unwrap();
        site
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    /// Publish a version as the holder with this id. `all` lists every version there is now.
    fn publish(&self, version: &str, owner: &str, all: &[&str]) {
        let gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        let mut tar = tar::Builder::new(gzip);
        let manifest = format!(
            "[package]\norg = \"acme\"\nname = \"http\"\nversion = \"{version}\"\n\n\
             [package.repository]\nvcs = \"git\"\nurl = \"https://example.com/x\"\n"
        );
        let mut header = tar::Header::new_ustar();
        header.set_mode(0o644);
        header.set_size(manifest.len() as u64);
        tar.append_data(&mut header, "pkg/.zpkg.toml", manifest.as_bytes())
            .unwrap();
        let archive = tar.into_inner().unwrap().finish().unwrap();
        let sha256 = format!("{:x}", Sha256::digest(&archive));
        let file = self.path(&format!("registry/artifacts/{sha256}.tar.gz"));
        fs::write(&file, &archive).unwrap();
        let package = self.path("registry/packages/acme/http");
        fs::create_dir_all(package.join("versions")).unwrap();
        let listing = serde_json::json!({
            "org": "acme", "name": "http", "vcs": "git", "repo_url": "https://example.com/x",
            "latest": version, "versions": all,
        });
        fs::write(package.join("package.json"), listing.to_string()).unwrap();
        let details = serde_json::json!({
            "org": "acme", "name": "http", "version": version, "sha256": sha256,
            "size": archive.len(), "format": "tar.gz", "vcs_tag": version, "owner_id": owner,
            "download_url": format!("file://{}", file.display()),
            "published_at": "2026-12-31T00:00:00Z",
        });
        let version_file = package.join(format!("versions/{version}.json"));
        fs::write(version_file, details.to_string()).unwrap();
    }

    fn zed(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_zed"))
            .args(args)
            .current_dir(self.path("project"))
            .env("ZED_PKG_HOME", self.path("home"))
            .env(
                "ZED_PKG_REGISTRY",
                format!("file://{}", self.path("registry").display()),
            )
            .output()
            .unwrap()
    }

    fn lock(&self) -> String {
        fs::read_to_string(self.path("project/.zpkg.lock")).unwrap()
    }
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn an_update_to_a_new_owner_needs_a_yes() {
    let site = Site::new();
    site.publish("1.0.0", "first", &["1.0.0"]);
    let first = site.zed(&["install"]);
    assert!(first.status.success(), "{}", stderr(&first));
    assert!(site.lock().contains("owner_id = \"first\""));

    // The same owner publishes again, and nobody is asked.
    site.publish("1.0.1", "first", &["1.0.1", "1.0.0"]);
    let same = site.zed(&["install"]);
    assert!(same.status.success(), "{}", stderr(&same));
    assert!(!stderr(&same).contains("new owner"), "{}", stderr(&same));
    let locked = site.lock();
    assert!(locked.contains("1.0.1"), "{locked}");

    // Another owner does. A test has no terminal, so nobody can say yes.
    site.publish("1.1.0", "second", &["1.1.0", "1.0.1", "1.0.0"]);
    let refused = site.zed(&["install"]);
    assert!(!refused.status.success());
    let said = stderr(&refused);
    assert!(
        said.contains("acme/http: you have 1.0.1, and 1.1.0 was published by the new owner"),
        "{said}"
    );
    assert_eq!(site.lock(), locked, "the project stays as it was");

    let frozen = site.zed(&["install", "--frozen"]);
    assert!(frozen.status.success(), "{}", stderr(&frozen));
    assert_eq!(site.lock(), locked);

    // The message names this way to accept without a terminal.
    let accepted: String = locked
        .lines()
        .filter(|line| !line.starts_with("owner_id"))
        .map(|line| format!("{line}\n"))
        .collect();
    fs::write(site.path("project/.zpkg.lock"), accepted).unwrap();
    let updated = site.zed(&["install"]);
    assert!(updated.status.success(), "{}", stderr(&updated));
    assert!(site.lock().contains("owner_id = \"second\""));
    assert!(site.lock().contains("1.1.0"));
}
