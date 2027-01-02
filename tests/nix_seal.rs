//! Sealing a Nix output as a zed package, and checking what was sealed.
#![cfg(unix)]

#[path = "nix_seal/forged.rs"]
mod forged;
#[path = "nix_seal/support.rs"]
mod support;

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use support::{
    ARCHIVE, OTHER_PATH, REVISION, STORE_PATH, extract, info, refused, request, seal_refused,
    sealed,
};
use zed_cli::nix_seal::{Bridge, Request, parse_bins, parse_package, seal, verify};
use zed_cli::registry::{FileRegistry, Registry};
use zed_interfaces::artifact::ArtifactFormat;
use zed_interfaces::registry::PublishMeta;

fn read_json(path: PathBuf) -> Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

#[test]
fn the_same_output_gives_the_same_bytes() -> Result<()> {
    let (one, two) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let (first, bridge) = sealed(one.path())?;
    let (second, _) = sealed(two.path())?;
    for name in [ARCHIVE, "zed-nix-adapter.json", "bridge.json"] {
        ensure!(
            fs::read(first.out_dir.join(name))? == fs::read(second.out_dir.join(name))?,
            "{name} differs"
        );
    }
    assert_eq!(verify(&first.out_dir)?, bridge);
    Ok(())
}

#[test]
fn zed_installs_the_package() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (request, bridge) = sealed(root.path())?;
    let archive = request.out_dir.join(ARCHIVE);
    extract(&archive, &root.path().join("unpacked"))?;
    let manifest = fs::read_to_string(root.path().join("unpacked/pkg/.zpkg.toml"))?;
    let registry = root.path().join("registry");
    let meta = PublishMeta {
        manifest: zed_interfaces::Manifest::parse(&manifest)?,
        vcs_tag: "v1.0.0".to_owned(),
        vcs_commit: Some(REVISION.to_owned()),
        sha256: bridge.artifact_sha256,
        size: bridge.artifact_size,
        format: ArtifactFormat::TarGz,
        mirrors: Vec::new(),
        published_at: None,
        signatures: Vec::new(),
    };
    FileRegistry::new(registry.clone()).publish(&meta, &archive, None)?;

    let project = root.path().join("project");
    fs::create_dir(&project)?;
    fs::write(
        project.join(".zpkg.toml"),
        "[package]\norg = \"acme\"\nname = \"app\"\nversion = \"1.0.0\"\n\
         [package.repository]\nurl = \"https://github.com/acme/app\"\n\
         [dependencies]\n\"acme/nix-portable\" = \"1.0.0\"\n",
    )?;
    let zed = |arguments: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_zed"))
            .args(["--registry", &format!("file://{}", registry.display())])
            .arg("--home")
            .arg(root.path().join("home"))
            .args(arguments)
            .current_dir(&project)
            .output()
    };
    let install = zed(&["install"])?;
    ensure!(
        install.status.success(),
        "{}",
        String::from_utf8_lossy(&install.stderr)
    );
    assert_eq!(zed(&["run", "portable"])?.stdout, b"portable\n");
    Ok(())
}

#[test]
fn zed_unpacks_the_package_and_it_runs_without_nix() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (request, _) = sealed(root.path())?;
    extract(
        &request.out_dir.join(ARCHIVE),
        &root.path().join("unpacked"),
    )?;
    let unpacked = root.path().join("unpacked/pkg");
    assert_eq!(
        fs::read_to_string(unpacked.join("doc/message.txt"))?,
        "sealed bytes\n"
    );
    ensure!(!unpacked.join("bin/portable").is_symlink());

    let run = Command::new(unpacked.join("bin/portable")).output()?;
    assert_eq!(run.stdout, b"portable\n");
    let manifest =
        zed_interfaces::Manifest::parse(&fs::read_to_string(unpacked.join(".zpkg.toml"))?)?;
    assert_eq!(
        manifest.bin,
        BTreeMap::from([("portable".to_owned(), "bin/portable".to_owned())])
    );
    assert_eq!(
        manifest.package.description.as_deref(),
        Some(request.description.as_str())
    );

    let runtime = read_json(unpacked.join("zed-nix-runtime.json"))?;
    assert_eq!(runtime["policy"]["nix_required_at_zed_runtime"], false);
    assert_eq!(runtime["policy"]["profile"], "strict-v1");
    ensure!(!runtime.to_string().contains(STORE_PATH));

    let adapter = read_json(request.out_dir.join("zed-nix-adapter.json"))?;
    assert_eq!(adapter["direction"], "nix-to-zed");
    assert_eq!(adapter["source"]["realized"]["store_path"], STORE_PATH);
    assert_eq!(
        adapter["source"]["realized"]["signatures"],
        json!(["cache-1:a", "cache-2:b"])
    );
    Ok(())
}

