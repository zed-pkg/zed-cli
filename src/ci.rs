//! `zed ci`: the one install for automated builds and containers.
//!
//! It is `zed install --frozen --install-mode copy` with the checks of
//! `zed validate --require-lock` first, so a build either gets exactly what
//! the lockfile says or stops before anything is downloaded.

use std::path::Path;

use anyhow::{Context, Result};
use zed_interfaces::paths::{LOCKFILE_FILE, MANIFEST_FILE};

use crate::cli::{Adapter, Cmd, InstallMode};
use crate::local_registry::LocalRegistryMode;
use crate::validation;

/// Turn `zed ci` into the install it stands for. Other commands are returned
/// as they are.
pub fn into_install(cwd: &Path, command: Cmd) -> Result<Cmd> {
    let Cmd::Ci {
        install_mode,
        allow_build,
        allow_native_deps,
        allow_install_hooks,
    } = command
    else {
        return Ok(command);
    };
    validation::run(
        cwd,
        Path::new(MANIFEST_FILE),
        Path::new(LOCKFILE_FILE),
        true,
        false,
    )
    .with_context(|| {
        format!(
            "`zed ci` installs what {LOCKFILE_FILE} pins; \
             run `zed install` in the project and commit both files"
        )
    })?;
    Ok(Cmd::Install {
        npm: false,
        ecosystem: None,
        install_bin: None,
        go_offline: false,
        specs: Vec::new(),
        cli: Vec::new(),
        cli_target: None,
        cli_install_mode: InstallMode::Copy,
        frozen: true,
        install_mode,
        adapter: Adapter::Auto,
        allow_build,
        allow_native_deps,
        allow_install_hooks,
        native_manager: None,
        target: None,
        allow_no_manifest: false,
        allow_ecosystem_mismatch: false,
        // A checkout registered on one computer must not decide a build.
        local_registry: LocalRegistryMode::Off,
    })
}
