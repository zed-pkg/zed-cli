//! Generate or replay a production npm lock.
const USAGE: &str = "usage: zed-npm-ci [--lock]";

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args_os().skip(1);
    match (args.next(), args.next()) {
        (Some(flag), None) if flag == "--help" || flag == "-h" => {
            println!("{USAGE}");
            Ok(())
        }
        (None, None) => zed_cli::npm_ci::install(),
        (Some(flag), None) if flag == "--lock" => zed_cli::npm_ci::generate_lock(),
        _ => anyhow::bail!(USAGE),
    }
}
