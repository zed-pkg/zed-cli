//! An org that signs: `zed` publishes with its key, and refuses what does not
//! fit the signature, whoever changed it at the registry.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use zed_interfaces::Lockfile;

/// What the registry answers, by path.
type Answers = Arc<Mutex<BTreeMap<String, Vec<u8>>>>;

const PACKAGE: &str = "/v1/packages/acme/net.http";

struct World {
    root: tempfile::TempDir,
    answers: Answers,
    address: String,
}

impl World {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let answers = Answers::default();
        let served = Arc::clone(&answers);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut head = Vec::new();
                let mut byte = [0];
                while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
                    head.push(byte[0]);
                }
                let head = String::from_utf8_lossy(&head).into_owned();
                let path = head.split(' ').nth(1).unwrap_or_default();
                let found = served.lock().unwrap().get(path).cloned();
                let status = if found.is_some() {
                    "200 OK"
                } else {
                    "404 Not Found"
                };
                let body =
                    found.unwrap_or_else(|| br#"{"code":"not_found","message":"none"}"#.to_vec());
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&body);
            }
        });
        Self {
            root: tempfile::tempdir().unwrap(),
            answers,
            address,
        }
    }

    fn path(&self, path: &str) -> std::path::PathBuf {
        self.root.path().join(path)
    }

    fn zed(&self, registry: &str, dir: &str, args: &[&str]) -> Output {
        fs::create_dir_all(self.path(dir)).unwrap();
        // Nothing on this machine is left from before, so every install asks the registry.
        let store = self.path("home/.zpkg/store");
        if store.exists() {
            fs::remove_dir_all(store).unwrap();
        }
        Command::new(env!("CARGO_BIN_EXE_zed"))
            .current_dir(self.path(dir))
            .args(args)
            .env("HOME", self.path("home"))
            .env("ZED_PKG_HOME", self.path("home/.zpkg"))
            .env("ZED_PKG_REGISTRY", registry)
            .env("ZED_PKG_SOURCE_FALLBACK", "false")
            .env("NO_PROXY", "127.0.0.1")
            .env_remove("ZED_PKG_SIGNING_KEY")
            .env_remove("ZED_PKG_TOKEN")
            .env_remove("GITHUB_TOKEN")
            .env_remove("GH_TOKEN")
            .output()
            .unwrap()
    }

    fn ok(&self, registry: &str, dir: &str, args: &[&str]) -> String {
        let out = self.zed(registry, dir, args);
        assert!(out.status.success(), "zed {args:?}: {}", said(&out));
        said(&out)
    }

    /// Publish a version into a folder, and let the registry answer with it.
    fn publish(&self, version: &str, content: &str, key_id: &str) {
        let signing = if key_id.is_empty() {
            String::new()
        } else {
            format!("[signing]\nkey_id = \"{key_id}\"\n")
        };
        fs::create_dir_all(self.path("lib")).unwrap();
        fs::write(
            self.path("lib/.zpkg.toml"),
            format!(
                "[package]\norg = \"acme\"\nproject = \"net\"\nname = \"http\"\nversion = \"{version}\"\n\
                 [package.repository]\nvcs = \"git\"\nurl = \"https://github.com/acme/http\"\n{signing}"
            ),
        )
        .unwrap();
        fs::write(self.path("lib/http.txt"), content).unwrap();
        let folder = format!("registry-{version}-{content}");
        fs::create_dir_all(self.path(&folder)).unwrap();
        let registry = reqwest::Url::from_file_path(self.path(&folder)).unwrap();
        self.ok(registry.as_str(), "lib", &["publish", "--skip-vcs-checks"]);

        let document = self.path(&format!(
            "{folder}/packages/acme/net.http/versions/{version}.json"
        ));
        let mut document: Value = serde_json::from_slice(&fs::read(document).unwrap()).unwrap();
        document["registry_received_at"] = json!("2027-01-02T10:00:00.000Z");
        let bytes = find(&self.path(&folder), document["sha256"].as_str().unwrap());
        self.serve(version, document, bytes);
    }

    fn serve(&self, version: &str, mut document: Value, bytes: Vec<u8>) {
        let file = format!("/v1/artifacts/{}", document["sha256"].as_str().unwrap());
        document["download_url"] = json!(format!("{}{file}", self.address));
        let mut answers = self.answers.lock().unwrap();
        answers.insert(
            format!("{PACKAGE}/versions/{version}"),
            document.to_string().into_bytes(),
        );
        answers.insert(file, bytes);
    }

    fn version(&self, version: &str) -> Value {
        let answers = self.answers.lock().unwrap();
        serde_json::from_slice(&answers[&format!("{PACKAGE}/versions/{version}")]).unwrap()
    }

    /// The package with these versions, and the keys of its org.
    fn list(&self, versions: &[&str], keys: &Value) {
        let document = json!({
            "org": "acme", "project": "net", "name": "http", "vcs": "git", "repo_url": "https://github.com/acme/http",
            "latest": versions[0], "tags": [], "versions": versions, "signing_keys": keys,
        });
        self.answers
            .lock()
            .unwrap()
            .insert(PACKAGE.into(), document.to_string().into_bytes());
    }

    fn key(&self, key_id: &str) -> Value {
        self.ok(
            &self.address,
            "lib",
            &["key", "generate", "--org", "acme", "--key-id", key_id],
        );
        let public = self.ok(
            &self.address,
            "lib",
            &["key", "show", "--org", "acme", "--key-id", key_id],
        );
        json!({
            "key_id": key_id, "algorithm": "ed25519", "public_key_multibase": public.trim(),
            "state": "active", "enrolled_at": "2027-01-01T10:00:00.000Z",
        })
    }

    fn app(&self, dir: &str) {
        fs::create_dir_all(self.path(dir)).unwrap();
        fs::write(
            self.path(dir).join(".zpkg.toml"),
            "[package]\norg = \"acme\"\nname = \"app\"\nversion = \"1.0.0\"\n\
             [package.repository]\nvcs = \"git\"\nurl = \"https://github.com/acme/app\"\n\
             [dependencies]\n\"@acme.net.http\" = \"^1\"\n",
        )
        .unwrap();
    }

    fn refused(&self, dir: &str, why: &str) {
        let before = fs::read(self.path(dir).join(".zpkg.lock")).ok();
        let out = self.zed(&self.address, dir, &["install"]);
        let text = said(&out);
        assert!(!out.status.success() && text.contains(why), "{text}");
        assert_eq!(
            fs::read(self.path(dir).join(".zpkg.lock")).ok(),
            before,
            "the lockfile stays"
        );
    }
}

