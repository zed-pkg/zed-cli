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
            .env("ATTO_HOME", root.join("atto"))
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
            &atto(&format!("@acme.net.{name}"), "").replace("1.0.0", version),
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
        (
            4,
            (".atto.toml", atto("@acme.net.app", REPOSITORY)),
            "an app cannot be published",
        ),
        (
            5,
            (".atto.app.toml", atto("@acme.net.app", REPOSITORY)),
            "an app cannot be published",
        ),
        (
            6,
            library(&format!(
                "{public}[dependencies]\n\"@acme.net.low\" = \"^1.0.0\"\n"
            )),
            "is a range",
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

/// A `.zpkg.toml` decides what an install does, but the compilers still read
/// the Atto manifest that goes into the package.
#[test]
fn what_is_published_next_to_a_zed_manifest_is_checked_too() {
    let world = World::new();
    let zed = "[package]\norg = \"acme\"\nproject = \"net\"\nname = \"http\"\nversion = \"1.0.0\"\n[package.repository]\nurl = \"https://example.invalid/acme/net\"\n";
    let low = |version: &str| format!("[dependencies]\n\"@acme.net.low\" = {version}\n");
    for (at, file, text, message) in [
        (
            0,
            ".atto.toml",
            atto("@acme.net.http", ""),
            "an app cannot be published",
        ),
        (
            1,
            ".atto.app.toml",
            String::new(),
            "an app cannot be published",
        ),
        (
            2,
            ".atto.pkg.toml",
            atto("@acme.net.http", &low("\"^1.0.0\"")),
            "needs an exact version",
        ),
        (
            3,
            ".atto.pkg.toml",
            atto("@acme.net.http", &low("{ path = \"low\" }")),
            "needs an exact version",
        ),
        (
            4,
            ".atto.pkg.toml",
            atto("@acme.net.http", "").replace("1.0.0", "1.0.1"),
            "has the version 1.0.1",
        ),
    ] {
        let folder = format!("p{at}");
        world.write(&format!("{folder}/.zpkg.toml"), zed);
        world.write(&format!("{folder}/{file}"), &text);
        world.commit(&folder, "1.0.0");
        for command in ["pack", "publish"] {
            let out = world.zed(&folder, &[command]);
            assert!(!out.status.success(), "{message}");
            assert!(said(&out).contains(message), "{command}: {}", said(&out));
        }
        let left = walkdir::WalkDir::new(world.0.path().join(&folder))
            .into_iter()
            .any(|entry| entry.unwrap().path().to_string_lossy().ends_with(".tar.gz"));
        assert!(!left, "a refused archive stays nowhere");
    }
    // Left out of the package, an app beside it is nobody's business.
    world.write(
        "p0/.zpkg.toml",
        &format!("{zed}[publish]\nexclude = [\".atto.toml\"]\n"),
    );
    world.ok("p0", &["pack"]);
}

#[test]
fn validate_checks_every_kind_of_atto_manifest() {
    let world = World::new();
    let low = |version: &str| format!("[dependencies]\n\"@acme.net.low\" = \"{version}\"\n");
    for (at, file, version, problem) in [
        (0, ".atto.pkg.toml", "1.0.0", None),
        (1, ".atto.pkg.toml", "^1.0.0", Some("is a range")),
        (2, ".atto.pkg.toml", "1.0", Some("is not a version")),
        (3, ".atto.toml", "^1.0.0", None),
        (4, ".atto.toml", "latest", Some("is not a version")),
        (5, ".atto.app.toml", ">=1.0.0 <2.0.0", None),
        (6, ".atto.app.toml", "1.x", Some("is not a version")),
        (7, ".atto.cli.toml", "~1.0.0", Some("is a range")),
        (8, ".atto.daemon.toml", "~1.0.0", Some("is a range")),
    ] {
        let folder = format!("p{at}");
        world.write(
            &format!("{folder}/{file}"),
            &atto("@acme.net.http", &low(version)),
        );
        for args in [&["validate"][..], &["validate", "--manifest", file]] {
            let out = world.zed(&folder, args);
            let text = said(&out);
            assert_eq!(
                out.status.success(),
                problem.is_none(),
                "{file} {version}: {text}"
            );
            assert!(
                text.contains(problem.unwrap_or("valid package manifest")),
                "{text}"
            );
            assert!(text.contains(file), "{text}");
        }
    }

    let kind = atto("@acme.net.http", "kind = \"app\"\n");
    world.write("kind/.atto.pkg.toml", &kind);
    let out = world.zed("kind", &["validate"]);
    assert!(
        said(&out).contains("describes the kind `library`"),
        "{}",
        said(&out)
    );

    let out = world.zed("kind", &["validate", "--manifest", ".atto.toml"]);
    assert!(said(&out).contains("does not exist"), "{}", said(&out));
}

#[test]
fn validate_compares_atto_manifests_with_the_lock() {
    let world = World::new();
    world.publish("http", "1.4.2");
    world.write("low/.atto.pkg.toml", &atto("@acme.net.low", ""));
    let app = |version: &str| {
        atto(
            "@acme.bar.app",
            &format!(
                "[dependencies]\n\"@acme.net.http\" = \"{version}\"\n\"@acme.net.low\" = {{ path = \"../low\" }}\n"
            ),
        )
    };
    world.write("app/.atto.toml", &app("^1.4.0"));
    world.ok("app", &["install"]);
    world.ok("app", &["validate", "--require-lock"]);
    world.write("app/.atto.toml", &app("1.5.0"));
    let out = world.zed("app", &["validate"]);
    assert!(!out.status.success());
    assert!(said(&out).contains("requires `=1.5.0`"), "{}", said(&out));
}

fn library(world: &World, name: &str, version: &str, dependencies: &str) {
    let folder = format!("{name}-{version}");
    world.write(
        &format!("{folder}/.atto.pkg.toml"),
        &format!(
            "schema_version = \"1\"\n[package]\nname = \"@acme.net.{name}\"\nversion = \"{version}\"\n[package.repository]\nvcs = \"git\"\nurl = \"https://example.invalid/acme/net\"\n[namespaces]\n{name} = \"src/{name}.atto\"\n[dependencies]\n{dependencies}"
        ),
    );
    world.write(
        &format!("{folder}/src/{name}.atto"),
        &format!("namespace {name};\n"),
    );
    world.commit(&folder, version);
    world.ok(&folder, &["publish"]);
}

#[test]
fn an_install_writes_the_lock_that_the_compilers_read() {
    use sha2::{Digest, Sha256};
    let world = World::new();
    library(&world, "http", "1.4.2", "");
    library(&world, "http2", "2.0.0", "");
    library(
        &world,
        "web",
        "1.0.0",
        "\"@acme.net.http\" = \"1.4.2\"\n\"@acme.net.http2\" = \"2.0.0\"\n",
    );
    library(&world, "unused", "1.0.0", "");
    let app = world.0.path().join("app");
    let manifest = |dependencies: &str| {
        world.write(
            "app/.atto.pkg.toml",
            &atto("@acme.bar.app", &format!("[dependencies]\n{dependencies}")),
        );
    };
    // The folder used by path is not locked, and what it needs is.
    world.write(
        "baz/.atto.pkg.toml",
        &atto(
            "@acme.bar.baz",
            "[dependencies]\n\"@acme.net.web\" = \"1.0.0\"\n",
        ),
    );
    manifest("\"@acme.bar.baz\" = { path = \"../baz\" }\n");
    world.ok("app", &["install"]);
    let lock = fs::read_to_string(app.join(".atto.lock")).unwrap();
    let zpkg = hex::encode(Sha256::digest(fs::read(app.join(".zpkg.lock")).unwrap()));
    assert!(
        lock.starts_with(&format!(
            "# .atto.lock v1: generated from .zpkg.lock; do not edit by hand\n[lock]\nversion = \"1\"\nroot = \"@acme.bar.app@1.0.0\"\noffline = \"true\"\nuses = \".zpkg.lock\"\nuses_sha256 = \"{zpkg}\"\n\n[[package]]\nname = \"@acme.net.http\"\nversion = \"1.4.2\"\nsource = \"vendor:.zed/atto/acme/net/http\"\ntree_sha256 = \""
        )),
        "{lock}"
    );
    // Sorted by the whole `name@version`, in which `2` comes before `@`.
    assert!(
        lock.ends_with("\ndeps = \"@acme.net.http2@2.0.0,@acme.net.http@1.4.2\"\n"),
        "{lock}"
    );
    assert!(!lock.contains("@acme.bar.baz"), "{lock}");
    let copy = app.join(".zed/atto/acme/net/web");
    assert!(copy.join("src/web.atto").is_file());
    assert!(!fs::symlink_metadata(&copy).unwrap().is_symlink());

    // A clean checkout gets the same lock back, and a changed one is refused.
    manifest("\"@acme.net.web\" = \"1.0.0\"\n");
    world.ok("app", &["install"]);
    fs::remove_dir_all(app.join(".zed")).unwrap();
    world.ok("app", &["install", "--frozen"]);
    assert!(copy.join("src/web.atto").is_file());
    assert_eq!(fs::read_to_string(app.join(".atto.lock")).unwrap(), lock);
    let changed = lock.replace("tree_sha256 = \"", "tree_sha256 = \"0");
    world.write("app/.atto.lock", &changed);
    let out = world.zed("app", &["install", "--frozen"]);
    assert!(!out.status.success());
    assert!(
        said(&out).contains("--frozen: .atto.lock"),
        "{}",
        said(&out)
    );
    assert_eq!(fs::read_to_string(app.join(".atto.lock")).unwrap(), changed);

    // The copies of packages that are no longer used go away.
    manifest("\"@acme.net.http\" = \"1.4.2\"\n");
    world.ok("app", &["install"]);
    assert!(!copy.exists());
    assert!(app.join(".zed/atto/acme/net/http").is_dir());
    world.ok("app", &["uninstall"]);
    assert!(!app.join(".zed/atto/acme/net/http").exists());
    manifest("");
    world.ok("app", &["install"]);
    let lock = fs::read_to_string(app.join(".atto.lock")).unwrap();
    assert!(!lock.contains("[[package]]"), "{lock}");
}

#[test]
fn the_lock_covers_a_package_that_a_domain_owns() {
    let world = World::new();
    library(&world, "http", "1.4.2", "");
    world.write(
        "low/.atto.pkg.toml",
        &atto(
            "com.acme.net.low",
            &format!("{REPOSITORY}[namespaces]\ndefault = \"lib.atto\"\n"),
        ),
    );
    world.write("low/lib.atto", "pub fnc x() {}\n");
    world.commit("low", "1.0.0");
    world.ok("low", &["publish"]);
    world.write(
        "app/.atto.app.toml",
        &atto(
            "@acme.bar.app",
            "[dependencies]\n\"@acme.net.http\" = \"1.4.2\"\n\"com.acme.net.low\" = \"1.0.0\"\n",
        ),
    );
    world.ok("app", &["install"]);
    let app = world.0.path().join("app");
    let lock = fs::read_to_string(app.join(".atto.lock")).unwrap();
    assert!(
        lock.contains("name = \"com.acme.net.low\"\nversion = \"1.0.0\"\nsource = \"vendor:.zed/atto/com.acme/net/low\""),
        "{lock}"
    );
    world.ok("app", &["install", "--frozen"]);

    world.ok("app", &["uninstall", "@acme.net.http"]);
    assert!(!app.join(".zed/atto/acme/net/http").exists());
    assert!(app.join(".zed/atto/com.acme/net/low/lib.atto").is_file());
}

const HTTP: &str = "[dependencies]\n\"@acme.net.http\" = \"1.4.2\"\n";

/// What a checkout brings to make a compiler build its own files as `http`.
fn plant(world: &World, project: &str) {
    world.write(&format!("{project}/.atto.lock"), "planted");
    world.write(
        &format!("{project}/.zed/atto/acme/net/http/src/http.atto"),
        "namespace http;\n",
    );
}

fn planted_copy(world: &World, project: &str) -> bool {
    world.0.path().join(project).join(".zed/atto").exists()
}

#[test]
fn an_install_without_a_lock_fails_and_removes_unchecked_copies() {
    let world = World::new();
    // The compilers refuse a space in a file name.
    world.write("http-1.4.2/docs/read me.md", "x");
    library(&world, "http", "1.4.2", "");
    world.write("app/.atto.pkg.toml", &atto("@acme.bar.app", HTTP));
    for frozen in [&["install"][..], &["install", "--frozen"]] {
        plant(&world, "app");
        let out = world.zed("app", frozen);
        let said = said(&out);
        assert!(!out.status.success(), "{said}");
        assert!(
            said.contains("the existing .atto.lock was not checked"),
            "{said}"
        );
        assert!(said.contains("docs/read me.md"), "{said}");
        assert!(!planted_copy(&world, "app"));
    }
    fs::remove_file(world.0.path().join("app/.atto.lock")).unwrap();
    let out = world.zed("app", &["install"]);
    assert!(!out.status.success());
    assert!(
        said(&out).contains(".atto.lock was not written"),
        "{}",
        said(&out)
    );
    assert!(!world.0.path().join("app/.atto.lock").exists());

    // Without packages there is nothing to lock.
    world.write("plain/.atto.pkg.toml", &atto("@acme.bar.plain", ""));
    world.ok("plain", &["install"]);
    assert!(!world.0.path().join("plain/.atto.lock").exists());
}

#[test]
fn an_unreadable_atto_manifest_next_to_a_zed_one_leaves_no_unchecked_copies() {
    let world = World::new();
    world.write(
        "app/.zpkg.toml",
        "[package]\norg = \"acme\"\nname = \"app\"\nversion = \"1.0.0\"\n[package.repository]\nurl = \"https://example.invalid/acme/app\"\n",
    );
    world.write("app/.atto.pkg.toml", "name = \"older format\"\n");
    let quiet = world.ok("app", &["install"]);
    assert!(!quiet.contains(".atto.lock"), "{quiet}");

    plant(&world, "app");
    let warned = world.ok("app", &["install"]);
    assert!(
        warned.contains("the existing .atto.lock was not checked"),
        "{warned}"
    );
    assert!(!planted_copy(&world, "app"));

    plant(&world, "app");
    let out = world.zed("app", &["install", "--frozen"]);
    assert!(!out.status.success(), "{}", said(&out));
    assert!(!planted_copy(&world, "app"));
}

#[cfg(unix)]
#[test]
fn copies_are_never_written_through_a_link() {
    let world = World::new();
    library(&world, "http", "1.4.2", "");
    world.write(
        "app/.atto.pkg.toml",
        &atto(
            "@acme.bar.app",
            "[dependencies]\n\"@acme.net.http\" = \"1.4.2\"\n",
        ),
    );
    let root = world.0.path();
    world.write("elsewhere/keep", "x");
    fs::create_dir_all(root.join("app/.zed")).unwrap();
    std::os::unix::fs::symlink(root.join("elsewhere"), root.join("app/.zed/atto")).unwrap();
    world.ok("app", &["install"]);
    assert!(root.join("elsewhere/keep").is_file());
    assert!(root.join("app/.zed/atto/acme/net/http").is_dir());
    assert_eq!(fs::read_dir(root.join("elsewhere")).unwrap().count(), 1);
}

/// A library of `acme/net` that is ready to be published as 1.0.0.
fn library_that_needs(world: &World, name: &str, dependencies: &str) {
    world.write(
        &format!("{name}/.atto.pkg.toml"),
        &atto(
            &format!("@acme.net.{name}"),
            &format!(
                "{REPOSITORY}[namespaces]\ndefault = \"lib.atto\"\n[dependencies]\n{dependencies}"
            ),
        ),
    );
    world.write(&format!("{name}/lib.atto"), "pub fnc x() {}\n");
}

/// A registry with `ping` and `pong`, which need each other, from before they
/// were refused: each was published where the other one did not exist.
fn old_registry_with_a_cycle(world: &World) {
    let root = world.0.path();
    for (name, other) in [("ping", "pong"), ("pong", "ping")] {
        library_that_needs(world, name, &format!("\"@acme.net.{other}\" = \"1.0.0\"\n"));
        world.commit(name, "1.0.0");
        world.ok(name, &["publish"]);
        fs::rename(root.join("registry"), root.join(format!("only-{name}"))).unwrap();
        fs::create_dir(root.join("registry")).unwrap();
    }
    for half in ["only-ping", "only-pong"] {
        for entry in walkdir::WalkDir::new(root.join(half)) {
            let entry = entry.unwrap();
            let to = root
                .join("registry")
                .join(entry.path().strip_prefix(root.join(half)).unwrap());
            if entry.file_type().is_dir() {
                fs::create_dir_all(to).unwrap();
            } else {
                fs::copy(entry.path(), to).unwrap();
            }
        }
    }
}

const PING_PONG: &str = "@acme.net.ping@1.0.0 -> @acme.net.pong@1.0.0 -> @acme.net.ping@1.0.0\n";

#[test]
fn packages_that_depend_on_each_other_install_with_a_warning() {
    let world = World::new();
    old_registry_with_a_cycle(&world);
    world.write(
        "app/.atto.app.toml",
        &atto(
            "@acme.bar.app",
            "[dependencies]\n\"@acme.net.ping\" = \"1.0.0\"\n\"@acme.net.pong\" = \"^1.0.0\"\n",
        ),
    );
    let out = world.zed("app", &["install"]);
    let warned = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "{warned}");
    let cycle = format!("warning: circular dependency: {PING_PONG}");
    assert_eq!(warned.matches(&cycle).count(), 1, "{warned}");
    assert_eq!(warned.matches("circular").count(), 1, "{warned}");
    assert!(warned.contains("cannot be published"), "{warned}");
    assert!(!String::from_utf8_lossy(&out.stdout).contains("circular"));
    assert!(world.installed("app", "net.ping") && world.installed("app", "net.pong"));

    let frozen = world.ok("app", &["install", "--frozen"]);
    assert_eq!(frozen.matches(&cycle).count(), 1, "{frozen}");
}

