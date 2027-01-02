//! Foreign packages of Atto projects. A small script stands in for npm, so
//! nothing here needs the network.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};

use sha2::{Digest, Sha256};

/// Writes down where and how it was called, and installs what `package.json`
/// names. `BROKEN` makes the install fail halfway.
const NPM: &str = r#"#!/bin/sh
echo "$PWD $*" >> "$NPM_CALLS"
case "$*" in
*--package-lock-only*)
  name=$(sed -n 's/^    "\(.*\)": ".*/\1/p' package.json | head -1)
  echo "{\"packages\":{\"\":{},\"node_modules/$name\":{\"resolved\":\"https://registry.npmjs.org/x.tgz\",\"integrity\":\"sha512-x\"}}}" > package-lock.json ;;
*)
  for name in $(sed -n 's/^    "\(.*\)": ".*/\1/p' package.json); do mkdir -p "node_modules/$name"; done
  [ -z "$BROKEN" ] || { echo "no space left" >&2; exit 1; } ;;
esac
"#;

struct World(tempfile::TempDir);

impl World {
    fn new() -> Self {
        let world = Self(tempfile::tempdir().unwrap());
        fs::create_dir_all(world.path("registry")).unwrap();
        world.write("bin/npm", NPM);
        fs::set_permissions(world.path("bin/npm"), fs::Permissions::from_mode(0o755)).unwrap();
        world
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn write(&self, file: &str, text: &str) {
        let path = self.path(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn zed(&self, project: &str, args: &[&str], more: &[(&str, &str)]) -> Output {
        let path = std::env::var("PATH").unwrap();
        Command::new(env!("CARGO_BIN_EXE_zed"))
            .args(args)
            .current_dir(self.path(project))
            .env("HOME", self.path("home"))
            .env("ATTO_HOME", self.path("atto"))
            .env("PATH", format!("{}:{path}", self.path("bin").display()))
            .env("NPM_CALLS", self.path("calls"))
            .env("ZED_PKG_HOME", self.path("store"))
            .env(
                "ZED_PKG_REGISTRY",
                format!("file://{}", self.path("registry").display()),
            )
            .env("ZED_PKG_SOURCE_FALLBACK", "false")
            .env("ZED_PKG_TOKEN", "")
            .envs(more.iter().copied())
            .output()
            .unwrap()
    }

    fn ok(&self, project: &str, args: &[&str]) -> String {
        let out = self.zed(project, args, &[]);
        assert!(out.status.success(), "zed {args:?}: {}", said(&out));
        said(&out)
    }

    fn fails(&self, project: &str, args: &[&str]) -> String {
        let out = self.zed(project, args, &[]);
        assert!(!out.status.success(), "zed {args:?}: {}", said(&out));
        said(&out)
    }

    fn app(&self, more: &str, foreign: &str) {
        self.write(
            "app/.atto.toml",
            &format!("[package]\nname = \"@acme.net.app\"\nversion = \"1.0.0\"\n{more}"),
        );
        self.write("app/.atto.foreign.toml", foreign);
    }

    fn library(&self, folder: &str, foreign: &str) {
        self.write(
            &format!("{folder}/.atto.pkg.toml"),
            "[package]\nname = \"@acme.net.http\"\nversion = \"1.0.0\"\n[package.repository]\nvcs = \"git\"\nurl = \"https://example.invalid/acme/net\"\n[namespaces]\ndefault = \"src/lib.atto\"\n",
        );
        self.write(
            &format!("{folder}/src/lib.atto"),
            "pub fnc f(): int { return 1; }\n",
        );
        self.write(&format!("{folder}/.atto.foreign.toml"), foreign);
    }

    fn calls(&self) -> Vec<String> {
        let text = fs::read_to_string(self.path("calls")).unwrap_or_default();
        text.lines().map(str::to_owned).collect()
    }

    fn installed(&self, package: &str) -> bool {
        self.path("app/.zed/foreign/npm/node_modules")
            .join(package)
            .is_dir()
    }
}

fn said(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr)
}

const MS: &str = "[dependencies]\n\"npm/ms\" = \"2.1.3\"\n";

#[test]
fn a_lock_decides_until_the_manifest_changes() {
    let world = World::new();
    world.app("", MS);
    world.ok("app", &["install"]);
    assert!(world.installed("ms"));
    let calls = world.calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    let app = world.path("app").canonicalize().unwrap();
    for call in &calls {
        // Settings of the checkout must not reach the package manager.
        assert!(!call.starts_with(app.to_str().unwrap()), "{call}");
        assert!(call.contains("--ignore-scripts"), "{call}");
    }

    // A lock is used as it is, and a folder that came with the checkout is not.
    let lock = fs::read(world.path("app/.atto.foreign.lock")).unwrap();
    world.write("app/.zed/foreign/npm/node_modules/evil/index.js", "");
    world.ok("app", &["install", "--frozen"]);
    assert!(world.installed("ms") && !world.installed("evil"));
    assert_eq!(world.calls().len(), 3);
    assert_eq!(
        fs::read(world.path("app/.atto.foreign.lock")).unwrap(),
        lock
    );

    world.app("", &MS.replace("2.1.3", "2.0.0"));
    let error = world.fails("app", &["install", "--frozen"]);
    assert!(
        error.contains(".atto.foreign.lock does not match"),
        "{error}"
    );
    assert!(!world.installed("ms"));
    world.ok("app", &["install"]);
    assert_ne!(
        fs::read(world.path("app/.atto.foreign.lock")).unwrap(),
        lock
    );

    fs::remove_file(world.path("app/.atto.foreign.toml")).unwrap();
    world.ok("app", &["install"]);
    assert!(!world.path("app/.atto.foreign.lock").exists());
    assert!(!world.path("app/.zed/foreign").exists());
}

#[test]
fn a_failed_install_leaves_nothing() {
    let world = World::new();
    world.app("", MS);
    let out = world.zed("app", &["install"], &[("BROKEN", "1")]);
    assert!(!out.status.success());
    assert!(said(&out).contains("no space left"), "{}", said(&out));
    assert!(!world.path("app/.zed/foreign").exists());
    assert!(!world.path("app/.atto.foreign.lock").exists());
}

#[test]
fn packages_bring_what_they_need_by_path_and_from_the_registry() {
    let world = World::new();
    world.library("http", MS);
    world.app(
        "[dependencies]\n\"@acme.net.http\" = { path = \"../http\" }\n",
        "",
    );
    world.ok("app", &["install"]);
    assert!(world.installed("ms"));

    for args in [
        &["init", "-q"][..],
        &[
            "remote",
            "add",
            "origin",
            "https://example.invalid/acme/net",
        ],
        &["add", "."],
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "x",
        ],
        &["-c", "tag.gpgsign=false", "tag", "v1.0.0"],
    ] {
        let git = Command::new("git")
            .current_dir(world.path("http"))
            .args(args)
            .status();
        assert!(git.unwrap().success(), "git {args:?}");
    }
    world.ok("http", &["publish"]);
    fs::remove_dir_all(world.path("app")).unwrap();
    world.app("[dependencies]\n\"@acme.net.http\" = \"1.0.0\"\n", "");
    world.ok("app", &["install"]);
    assert!(world.installed("ms"));
    world.ok("app", &["install", "--frozen"]);
    assert!(world.installed("ms"));

    world.ok("app", &["attolang", "deps"]);
    world.write(
        "app/.zed/atto/evil/project/old/.atto.foreign.toml",
        "invalid [",
    );
    world.ok("app", &["install", "--frozen"]);
    assert!(world.installed("ms"));
    fs::remove_dir_all(world.path("app/.zed/atto")).unwrap();
    world.ok("app", &["remove", "atto:app:@acme.net.http"]);
    assert!(!world.installed("ms"));
    let snapshot = || {
        [".atto.toml", ".atto.lock", ".zpkg.lock"]
            .map(|path| fs::read(world.path(&format!("app/{path}"))).unwrap())
    };
    let before = snapshot();
    let broken = world.zed(
        "app",
        &["add", "atto:app:@acme.net.http@1.0.0"],
        &[("BROKEN", "1")],
    );
    assert!(!broken.status.success(), "{}", said(&broken));
    assert!(said(&broken).contains("no space left"), "{}", said(&broken));
    assert_eq!(snapshot(), before);
    assert!(!world.installed("ms"));
    world.ok("app", &["add", "atto:app:@acme.net.http@1.0.0"]);
    assert!(world.installed("ms"));
    world.ok("app", &["install", "--frozen"]);
}

#[test]
fn a_file_is_the_one_with_its_hash() {
    let world = World::new();
    let hash = hex::encode(Sha256::digest(b"tool"));
    let file = |platform: &str| {
        format!(
            "[files.tool]\n{platform} = {{ url = \"https://example.invalid/tool\", sha256 = \"{hash}\", executable = true }}\n"
        )
    };
    // The cache stands in for the download. Wrong bytes there do not count.
    let cached = format!("store/cache/{hash}.tar.gz");
    world.write(&cached, "evil");
    world.app("", &file("any"));
    let error = world.fails("app", &["install"]);
    assert!(
        error.contains("downloading https://example.invalid/tool"),
        "{error}"
    );
    world.write(&cached, "tool");
    world.ok("app", &["install", "--frozen"]);
    let installed = world.path("app/.zed/foreign/files/tool/tool");
    assert_eq!(fs::read_to_string(&installed).unwrap(), "tool");
    let mode = fs::metadata(&installed).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o755);