fn said(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// The stored file with this hash.
fn find(folder: &Path, sha256: &str) -> Vec<u8> {
    walkdir::WalkDir::new(folder)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_file())
        .map(|entry| fs::read(entry.path()).unwrap())
        .find(|bytes| hash(bytes) == sha256)
        .expect("the published file")
}

fn hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn lock(world: &World, dir: &str) -> zed_interfaces::lockfile::LockedPackage {
    let text = fs::read_to_string(world.path(dir).join(".zpkg.lock")).unwrap();
    Lockfile::parse(&text).unwrap().packages[0].clone()
}

#[test]
fn only_what_the_org_signed_is_installed() {
    let world = World::new();
    let laptop = world.key("laptop");
    let keys = json!([laptop]);
    world.publish("1.0.0", "one", "laptop");
    world.list(&["1.0.0"], &keys);
    world.app("app");
    world.ok(&world.address, "app", &["install"]);
    let locked = lock(&world, "app");
    assert_eq!(locked.signed_by.as_deref(), Some("laptop"));
    assert_eq!(
        locked.signing_key.as_deref(),
        laptop["public_key_multibase"].as_str()
    );
    world.ok(&world.address, "app", &["install", "--frozen"]);

    // Somebody replaces the file at the registry, and its hash in the document.
    world.publish("1.0.1", "harmful", "");
    let harmful = world.version("1.0.1");
    world.publish("1.0.1", "two", "laptop");
    let good = world.version("1.0.1");
    world.list(&["1.0.1", "1.0.0"], &keys);
    let file = world.answers.lock().unwrap()
        [&format!("/v1/artifacts/{}", harmful["sha256"].as_str().unwrap())]
        .clone();
    let mut forged = good.clone();
    forged["sha256"] = harmful["sha256"].clone();
    forged["size"] = harmful["size"].clone();
    world.serve("1.0.1", forged.clone(), file.clone());
    world.refused("app", "somebody changed it after it was published");
    forged.as_object_mut().unwrap().remove("signatures");
    world.serve("1.0.1", forged, file);
    world.app("new");
    for dir in ["app", "new"] {
        world.refused(dir, "has no signature of acme");
    }
    // What is locked does not change, whatever the registry says now.
    world.ok(&world.address, "app", &["install", "--frozen"]);

    // A registry that hides the keys too is noticed where an older version is locked.
    world.list(&["1.0.1", "1.0.0"], &json!([]));
    world.refused("app", "is not signed, but version 1.0.0 in .zpkg.lock was");

    // The real version again. Then the key turns out to be stolen.
    let bytes = find(
        &world.path("registry-1.0.1-two"),
        good["sha256"].as_str().unwrap(),
    );
    world.serve("1.0.1", good, bytes);
    world.list(&["1.0.1", "1.0.0"], &keys);
    world.ok(&world.address, "app", &["install"]);
    let mut stolen = laptop.clone();
    stolen["state"] = json!("revoked");
    stolen["revoked_reason"] = json!("reported as stolen on 2027-01-03");
    let office = world.key("office");
    world.list(&["1.0.1", "1.0.0"], &json!([stolen, office]));
    world.refused("new", "no longer trusts (reported as stolen on 2027-01-03)");

    // A newer version with another key. The lockfile knows the old one.
    world.publish("1.1.0", "three", "office");
    world.list(&["1.1.0", "1.0.1", "1.0.0"], &json!([stolen, office]));
    let text = world.ok(&world.address, "app", &["install"]);
    assert!(text.contains("is signed with the key `office`"), "{text}");
    assert_eq!(lock(&world, "app").signed_by.as_deref(), Some("office"));
    let text = world.ok(&world.address, "app", &["install"]);
    assert!(
        !text.contains("is signed with the key"),
        "only once: {text}"
    );
}

#[test]
fn a_publish_without_the_keys_of_the_org_stops_before_the_upload() {
    let world = World::new();
    world.publish("1.0.0", "one", "");
    let mut strangers = world.key("laptop");
    fs::remove_dir_all(world.path("home/.zpkg/keys")).unwrap();
    strangers["key_id"] = json!("office");
    world.answers.lock().unwrap().insert(
        "/v1/orgs/acme/keys".into(),
        json!({ "keys": [strangers] }).to_string().into_bytes(),
    );
    let out = world.zed(&world.address, "lib", &["publish", "--skip-vcs-checks"]);
    let text = said(&out);
    assert!(!out.status.success(), "{text}");
    assert!(
        text.contains("acme signs its packages, and this computer has none of its keys (office)"),
        "{text}"
    );
}