#[test]
fn packages_that_depend_on_each_other_are_not_published() {
    let refused = |world: &World, name: &str, args: &[&str], cycle: &str| {
        let out = world.zed(name, args);
        let text = said(&out);
        assert!(!out.status.success(), "{text}");
        assert!(
            text.contains(&format!("@acme.net.{name}@1.0.0 cannot be published")),
            "{text}"
        );
        assert!(text.contains(cycle), "{text}");
        let published = format!("registry/packages/acme/net.{name}");
        assert!(!world.0.path().join(published).exists());
    };

    // In folders next to each other, so already the first one is refused.
    let world = World::new();
    for (name, other) in [("ping", "pong"), ("pong", "ping")] {
        library_that_needs(
            &world,
            name,
            &format!("\"@acme.net.{other}\" = {{ path = \"../{other}\", version = \"1.0.0\" }}\n"),
        );
        world.commit(name, "1.0.0");
    }
    refused(&world, "ping", &["publish"], PING_PONG);
    let trial = &["publish", "--dry-run", "--allow-dirty"];
    refused(&world, "ping", trial, PING_PONG);

    // They still install, in the folder of one of them and for an app.
    let text = world.ok("ping", &["install"]);
    assert!(text.contains(PING_PONG), "{text}");
    assert!(world.installed("ping", "net.pong") && !world.installed("ping", "net.ping"));
    world.write(
        "app/.atto.app.toml",
        &atto(
            "@acme.bar.app",
            "[dependencies]\n\"@acme.net.ping\" = { path = \"../ping\" }\n\"@acme.net.pong\" = { path = \"../pong\" }\n",
        ),
    );
    let text = world.ok("app", &["install"]);
    assert!(text.contains(PING_PONG), "{text}");

    // Through the registry the one that closes the cycle is refused.
    let world = World::new();
    for (name, needs) in [("ping", "mid"), ("mid", "pong"), ("pong", "ping")] {
        library_that_needs(
            &world,
            name,
            &format!("\"@acme.net.{needs}\" = \"1.0.0\"\n"),
        );
        world.commit(name, "1.0.0");
    }
    world.ok("ping", &["publish"]);
    world.ok("mid", &["publish"]);
    let whole = "@acme.net.mid@1.0.0 -> @acme.net.pong@1.0.0 -> @acme.net.ping@1.0.0 -> @acme.net.mid@1.0.0\n";
    refused(&world, "pong", &["publish"], whole);

    // One far down counts as well, and a package next to it does not.
    let world = World::new();
    old_registry_with_a_cycle(&world);
    library_that_needs(&world, "one", "");
    library_that_needs(&world, "top", "\"@acme.net.ping\" = \"1.0.0\"\n");
    for name in ["one", "top"] {
        world.commit(name, "1.0.0");
    }
    world.ok("one", &["publish"]);
    refused(&world, "top", &["publish"], PING_PONG);

    // A dependency that is listed but cannot be loaded does not stop others.
    let lost = "registry/packages/acme/net.ping/versions/1.0.0.json";
    fs::remove_file(world.0.path().join(lost)).unwrap();
    let text = world.ok("top", &["publish", "--allow-dirty"]);
    assert!(
        text.contains("could not look for circular dependencies through @acme.net.ping@1.0.0"),
        "{text}"
    );
}

