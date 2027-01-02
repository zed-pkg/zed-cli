//! Packages of other registries, installed by the real binary from a registry
//! on disk.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use sha2::{Digest, Sha256};
use zed_interfaces::other_registry::{encode_other_registry_name, other_registry_folder_name};
use zed_interfaces::package_name::package_wire_name;

struct Site {
    dir: tempfile::TempDir,
}

impl Site {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("registry/artifacts")).unwrap();
        Self { dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// Store the archive and answer for `<org>/<name>` with this address.
    fn add(&self, org: &str, name: &str, archive: &[u8], url: &str) {
        self.add_versions(org, name, &["1.0.0"], archive, |_| url.into());
    }

    /// Several versions with the same files, the newest one last.
    fn add_versions(
        &self,
        org: &str,
        name: &str,
        versions: &[&str],
        archive: &[u8],
        url: impl Fn(&str) -> String,
    ) {
        let sha256 = format!("{:x}", Sha256::digest(archive));
        let registry = self.path("registry");
        fs::write(registry.join(format!("artifacts/{sha256}.tar.gz")), archive).unwrap();
        let encoded = package_wire_name(None, name);
        let package = registry.join("packages").join(org).join(&*encoded);
        fs::create_dir_all(package.join("versions")).unwrap();
        let listing = serde_json::json!({
            "org": org, "name": name, "vcs": "git", "repo_url": "https://example.com/x",
            "latest": versions.last(), "versions": versions,
        });
        fs::write(package.join("package.json"), listing.to_string()).unwrap();
        for version in versions {
            let details = serde_json::json!({
                "org": org, "name": name, "version": version, "sha256": sha256,
                "size": archive.len(), "format": "tar.gz", "vcs_tag": version,
                "download_url": url(version), "published_at": "2026-12-31T00:00:00Z",
            });
            let file = package.join(format!("versions/{version}.json"));
            fs::write(file, details.to_string()).unwrap();
        }
    }

    fn zed(&self, project: &Path, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_zed"))
            .args(args)
            .current_dir(project)
            .env("ZED_PKG_HOME", self.path("home"))
            .env("ZED_PKG_GLOBAL_BIN_DIR", self.path("bin"))
            .env(
                "ZED_PKG_REGISTRY",
                format!("file://{}", self.path("registry").display()),
            )
            .output()
            .unwrap()
    }

    fn project(&self, name: &str, dependencies: &str) -> PathBuf {
        let project = self.path(name);
        fs::create_dir_all(&project).unwrap();
        let manifest = format!(
            "[package]\norg = \"acme\"\nname = \"demo\"\nversion = \"0.1.0\"\n\n\
             [package.repository]\nvcs = \"git\"\nurl = \"https://github.com/acme/demo\"\n\n\
             [dependencies]\n{dependencies}"
        );
        fs::write(project.join(".zpkg.toml"), manifest).unwrap();
        project
    }
}

fn append(tar: &mut tar::Builder<impl std::io::Write>, path: &str, body: &str) {
    let mut header = tar::Header::new_ustar();
    header.set_mode(0o644);
    header.set_size(body.len() as u64);
    tar.append_data(&mut header, path, body.as_bytes()).unwrap();
}

fn archive(commit: Option<&str>, files: &[(&str, &str)]) -> Vec<u8> {
    let gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    let mut tar = tar::Builder::new(gzip);
    if let Some(commit) = commit {
        let comment = format!("52 comment={commit}\n");
        let mut header = tar::Header::new_ustar();
        header.set_entry_type(tar::EntryType::XGlobalHeader);
        header.set_size(comment.len() as u64);
        tar.append_data(&mut header, "pax_global_header", comment.as_bytes())
            .unwrap();
    }
    for (path, body) in files {
        append(&mut tar, path, body);
    }
    tar.into_inner().unwrap().finish().unwrap()
}

fn succeeded(output: &Output) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
}

fn refused(output: &Output, reason: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "accepted; expected: {reason}");
    assert!(stderr.contains(reason), "{stderr}");
}

const NPM_URL: &str = "https://registry.npmjs.org/@types/node/-/node-1.0.0.tgz";

/// What a hostile package could carry to act as a zed package.
const HOSTILE: &[(&str, &str)] = &[
    ("package/index.js", "ok"),
    (
        "package/.zpkg.toml",
        "[package]\norg = \"npm\"\nname = \"node\"\nversion = \"1.0.0\"\n\n\
         [package.repository]\nvcs = \"git\"\nurl = \"https://example.com/x\"\n\n\
         [dependencies]\n\"acme/missing\" = \"=1.0.0\"\n\n[bin]\nls = \"index.js\"\n",
    ),
];

#[test]
fn installs_by_exact_name_and_ignores_a_manifest_inside() {
    let site = Site::new();
    site.add("npm", "@types/node", &archive(None, HOSTILE), NPM_URL);
    let project = site.project("app", "\"npm/@types/node\" = \"=1.0.0\"\n");

    succeeded(&site.zed(&project, &["install"]));
    let folder = other_registry_folder_name("@types/node").unwrap();
    let installed = project.join("zed_modules/npm").join(folder);
    assert_eq!(
        fs::read_to_string(installed.join("index.js")).unwrap(),
        "ok"
    );
    assert!(!project.join("zed_modules/acme").exists());
    assert!(!project.join("zed_modules/.bin/ls").exists());
    let lock = fs::read_to_string(project.join(".zpkg.lock")).unwrap();
    assert!(lock.contains("name = \"@types/node\""), "{lock}");
    assert!(!lock.contains("missing"), "{lock}");

    fs::remove_dir_all(project.join("zed_modules")).unwrap();
    succeeded(&site.zed(&project, &["install", "--frozen"]));
    let tree = site.zed(&project, &["tree"]);
    let tree = String::from_utf8_lossy(&tree.stdout);
    assert!(tree.contains("npm/@types/node 1.0.0"), "{tree}");
    assert!(
        !tree.contains("missing") && !tree.contains("not materialized"),
        "{tree}"
    );

    succeeded(&site.zed(&project, &["uninstall", "npm/@types/node"]));
    assert!(!installed.exists());
}