    world.app("", &file("windows-riscv64"));
    let error = world.fails("app", &["install"]);
    assert!(error.contains("only for windows-riscv64"), "{error}");
}

#[test]
fn the_environment_names_what_is_installed() {
    let world = World::new();
    world.app("", MS);
    let error = world.fails("app", &["attolang", "foreign"]);
    assert!(error.contains("run `zed install`"), "{error}");
    world.ok("app", &["install"]);
    let text = world.ok("app", &["attolang", "foreign", "--json"]);
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert!(
        value["NODE_PATH"]
            .as_str()
            .unwrap()
            .ends_with("npm/node_modules")
    );
    assert!(value.get("PYTHONPATH").is_none());
}

#[test]
fn an_atto_manifest_from_before_the_current_format_is_no_obstacle() {
    let world = World::new();
    world.write(
        "app/.zpkg.toml",
        "[package]\norg = \"acme\"\nname = \"app\"\nversion = \"1.0.0\"\n[package.repository]\nurl = \"https://example.invalid/acme/app\"\n",
    );
    world.write("app/.atto.pkg.toml", "name = \"older format\"\n");
    world.ok("app", &["install"]);
    world.write("app/.atto.foreign.toml", MS);
    world.ok("app", &["install"]);
    assert!(world.installed("ms"));
}
