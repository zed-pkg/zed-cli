//! Optional consumer-built Zed profile. The directory is a trusted, immutable
//! input outside the project, selected when building the binary. No discovery
//! from package metadata, the current directory, PATH or runtime environment.
//! This authenticates the frozen plan before registry package materialization.
//! Store integrity and lifecycle code remain separate trust boundaries.

use anyhow::{Context, Result as Checked, ensure};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

pub(super) const POLICY: Option<&str> = option_env!("ZED_ATTO_RECEIPT_DIR");
// The formal snapshot has two flat files, unlike a registry tarball rooted
// at pkg/. Never route flat archives through the general extractor.
fn members(policy: &Path, key: &str, digest: &str) -> Checked<[String; 2]> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let plan = fs::read_to_string(policy.join("consumer.plan"))?;
    let index = plan
        .lines()
        .take(32)
        .position(|row| row.split_once(' ').is_some_and(|(id, _)| id == key))
        .context("package missing from Atto plan")?;
    let archive = policy.join(format!("{index}.tar.gz"));
    ensure!(
        archive.symlink_metadata()?.is_file() && archive.metadata()?.len() <= 1_048_576,
        "invalid Atto archive"
    );
    let bytes = fs::read(archive)?;
    ensure!(
        format!("{:x}", Sha256::digest(&bytes)) == digest,
        "Atto archive digest mismatch for {key}"
    );
    let [manifest, source] = tar::Archive::new(flate2::read::GzDecoder::new(bytes.as_slice()))
        .entries()?
        .try_fold([None, None], |mut files, entry| -> Checked<_> {
            let entry = entry?;
            ensure!(
                entry.header().entry_type().is_file() && entry.size() <= 65536,
                "invalid Atto archive entry"
            );
            let slot = FILES
                .iter()
                .position(|name| name.as_bytes() == entry.path_bytes().as_ref())
                .context("unsupported Atto archive member")?;
            ensure!(files[slot].is_none(), "duplicate Atto archive member");
            let size = entry.size();
            let content = std::io::read_to_string(entry.take(65537))?;
            ensure!(
                content.len() as u64 == size,
                "truncated Atto archive member"
            );
            files[slot] = Some(content);
            Ok(files)
        })?;
    Ok([
        manifest.context("missing .zpkg.toml")?,
        source.context("missing main.atto")?,
    ])
}

const FILES: [&str; 2] = [".zpkg.toml", "main.atto"];

pub(super) fn tree(policy: &Path, key: &str, digest: &str, root: &Path) -> Checked<()> {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    ensure!(
        root.symlink_metadata()?.is_dir(),
        "Atto package root must be a directory"
    );
    ensure!(
        fs::read_dir(root)?
            .take(3)
            .collect::<std::io::Result<Vec<_>>>()?
            .len()
            == 2,
        "unexpected Atto package member"
    );
    for (name, data) in FILES.into_iter().zip(members(policy, key, digest)?) {
        let path = root.join(name);
        let meta = fs::symlink_metadata(&path)?;
        ensure!(
            meta.is_file() && meta.len() == data.len() as u64,
            "invalid Atto file {name}"
        );
        #[cfg(unix)]
        ensure!(meta.nlink() == 1, "shared Atto file inode");
        ensure!(
            fs::read(path)? == data.as_bytes(),
            "Atto content mismatch for {key}/{name}"
        );
    }
    Ok(())
}

// Build a temporary verified source for copy mode only. Neither a registry
// fallback nor a cache hit can substitute bytes for the pinned policy.
pub(super) fn stage(
    policy: &Path,
    key: &str,
    digest: &str,
    temp: &Path,
    store: &crate::store::Store,
) -> Checked<std::path::PathBuf> {
    use sha2::{Digest, Sha256};
    let expected = members(policy, key, digest)?;
    if store.has(digest) {
        tree(policy, key, digest, &store.pkg_dir(digest))?;
    }
    let cache = store.cached_artifact(digest);
    match cache.symlink_metadata() {
        Ok(meta) => {
            ensure!(
                meta.is_file()
                    && meta.len() <= 1_048_576
                    && format!("{:x}", Sha256::digest(fs::read(cache)?)) == digest,
                "Atto cache mismatch for {key}"
            );
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let root = temp.join(digest);
    fs::create_dir(&root)?;
    for (name, data) in FILES.into_iter().zip(expected) {
        fs::write(root.join(name), data)?;
    }
    tree(policy, key, digest, &root)?;
    Ok(root)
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
        fn append(
            tar: &mut tar::Builder<impl std::io::Write>,
            mut header: tar::Header,
            name: &str,
            data: &str,
        ) -> super::Checked<()> {
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            tar.append_data(&mut header, name, data.as_bytes())?;
            Ok(())
        }
        let tar = [(".zpkg.toml", "metadata"), ("main.atto", "original")]
            .into_iter()
            .try_fold(
                tar::Builder::new(gzip),
                |mut tar, (name, data)| -> super::Checked<_> {
                    append(&mut tar, tar::Header::new_ustar(), name, data)?;
                    fs::write(cache.join(name), data)?;
                    fs::copy(cache.join(name), copy.join(name))?;
                    Ok(tar)
                },
            )?;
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
    fn requires_exact_lock_epoch_checker_status_profile_and_count() -> super::Checked<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let executable = dir.join("verify-zed-both");
        let run = || admit(dir, "lock\n", 3, false);
        fs::write(dir.join(".zpkg.lock"), "lock\n")?;
        fs::write(dir.join("epoch"), "7\n")?;
        assert!(run().is_err());
        let script = |body: &str| -> std::io::Result<()> {
            fs::write(
                &executable,
                format!(
                    "#!/bin/sh\nset -eu\ntest \"$#\" = 4 && test \"$1\" = \"$PWD\" && test \"$2\" = \"$PWD/proof.apb\" && test \"$3\" = 7 && test \"$4\" = wasm32-shared-class-loan-v1 || exit 2\n{body}\n"
                ),
            )?;
            fs::set_permissions(&executable, fs::Permissions::from_mode(0o700))
        };
        for body in [
            "exit 0",
            "echo 'HOST_MODEL disjoint-bytes-v0 nodes=3'",
            &format!("echo '{OK}'; exit 1"),
            &format!("echo '{OK}'; echo extra"),
        ] {
            script(body)?;
            assert!(run().is_err());
        }
        script(&format!("echo '{OK}'"))?;
        run().map_err(|message| anyhow::anyhow!(message))?;
        assert!(admit(dir, "lock", 3, false).is_err());
        assert!(admit(dir, "lock\n", 2, false).is_err());
        assert!(admit(dir, "lock\n", 3, true).is_err());
        for epoch in ["0", "07", "-1", "7\n\n", "4294967296"] {
            fs::write(dir.join("epoch"), epoch)?;
            assert!(run().is_err());
        }
        fs::write(dir.join("epoch"), "7")?;
        script(&format!("echo '{OK}'; echo changed > .zpkg.lock"))?;
        assert!(run().is_err());
        Ok(())
    }
}
