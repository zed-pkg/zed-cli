#!/usr/bin/env bash
set -euo pipefail
zed=$(realpath "${1:-target/debug/zed}")
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
cd "$root"
export HOME="$root/home"
mkdir -p "$HOME"
cat >package.json <<'JSON'
{"name":"override-fixture","version":"1.0.0","dependencies":{"debug":"2.6.9"},"overrides":{"ms":"2.1.3"}}
JSON

verify() {
  node <<'JS'
const assert = require('node:assert/strict')
const dep = require('node:module').createRequire(require.resolve('debug'))
const lock = require('./package-lock.json').packages
assert.equal(lock['node_modules/debug'].dependencies.ms, '2.0.0')
assert.equal(dep('ms/package.json').version, '2.1.3')
assert.equal(dep('ms')('42s'), 42000)
JS
}

# Zed writes an npm lock preserving debug's declared ms version.
PATH="" "$zed" install
verify
sha256sum package*.json >before
rm -rf node_modules
ZED_NPM_OFFLINE=1 PATH="" "$zed" install --frozen
verify
npm ci --ignore-scripts --no-audit --no-fund
verify
sha256sum -c before

# npm's own lock must replay using only the previously cached archives.
rm -rf node_modules package-lock.json
npm install --package-lock-only --ignore-scripts --no-audit --no-fund
sha256sum package*.json >before
ZED_NPM_OFFLINE=1 PATH="" "$zed" install --frozen
verify
sha256sum -c before
echo 'PASS root override, frozen replay and npm lock interoperability'

# A new policy must never silently accept a stale lock or replace the old tree.
sed -i 's/2\.1\.3/2.0.0/' package.json
touch node_modules/preserve
sha256sum package*.json >before
if ZED_NPM_OFFLINE=1 PATH="" "$zed" install --frozen 2>err; then exit 1; fi
grep 'the lock has ms 2.1.3' err
test -f node_modules/preserve
verify
sha256sum -c before
echo 'PASS stale override rejected before installation'
