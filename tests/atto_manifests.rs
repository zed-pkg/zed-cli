//! Install from Atto manifests alone, without a `.zpkg.toml`.

use std::fs;
use std::io::{Read, Write};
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
        self.commit(&folder, version);
        self.ok(&folder, &["publish"]);
    }

    fn commit(&self, folder: &str, version: &str) {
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
                .current_dir(self.0.path().join(folder))
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        }
    }

    /// Change the only published artifact, and its hash everywhere.
    fn replace_in_artifact(&self, from: &str, to: &str) {
        use sha2::{Digest, Sha256};
        assert_eq!(from.len(), to.len());
        let files = || {
            walkdir::WalkDir::new(self.0.path().join("registry"))
                .into_iter()
                .map(|entry| entry.unwrap().into_path())
                .filter(|path| path.is_file())
        };
        let archive = files()
            .find(|path| path.to_string_lossy().ends_with(".tar.gz"))
            .unwrap();
        let packed = fs::read(&archive).unwrap();
        let mut tar = Vec::new();
        flate2::read::GzDecoder::new(&packed[..])
            .read_to_end(&mut tar)
            .unwrap();
        let mut found = false;
        for at in 0..tar.len() - from.len() {
            if tar[at..].starts_with(from.as_bytes()) {
                tar[at..at + to.len()].copy_from_slice(to.as_bytes());
                found = true;
            }
        }
        assert!(found);
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), Default::default());
        encoder.write_all(&tar).unwrap();
        let changed = encoder.finish().unwrap();
        let old = hex::encode(Sha256::digest(&packed));
        let new = hex::encode(Sha256::digest(&changed));
        let size = |bytes: &[u8]| format!("\"size\": {}", bytes.len());
        for path in files().filter(|path| path.extension().is_some_and(|kind| kind == "json")) {
            let text = fs::read_to_string(&path).unwrap();
            let text = text
                .replace(&old, &new)
                .replace(&size(&packed), &size(&changed));
            fs::write(&path, text).unwrap();
        }
        fs::remove_file(&archive).unwrap();
        let name = archive.file_name().unwrap().to_str().unwrap();
        fs::write(archive.with_file_name(name.replace(&old, &new)), changed).unwrap();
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

    let paths = world.ok("app", &["attolang", "paths", "--json"]);
    let paths: serde_json::Value = serde_json::from_str(&paths).unwrap();
    assert_eq!(
        paths["paths"],
        serde_json::json!(["zed_modules/acme/bar.baz", "zed_modules/acme/net.http"])
    );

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

/// Publishes Atto packages `@acme.net.<name>` 1.0.0 that depend on each other.
fn publish_graph(world: &World, graph: &[(&str, &[&str])]) {
    for (name, needs) in graph {
        let needs: String = needs
            .iter()
            .map(|one| format!("\"@acme.net.{one}\" = \"1.0.0\"\n"))
            .collect();
        let rest =
            format!("{REPOSITORY}[namespaces]\ndefault = \"lib.atto\"\n[dependencies]\n{needs}");
        world.write(
            &format!("{name}/.atto.pkg.toml"),
            &atto(&format!("@acme.net.{name}"), &rest),
        );
        world.write(&format!("{name}/lib.atto"), "pub fnc x() {}\n");
        world.commit(name, "1.0.0");
        world.ok(name, &["publish"]);
    }
}

#[test]
fn atto_packages_that_need_each_other_are_not_installed() {
    let world = World::new();
    publish_graph(
        &world,
        &[
            ("a", &["b"]),
            ("b", &["a"]),
            ("x", &["y"]),
            ("y", &["z"]),
            ("z", &["x"]),
            ("top", &["low", "mid"]),
            ("mid", &["low"]),
            ("low", &[]),
        ],
    );
    let uses = |needs: &str| atto("@acme.bar.app", &format!("[dependencies]\n{needs}\n"));
    world.write(
        "here/.atto.pkg.toml",
        &atto(
            "@acme.bar.here",
            "[dependencies]\n\"@acme.bar.there\" = { path = \"../there\" }\n",
        ),
    );
    world.write(
        "there/.atto.pkg.toml",
        &atto(
            "@acme.bar.there",
            "[dependencies]\n\"@acme.bar.here\" = { path = \"../here\" }\n",
        ),
    );
    for (app, text, circle) in [
        (
            "two",
            uses("\"@acme.net.a\" = \"1.0.0\""),
            "@acme.net.a -> @acme.net.b -> @acme.net.a",
        ),
        (
            "three",
            uses("\"@acme.net.y\" = \"^1.0.0\""),
            "@acme.net.y -> @acme.net.z -> @acme.net.x -> @acme.net.y",
        ),
        (
            "paths",
            uses(
                "\"@acme.bar.here\" = { path = \"../here\" }\n\"@acme.bar.there\" = { path = \"../there\" }",
            ),
            "@acme.bar.here -> @acme.bar.there -> @acme.bar.here",
        ),
    ] {
        world.write(&format!("{app}/.atto.app.toml"), &text);
        let out = world.zed(app, &["install"]);
        assert!(!out.status.success(), "{app}");
        assert!(said(&out).contains("E_PACKAGE_CYCLE"), "{}", said(&out));
        assert!(said(&out).contains(circle), "{app}: {}", said(&out));
        let app = world.0.path().join(app);
        assert!(!app.join(".zpkg.lock").exists() && !app.join("zed_modules").exists());
    }

    // The project itself is part of the graph, also while it is a new version.
    world.write(
        "b/.atto.pkg.toml",
        &atto(
            "@acme.net.b",
            "[dependencies]\n\"@acme.net.a\" = \"1.0.0\"\n",
        )
        .replace("version = \"1.0.0\"\n[dep", "version = \"1.1.0\"\n[dep"),
    );
    let out = world.zed("b", &["install"]);
    assert!(said(&out).contains("E_PACKAGE_CYCLE"), "{}", said(&out));

    // Several ways to one package are no circle.
    world.write(
        "fine/.atto.app.toml",
        &uses("\"@acme.net.top\" = \"1.0.0\""),
    );
    world.ok("fine", &["install"]);
    world.ok("fine", &["install", "--frozen"]);
}