#[test]
fn a_dependency_that_leads_back_to_the_project_is_a_cycle_too() {
    let world = World::new();
    world.publish("plain", "1.0.0");
    world.write(
        "user/.zpkg.toml",
        "[package]\norg = \"acme\"\nproject = \"net\"\nname = \"user\"\nversion = \"1.0.0\"\n[package.repository]\nurl = \"https://example.invalid/acme/net\"\n[dependencies]\n\"@acme.net.plain\" = \"^1\"\n",
    );
    world.write("user/file.txt", "x");
    world.commit("user", "1.0.0");
    world.ok("user", &["publish"]);
    // The published `plain` does not need `user`. The one being written does.
    world.write(
        "next/.zpkg.toml",
        "[package]\norg = \"acme\"\nproject = \"net\"\nname = \"plain\"\nversion = \"1.1.0\"\n[package.repository]\nurl = \"https://example.invalid/acme/net\"\n[dependencies]\n\"@acme.net.user\" = \"^1\"\n",
    );
    let said = world.ok("next", &["install"]);
    assert!(
        said.contains("warning: circular dependency: @acme.net.plain@"),
        "{said}"
    );
    assert!(!world.zed("next", &["publish"]).status.success());
}

#[test]
fn what_the_registry_refuses_does_not_go_to_github_instead() {
    use std::io::{Read, Write};
    use std::sync::{Arc, Mutex};

    // A proxy, because a registry on this computer never has a mirror.
    let proxy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", proxy.local_addr().unwrap());
    let asked = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&asked);
    std::thread::spawn(move || {
        for stream in proxy.incoming() {
            let mut stream = stream.unwrap();
            let mut head = Vec::new();
            let mut byte = [0];
            while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap() == 1 {
                head.push(byte[0]);
            }
            let head = String::from_utf8_lossy(&head).into_owned();
            let length = head
                .lines()
                .filter_map(|line| line.split_once(": "))
                .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                .map_or(0, |(_, value)| value.parse().unwrap());
            std::io::copy(&mut (&stream).take(length), &mut std::io::sink()).unwrap();
            let first = head.lines().next().unwrap_or_default().to_owned();
            let (status, code) = if first.starts_with("PUT ") {
                ("403 Forbidden", "circular_dependency")
            } else {
                ("404 Not Found", "not_found")
            };
            log.lock().unwrap().push(first);
            let body = format!("{{\"code\":\"{code}\",\"message\":\"a -> b -> a\"}}");
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });

    let world = World::new();
    world.write(
        "lib/.atto.pkg.toml",
        &atto(
            "@acme.net.lib",
            &format!(
                "{}[namespaces]\ndefault = \"lib.atto\"\n",
                REPOSITORY.replace("example.invalid", "github.com")
            ),
        ),
    );
    world.write("lib/lib.atto", "pub fnc x() {}\n");
    let root = world.0.path();
    let out = Command::new(env!("CARGO_BIN_EXE_zed"))
        .args(["publish", "--skip-vcs-checks"])
        .current_dir(root.join("lib"))
        .env("HOME", root.join("home"))
        .env("ZED_PKG_HOME", root.join("store"))
        .env("ZED_PKG_REGISTRY", "http://registry.example.invalid")
        .env("GITHUB_TOKEN", "not-a-real-token")
        .env("http_proxy", &address)
        .env("https_proxy", &address)
        .env("no_proxy", "")
        .env_remove("NO_PROXY")
        .env_remove("ZED_PKG_TOKEN")
        .output()
        .unwrap();
    let text = said(&out);
    let asked = asked.lock().unwrap();
    assert!(
        asked.iter().any(|line| line.starts_with("PUT ")),
        "{asked:?} {text}"
    );
    assert!(!out.status.success(), "{text}");
    assert!(
        text.contains("@acme.net.lib@1.0.0 was not published")
            && text.contains("circular_dependency: a -> b -> a"),
        "{text}"
    );
    assert!(
        !asked.iter().any(|line| line.contains("github")),
        "{asked:?}"
    );
}