#[test]
fn an_output_that_needs_the_store_is_refused() -> Result<()> {
    seal_refused(
        |request| {
            Ok(Request {
                path_info: info(json!({ "references": [OTHER_PATH] }))?,
                ..request
            })
        },
        "needs other files of the Nix store",
    )?;
    seal_refused(
        |request| {
            symlink(OTHER_PATH, request.files.join("lib"))?;
            Ok(request)
        },
        "leads to nothing",
    )?;
    seal_refused(
        |request| {
            let text = format!("x\0{OTHER_PATH}\0");
            fs::write(request.files.join("share/store.txt"), text)?;
            Ok(request)
        },
        "store.txt needs a file of the Nix store",
    )?;
    seal_refused(
        |request| {
            Ok(Request {
                description: format!("see {OTHER_PATH}"),
                ..request
            })
        },
        ".zpkg.toml needs a file of the Nix store",
    )?;
    Ok(())
}

#[test]
fn unsafe_files_are_refused() -> Result<()> {
    seal_refused(
        |request| {
            symlink("../..", request.files.join("escape"))?;
            Ok(request)
        },
        "the link escape leaves the output",
    )?;
    seal_refused(
        |request| {
            symlink("..", request.files.join("share/up"))?;
            Ok(request)
        },
        "leads to a folder that it lies in",
    )?;
    seal_refused(
        |request| {
            Ok(Request {
                files: request.files.join("share/message.txt"),
                ..request
            })
        },
        "the output is not a folder",
    )?;
    seal_refused(
        |request| {
            fs::write(request.files.join(".ZPKG.toml"), "")?;
            Ok(request)
        },
        "macOS cannot hold both",
    )?;
    seal_refused(
        |request| {
            let pipe = request.files.join("pipe");
            ensure!(Command::new("mkfifo").arg(pipe).status()?.success());
            Ok(request)
        },
        "not a file or a folder",
    )
}

type Change = fn(Request) -> Request;

const CHANGES: [(Change, &str); 12] = [
    (
        |r| Request {
            locked_ref: "github:acme/portable/main".into(),
            ..r
        },
        "immutable",
    ),
    (
        |r| Request {
            source_revision: "f".repeat(40),
            ..r
        },
        "does not name the source revision",
    ),
    (
        |r| Request {
            source_revision: "0123".into(),
            ..r
        },
        "full commit",
    ),
    (
        |r| Request {
            repository: "http://github.com/acme/portable".into(),
            ..r
        },
        "https",
    ),
    (
        |r| Request {
            store_path: "/tmp/output".into(),
            ..r
        },
        "no record of /tmp/output",
    ),
    (
        |r| Request {
            attribute: "packages..x".into(),
            ..r
        },
        "attribute",
    ),
    (
        |r| Request {
            system: "linux".into(),
            ..r
        },
        "system",
    ),
    (
        |r| Request {
            store_info_json_version: 4,
            ..r
        },
        "store-info JSON version",
    ),
    (
        |r| Request {
            nix_version: " ".into(),
            ..r
        },
        "Nix version",
    ),
    (
        |r| Request {
            flake_lock: b"{".to_vec(),
            ..r
        },
        "flake.lock is not valid JSON",
    ),
    (
        |r| Request {
            path_info: b"[]".to_vec(),
            ..r
        },
        "no record",
    ),
    (
        |r| Request {
            bins: BTreeMap::from([("x".into(), "share/message.txt".into())]),
            ..r
        },
        "not an executable file",
    ),
];

#[test]
fn unclear_requests_are_refused() -> Result<()> {
    CHANGES
        .iter()
        .try_for_each(|(change, reason)| seal_refused(|request| Ok(change(request)), reason))?;
    seal_refused(
        |r| {
            Ok(Request {
                path_info: info(json!({ "narHash": "x" }))?,
                ..r
            })
        },
        "NAR hash",
    )?;
    seal_refused(
        |r| {
            Ok(Request {
                path_info: info(json!({ "narSize": 0 }))?,
                ..r
            })
        },
        "NAR size",
    )?;
    seal_refused(
        |r| {
            Ok(Request {
                package: parse_package("acme/x@1.0.0/../../y", None)?,
                ..r
            })
        },
        "part of a file name",
    )
}