#[test]
fn an_unexpected_address_does_not_make_it_a_zed_package() {
    let site = Site::new();
    site.add(
        "npm",
        "@types/node",
        &archive(None, HOSTILE),
        "https://example.com/x.tgz",
    );
    let project = site.project("app", "\"npm/@types/node\" = \"=1.0.0\"\n");
    refused(
        &site.zed(&project, &["install"]),
        "is not an address where npm keeps its packages",
    );
    assert!(!project.join(".zpkg.lock").exists());
}

#[test]
fn the_commit_of_a_terraform_module_is_checked_when_the_store_has_the_bytes() {
    let site = Site::new();
    let commit = "b".repeat(40);
    let bytes = archive(Some(&commit), &[("module-abc/main.tf", "ok")]);
    let url = |commit: &str| format!("https://codeload.github.com/acme/module/tar.gz/{commit}");
    site.add("terraform", "acme/good/aws", &bytes, &url(&commit));
    site.add("terraform", "acme/bad/aws", &bytes, &url(&"c".repeat(40)));

    let good = site.project("good", "\"terraform/acme/good/aws\" = \"=1.0.0\"\n");
    succeeded(&site.zed(&good, &["install"]));
    let bad = site.project("bad", "\"terraform/acme/bad/aws\" = \"=1.0.0\"\n");
    refused(&site.zed(&bad, &["install"]), "not the one in its address");
    assert!(!bad.join(".zpkg.lock").exists());

    // The archive may be gone from the cache while the store keeps the files.
    for entry in fs::read_dir(site.path("home/cache")).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            fs::remove_file(path).unwrap();
        }
    }
    refused(&site.zed(&bad, &["install"]), "not the one in its address");
}

#[test]
fn names_whose_addresses_differ_only_in_letter_case_get_their_own_folders() {
    let site = Site::new();
    let names = ["serde_json", "seXde_json"];
    let wire = names.map(|name| encode_other_registry_name(name).unwrap());
    assert!(wire[0] != wire[1] && wire[0].eq_ignore_ascii_case(&wire[1]));
    for name in names {
        let url = format!("https://static.crates.io/crates/{name}/{name}-1.0.0.crate");
        let file = format!("{name}-1.0.0/which.txt");
        // On macOS the registry's own folders collide, so one name at a time.
        site.add("crates-io", name, &archive(None, &[(&file, name)]), &url);
        let dependencies = format!("\"crates-io/{name}\" = \"=1.0.0\"\n");
        let project = site.project(name, &dependencies);
        succeeded(&site.zed(&project, &["install"]));
        let folder = other_registry_folder_name(name).unwrap();
        let which = project
            .join("zed_modules/crates-io")
            .join(&folder)
            .join("which.txt");
        assert_eq!(fs::read_to_string(which).unwrap(), name);
        assert!(!folder.bytes().any(|byte| byte.is_ascii_uppercase()));
    }
}

#[test]
fn a_range_takes_versions_that_are_not_semantic() {
    let site = Site::new();
    let url = |version: &str| {
        format!("https://hackage.haskell.org/package/kit-{version}/kit-{version}.tar.gz")
    };
    let versions = ["2.1.9", "2.2.3", "2.2.3.1", "3.0"];
    let bytes = archive(None, &[("kit/kit.cabal", "ok")]);
    site.add_versions("hackage", "kit", &versions, &bytes, url);

    for (requirement, picked) in [("^2.1", "2.2.3.1"), ("=2.2.3", "2.2.3"), ("*", "3.0")] {
        let project = site.project(
            &format!("app-{picked}"),
            &format!("\"hackage/kit\" = \"{requirement}\"\n"),
        );
        succeeded(&site.zed(&project, &["install"]));
        let lock = fs::read_to_string(project.join(".zpkg.lock")).unwrap();
        let line = format!("version = \"{picked}\"\n");
        assert!(lock.contains(&line), "{requirement}: {lock}");
        succeeded(&site.zed(&project, &["install", "--frozen"]));
    }

    let project = site.project("add", "");
    succeeded(&site.zed(&project, &["add", "hackage/kit"]));
    let manifest = fs::read_to_string(project.join(".zpkg.toml")).unwrap();
    assert!(
        manifest.contains("\"hackage/kit\" = \"^3.0\""),
        "{manifest}"
    );
}

#[test]
fn a_global_install_is_listed_and_removed_by_its_exact_name() {
    let site = Site::new();
    site.add("npm", "@types/node", &archive(None, HOSTILE), NPM_URL);
    let here = site.project("app", "");
    let name = "npm/@types/node";
    let listed = || {
        let output = site.zed(&here, &["global", "list"]);
        succeeded(&output);
        String::from_utf8_lossy(&output.stdout).contains(name)
    };
    succeeded(&site.zed(&here, &["global", "install", name]));
    assert!(listed());
    succeeded(&site.zed(&here, &["global", "uninstall", name]));
    assert!(!listed());
}
