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