#[test]
fn every_form_of_the_path_info_is_read() -> Result<()> {
    let record: Value = serde_json::from_slice::<Vec<Value>>(&info(json!({}))?)?.remove(0);
    let name = STORE_PATH.trim_start_matches("/nix/store/");
    let fields = record.as_object().context("a record")?.clone();
    let with = |changes: Value| -> Value {
        let changes = changes.as_object().cloned().unwrap_or_default();
        Value::Object(fields.clone().into_iter().chain(changes).collect())
    };
    let second = with(json!({ "references": [name] }));
    let third = with(json!({
        "references": [name],
        "signatures": [
            { "keyName": "cache-2", "sig": "b" },
            { "keyName": "cache-1", "sig": "a" },
        ],
    }));
    for path_info in [
        record.clone(),
        json!({ STORE_PATH: with(json!({ "version": 1 })) }),
        json!({ "version": 2, "info": { name: second } }),
        json!({ "version": 3, "info": { name: third } }),
    ] {
        let version = path_info["version"].as_u64().unwrap_or(1);
        let root = tempfile::tempdir()?;
        let request = Request {
            path_info: serde_json::to_vec(&path_info)?,
            store_info_json_version: version.try_into()?,
            ..request(root.path())?
        };
        seal(&request)?;
        if path_info.get("version").is_some() {
            let other = Request {
                store_info_json_version: version.try_into().map(|own: u32| own % 3 + 1)?,
                ..request.clone()
            };
            refused(seal(&other), "the path info has the JSON version")?;
        }
        let adapter = read_json(request.out_dir.join("zed-nix-adapter.json"))?;
        assert_eq!(
            adapter["source"]["realized"]["signatures"],
            json!(["cache-1:a", "cache-2:b"])
        );
    }
    Ok(())
}

/// Each folder leads to the next one twice, so the last has many names.
#[test]
fn links_cannot_multiply_without_end() -> Result<()> {
    seal_refused(
        |request| {
            (0..40).try_for_each(|level| {
                let folder = request.files.join(format!("level{level}"));
                fs::create_dir(&folder)?;
                symlink(format!("../level{}", level + 1), folder.join("a"))?;
                symlink(format!("../level{}", level + 1), folder.join("b"))
            })?;
            fs::create_dir(request.files.join("level40"))?;
            Ok(request)
        },
        "files and folders, with those behind links",
    )
}

#[test]
fn names_are_read_exactly() -> Result<()> {
    for package in [
        "acme",
        "acme/x",
        "x@1.0.0",
        "Acme/x@1.0.0",
        "acme/x@",
        "acme/x@1 0",
    ] {
        ensure!(parse_package(package, None).is_err(), "{package}");
    }
    ensure!(parse_package("acme/x@1.0.0", Some("Bad".into())).is_err());
    for bins in [vec!["x"], vec!["x=a", "x=b"]] {
        let bins: Vec<String> = bins.into_iter().map(str::to_owned).collect();
        ensure!(parse_bins(&bins).is_err(), "{bins:?}");
    }
    Ok(())
}

#[test]
fn earlier_files_are_replaced_only_with_force() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (request, bridge) = sealed(root.path())?;
    refused(seal(&request), "--force")?;
    let request = Request {
        force: true,
        ..request
    };
    assert_eq!(seal(&request)?, bridge);

    let other = root.path().join("keep");
    fs::write(&other, "keep")?;
    fs::remove_file(request.out_dir.join("bridge.json"))?;
    symlink(&other, request.out_dir.join("bridge.json"))?;
    refused(seal(&request), "not a regular file")?;
    refused(verify(&request.out_dir), "not a regular file")?;
    assert_eq!(fs::read_to_string(other)?, "keep");
    Ok(())
}

#[test]
fn a_changed_file_is_found() -> Result<()> {
    for (name, reason) in [
        (ARCHIVE, "the SHA-256 of the archive"),
        ("zed-nix-adapter.json", "the SHA-256 of the adapter record"),
        ("bridge.json", "bridge.json is not valid"),
    ] {
        let root = tempfile::tempdir()?;
        let (request, _) = sealed(root.path())?;
        let path = request.out_dir.join(name);
        fs::write(&path, [fs::read(&path)?, b"x".to_vec()].concat())?;
        refused(verify(&request.out_dir), reason)?;
    }
    Ok(())
}

#[test]
fn the_command_reports_errors() -> Result<()> {
    let root = tempfile::tempdir()?;
    let program = || Command::new(env!("CARGO_BIN_EXE_zed-nix-seal"));
    assert!(program().arg("--help").output()?.status.success());
    let missing = program()
        .arg("verify")
        .arg("--directory")
        .arg(root.path())
        .output()?;
    assert_eq!(missing.status.code(), Some(1));
    assert!(String::from_utf8(missing.stderr)?.starts_with("error: read "));

    let (request, bridge) = sealed(root.path())?;
    let good = program()
        .arg("verify")
        .arg("--directory")
        .arg(&request.out_dir)
        .output()?;
    assert!(good.status.success());
    assert_eq!(serde_json::from_slice::<Bridge>(&good.stdout)?, bridge);
    let limited = program()
        .env("ZED_PKG_MAX_UNPACKED_BYTES", "1000")
        .arg("verify")
        .arg("--directory")
        .arg(&request.out_dir)
        .output()?;
    assert!(String::from_utf8(limited.stderr)?.contains("unpacks to more than 1000 bytes"));
    Ok(())
}
