//! Copies a checksum-verified release directory to private Cloudflare R2.
//!
//! The credentials come from the environment and never reach a report.

mod error;
mod files;
mod names;
mod publish;
mod r2;
mod report;
mod sign;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Parser;

use crate::error::{Error, io_error};
use crate::publish::Policy;
use crate::report::{Report, Source};

#[derive(Parser)]
#[command(about = "Copies a checksum-verified release directory to private Cloudflare R2")]
struct Args {
    #[arg(long)]
    directory: PathBuf,
    #[arg(long)]
    bucket: String,
    #[arg(long)]
    prefix: String,
    #[arg(long)]
    release: String,
    #[arg(long)]
    source_repository: String,
    #[arg(long)]
    source_run_id: String,
    /// Where to write the report
    #[arg(long)]
    report: PathBuf,
    /// Create the bucket if it does not exist
    #[arg(long)]
    create_bucket: bool,
    /// Replace objects that differ
    #[arg(long)]
    overwrite: bool,
    /// Only say what would be uploaded; needs no credentials
    #[arg(long)]
    dry_run: bool,
}

fn run(args: Args) -> Result<String, Error> {
    let source = Source {
        bucket: names::bucket(&args.bucket)?,
        prefix: names::prefix(&args.prefix)?,
        release: args.release,
        source_repository: args.source_repository,
        source_run_id: args.source_run_id,
    };
    let report = if args.dry_run {
        publish::plan(source, &args.directory)?
    } else {
        let policy = Policy {
            create_bucket: args.create_bucket,
            overwrite: args.overwrite,
        };
        publish::publish(
            &mut r2::Client::new(r2::Credentials::from_env()?)?,
            source,
            &args.directory,
            policy,
        )?
    };
    save(&args.report, &report)
}

fn save(path: &Path, report: &Report) -> Result<String, Error> {
    let text = report.to_json()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(io_error(parent))?;
    }
    std::fs::write(path, format!("{text}\n")).map_err(io_error(path))?;
    Ok(text)
}

fn main() -> ExitCode {
    match run(Args::parse()) {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}
