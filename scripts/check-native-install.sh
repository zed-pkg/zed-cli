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
ZED_PKG_INSTALL_BIN=demo reject 'builds require explicit' --ecosystem rust
ZED_PKG_INSTALL_ECOSYSTEM=rust reject 'builds require explicit' --install-bin demo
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
mkdir -p "$tmp/plain/packages/tool"
cd "$tmp/plain"
echo '{"name":"plain","private":true,"scripts":{"postinstall":"touch unexpected-script"},"workspaces":["packages/*"],"dependencies":{"express":"^4.19.0","react-dom":"^18.0.0","yocto-queue":"1.1.1"},"devDependencies":{"typescript":"~5.6.0"}}' > package.json
echo '{"name":"tool","version":"1.0.0","bin":"cli.js","dependencies":{"semver":"^6.0.0"}}' > packages/tool/package.json
printf '#!/usr/bin/env node\nconsole.log(require("semver").major("42.0.0"))\n' > packages/tool/cli.js
node_bin=$(command -v node)
check_node_consumers() {
  PATH="" "$node_bin" --input-type=commonjs -e 'require("node:assert/strict").equal(typeof require("express")(), "function")'
  PATH="" "$node_bin" --input-type=module <<'JS'
import Queue from "yocto-queue";
import assert from "node:assert/strict";
const queue = new Queue();
queue.enqueue(42);
assert.equal(queue.dequeue(),42);
JS
  test ! -e unexpected-script
}
ZED_PKG_REGISTRY=https://example.invalid ZED_NPM_OFFLINE=1 reject 'native commands require public sources' --frozen
test ! -e package-lock.json && test ! -e node_modules
reject 'needs a package-lock.json' --frozen
PATH="" "$zed" install
test ! -e .zpkg.toml
check_node_consumers
sha256sum package*.json > before
node -e 'require("react-dom/server"); require("node:assert/strict").equal(typeof require("express")(), "function")'
test "$(node_modules/.bin/tsc --version | cut -d. -f1)" = 'Version 5'
test "$(node_modules/.bin/tool)" = 42
rm -r node_modules
ZED_NPM_OFFLINE=1 PATH="" "$zed" install --frozen
check_node_consumers
test "$(node_modules/.bin/tool)" = 42
sha256sum -c before
npm ls --all --json > zed-tree.json
npm ci --ignore-scripts --no-audit --no-fund
check_node_consumers
npm ls --all --json > npm-tree.json
sha256sum package.json package-lock.json
node <<'JS'
const assert = require("node:assert/strict");
// Compare every name, version and edge. The installers may record different
// local paths and download metadata for the same graph.
function graph(item) {
  assert.equal(item.invalid, undefined);
  assert.equal(item.extraneous, undefined);
  return [item.version, Object.fromEntries(Object.entries(item.dependencies || {})
    .map(([name, child]) => [name, graph(child)]))];
}
const tree = require("./zed-tree.json");
assert.ok(tree.dependencies.express && tree.dependencies["yocto-queue"]);
assert.deepEqual(graph(tree), graph(require("./npm-tree.json")));
JS
test "$(node_modules/.bin/tool)" = 42
sha256sum -c before
rm -rf node_modules
mkdir -p node_modules/.pnpm/other
touch node_modules/.modules.yaml
reject 'was not made by zed or npm'
test -d node_modules/.pnpm/other
rm -r node_modules package-lock.json
touch yarn.lock
reject 'zed cannot read yarn.lock yet'
test ! -e package-lock.json
echo 'PASS plain install of an npm project, CJS and ESM without npm, and npm ci graph parity'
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
test "$("$zed" exec consumer)" = 42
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
test "$("$zed" exec --ecosystem go godotenv -f fixture.env printenv ZED_GO_VALUE)" = 42
sha256sum -c before
echo 'PASS unified locked installs and explicit builds'
# Verify literal argument forwarding, exit status, ambiguity and no PATH fallback.
mkdir "$tmp/exec"
cd "$tmp/exec"
mkdir zed-go-bin zed-rust-bin
cat > zed-go-bin/tool <<'TOOL'
#!/bin/sh
test -z "${ZED_PKG_TOKEN-}" || exit 2
test -z "${ZED_PKG_SUPABASE_KEY-}" || exit 3
test "$#" = 2 && test "$1" = '--value' && test "$2" = '$(touch unexpected)' || exit 4
exit 37
TOOL
chmod 755 zed-go-bin/tool
status=0
ZED_PKG_TOKEN=dummy ZED_PKG_SUPABASE_KEY=dummy "$zed" exec tool --value '$(touch unexpected)' || status=$?
test "$status" = 37
test ! -e unexpected
cp zed-go-bin/tool zed-rust-bin/tool
deny() {
  local reason=$1
  shift
  if "$zed" exec "$@" >out 2>err; then exit 1; fi
  grep -F "$reason" err || { cat err; exit 1; }
}
deny 'duplicate command' tool
deny 'invalid executable name' ../tool
deny 'command not installed' true
ln -s /bin/true zed-go-bin/linked
deny 'expected regular executable' linked
mv zed-go-bin hidden
ln -s hidden zed-go-bin
deny 'invalid executable directory' tool
echo 'PASS command selection and refusal checks'
