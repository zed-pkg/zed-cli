#!/usr/bin/env bash
# Exercise the exact native sparse resolver against a mixed-target Cargo.lock.
set -euo pipefail
zed=$(realpath "${1:-target/debug/zed}")
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"
mkdir src
mkdir -m 700 cache
export ZED_NATIVE_CACHE="$work/cache" ZED_CARGO_RESOLVER=native
cat > Cargo.toml <<'TOML'
[package]
name = "consumer"
version = "1.0.0"
edition = "2021"

[dependencies]
syn = { version = "=2.0.117", default-features = false, features = ["parsing", "full"] }

[target.'cfg(windows)'.dependencies]
quote = "=1.0.40"
syn = { version = "=2.0.117", default-features = false, features = ["printing", "proc-macro"] }
TOML
cat > Cargo.lock <<'LOCK'
version = 4

[[package]]
name = "consumer"
version = "1.0.0"
dependencies = ["quote", "syn"]

[[package]]
name = "proc-macro2"
version = "1.0.101"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "89ae43fd86e4158d6db51ad8e2b80f313af9cc74f5c0e03ccb87de09998732de"
dependencies = ["unicode-ident"]

[[package]]
name = "quote"
version = "1.0.40"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "1885c039570dc00dcb4ff087a89e185fd56bae234ddc7f056a945bf36467248d"
dependencies = ["proc-macro2"]

[[package]]
name = "syn"
version = "2.0.117"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "e665b8803e7b1d2a727f4023456bbbbe74da67099c585258af0ad9c5013b9b99"
dependencies = ["proc-macro2", "quote", "unicode-ident"]

[[package]]
name = "unicode-ident"
version = "1.0.19"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "f63a545481291138910575129486daeaf8ac54aee4387fe7906919f7830c7d9d"
LOCK
cat > src/main.rs <<'RS'
fn main() {
    let n = syn::parse_str::<syn::LitInt>("42").unwrap().base10_parse::<u32>().unwrap();
    println!("{}", itoa::Buffer::new().format(n));
}
RS

cp Cargo.toml original
cp Cargo.lock pinned
reject() {
    sha256sum Cargo.toml Cargo.lock > expected
    if PATH="" "$zed" add rust:itoa@1.0.18 2>err; then
        echo 'unexpected native add success' >&2
        exit 1
    fi
    grep -F "$1" err || { cat err >&2; exit 1; }
    sha256sum -c expected
}
sed 's/=2.0.117", default-features = false, features = \["printing"/=2.0.116", default-features = false, features = ["printing"/' original > Cargo.toml
reject 'conflicting target versions'
sed 's/"quote", "syn"/"syn"/' pinned > Cargo.lock
cp original Cargo.toml
reject 'unsupported or stale lock'
cp pinned Cargo.lock
PATH="" "$zed" add rust:itoa@1.0.18
python3 - <<'PY'
from pathlib import Path
import tomllib

def read(name):
    return tomllib.loads(Path(name).read_text())

expected = read('original')
expected['dependencies']['itoa'] = '=1.0.18'
assert read('Cargo.toml') == expected
before = read('pinned')['package']
after = read('Cargo.lock')['package']
assert after[0]['dependencies'] == ['itoa', 'quote', 'syn']
assert all(pin in after for pin in before[1:])
PY
sha256sum Cargo.toml Cargo.lock > expected
PATH="" "$zed" install --ecosystem rust --frozen
test -s zed-vendor/quote-1.0.40/.cargo-checksum.json
export ZED_CRATE_OFFLINE=1 CARGO_NET_OFFLINE=true CARGO_HOME="$work/offline"
"$zed" install --ecosystem rust --install-bin consumer --frozen
test "$(zed-rust-bin/consumer)" = 42
mkdir .cargo
printf '%s\n' '[source.crates-io]' 'replace-with="zed"' '[source.zed]' 'directory="zed-vendor"' >.cargo/config.toml
cargo tree --offline --locked --target x86_64-unknown-linux-gnu > linux-tree
cargo tree --offline --locked --target x86_64-pc-windows-msvc > windows-tree
grep -F 'syn v2.0.117' linux-tree
if grep -F 'quote v1.0.40' linux-tree; then exit 1; fi
grep -F 'quote v1.0.40' windows-tree
test "$(cargo run --offline --locked --quiet)" = 42
sha256sum -c expected
echo 'PASS native target graph, frozen binary and offline Cargo consumer returned 42'
