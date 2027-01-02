#!/usr/bin/env bash
set -euo pipefail
zed="$(realpath target/debug/zed)"
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
mkdir "$root"/{node,rust,go}
export ZED_NATIVE_CACHE="$root/cache"
mkdir -m 700 "$ZED_NATIVE_CACHE"
cd "$root/node"
echo '{"name":"app","version":"1.0.0"}' > package.json
cp package.json before
if "$zed" add npm:ms@latest 2>err; then exit 1; fi
cmp before package.json
test ! -e package-lock.json
PATH="" "$zed" add npm:ms@2.1.3
cp package-lock.json first
cp package-lock.json clean
node -e 'const l=require("./package-lock.json");l.packages["node_modules/ms"].integrity="invalid";require("fs").writeFileSync("package-lock.json",JSON.stringify(l))'
sha256sum package*.json > before
if "$zed" add npm:debug@2.6.9 2>err; then exit 1; fi
grep 'refusing to change existing npm pins' err
sha256sum -c before
mv clean package-lock.json
PATH="" "$zed" add npm:debug@2.6.9
node -e 'const a=require("node:assert/strict"); const lock=require("./package-lock.json"); a.deepEqual(lock.packages["node_modules/ms"],JSON.parse(require("fs").readFileSync("first")).packages["node_modules/ms"])'
sha256sum package*.json > before
if PATH="" "$zed" add npm:redux-thunk@3.1.0 2>err; then exit 1; fi
grep 'requires an explicit root dependency' err
sha256sum -c before
cp package-lock.json prior
PATH="" ZED_NPM_AUTO_PEERS=1 "$zed" add npm:redux-thunk@3.1.0
node <<'JS'
const assert = require('node:assert/strict')
const lock = require('./package-lock.json').packages
const deps = require('./package.json').dependencies
assert.match(deps.redux, /^5\.\d+\.\d+$/)
assert.equal(lock['node_modules/redux'].version, deps.redux)
assert.deepEqual(lock[''].dependencies, deps)
for (const [key, entry] of Object.entries(JSON.parse(require('fs').readFileSync('prior')).packages)) {
  if (key) assert.deepEqual(lock[key], entry)
}
JS
sha256sum package*.json > before
ZED_NPM_OFFLINE=1 "$zed" install --ecosystem auto
node -e 'require("node:assert/strict").equal(require("ms")("42s"),42000)'
sha256sum -c before
node <<'JS'
const {createStore, applyMiddleware} = require('redux')
const {thunk} = require('redux-thunk')
const store = createStore((s=0, a) => a.type === 'answer' ? 42 : s, applyMiddleware(thunk))
store.dispatch(dispatch => dispatch({type:'answer'}))
require('node:assert/strict').equal(store.getState(),42)
JS
echo 'PASS npm add and offline peer dispatch'
mkdir "$root/conflict"
cd "$root/conflict"
echo '{"devDependencies":{"redux":"4.2.1"}}' > package.json
cp package.json before
if PATH="" ZED_NPM_AUTO_PEERS=1 "$zed" add npm:redux-thunk@3.1.0 2>err; then exit 1; fi
grep 'incompatible peer redux' err || { cat err >&2; exit 1; }
cmp package.json before
test ! -e package-lock.json
cd "$root/rust"
printf '%s\n' '[package]' 'name="demo"' 'version="0.1.0"' 'edition="2021"' > Cargo.toml
mkdir src
echo 'fn main(){println!("{}",itoa::Buffer::new().format(42));}' > src/main.rs
export ZED_CARGO_RESOLVER=native
PATH="" "$zed" add rust:itoa@1.0.18
grep '8f42a60cbdf9a97f5d2305f08a87dc4e09308d1276d28c869c684d7777685682' Cargo.lock
PATH="" "$zed" add rust:ryu@1.0.20
grep '8f42a60cbdf9a97f5d2305f08a87dc4e09308d1276d28c869c684d7777685682' Cargo.lock
PATH="" "$zed" add rust:rand_xorshift@0.3.0
PATH="" "$zed" add rust:rand_pcg@0.3.1
python3 - <<'PY'
import tomllib
with open('Cargo.lock','rb') as f:
    nodes = tomllib.load(f)['package']
