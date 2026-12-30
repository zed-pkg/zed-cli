#!/usr/bin/env bash
set -euo pipefail
zed="$(realpath target/debug/zed)"
npm_lock="$(realpath target/debug/zed-npm-ci)"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp"/{node,rust,go,mixed}
reject() {
  local expected=$1
  shift
  if "$zed" install "$@" >out 2>err; then echo "unexpected success: $*"; exit 1; fi
  grep -F "$expected" err || { cat err; exit 1; }
}
cd "$tmp/mixed"
touch package.json Cargo.toml
reject 'mixed native project' --ecosystem auto
reject 'explicit ecosystem' --ecosystem auto --install-bin demo
reject 'missing required Cargo.lock' --ecosystem rust
touch "$tmp/.zpkg.toml"
reject 'ambiguous project' --ecosystem auto
rm "$tmp/.zpkg.toml"
ln -s package.json Cargo.lock
reject 'expected regular file' --ecosystem rust
test ! -e .zpkg.toml && test ! -e .zed
cd "$tmp/node"
echo '{"name":"demo","version":"1.0.0","dependencies":{"ms":"2.1.3"}}' > package.json
"$npm_lock" --lock
sha256sum package*.json > before
ZED_NPM_OFFLINE=1 PATH="" "$zed" install --ecosystem auto --frozen
node -e 'require("node:assert/strict").equal(require("ms")("42s"),42000)'
sha256sum -c before
cd "$tmp/rust"
cat > Cargo.lock <<'LOCK'
version = 4

[[package]]
name = "consumer"
version = "0.1.0"
dependencies = [
 "itoa",
]

[[package]]
name = "itoa"
version = "1.0.18"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "8f42a60cbdf9a97f5d2305f08a87dc4e09308d1276d28c869c684d7777685682"
LOCK
printf '%s\n' '[package]' 'name="consumer"' 'version="0.1.0"' 'edition="2021"' '[dependencies]' 'itoa="=1.0.18"' > Cargo.toml
mkdir src
echo 'fn main(){println!("{}", itoa::Buffer::new().format(42));}' > src/main.rs
sha256sum Cargo.toml Cargo.lock > before
PATH="" "$zed" install --ecosystem auto
test -f zed-vendor/itoa-1.0.18/.cargo-checksum.json
"$zed" install --ecosystem rust --install-bin consumer
test "$(zed-rust-bin/consumer)" = 42
sha256sum -c before
cd "$tmp/go"
cat > go.mod <<'MOD'
module example.com/zed/demo

go 1.21

require (
    github.com/joho/godotenv v1.5.1
)
MOD
# Independently pinned from cli/cli@960767c64680acbbe65c36e9c5bc742ef035048f go.sum.
cat > go.sum <<'SUM'
github.com/joho/godotenv v1.5.1 h1:7eLL/+HRGLY0ldzfGMeQkb7vMd0as4CfYvUVzLqw0N0=
github.com/joho/godotenv v1.5.1/go.mod h1:f4LDr5Voq0i2e/R5DDNOoa2zzDfwtkZa6DnEwAbqwq4=
SUM
sha256sum go.mod go.sum > before
cmd=github.com/joho/godotenv/cmd/godotenv
echo 'raise RuntimeError("workspace import")' > argparse.py
"$zed" install --ecosystem auto
HTTPS_PROXY=http://127.0.0.1:1 "$zed" install --ecosystem go --go-offline --install-bin "$cmd"
echo 'ZED_GO_VALUE=42' >fixture.env
test "$(zed-go-bin/godotenv -f fixture.env printenv ZED_GO_VALUE)" = 42
sha256sum -c before
echo 'PASS unified locked installs and explicit builds'
