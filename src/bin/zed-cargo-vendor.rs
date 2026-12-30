fn main() -> anyhow::Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let bin = match args.as_slice() {
        [] => None,
        [flag, name] if flag == "--install-bin" => Some(
            name.to_str()
                .ok_or_else(|| anyhow::anyhow!("invalid binary name"))?,
        ),
        _ => anyhow::bail!("usage: zed-cargo-vendor [--install-bin NAME]"),
    };
    zed_cli::cargo_vendor::install(bin)
}
