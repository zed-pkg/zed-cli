//! Optional consumer-built Zed profile. The directory is a trusted, immutable
//! input outside the project, selected when building the binary. No discovery
//! from package metadata, the current directory, PATH or runtime environment.
//! This authenticates the frozen plan before registry package materialization.
//! Store integrity and lifecycle code remain separate trust boundaries.

use anyhow::Result as Checked;
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

pub(super) const POLICY: Option<&str> = option_env!("ZED_ATTO_RECEIPT_DIR");
// Re-read the exact archive selected by the verified plan, never an archive
// discovered through the cache. Only the two-file C projection is supported.
pub(super) fn tree(policy: &Path, key: &str, digest: &str, root: &Path) -> Checked<()> {
    use anyhow::{Context, ensure};
    use sha2::{Digest, Sha256};
    use std::io::Read;

    let plan = fs::read_to_string(policy.join("consumer.plan"))?;
    let index = plan
        .lines()
        .take(32)
        .position(|row| row.split_once(' ').is_some_and(|(id, _)| id == key))
        .context("package missing from Atto plan")?;
    let bytes = fs::read(policy.join(format!("{index}.tar.gz")))?;
    ensure!(
        format!("{:x}", Sha256::digest(&bytes)) == digest,
        "Atto archive digest mismatch for {key}"
    );
    ensure!(
        root.symlink_metadata()?.is_dir(),
        "Atto package root must be a directory"
    );
    let mut count = 0;
    for file in fs::read_dir(root)? {
        let file = file?;
        count += 1;
        ensure!(
            count <= 2 && matches!(file.file_name().to_str(), Some(".zpkg.toml" | "main.atto")),
            "unexpected Atto package member"
        );
    }
    ensure!(count == 2, "incomplete Atto package");
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(bytes.as_slice()));
    let mut seen = 0;
    for entry in archive.entries()? {
        let entry = entry?;
        let (bit, name) = match entry.path_bytes().as_ref() {
            b".zpkg.toml" => (1, ".zpkg.toml"),
            b"main.atto" => (2, "main.atto"),
            _ => anyhow::bail!("unsupported Atto archive member"),
        };
        ensure!(
            seen & bit == 0 && entry.header().entry_type().is_file() && entry.size() <= 65536,
            "invalid Atto archive entry"
        );
        seen |= bit;
        let path = root.join(name);
        let meta = path.symlink_metadata()?;
        ensure!(
            meta.is_file() && meta.len() == entry.size(),
            "unexpected Atto file type or size"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ensure!(meta.nlink() == 1, "shared Atto file inode");
        }
        let mut expected = Vec::new();
        entry.take(65537).read_to_end(&mut expected)?;
        let mut actual = Vec::new();
        fs::File::open(path)?.take(65537).read_to_end(&mut actual)?;
        ensure!(
            expected.len() as u64 == meta.len() && expected == actual,
            "Atto content mismatch for {key}/{name}"
        );
    }
    ensure!(seen == 3, "missing Atto archive member");
    Ok(())
}

pub(super) fn admit(
    directory: &Path,
    lock: &str,
    nodes: usize,
    has_links: bool,
) -> Result<(), &'static str> {
    if !directory.is_absolute() || !cfg!(target_os = "linux") {
        return Err("Atto replay requires an absolute policy directory on Linux");
    }
    if has_links || !(1..=32).contains(&nodes) || lock.is_empty() || lock.len() > 65536 {
        return Err("Atto replay requires 1 to 32 frozen packages without source links");
    }
    let matches = || fs::read(directory.join(".zpkg.lock")).is_ok_and(|b| b == lock.as_bytes());
    if !matches() {
        return Err("Atto receipt snapshot differs from the frozen project lock");
    }
    let epoch = fs::read_to_string(directory.join("epoch")).map_err(|_| "missing Atto epoch")?;
    let epoch = epoch.strip_suffix('\n').unwrap_or(&epoch);
    if !epoch
        .parse::<u32>()
        .is_ok_and(|v| v != 0 && v.to_string() == epoch)
    {
        return Err("invalid Atto epoch");
    }
    let output = Command::new(directory.join("verify-zed-both"))
        .env_clear()
        .current_dir(directory)
        .arg(directory)
        .arg(directory.join("proof.apb"))
        .args([epoch, "wasm32-shared-class-loan-v1"])
        .output()
        .map_err(|_| "Atto receipt verifier unavailable")?;
    if !accepted(&output, nodes) || !matches() {
        return Err("Atto combined receipt replay failed");
    }
    Ok(())
}

