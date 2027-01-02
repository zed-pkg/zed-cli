#!/usr/bin/env bash
set -euo pipefail
zed=$(realpath target/debug/zed)
lock=$(realpath target/debug/zed-npm-ci)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cd "$tmp"
mkdir -p packages/{app,lib}
printf '%s\n' '{"name":"demo","private":true,"workspaces":["packages/app","packages/lib"]}' >package.json
echo '{"name":"app","version":"1.0.0","dependencies":{"@org/lib":"^1.0.0"}}' >packages/app/package.json
echo '{"name":"@org/lib","version":"1.0.0"}' >packages/lib/package.json
echo 'module.exports = require("@org/lib")' >packages/app/index.js
echo 'module.exports = 42' >packages/lib/index.js
npm install --package-lock-only --offline --no-audit --ignore-scripts
ZED_NPM_OFFLINE=1 "$zed" install --ecosystem npm
node -e 'require("node:assert/strict").equal(require("app"),42)'
rm -rf node_modules package-lock.json
echo 'PASS Zed consumed npm workspace lock'
app() {
    printf '{"name":"app","version":"1.0.0","dependencies":{"@org/lib":"^1.0.0","ms":"%s"}}\n' "$1" >packages/app/package.json
}
app '1.0.0'
echo '{"name":"@org/lib","version":"1.0.0","dependencies":{"ms":"~2.1.0"}}' >packages/lib/package.json
echo 'module.exports = require("ms")' >packages/lib/index.js
PATH="" "$lock" --lock
ZED_NPM_OFFLINE=1 "$zed" install --ecosystem npm
node <<'JS'
const {createRequire} = require('module')
const version = member => createRequire(process.cwd()+`/packages/${member}/`)('ms/package.json').version
require('node:assert/strict').deepEqual([version('app'), version('lib')], ['1.0.0', '2.1.3'])
JS
npm ci --ignore-scripts --no-audit --no-fund
rm -rf node_modules packages/*/node_modules package-lock.json
echo 'PASS members with different versions of a package'
app '^2.0.0'
PATH="" "$lock" --lock
cp package-lock.json clean
reject() {
    if ZED_NPM_OFFLINE=1 "$zed" install --ecosystem npm 2>err; then exit 1; fi
    grep -F "$1" err || { cat err >&2; exit 1; }
    test ! -e node_modules
}
node -e 'const l=require("./package-lock.json");l.packages["node_modules/app"].resolved="../outside";require("fs").writeFileSync("package-lock.json",JSON.stringify(l))'
reject 'does not match packages/app/package.json'
cp clean package-lock.json
app '^2.1.0'
reject 'does not match packages/app/package.json'
app '^2.0.0'
mv packages/lib original
ln -s ../original packages/lib
reject 'must be a real folder'
unlink packages/lib
mv original packages/lib
mkdir -p packages/app/node_modules/ms
reject 'was not made by zed or npm'
rm -r packages/app/node_modules
check() {
    node <<'JS'
const assert = require('node:assert/strict')
const lock = require('./package-lock.json')
const slots = Object.keys(lock.packages).filter(x=>x.endsWith('/ms')).sort()
const nested = 'node_modules/debug/node_modules/ms'
if (lock.packages['node_modules/debug']) {
  assert.deepEqual(slots, [nested,'node_modules/ms'])
  assert.equal(lock.packages[nested].version, '2.0.0')
  assert.equal(lock.packages[nested].dev, true)
  assert.equal(require('./'+nested+'/package.json').version, '2.0.0')
  assert.equal(require('ms/package.json').version, '2.1.3')
} else {
  assert.deepEqual(slots, ['node_modules/ms'])
}
assert.equal(require('app'), require('ms'))
assert.equal(require('app')('42s'),42000)
JS
}
sha256sum package*.json packages/*/package.json >before
ZED_NPM_OFFLINE=1 HTTPS_PROXY=http://127.0.0.1:1 "$zed" install --ecosystem npm
check
sha256sum -c before
rm -rf node_modules
npm ci --ignore-scripts --no-audit --no-fund
check
sha256sum -c before
echo 'PASS shared dependency, offline install and npm ci interoperability'

rm -rf node_modules package-lock.json
echo '{"name":"demo","private":true,"workspaces":["packages/*"],"devDependencies":{"ms":"2.1.3"}}' >package.json
echo '{"name":"@org/lib","version":"1.0.0","dependencies":{"ms":"~2.1.0"},"devDependencies":{"debug":"2.6.9"}}' >packages/lib/package.json
PATH="" "$lock" --lock
node <<'JS'
const p = require('./package-lock.json').packages
const a = require('node:assert/strict')
a.equal(p['node_modules/debug'].dev, true)
a.equal(p['node_modules/ms'].dev, undefined)
a.equal(p['node_modules/ms'].version,'2.1.3')
JS
mkdir packages/third
echo '{"name":"third","version":"1.0.0"}' >packages/third/package.json
reject 'does not match packages/third/package.json'
rm -r packages/third
sha256sum package*.json packages/*/package.json >before
ZED_NPM_OFFLINE=1 "$zed" install --ecosystem npm
check
node -e 'require("node:assert/strict").equal(typeof require("debug"), "function")'
sha256sum -c before
rm -rf node_modules
npm ci --ignore-scripts --no-audit --no-fund
check
sha256sum -c before
echo 'PASS workspace glob, dev-only and shared runtime dependencies'