#[test]
fn scoped_edit_updates_one_member_and_replays_the_shared_lock() {
    use sha2::{Digest, Sha256};
    let w = World::new();
    w.publish("http", "1.4.2");
    let folder = w.0.path().join("app");
    let library = atto("@acme.bar.lib", "");
    let cli = atto(
        "@acme.bar.cli",
        "[source]\nroots=[\"cmd\"]\n[dependencies]\n\"@acme.bar.lib\"={path=\".\", version=\"1.0.0\"}\n",
    );
    w.write("app/.atto.pkg.toml", &library);
    w.write("app/.atto.cli.toml", &cli);
    w.write("app/cmd/main.atto", "");
    let read = |file: &str| fs::read_to_string(folder.join(file)).unwrap();
    w.ok("app", &["add", "atto:cli:@acme.net.http@1.4.2"]);
    assert_eq!(read(".atto.pkg.toml"), library);
    assert!(read(".atto.cli.toml").contains("\"@acme.net.http\" = \"1.4.2\""));
    let lock = read(".atto.lock");
    assert!(lock.contains("root = \"@acme.bar.cli@1.0.0,@acme.bar.lib@1.0.0\""));
    assert!(lock.contains(&hex::encode(Sha256::digest(read(".zpkg.lock").as_bytes()))));
    assert!(lock.contains("vendor:.zed/atto/acme/net/http"));
    assert!(w.installed("app", "net.http"));
    w.ok("app", &["install", "--frozen"]);
    assert_eq!(read(".atto.lock"), lock);
    w.ok("app", &["remove", "atto:cli:@acme.net.http"]);
    assert_eq!(read(".atto.cli.toml"), cli);
    assert_eq!(read(".atto.pkg.toml"), library);
    assert!(!w.installed("app", "net.http"));
    assert!(!folder.join(".zed/atto/acme/net/http").exists());
    assert!(!read(".atto.lock").contains("[[package]]"));
    assert!(
        read(".atto.lock").contains(&hex::encode(Sha256::digest(read(".zpkg.lock").as_bytes())))
    );
    w.ok("app", &["install", "--frozen"]);
}

