#!/usr/bin/env bash
set -euo pipefail
zed="$(realpath target/debug/zed)"
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
mkdir "$root"/{node,rust,go}
cd "$root/node"
echo '{"name":"app","version":"1.0.0"}' > package.json
cp package.json before
if "$zed" add npm:ms@latest 2>err; then exit 1; fi
cmp before package.json
test ! -e package-lock.json
PATH="" "$zed" add npm:ms@2.1.3
sha256sum package*.json > before
if "$zed" add npm:debug@2.6.9 2>err; then exit 1; fi
grep 'existing npm lock' err
ZED_NPM_OFFLINE=1 "$zed" install --ecosystem auto
node -e 'require("node:assert/strict").equal(require("ms")("42s"),42000)'
sha256sum -c before
echo 'PASS npm add'
cd "$root/rust"
printf '%s\n' '[package]' 'name="demo"' 'version="0.1.0"' 'edition="2021"' > Cargo.toml
mkdir src
echo 'fn main(){println!("{}",itoa::Buffer::new().format(42));}' > src/main.rs
"$zed" add rust:itoa@1.0.18
sha256sum Cargo.toml Cargo.lock > before
if "$zed" add rust:itoa@1.0.17 2>err; then exit 1; fi
grep 'already declared' err
"$zed" build rust:demo
test "$("$zed" exec demo)" = 42
sha256sum -c before
echo 'PASS rust add and build'
cd "$root/go"
printf 'module example.com/demo\n\ngo 1.21\n' > go.mod
"$zed" add go:github.com/joho/godotenv@v1.5.1
sha256sum go.mod go.sum > before
if "$zed" add go:github.com/joho/godotenv@v1.5.0 2>err; then exit 1; fi
grep 'already declared' err
"$zed" build go:github.com/joho/godotenv/cmd/godotenv
echo 'ANSWER=42' > demo.env
test "$("$zed" exec godotenv -f demo.env printenv ANSWER)" = 42
sha256sum -c before
echo 'PASS go add and build'