shared = [p for p in nodes if p['name'] == 'rand_core']
assert len(shared) == 1 and shared[0]['version'].startswith('0.6.')
for p in ('rand_pcg', 'rand_xorshift'):
    assert next(n for n in nodes if n['name'] == p)['dependencies'] == ['rand_core']
assert 'rand_core' not in next(n for n in nodes if n['name'] == 'demo')['dependencies']
PY
echo 'fn main(){assert!(std::mem::size_of::<rand_pcg::Pcg32>()>0); assert!(std::mem::size_of::<rand_xorshift::XorShiftRng>()>0); println!("{}",itoa::Buffer::new().format(42));}' > src/main.rs
sha256sum Cargo.toml Cargo.lock > before
if PATH="" "$zed" add rust:rand_core@0.6.3 2>err; then exit 1; fi
grep 'incompatible Rust requirements' err
sha256sum -c before
if "$zed" add rust:itoa@1.0.17 2>err; then exit 1; fi
grep 'already declared' err
if PATH="" ZED_CRATE_OFFLINE=1 "$zed" add rust:other@1.0.0 2>err; then exit 1; fi
grep 'needs index access' err
sha256sum -c before
cp Cargo.lock single
PATH="" "$zed" add rust:rand_core@0.5.1
python3 - <<'PY'
import tomllib
def packages(path):
    with open(path,'rb') as f:
        return tomllib.load(f)['package']
prior = next(p for p in packages('single') if p['name']=='rand_core')
nodes = packages('Cargo.lock')
assert [p['version'] for p in nodes if p['name']=='rand_core'] == ['0.5.1',prior['version']]
assert prior in nodes
assert 'rand_core 0.5.1' in next(p for p in nodes if p['name']=='demo')['dependencies']
for parent in ('rand_pcg','rand_xorshift'):
    assert next(p for p in nodes if p['name']==parent)['dependencies']==['rand_core '+prior['version']]
PY
cp Cargo.lock dual
sed -i 's/rand_core 0.5.1/rand_core 0.6.4/g' Cargo.lock
sha256sum Cargo.toml Cargo.lock > before
if PATH="" "$zed" add rust:quote@1.0.40 2>err; then exit 1; fi
grep 'unsupported or stale lock' err
sha256sum -c before
mv dual Cargo.lock
PATH="" "$zed" add rust:quote@1.0.40
grep -F 'name = "proc-macro2"' Cargo.lock
grep -F 'name = "unicode-ident"' Cargo.lock
sed -i 's/fn main(){/fn main(){assert!(std::mem::size_of::<rand_core::Error>()>0);assert_eq!(quote::quote!(answer).to_string(),"answer");/' src/main.rs
sha256sum Cargo.toml Cargo.lock > before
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

# Replay all three from a clean workspace with no local install state.
mkdir "$root/replay"
cd "$root/replay"
cp "$root/node/"package*.json "$root/rust/"Cargo.* "$root/go/"go.* .
export HTTPS_PROXY=http://127.0.0.1:1
ZED_NPM_OFFLINE=1 "$zed" install --ecosystem npm
node -e 'require("node:assert/strict").equal(require("ms")("42s"),42000)'
ZED_CRATE_OFFLINE=1 "$zed" install --ecosystem rust
test -f zed-vendor/itoa-1.0.18/.cargo-checksum.json
test -f zed-vendor/rand_core-0.5.1/.cargo-checksum.json
test -f zed-vendor/rand_core-0.6.*/.cargo-checksum.json
"$zed" install --ecosystem go --go-offline
for kind in npm cargo go; do
  test -d "$ZED_NATIVE_CACHE/$kind"
done
echo 'PASS shared offline replay in mixed workspace'
