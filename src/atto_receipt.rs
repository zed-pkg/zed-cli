//! Optional consumer-built Zed profile. The directory is a trusted, immutable
//! input outside the project, selected when building the binary. No discovery
//! from package metadata, the current directory, PATH or runtime environment.
//! This authenticates the frozen plan before registry package materialization.
//! Store integrity and lifecycle code remain separate trust boundaries.

use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

pub(super) const POLICY: Option<&str> = option_env!("ZED_ATTO_RECEIPT_DIR");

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