fn accepted(output: &Output, nodes: usize) -> bool {
    output.status.success() && output.stdout == format!(
        "HOST_MODEL disjoint-bytes-v0 SAME_COMPILER shared-class-loan-v1 C11_PROJECTION_V1 nodes={nodes}\n"
    ).as_bytes()
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    #[test]
    fn compares_cache_and_copy_against_pinned_archive() -> super::Checked<()> {
        use sha2::{Digest, Sha256};
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir()?;
        let policy = tmp.path();
        let key = "example/base";
        fs::write(policy.join("consumer.plan"), "example/base 8 0 4 4 8\n")?;
        let cache = policy.join("cache");
        let copy = policy.join("copy");
        fs::create_dir(&cache)?;
        fs::create_dir(&copy)?;
        let gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        let mut tar = tar::Builder::new(gzip);
        for (name, data) in [(".zpkg.toml", "metadata"), ("main.atto", "original")] {
            let mut header = tar::Header::new_ustar();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            tar.append_data(&mut header, name, data.as_bytes())?;
            fs::write(cache.join(name), data)?;
            fs::copy(cache.join(name), copy.join(name))?;
        }
        let archive = tar.into_inner()?.finish()?;
        let digest = format!("{:x}", Sha256::digest(&archive));
        fs::write(policy.join("0.tar.gz"), archive)?;
        let check = |root: &Path| tree(policy, key, &digest, root);
        check(&cache)?;
        check(&copy)?;
        assert!(tree(policy, key, "bad", &copy).is_err());
        assert!(tree(policy, "example/other", &digest, &copy).is_err());
        fs::write(cache.join("main.atto"), "modified")?;
        assert!(check(&cache).is_err());
        check(&copy)?;
        fs::write(copy.join("extra"), "")?;
        assert!(check(&copy).is_err());
        fs::remove_file(copy.join("extra"))?;
        let path = copy.join(".zpkg.toml");
        fs::remove_file(&path)?;
        assert!(check(&copy).is_err());
        symlink(cache.join(".zpkg.toml"), &path)?;
        assert!(check(&copy).is_err());
        fs::remove_file(&path)?;
        fs::hard_link(cache.join(".zpkg.toml"), &path)?;
        assert!(check(&copy).is_err());
        Ok(())
    }
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    const OK: &str =
        "HOST_MODEL disjoint-bytes-v0 SAME_COMPILER shared-class-loan-v1 C11_PROJECTION_V1 nodes=3";
    #[test]
    fn rejects_invalid_plans_before_execution() {
        for (path, text, count, links) in [
            ("relative", "lock", 3, false),
            ("/", "", 3, false),
            ("/", "lock", 0, false),
            ("/", "lock", 33, false),
            ("/", "lock", 3, true),
        ] {
            assert!(admit(Path::new(path), text, count, links).is_err());
        }
    }

    #[test]
    fn requires_exact_lock_epoch_checker_status_profile_and_count() {
        let dir = std::env::temp_dir().join(format!("zed-atto-test-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let executable = dir.join("verify-zed-both");
        let run = || admit(&dir, "lock\n", 3, false);
        fs::write(dir.join(".zpkg.lock"), "lock\n").unwrap();
        fs::write(dir.join("epoch"), "7\n").unwrap();
        assert!(run().is_err());
        let script = |body: &str| {
            fs::write(&executable,format!("#!/bin/sh\nset -eu\ntest \"$#\" = 4 && test \"$1\" = \"$PWD\" && test \"$2\" = \"$PWD/proof.apb\" && test \"$3\" = 7 && test \"$4\" = wasm32-shared-class-loan-v1 || exit 2\n{body}\n")).unwrap();
            fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        };
        for body in [
            "exit 0",
            "echo 'HOST_MODEL disjoint-bytes-v0 nodes=3'",
            &format!("echo '{OK}'; exit 1"),
            &format!("echo '{OK}'; echo extra"),
        ] {
            script(body);
            assert!(run().is_err());
        }
        script(&format!("echo '{OK}'"));
        run().unwrap();
        assert!(admit(&dir, "lock", 3, false).is_err());
        assert!(admit(&dir, "lock\n", 2, false).is_err());
        assert!(admit(&dir, "lock\n", 3, true).is_err());
        for epoch in ["0", "07", "-1", "7\n\n", "4294967296"] {
            fs::write(dir.join("epoch"), epoch).unwrap();
            assert!(run().is_err());
        }
        fs::write(dir.join("epoch"), "7").unwrap();
        script(&format!("echo '{OK}'; echo changed > .zpkg.lock"));
        assert!(run().is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
