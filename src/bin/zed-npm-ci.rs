//! Standalone compatibility entry point for the frozen npm installer.
fn main() -> anyhow::Result<()> {
    anyhow::ensure!(std::env::args_os().len() == 1, "usage: zed-npm-ci");
    zed_cli::npm_ci::install()
}