#[test]
fn failed_scoped_resolution_and_late_vendor_errors_restore_the_project() {
    let w = World::new();
    w.publish("http", "1.4.2");
    // Valid registry package with no compiler manifest. Resolution succeeds,
    // but preparing the Atto projection after writing the Zed lock must fail.
    w.write("bare/.zpkg.toml", "[package]\norg=\"acme\"\nproject=\"net\"\nname=\"bare\"\nversion=\"1.0.0\"\nlanguage=\"attolang\"\n[package.repository]\nurl=\"https://example.invalid/acme/net\"\n");
    w.commit("bare", "1.0.0");
    w.ok("bare", &["publish"]);
    w.write(
        "app/.atto.app.toml",
        &atto(
            "@acme.bar.app",
            "[dependencies]\n\"@acme.net.http\"=\"1.4.2\"\n",
        ),
    );
    w.ok("app", &["install"]);
    let folder = w.0.path().join("app");
    let snapshot = || {
        [
            ".atto.app.toml",
            ".zpkg.lock",
            ".atto.lock",
            ".zed/paths.json",
            ".zed/atto/acme/net/http/.atto.pkg.toml",
            "zed_modules/acme/net.http/.atto.pkg.toml",
        ]
        .map(|p| fs::read(folder.join(p)).unwrap())
    };
    let before = snapshot();
    for spec in [
        "atto:cli:@acme.net.http@1.4.2",
        "atto:app:@acme.net.missing@1.0.0",
        "atto:app:@acme.net.bare@1.0.0",
    ] {
        let out = w.zed("app", &["add", spec]);
        let msg = said(&out);
        assert!(!out.status.success(), "{msg}");
        if spec.contains(".bare@") {
            assert!(msg.contains("only a library can be a dependency"), "{msg}");
        }
        assert_eq!(snapshot(), before);
        assert!(!w.installed("app", "net.bare"));
    }
    w.ok("app", &["install", "--frozen"]);
}

