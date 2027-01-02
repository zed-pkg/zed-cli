//! Sealing a Nix output as a zed package, and checking what was sealed.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use zed_cli::nix_seal::{Bridge, Request, parse_bins, parse_package, seal, verify};

const REVISION: &str = "0123456789abcdef0123456789abcdef01234567";
const STORE_PATH: &str = "/nix/store/00000000000000000000000000000000-portable-1.0.0";
const OTHER_PATH: &str = "/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-glibc";
const ARCHIVE: &str = "nix-portable-1.0.0.tar.gz";

fn info(changes: Value) -> Result<Vec<u8>> {
    let record = json!({
        "path": STORE_PATH,
        "narHash": "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
        "narSize": 123,
        "references": [STORE_PATH],
        "signatures": ["cache-2:b", "cache-1:a"],
    });
    let fields = [&record, &changes]
        .into_iter()
        .filter_map(Value::as_object)
        .flatten()
        .map(|(name, value)| (name.clone(), value.clone()));
    Ok(serde_json::to_vec(&json!([Value::Object(
        fields.collect()
    )]))?)
}

/// An output with a program, a link to it, a text and a path longer than the
/// name field of a tar header.
fn request(root: &Path) -> Result<Request> {
    let files = root.join("output");
    let deep = format!("share/{}/{}", "a".repeat(90), "b".repeat(90));
    fs::create_dir_all(files.join("bin"))?;
    fs::create_dir_all(files.join("libexec"))?;
    fs::create_dir_all(files.join(&deep))?;
    fs::write(files.join("libexec/portable"), "#!/bin/sh\necho portable\n")?;
    fs::set_permissions(
        files.join("libexec/portable"),
        fs::Permissions::from_mode(0o555),
    )?;
    symlink("../libexec/portable", files.join("bin/portable"))?;
    fs::write(files.join("share/message.txt"), "sealed bytes\n")?;
    fs::write(files.join(deep).join("deep.txt"), "deep\n")?;
    Ok(Request {
        files,
        store_path: STORE_PATH.to_owned(),
        path_info: info(json!({}))?,
        derivation_json: br#"{"drv":{"outputs":{"out":{}}}}"#.to_vec(),
        flake_lock: br#"{"nodes":{"root":{}},"root":"root","version":7}"#.to_vec(),
        locked_ref: format!("github:acme/portable/{REVISION}"),
        attribute: "packages.x86_64-linux.portable".to_owned(),
        system: "x86_64-linux".to_owned(),
        output: "out".to_owned(),
        nix_version: "nix (Nix) 2.31.0".to_owned(),
        store_info_json_version: 1,
        package: parse_package("acme/nix-portable@1.0.0", None)?,
        bins: parse_bins(&["portable=bin/portable".to_owned()])?,
        repository: "https://github.com/acme/portable".to_owned(),
        source_revision: REVISION.to_owned(),
        license: "MIT".to_owned(),
        description: "A \"portable\" fixture \\ é".to_owned(),
        out_dir: root.join("sealed"),
        force: false,
    })
}

fn sealed(root: &Path) -> Result<(Request, Bridge)> {
    let request = request(root)?;
    let bridge = seal(&request)?;
    Ok((request, bridge))
}

fn refused<T>(result: Result<T>, reason: &str) -> Result<()> {
    let error = result
        .err()
        .with_context(|| format!("accepted: {reason}"))?;
    let text = format!("{error:#}");
    ensure!(text.contains(reason), "expected {reason:?}, got {text:?}");
    Ok(())
}

/// Seal a changed request or output, which has to be refused.
fn seal_refused(change: impl Fn(Request) -> Result<Request>, reason: &str) -> Result<()> {
    let root = tempfile::tempdir()?;
    let request = change(request(root.path())?)?;
    refused(seal(&request), reason)?;
    ensure!(!request.out_dir.exists(), "wrote files: {reason}");
    Ok(())
}

fn extract(archive: &Path, to: &Path) -> Result<()> {
    let gzip = flate2::read::GzDecoder::new(fs::File::open(archive)?);
    Ok(tar::Archive::new(gzip).unpack(to)?)
}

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
fn the_package_runs_without_nix_and_does_not_name_the_store() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (request, _) = sealed(root.path())?;
    let unpacked = root.path().join("unpacked");
    extract(&request.out_dir.join(ARCHIVE), &unpacked)?;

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
        "does not stay inside",
    )?;
    // Found while the archive is written, which is before any file is placed.
    let root = tempfile::tempdir()?;
    let request = request(root.path())?;
    fs::write(
        request.files.join("share/store.txt"),
        format!("x\0{OTHER_PATH}\0"),
    )?;
    refused(seal(&request), "needs a file of the Nix store")?;
    assert_eq!(fs::read_dir(&request.out_dir)?.count(), 0);
    Ok(())
}

