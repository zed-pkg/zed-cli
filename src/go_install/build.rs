//! Build one command with Go from the verified modules only.

use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::Path;
use std::process::{Child, Command, ExitStatus};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};

use super::Inputs;
use super::modules::Modules;

const DESTINATION: &str = "zed-go-bin";
const TIME_LIMIT: Duration = Duration::from_secs(180);

/// Build in `directory`, which is private and temporary, and publish the
/// program in the project at `root`. An existing program is not replaced.
pub(super) fn install(
    root: &Path,
    directory: &Path,
    inputs: &Inputs,
    modules: &Modules,
    command: &str,
) -> Result<()> {
    // The complete selection in a manifest of its own. The one of the project
    // stays as it is, also where Go would want to add to it.
    let requirements = modules
        .selected
        .iter()
        .map(|(path, pin)| format!("require {path} {pin}\n"))
        .collect::<String>();
    let exclusions = inputs
        .excluded
        .iter()
        .map(|(path, pin)| format!("exclude {path} {pin}\n"))
        .collect::<String>();
    let manifest = format!(
        "module {}\n\ngo {}\n\n{requirements}{exclusions}",
        inputs.name, inputs.go.text
    );
    let (manifest_path, sums_path) = (directory.join("go.mod"), directory.join("go.sum"));
    fs::write(&manifest_path, &manifest)?;
    fs::write(&sums_path, &inputs.raw_sums)?;

    let program = directory.join("command");
    let status = wait(go_build(directory, modules, &program, command)?)?;
    ensure!(status.success(), "go build failed with {status}");
    ensure!(
        fs::metadata(&program)?.permissions().mode() & 0o111 != 0
            && fs::read(&sums_path)? == inputs.raw_sums
            && fs::read(&manifest_path)? == manifest.as_bytes(),
        "not a command or input drift"
    );
    publish(&root.join(DESTINATION), &program, command)
}

/// Nothing of the caller's environment reaches Go except `PATH`.
fn go_build(directory: &Path, modules: &Modules, program: &Path, command: &str) -> Result<Child> {
    let proxy = reqwest::Url::from_file_path(&modules.proxy)
        .ok()
        .context("the temporary folder has no file address")?;
    let path = std::env::var_os("PATH").context("PATH is not set")?;
    Command::new("go")
        // Without `-modcacherw` Go makes the folders in its module cache
        // read-only, and the temporary folder could not be removed.
        .args(["build", "-mod=readonly", "-modcacherw", "-trimpath", "-o"])
        .arg(program)
        .arg(command)
        .current_dir(directory)
        .env_clear()
        .env("PATH", path)
        .env("HOME", directory)
        .env("GOENV", "off")
        .env("GOWORK", "off")
        .env("GOPATH", directory.join("go"))
        .env("GOCACHE", directory.join("build-cache"))
        .env("GOTOOLCHAIN", "local")
        .env("GOPROXY", proxy.as_str())
        .env("GONOPROXY", "none")
        .env("GOSUMDB", "off")
        .env("GOVCS", "*:off")
        .env("GOFLAGS", "")
        .env("CGO_ENABLED", "0")
        .spawn()
        .context("starting Go, which has to be installed to build a command")
}

fn wait(mut child: Child) -> Result<ExitStatus> {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if start.elapsed() > TIME_LIMIT {
            child.kill()?;
            child.wait()?;
            bail!("go build took longer than {} seconds", TIME_LIMIT.as_secs());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn publish(destination: &Path, program: &Path, command: &str) -> Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(destination) {
        Err(error) if error.kind() != ErrorKind::AlreadyExists => {
            return Err(error).with_context(|| format!("creating {}", destination.display()));
        }
        Ok(()) | Err(_) => {}
    }
    ensure!(
        destination.symlink_metadata()?.is_dir(),
        "invalid destination"
    );
    let stage = tempfile::tempdir_in(destination)?;
    let staged = stage.path().join("command");
    fs::copy(program, &staged)?;
    fs::set_permissions(&staged, fs::Permissions::from_mode(0o755))?;
    let name = command.rsplit('/').next().unwrap_or(command);
    let installed = destination.join(name);
    // A link fails where a rename would replace an existing program.
    fs::hard_link(&staged, &installed)
        .with_context(|| format!("installing {}", installed.display()))
}
