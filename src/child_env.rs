//! What a program that runs other people's code may see of Zed's own secrets.

use std::process::Command;

/// Sign-in details that only Zed itself needs.
pub const ZED_SECRET_ENVS: &[&str] = &[
    "ZED_PKG_TOKEN",
    "ZED_PKG_SUPABASE_KEY",
    "ZED_PKG_AUTH_PASSWORD",
    "ZED_PKG_GITHUB_TOKEN",
];

/// Leaves Zed's secrets out of the environment of a program. Everything that
/// can run code of a dependency goes through here: builds, install hooks, other
/// package managers, and installed commands.
pub fn without_zed_secrets(command: &mut Command) -> &mut Command {
    for name in ZED_SECRET_ENVS {
        command.env_remove(name);
    }
    command
}