#[test]
fn unsafe_files_are_refused() -> Result<()> {
    seal_refused(
        |request| {
            symlink("../../outside", request.files.join("escape"))?;
            Ok(request)
        },
        "leaves the package",
    )?;
    seal_refused(
        |request| {
            fs::write(request.files.join(".zpkg.toml"), "")?;
            Ok(request)
        },
        "which sealing adds itself",
    )?;
    seal_refused(
        |request| {
            let pipe = request.files.join("pipe");
            ensure!(Command::new("mkfifo").arg(pipe).status()?.success());
            Ok(request)
        },
        "not a file, a folder or a link",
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
    for path_info in [record.clone(), json!({ STORE_PATH: record })] {
        let root = tempfile::tempdir()?;
        let request = Request {
            path_info: serde_json::to_vec(&path_info)?,
            ..request(root.path())?
        };
        seal(&request)?;
    }
    Ok(())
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

/// Replace a file of the archive and write the hashes of all files again, as
/// somebody would who wants to hide the change.
fn forge(directory: &Path, path: &str, bytes: &[u8]) -> Result<()> {
    let digest = |bytes: &[u8]| {
        use sha2::{Digest, Sha256};
        hex::encode(Sha256::digest(bytes))
    };
    let unpacked = tempfile::tempdir()?;
    extract(&directory.join(ARCHIVE), unpacked.path())?;
    fs::write(unpacked.path().join(path), bytes)?;
    let status = Command::new("tar")
        .env("COPYFILE_DISABLE", "1")
        .args(["-czf", ARCHIVE, "-C"])
        .arg(unpacked.path())
        .args(
            fs::read_dir(unpacked.path())?
                .map(|item| Ok(item?.file_name()))
                .collect::<Result<Vec<_>>>()?,
        )
        .current_dir(directory)
        .status()?;
    ensure!(status.success());
    let archive = fs::read(directory.join(ARCHIVE))?;
    let with = |path: &str, changes: Value| -> Result<Vec<u8>> {
        let fields = [read_json(directory.join(path))?, changes];
        let fields = fields.iter().filter_map(Value::as_object).flatten();
        let all = fields
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        Ok(serde_json::to_vec(&Value::Object(all))?)
    };
    let artifact = json!({ "format": "tar.gz", "sha256": digest(&archive), "size": archive.len() });
    let adapter = with("zed-nix-adapter.json", json!({ "artifact": artifact }))?;
    let bridge = with(
        "bridge.json",
        json!({
            "artifact_sha256": digest(&archive),
            "artifact_size": archive.len(),
            "adapter_sha256": digest(&adapter),
            "manifest_sha256": digest(&fs::read(unpacked.path().join(".zpkg.toml"))?),
            "runtime_projection_sha256": digest(&fs::read(unpacked.path().join("zed-nix-runtime.json"))?),
        }),
    )?;
    fs::write(directory.join("zed-nix-adapter.json"), adapter)?;
    Ok(fs::write(directory.join("bridge.json"), bridge)?)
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
fn a_change_with_new_hashes_is_found_too() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (request, _) = sealed(root.path())?;
    let manifest = "[package]\norg = \"acme\"\nname = \"other\"\nversion = \"1.0.0\"\n\
                    [package.repository]\nvcs = \"git\"\nurl = \"https://github.com/acme/portable\"\n";
    for (path, bytes, reason) in [
        ("share/message.txt", "the same files".to_owned(), None),
        ("share/new.txt", String::new(), Some("does not match")),
        (
            "share/message.txt",
            OTHER_PATH.to_owned(),
            Some("needs a file of the Nix store"),
        ),
        (
            ".zpkg.toml",
            manifest.to_owned(),
            Some("names another package"),
        ),
        (
            "zed-nix-runtime.json",
            "{}".to_owned(),
            Some("zed-nix-runtime.json is not valid"),
        ),
    ] {
        seal(&Request {
            force: true,
            ..request.clone()
        })?;
        forge(&request.out_dir, path, bytes.as_bytes())?;
        match reason {
            Some(reason) => refused(verify(&request.out_dir), reason)?,
            // Only a signature can show this one; the hashes do not.
            None => drop(verify(&request.out_dir)?),
        }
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
    Ok(())
}
