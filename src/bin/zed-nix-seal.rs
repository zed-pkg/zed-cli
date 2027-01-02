//! Seal one finished Nix output as a zed package, or check such a package.
use std::io::Write;
use std::process::ExitCode;

#[cfg(unix)]
mod cli {
    use std::fs;
    use std::path::{Path, PathBuf};

    use anyhow::{Context, Result};
    use clap::{Args, Parser, Subcommand};
    use zed_cli::nix_seal::{self, Request};

    #[derive(Debug, Parser)]
    #[command(
        name = "zed-nix-seal",
        version,
        about = "Make a zed package from a Nix output"
    )]
    pub(crate) struct Cli {
        #[command(subcommand)]
        command: Command,
    }

    #[derive(Debug, Subcommand)]
    enum Command {
        /// Write the package, its record and their hashes.
        Seal(Box<SealArgs>),
        /// Check every hash and rule of a sealed package.
        Verify {
            #[arg(long)]
            directory: PathBuf,
        },
    }

    #[derive(Debug, Args)]
    struct SealArgs {
        /// The output that `nix build` printed.
        #[arg(long)]
        store_path: PathBuf,
        /// What `nix path-info --json` printed for it.
        #[arg(long)]
        path_info: PathBuf,
        /// What `nix derivation show` printed for it.
        #[arg(long)]
        derivation_json: PathBuf,
        #[arg(long)]
        flake_lock: PathBuf,
        /// The flake with its full commit, as in `github:org/repo/<commit>`.
        #[arg(long)]
        locked_ref: String,
        #[arg(long)]
        attribute: String,
        #[arg(long)]
        system: String,
        #[arg(long)]
        output: String,
        /// The new package: `org/name@version`.
        #[arg(long)]
        as_package: String,
        #[arg(long)]
        target: Option<String>,
        /// A program of the package: `name=path/in/the/output`. Can be repeated.
        #[arg(long)]
        bin: Vec<String>,
        #[arg(long)]
        repository: String,
        #[arg(long)]
        source_revision: String,
        #[arg(long)]
        license: String,
        #[arg(long)]
        description: String,
        #[arg(long)]
        nix_version: String,
        #[arg(long, default_value_t = 1)]
        store_info_json_version: u32,
        #[arg(long)]
        out_dir: PathBuf,
        /// Replace the files of an earlier run.
        #[arg(long)]
        force: bool,
    }

    fn read(path: &Path) -> Result<Vec<u8>> {
        fs::read(path).with_context(|| format!("read {}", path.display()))
    }

    fn request(args: SealArgs) -> Result<Request> {
        let files = args
            .store_path
            .canonicalize()
            .with_context(|| format!("open {}", args.store_path.display()))?;
        Ok(Request {
            store_path: files
                .to_str()
                .context("the output's path is not UTF-8")?
                .to_owned(),
            path_info: read(&args.path_info)?,
            derivation_json: read(&args.derivation_json)?,
            flake_lock: read(&args.flake_lock)?,
            locked_ref: args.locked_ref,
            attribute: args.attribute,
            system: args.system,
            output: args.output,
            nix_version: args.nix_version,
            store_info_json_version: args.store_info_json_version,
            package: nix_seal::parse_package(&args.as_package, args.target)?,
            bins: nix_seal::parse_bins(&args.bin)?,
            repository: args.repository,
            source_revision: args.source_revision,
            license: args.license,
            description: args.description,
            out_dir: args.out_dir,
            force: args.force,
            files,
        })
    }

    pub(crate) fn run(cli: Cli) -> Result<String> {
        let bridge = match cli.command {
            Command::Seal(args) => nix_seal::seal(&request(*args)?)?,
            Command::Verify { directory } => nix_seal::verify(&directory)?,
        };
        Ok(serde_json::to_string_pretty(&bridge)?)
    }
}

#[cfg(unix)]
fn main() -> ExitCode {
    use clap::Parser;
    let (written, code) = match cli::run(cli::Cli::parse()) {
        Ok(text) => (writeln!(std::io::stdout(), "{text}"), ExitCode::SUCCESS),
        Err(error) => (
            writeln!(std::io::stderr(), "error: {error:#}"),
            ExitCode::FAILURE,
        ),
    };
    if written.is_ok() {
        code
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(not(unix))]
fn main() -> ExitCode {
    let _ = writeln!(
        std::io::stderr(),
        "error: zed-nix-seal needs a system that Nix runs on"
    );
    ExitCode::FAILURE
}
