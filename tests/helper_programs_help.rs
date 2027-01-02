//! Every program in this package answers `--help`. CI starts each of them that
//! way on every system.

use std::process::Command;

#[test]
fn programs_without_a_command_tree_answer_help() {
    for (program, usage) in [
        (env!("CARGO_BIN_EXE_zed-npm-ci"), "usage: zed-npm-ci"),
        (
            env!("CARGO_BIN_EXE_zed-cargo-vendor"),
            "usage: zed-cargo-vendor",
        ),
        (env!("CARGO_BIN_EXE_zed-go"), "usage: zed-go"),
    ] {
        let empty = tempfile::tempdir().unwrap();
        let out = Command::new(program)
            .arg("--help")
            .current_dir(&empty)
            .output()
            .unwrap();
        assert!(out.status.success(), "{program}");
        assert!(String::from_utf8_lossy(&out.stdout).starts_with(usage));
    }
}
