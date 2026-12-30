# Locked Rust installs on Linux

Build with `cargo build --locked --bin zed-cargo-vendor`. In a trusted Cargo project containing Cargo.lock v3 or v4, use either mode.

- `zed-cargo-vendor` writes a fresh zed-vendor directory without running Cargo.
- `zed-cargo-vendor --install-bin my-tool` fetches locked crates, points Cargo at a temporary verified directory, and runs a frozen release build. It publishes the requested host binary in zed-rust-bin only after success. The destination directory must be absent.

Set ZED_CRATE_DIR to a local directory of name-version.crate archives to avoid registry downloads. Only crates.io registry sources are supported. Workspace paths, manifests, the lock, Cargo configuration and the toolchain must be trusted. Build scripts and procedural macros run as the caller and may use the network independently of Cargo. This command does not resolve versions or fetch Git dependencies.