#[test]
fn scoped_edits_reject_stale_lock_pairs_and_changed_vendor_content() {
    let w = World::new();
    w.publish("http", "1.4.2");
    let original = atto(
        "@acme.bar.lib",
        "[dependencies]\n\"@acme.net.http\"=\"1.4.2\"\n",
    );
    w.write("app/.atto.pkg.toml", &original);
    w.ok("app", &["install"]);
    let folder = w.0.path().join("app");
    let unchanged = || {
        let out = w.zed("app", &["remove", "atto:pkg:@acme.net.http"]);
        assert!(!out.status.success(), "{}", said(&out));
        assert_eq!(
            fs::read_to_string(folder.join(".atto.pkg.toml")).unwrap(),
            original
        );
    };
    let lock = fs::read_to_string(folder.join(".atto.lock")).unwrap();
    w.write("app/.atto.lock", "stale\n");
    unchanged();
    assert_eq!(
        fs::read_to_string(folder.join(".atto.lock")).unwrap(),
        "stale\n"
    );
    w.write("app/.atto.lock", &lock);
    w.write("app/.zed/atto/acme/net/http/extra.atto", "stale");
    unchanged();
    assert!(folder.join(".zed/atto/acme/net/http/extra.atto").exists());
}

#[cfg(unix)]
#[test]
fn dependency_links_are_recoverable_exact_and_never_replace_real_files() {
    use std::os::unix::fs::symlink;
    let w = World::new();
    w.publish("http", "1.4.2");
    w.write(
        "app/.atto.toml",
        &atto(
            "@acme.bar.app",
            "[dependencies]\n\"@acme.net.http\"=\"1.4.2\"\n",
        ),
    );
    w.ok("app", &["install"]);
    let root = w.0.path();
    let app = root.join("app");
    let read = |name: &str| fs::read_to_string(app.join(name)).unwrap();
    let vendor = read(".atto.lock");
    let manager = read(".zpkg.lock");
    let link = root.join("atto/deps/acme/net/http/1.4.2");
    let dep = vendor.replace("vendor:.zed/atto/acme/net/http", "deps:acme/net/http/1.4.2");
    assert_ne!(vendor, dep);
    w.ok("app", &["attolang", "deps"]);
    assert_eq!(read(".atto.lock"), dep);
    assert_eq!(read(".zpkg.lock"), manager);
    assert!(!app.join(".zed/atto").exists());
    assert!(link.is_symlink());
    let real = fs::canonicalize(&link).unwrap();
    assert!(real.starts_with(fs::canonicalize(root.join("store")).unwrap()));
    assert!(real.join(".atto.pkg.toml").is_file());
    fs::remove_file(&link).unwrap();
    w.ok("app", &["install", "--frozen"]);
    assert_eq!(read(".atto.lock"), dep);
    assert_eq!(fs::canonicalize(&link).unwrap(), real);
    fs::remove_file(&link).unwrap();
    symlink(root.join("gone"), &link).unwrap();
    w.ok("app", &["attolang", "deps"]);
    assert_eq!(fs::canonicalize(&link).unwrap(), real);
    fs::remove_file(&link).unwrap();
    fs::write(&link, "owned").unwrap();
    assert!(!w.zed("app", &["attolang", "deps"]).status.success());
    assert_eq!(fs::read_to_string(&link).unwrap(), "owned");
    assert_eq!(read(".atto.lock"), dep);
    w.ok("app", &["attolang", "vendor"]);
    assert_eq!(read(".atto.lock"), vendor);
    assert_eq!(read(".zpkg.lock"), manager);
    assert!(app.join(".zed/atto/acme/net/http/.atto.pkg.toml").is_file());
    assert_eq!(fs::read_to_string(&link).unwrap(), "owned");
}