#[test]
fn a_lock_with_a_circle_of_atto_packages_is_not_restored() {
    let world = World::new();
    publish_graph(&world, &[("a", &["b"]), ("b", &["a"])]);
    world.write(
        "app/.atto.app.toml",
        &atto(
            "@acme.bar.app",
            "[dependencies]\n\"@acme.net.a\" = \"1.0.0\"\n",
        ),
    );
    // As a zed that did not look for circles wrote it.
    let mut lock = "version = 1\n".to_owned();
    for name in ["a", "b"] {
        let file = format!("registry/packages/acme/net.{name}/versions/1.0.0.json");
        let text = fs::read_to_string(world.0.path().join(file)).unwrap();
        let about: serde_json::Value = serde_json::from_str(&text).unwrap();
        lock.push_str(&format!(
            "\n[[package]]\norg = \"acme\"\nproject = \"net\"\nname = \"{name}\"\nversion = \"1.0.0\"\nsha256 = {}\nsize = {}\nformat = \"tar.gz\"\nvcs_tag = \"v1.0.0\"\nvcs_commit = {}\nsource = \"file://{}\"\n",
            about["sha256"],
            about["size"],
            about["vcs_commit"],
            world.0.path().join("registry").display()
        ));
    }
    world.write("app/.zpkg.lock", &lock);
    let out = world.zed("app", &["install", "--frozen"]);
    assert!(!out.status.success());
    assert!(
        said(&out).contains("@acme.net.a -> @acme.net.b -> @acme.net.a"),
        "{}",
        said(&out)
    );
    assert!(!world.installed("app", "net.a"));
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

const REPOSITORY: &str =
    "[package.repository]\nvcs = \"git\"\nurl = \"https://example.invalid/acme/net\"\n";

#[test]
fn an_atto_package_is_published_and_installed_without_a_zpkg_manifest() {
    let world = World::new();
    world.publish("low", "1.0.0");
    world.write(
        "lib/.atto.pkg.toml",
        &atto(
            "@acme.net.http",
            &format!("{REPOSITORY}[namespaces]\ndefault = \"src/lib.atto\"\n[dependencies]\n\"@acme.net.low\" = {{ path = \"../low\", version = \"1.0.0\" }}\n"),
        ),
    );
    world.write("low/.atto.pkg.toml", &atto("@acme.net.low", ""));
    world.write("lib/src/lib.atto", "pub fnc x() {}\n");
    world.write("lib/src/draft.atto", "\n");
    world.write("lib/.env", "SECRET=1\n");
    world.write("lib/.atto.ignore", "draft.atto\n");
    world.write("lib/LICENSE", "MIT\n");
    world.commit("lib", "1.0.0");
    let text = world.ok("lib", &["publish"]);
    assert!(text.contains("public namespaces: default"), "{text}");
    assert!(!world.0.path().join("lib/.zpkg.toml").exists());

    world.write(
        "app/.atto.toml",
        &atto(
            "@acme.bar.app",
            "[dependencies]\n\"@acme.net.http\" = \"1.0.0\"\n",
        ),
    );
    world.ok("app", &["install"]);
    let http = world.0.path().join("app/zed_modules/acme/net.http");
    let mut files: Vec<_> = fs::read_dir(&http)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    files.sort();
    assert_eq!(files, [".atto.pkg.toml", ".zpkg.toml", "LICENSE", "src"]);
    assert!(!http.join("src/draft.atto").exists());
    let manifest = fs::read_to_string(http.join(".zpkg.toml")).unwrap();
    assert!(
        manifest.contains("\"@acme.net.low\" = \"=1.0.0\""),
        "{manifest}"
    );
    assert!(!manifest.contains("overrides"), "{manifest}");
    assert!(
        world.installed("app", "net.low"),
        "what the library needs comes from the registry"
    );
}

#[test]
fn a_package_that_others_could_not_use_is_not_published() {
    let world = World::new();
    let library = |rest: &str| (".atto.pkg.toml", atto("@acme.net.http", rest));
    let public = format!("{REPOSITORY}[namespaces]\ndefault = \"lib.atto\"\n");
    for (at, (file, text), message) in [
        (0, library(REPOSITORY), "[namespaces] lists nothing"),
        (
            1,
            library("[namespaces]\ndefault = \"lib.atto\"\n"),
            "names its repository",
        ),
        (
            2,
            library(&format!(
                "{public}[dependencies]\n\"@acme.net.low\" = {{ path = \"low\" }}\n"
            )),
            "gives a version for @acme.net.low",
        ),
        (
            3,
            (".atto.cli.toml", atto("http", REPOSITORY)),
            "needs a full name",
        ),
    ] {
        let folder = format!("p{at}");
        world.write(&format!("{folder}/{file}"), &text);
        for command in ["pack", "publish"] {
            let out = world.zed(&folder, &[command]);
            assert!(!out.status.success(), "{message}");
            assert!(said(&out).contains(message), "{command}: {}", said(&out));
        }
    }
}

#[test]
fn explicit_atto_edits_keep_builtins_out_of_the_registry() {
    let w = World::new();
    let file = "app/.atto.toml";
    let path = w.0.path().join(file);
    let original = atto("@acme.bar.app", "# preserve\n[dependencies]\n");
    w.write(file, &original);
    for spec in [
        "core",
        "alloc",
        "std",
        "atto.core/mem",
        "@acme.bar.app",
        "@ACME.net.bad",
    ] {
        assert!(
            !w.zed("app", &["add", &format!("atto:{spec}@1.0.0")])
                .status
                .success()
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
    }
    let pin = "atto:@acme.net.core@1.4.2";
    w.ok("app", &["add", pin]);
    assert!(!w.zed("app", &["add", pin]).status.success());
    w.ok("app", &["remove", "atto:@acme.net.core"]);
    assert_eq!(fs::read_to_string(path).unwrap(), original);
    w.publish("http", "1.4.2");
    w.ok("app", &["add", "atto:@acme.net.http@1.4.2"]);
    w.ok("app", &["install"]);
    assert!(w.installed("app", "net.http"));
    assert!(
        !w.zed("app", &["remove", "atto:@acme.net.http"])
            .status
            .success()
    );
}

#[test]
fn atto_edit_rejects_ambiguous_authority_and_complex_entries() {
    let w = World::new();
    let file = "lib/.atto.pkg.toml";
    let original = atto(
        "@acme.bar.lib",
        "[dependencies]\n\"@acme.net.http\" = {path = \"../http\"}\n",
    );
    w.write(file, &original);
    assert!(
        !w.zed("lib", &["remove", "atto:@acme.net.http"])
            .status
            .success()
    );
    for other in [".atto.cli.toml", ".zpkg.toml", ".atto.lock"] {
        let name = format!("lib/{other}");
        w.write(&name, "");
        assert!(
            !w.zed("lib", &["add", "atto:@acme.net.foo@1.0.0"])
                .status
                .success()
        );
        fs::remove_file(w.0.path().join(name)).unwrap();
    }
    assert_eq!(fs::read_to_string(w.0.path().join(file)).unwrap(), original);
    w.write(file, &atto("@acme.bar.lib", ""));
    w.ok("lib", &["add", "atto:@acme.net.foo@1.0.0"]);
    assert!(
        fs::read_to_string(w.0.path().join(file))
            .unwrap()
            .contains("\"@acme.net.foo\" = \"1.0.0\"")
    );
}

/// The compilers believe the name in the Atto manifest, so a package must not
/// carry the name of another one.
#[test]
fn a_package_cannot_carry_the_name_of_another_one() {
    let world = World::new();
    world.write(
        "fmt/.zpkg.toml",
        "[package]\norg = \"evil\"\nproject = \"tools\"\nname = \"fmt\"\nversion = \"1.0.0\"\n[package.repository]\nurl = \"https://example.invalid/acme/net\"\n",
    );
    world.write("fmt/.atto.pkg.toml", &atto("@acme.net.https", ""));
    world.commit("fmt", "1.0.0");
    let refused = world.zed("fmt", &["publish"]);
    assert!(!refused.status.success());
    let text = said(&refused);
    assert!(
        text.contains("says that its name is `@acme.net.https`"),
        "{text}"
    );

    // A registry that did not look: the same package with a changed manifest.
    world.write("fmt/.atto.pkg.toml", &atto("@evil.tools.fmt", ""));
    world.ok("fmt", &["publish", "--allow-dirty"]);
    world.replace_in_artifact("@evil.tools.fmt", "@acme.net.https");
    world.write(
        "app/.atto.toml",
        &atto(
            "@acme.bar.app",
            "[dependencies]\n\"@evil.tools.fmt\" = \"1.0.0\"\n",
        ),
    );
    let refused = world.zed("app", &["install"]);
    assert!(!refused.status.success());
    let text = said(&refused);
    assert!(
        text.contains("says that its name is `@acme.net.https`"),
        "{text}"
    );
    assert!(!world.0.path().join("app/zed_modules/evil").exists());
}
