//! Install from Atto manifests alone, without a `.zpkg.toml`.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

struct World(tempfile::TempDir);

impl World {
    fn new() -> Self {
        let world = Self(tempfile::tempdir().unwrap());
        fs::create_dir_all(world.0.path().join("registry")).unwrap();
        world
    }

    fn write(&self, file: &str, text: &str) {
        let path = self.0.path().join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn zed(&self, project: &str, args: &[&str]) -> Output {
        let root = self.0.path();
        Command::new(env!("CARGO_BIN_EXE_zed"))
            .args(args)
            .current_dir(root.join(project))
            .env("HOME", root.join("home"))
            .env("ZED_PKG_HOME", root.join("store"))
            .env(
                "ZED_PKG_REGISTRY",
                format!("file://{}", root.join("registry").display()),
            )
            .env("ZED_PKG_SOURCE_FALLBACK", "false")
            .env_remove("ZED_PKG_TOKEN")
            .env_remove("GITHUB_TOKEN")
            .env_remove("GH_TOKEN")
            .output()
            .unwrap()
    }

    fn ok(&self, project: &str, args: &[&str]) -> String {
        let out = self.zed(project, args);
        let text = said(&out);
        assert!(out.status.success(), "zed {args:?}: {text}");
        text
    }

    fn publish(&self, name: &str, version: &str) {
        let folder = format!("{name}-{version}");
        self.write(
            &format!("{folder}/.zpkg.toml"),
            &format!(
                "[package]\norg = \"acme\"\nproject = \"net\"\nname = \"{name}\"\nversion = \"{version}\"\nlanguage = \"attolang\"\n[package.repository]\nurl = \"https://example.invalid/acme/net\"\n"
            ),
        );
        self.write(
            &format!("{folder}/.atto.pkg.toml"),
            &atto(&format!("@acme.net.{name}"), ""),
        );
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
            &["-c", "tag.gpgsign=false", "tag", &format!("v{version}")],
        ] {
            let status = Command::new("git")
                .current_dir(self.0.path().join(&folder))
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        }
        self.ok(&folder, &["publish"]);
    }

    fn installed(&self, project: &str, name: &str) -> bool {
        self.0
            .path()
            .join(project)
            .join("zed_modules/acme")
            .join(name)
            .exists()
    }
}

fn said(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn atto(name: &str, rest: &str) -> String {
    format!("schema_version = \"1\"\n[package]\nname = \"{name}\"\nversion = \"1.0.0\"\n{rest}")
}

#[test]
fn an_atto_project_installs_exactly_what_it_names() {
    let world = World::new();
    world.publish("http", "1.4.2");
    world.publish("http", "1.5.0");
    world.write(
        "app/.atto.toml",
        &atto("@acme.bar.app", "[dependencies]\n\"@acme.net.http\" = \"1.4.2\"\n\"@acme.bar.baz\" = { path = \"../baz\" }\n"),
    );
    world.write(
        "app/Cargo.toml",
        "[package]\nname = \"host\"\nversion = \"0.0.0\"\n",
    );
    world.write("baz/.atto.pkg.toml", &atto("@acme.bar.baz", ""));
    world.ok("app", &["install"]);
    assert!(world.installed("app", "net.http"));
    assert!(world.installed("app", "bar.baz"));
    let app = world.0.path().join("app");
    let lock = fs::read_to_string(app.join(".zpkg.lock")).unwrap();
    assert!(lock.contains("version = \"1.4.2\""), "{lock}");
    assert!(!lock.contains("1.5.0"), "{lock}");
    assert!(!app.join(".zpkg.toml").exists());

    let tree = world.ok("app", &["tree"]);
    assert!(tree.contains("@acme.net.http"), "{tree}");

    // A range takes the newest version inside it.
    world.write(
        "app/.atto.toml",
        &atto(
            "@acme.bar.app",
            "[dependencies]\n\"@acme.net.http\" = \"^1.4.2\"\n",
        ),
    );
    fs::remove_file(app.join(".zpkg.lock")).unwrap();
    world.ok("app", &["install"]);
    assert!(
        fs::read_to_string(app.join(".zpkg.lock"))
            .unwrap()
            .contains("version = \"1.5.0\"")
    );
    world.ok("app", &["install", "--frozen"]);
}

#[test]
fn zed_does_not_edit_an_atto_manifest() {
    let world = World::new();
    world.publish("http", "1.4.2");
    let text = atto("@acme.net.cli", "");
    world.write("app/.atto.cli.toml", &text);
    for args in [
        &["add", "@acme.net.http"][..],
        &["install", "@acme.net.http"],
        &["remove", "@acme.net.http"],
        &["init"],
    ] {
        let out = world.zed("app", args);
        assert!(!out.status.success(), "{args:?}");
        assert!(
            said(&out).contains(".atto.cli.toml"),
            "{args:?}: {}",
            said(&out)
        );
    }
    let app = world.0.path().join("app");
    assert_eq!(
        fs::read_to_string(app.join(".atto.cli.toml")).unwrap(),
        text
    );
    assert!(!Path::new(&app).join(".zpkg.toml").exists());
}