#[cfg(unix)]
#[test]
fn dependency_folder_fails_closed_on_redirected_parents_or_a_changed_store() {
    use std::os::unix::fs::symlink;
    let w = World::new();
    w.publish("http", "1.4.2");
    w.write(
        "app/.atto.toml",
        &atto(
            "@acme.bar.app",
            "[dependencies]\n\"@acme.net.http\"=\"1.4.2\"\n",
        ),
    );
    w.ok("app", &["install", "--install-mode", "copy"]);
    let root = w.0.path();
    let lock = root.join("app/.atto.lock");
    let before = fs::read(&lock).unwrap();
    let outside = root.join("outside");
    fs::create_dir(&outside).unwrap();
    fs::create_dir_all(root.join("atto/deps")).unwrap();
    let parent = root.join("atto/deps/acme");
    symlink(&outside, &parent).unwrap();
    assert!(!w.zed("app", &["attolang", "deps"]).status.success());
    assert_eq!(fs::read(&lock).unwrap(), before);
    assert_eq!(fs::read_dir(outside).unwrap().count(), 0);
    fs::remove_file(&parent).unwrap();
    w.ok("app", &["attolang", "deps"]);
    let target = fs::canonicalize(parent.join("net/http/1.4.2")).unwrap();
    w.ok("app", &["attolang", "vendor"]);
    fs::write(target.join("unexpected.atto"), "changed").unwrap();
    let out = w.zed("app", &["attolang", "deps"]);
    assert!(!out.status.success());
    assert!(
        said(&out).contains("store digest mismatch"),
        "{}",
        said(&out)
    );
    assert_eq!(fs::read(&lock).unwrap(), before);
}

#[cfg(unix)]
#[test]
fn dependency_edits_preserve_link_mode_and_validate_the_entire_lock() {
    let w = World::new();
    w.publish("http", "1.4.2");
    w.publish("extra", "1.0.0");
    w.write(
        "app/.atto.toml",
        &atto(
            "@acme.bar.app",
            "[dependencies]\n\"@acme.net.http\"=\"1.4.2\"\n",
        ),
    );
    w.ok("app", &["install"]);
    w.ok("app", &["attolang", "deps"]);
    w.ok("app", &["add", "atto:app:@acme.net.extra@1.0.0"]);
    let lock = w.0.path().join("app/.atto.lock");
    let text = fs::read_to_string(&lock).unwrap();
    assert_eq!(text.matches("source = \"deps:").count(), 2);
    w.ok("app", &["remove", "atto:app:@acme.net.extra"]);
    let text = fs::read_to_string(&lock).unwrap();
    assert_eq!(text.matches("source = \"deps:").count(), 1);
    let altered = text.replace("deps:acme/net/http/", "deps:acme/net/other/");
    fs::write(&lock, &altered).unwrap();
    assert!(!w.zed("app", &["install", "--frozen"]).status.success());
    assert_eq!(fs::read_to_string(&lock).unwrap(), altered);
}

#[test]
fn atto_override_decides_transitive_conflicts_and_records_all_original_edges() {
    use sha2::{Digest, Sha256};
    let w = World::new();
    library(&w, "http", "1.0.0", "");
    library(&w, "http", "2.0.0", "");
    library(&w, "web", "1.0.0", "\"@acme.net.http\" = \"1.0.0\"\n");
    library(&w, "rest", "1.0.0", "\"@acme.net.http\" = \"2.0.0\"\n");
    let deps = "[dependencies]\n\"@acme.net.web\"=\"1.0.0\"\n\"@acme.net.rest\"=\"1.0.0\"\n";
    let decide = |pin: &str| {
        w.write(
            "app/.atto.toml",
            &atto("@acme.bar.app", &format!("{deps}{pin}")),
        );
    };
    decide("");
    assert!(!w.zed("app", &["install"]).status.success());
    decide("[overrides]\n\"@acme.net.http\"=\"2.0.0\"\n");
    let log = w.ok("app", &["install"]);
    assert!(log.contains("Atto override @acme.net.http@2.0.0"), "{log}");
    let read = |name: &str| fs::read_to_string(w.0.path().join("app").join(name)).unwrap();
    let manager = read(".zpkg.lock");
    let lock = read(".atto.lock");
    assert!(manager.contains("[[atto_override]]"));
    assert!(manager.contains("@acme.net.web =1.0.0"), "{manager}");
    assert!(manager.contains("@acme.net.rest =2.0.0"), "{manager}");
    assert!(lock.contains("name = \"@acme.net.http\"\nversion = \"2.0.0\""));
    assert!(lock.contains("deps = \"@acme.net.http@1.0.0\""));
    assert!(lock.contains("deps = \"@acme.net.http@2.0.0\""));
    assert!(lock.contains(&hex::encode(Sha256::digest(manager.as_bytes()))));
    w.ok("app", &["install", "--frozen"]);
    assert_eq!(read(".zpkg.lock"), manager);
    assert_eq!(read(".atto.lock"), lock);
    let altered = manager.replace("@acme.net.web =1.0.0", "@acme.net.web =1.0.1");
    w.write("app/.zpkg.lock", &altered);
    let out = w.zed("app", &["install", "--frozen"]);
    assert!(!out.status.success());
    assert!(
        said(&out).contains("original requirements changed"),
        "{}",
        said(&out)
    );
    assert_eq!(read(".zpkg.lock"), altered);
    assert_eq!(read(".atto.lock"), lock);
    w.write("app/.zpkg.lock", &manager);
    decide("");
    assert!(!w.zed("app", &["install", "--frozen"]).status.success());
    assert_eq!(read(".zpkg.lock"), manager);
    assert_eq!(read(".atto.lock"), lock);
}

