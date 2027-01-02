const USAGE: &str = "usage: zed-cargo-vendor [--install-bin NAME]";

fn main() -> anyhow::Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let bin = match args.as_slice() {
        [flag] if flag == "--help" || flag == "-h" => {
            println!("{USAGE}");
            return Ok(());
        }
        [] => None,
        [flag, name] if flag == "--install-bin" => Some(
            name.to_str()
                .ok_or_else(|| anyhow::anyhow!("invalid binary name"))?,
        ),
        _ => anyhow::bail!(USAGE),
    };
    zed_cli::cargo_vendor::install(bin)
}