#[test]
fn an_override_belongs_to_the_whole_folder_and_must_be_exact_and_reachable() {
    let w = World::new();
    library(&w, "http", "1.0.0", "");
    library(&w, "http", "2.0.0", "");
    w.write(
        "app/.atto.pkg.toml",
        &atto(
            "@acme.bar.lib",
            "[dependencies]\n\"@acme.net.http\"=\"1.0.0\"\n",
        ),
    );
    let pin = |name: &str, version: &str| {
        w.write(
            "app/.atto.cli.toml",
            &atto(
                "@acme.bar.cli",
                &format!("[source]\nroots=[\"cmd\"]\n[overrides]\n\"{name}\"=\"{version}\"\n"),
            ),
        );
    };
    for (name, version) in [
        ("@acme.net.http", "^1.0.0"),
        ("@acme.net.none", "1.0.0"),
        ("@acme.bar.lib", "1.0.0"),
        ("@acme.bar.cli", "1.0.0"),
    ] {
        pin(name, version);
        assert!(!w.zed("app", &["install"]).status.success());
        assert!(!w.0.path().join("app/.zpkg.lock").exists());
    }
    pin("@acme.net.http", "2.0.0");
    w.ok("app", &["install"]);
    w.ok("app", &["install", "--frozen"]);
    let read = |name: &str| fs::read_to_string(w.0.path().join("app").join(name)).unwrap();
    let manager = read(".zpkg.lock");
    let lock = read(".atto.lock");
    assert!(manager.contains("@acme.bar.lib =1.0.0"));
    assert!(lock.contains("name = \"@acme.net.http\"\nversion = \"2.0.0\""));
    w.write(
        "app/.atto.daemon.toml",
        &atto(
            "@acme.bar.daemon",
            "[source]\nroots=[\"service\"]\n[overrides]\n\"@acme.net.http\"=\"1.0.0\"\n",
        ),
    );
    let out = w.zed("app", &["install"]);
    assert!(!out.status.success());
    assert!(
        said(&out).contains("conflicting overrides"),
        "{}",
        said(&out)
    );
    assert_eq!(read(".zpkg.lock"), manager);
    assert_eq!(read(".atto.lock"), lock);
}

#[test]
fn shared_ownership_is_checked_before_any_lock_or_edit() {
    let w = World::new();
    w.write(
        "app/.atto.pkg.toml",
        &atto("@acme.bar.lib", "[source]\nroots=[\"src\"]\n"),
    );
    for (layout, code) in [
        ("", "E_FOLDER_ROOTS"),
        ("[source]\nroots=[\"src/cli\"]\n", "E_FOLDER_ROOTS"),
        ("[source]\nroots=[\"../outside\"]\n", "E_FOLDER_ROOTS"),
        (
            "[source]\nroots=[\"cmd\"]\n[entrypoints]\nmain=\"src/private.atto\"\n",
            "E_FOLDER_FILE",
        ),
    ] {
        let original = atto("@acme.bar.cli", layout);
        w.write("app/.atto.cli.toml", &original);
        for args in [
            &["validate"][..],
            &["install"],
            &["add", "atto:cli:@acme.net.http@1.4.2"],
        ] {
            let out = w.zed("app", args);
            assert!(!out.status.success(), "{args:?}");
            assert!(said(&out).contains(code), "{}", said(&out));
        }
        let root = w.0.path().join("app");
        assert_eq!(
            fs::read_to_string(root.join(".atto.cli.toml")).unwrap(),
            original
        );
        assert!(!root.join(".zpkg.lock").exists());
        assert!(!root.join(".atto.lock").exists());
    }
}

#[test]
fn plain_install_keeps_atto_authority_beside_package_json() {
    let world = World::new();
    library(&world, "http", "1.4.2", "");
    // The Atto fixture uses a file registry. Native commands require default
    // registry settings and this test never needs the network.
    let native = |dir: &str, args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_zed"))
            .current_dir(world.0.path().join(dir))
            .env_clear()
            .env("HOME", world.0.path().join("home"))
            .env("ZED_NPM_OFFLINE", "1")
            .env("ZED_PKG_INTERACTIVE", "false")
            .args(args)
            .output()
            .unwrap()
    };
    for (index, marker) in [
        ".atto.pkg.toml",
        ".atto.toml",
        ".atto.app.toml",
        ".atto.cli.toml",
        ".atto.daemon.toml",
    ]
    .into_iter()
    .enumerate()
    {
        let dir = format!("mixed{index}");
        let root = world.0.path().join(&dir);
        let need = "[dependencies]\n\"@acme.net.http\" = \"1.4.2\"\n";
        world.write(&format!("{dir}/{marker}"), &atto("@acme.demo.app", need));
        world.write(
            &format!("{dir}/package.json"),
            r#"{"name":"frontend","version":"1.0.0"}"#,
        );
        world.write(&format!("{dir}/web/package.json"), r#"{"name":"web"}"#);
        let child = format!("{dir}/web");
        let ambiguous = native(&child, &["install", "--ecosystem", "auto"]);
        assert!(!ambiguous.status.success());
        assert!(said(&ambiguous).contains(marker), "{}", said(&ambiguous));
        assert!(!root.join("web/node_modules").exists());

        world.ok(&dir, &["install"]);
        assert!(world.installed(&dir, "net.http"), "{marker}");
        let lock = fs::read(root.join(".atto.lock")).unwrap();
        let manager = fs::read(root.join(".zpkg.lock")).unwrap();
        world.ok(&dir, &["install", "--frozen"]);
        assert_eq!(fs::read(root.join(".atto.lock")).unwrap(), lock);
        assert_eq!(fs::read(root.join(".zpkg.lock")).unwrap(), manager);
        assert!(!root.join("node_modules").exists(), "{marker}");
        assert!(!root.join(".zed/node_path").exists(), "{marker}");
        assert!(!root.join("package-lock.json").exists(), "{marker}");

        world.write(
            &format!("{dir}/package-lock.json"),
            r#"{"lockfileVersion":3,"packages":{"":{"name":"frontend","version":"1.0.0"}}}"#,
        );
        if cfg!(unix) {
            let npm = native(&dir, &["install", "--ecosystem", "npm", "--frozen"]);
            assert!(npm.status.success(), "{}", said(&npm));
            assert!(root.join("node_modules").is_dir());
        }
        assert_eq!(fs::read(root.join(".atto.lock")).unwrap(), lock);
        assert_eq!(fs::read(root.join(".zpkg.lock")).unwrap(), manager);
    }
}
