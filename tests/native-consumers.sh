#!/usr/bin/env bash
# Each consumer has its own file registry and installs a tagged local library.
# Usage: ZED_BIN=/path/to/zed bash tests/native-consumers.sh npm
set -euo pipefail
: "${ZED_BIN:?absolute path to zed required}"
[[ $ZED_BIN = /* && -x $ZED_BIN ]]
lane=${1:?choose cargo, maven, pip, npm, pnpm, elixir or gleam}
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
mkdir -p "$root"/{home,author,consumer,registry}
export HOME="$root/home" ZED_PKG_HOME="$root/first" ZED_PKG_REGISTRY="file://$root/registry"
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null GIT_TERMINAL_PROMPT=0
unset GH_TOKEN GITHUB_TOKEN ZED_PKG_GITHUB_TOKEN ZED_PKG_TOKEN ZED_PKG_SKIP_VCS_CHECKS ZED_PKG_ALLOW_DIRTY NODE_PATH NODE_OPTIONS CLASSPATH PYTHONPATH
export npm_config_audit=false npm_config_fund=false npm_config_update_notifier=false
cd "$root/author"
adapter=none
case "$lane" in
  npm|pnpm)
    adapter=node
    echo '{"name":"zed-probe","version":"1.0.0","main":"index.js"}' >package.json
    echo 'module.exports = () => 42;' >index.js ;;
  cargo)
    adapter=rust
    mkdir src
    printf '[package]\nname="zed_probe"\nversion="1.0.0"\nedition="2021"\n' > Cargo.toml
    echo 'pub fn value() -> u32 { 42 }' >src/lib.rs ;;
  pip)
    adapter=python
    echo 'def value(): return 42' >zed_probe.py
    printf '[build-system]\nrequires=["setuptools"]\nbuild-backend="setuptools.build_meta"\n[project]\nname="zed-probe"\nversion="1.0.0"\n[tool.setuptools]\npy-modules=["zed_probe"]\n' >pyproject.toml ;;
  maven)
    adapter=java
    echo 'package probe; public class Answer { public static int value(){return 42;} }' >Answer.java
    javac -d "$root/classes" Answer.java
    jar cf library.jar -C "$root/classes" .
    rm Answer.java ;;
  elixir)
    mkdir lib
    echo 'defmodule ZedProbe do
  def value, do: 42
end' >lib/zed_probe.ex
    echo 'defmodule ZedProbe.MixProject do
  use Mix.Project
  def project, do: [app: :zed_probe, version: "1.0.0"]
end' >mix.exs ;;
  gleam)
    mkdir src
    printf 'name = "zed_probe"\nversion = "1.0.0"\n' >gleam.toml
    echo 'pub fn value() { 42 }' >src/zed_probe.gleam ;;
  *) exit 2 ;;
esac
cat >.zpkg.toml <<TOML
[package]
org = "zed-e2e"
name = "fixture"
version = "1.0.0"
description = "Offline dependency"
license = "MIT"
[package.repository]
vcs = "git"
url = "https://example.invalid/test/fixture"
[publish]
tag_format = "v{version}"
TOML
git init -q
git add .
git -c user.name=Fixture -c user.email=fixture@example.invalid commit -qm fixture
git tag v1.0.0
"$ZED_BIN" publish
cd "$root/consumer"
rm -rf -- "$root/author"
install_copy() {
  "$ZED_BIN" install --adapter "$adapter" --install-mode copy "$@"
}
install_copy zed-e2e/fixture@=1.0.0
slot=.zed/pkg/zed-e2e/fixture
test -s "$slot/.zpkg.toml"
cp .zpkg.lock "$root/lock"
rm -rf -- .zed node_modules
export ZED_PKG_HOME="$root/cold"
install_copy --frozen
cmp .zpkg.lock "$root/lock"
test -s "$slot/.zpkg.toml"
develop() {
  "$ZED_BIN" develop --shell /bin/sh --python-venv never --no-install -c "$1"
}
case "$lane" in
  npm|pnpm)
    # Require via NODE_PATH outside the project before installing local npm links.
    echo 'const assert = require("node:assert/strict");
assert.equal(require("zed-e2e/fixture")(), 42);
assert.equal(require("node:path").delimiter + process.env.NODE_PATH.split(require("node:path").delimiter).at(-1), require("node:path").delimiter + process.env.EXTRA);' > "$root/check.cjs"
    export EXTRA="$root/extra" NODE_PATH="$root/extra" PROBE="$root/check.cjs"
    develop 'node "$PROBE"'
    echo '{"name":"consumer","private":true,"scripts":{"test":"node test.cjs"},"dependencies":{"zed-probe":"file:./.zed/pkg/zed-e2e/fixture"}}' > package.json
    echo 'require("node:assert/strict").equal(require("zed-probe")(), 42)' >test.cjs
    "$lane" install --offline --ignore-scripts
    "$lane" test ;;
  cargo)
    mkdir src
    printf '[package]\nname="consumer"\nversion="1.0.0"\nedition="2021"\n[dependencies]\nzed_probe = { path = "%s" }\n' "$slot" >Cargo.toml
    echo 'fn main(){assert_eq!(zed_probe::value(),42);}' >src/main.rs
    cargo run --offline --quiet ;;
  pip)
    python3 -m pip install --disable-pip-version-check --no-build-isolation --no-index --no-deps --target "$root/site" "$slot"
    PYTHONPATH="$root/site" python3 -s -c 'import zed_probe; assert zed_probe.value()==42'
    develop "python3 -s -c 'import zed_probe; assert zed_probe.value()==42'" ;;
  maven)
    export EXTRA="$root/classes-extra" CLASSPATH="$root/classes-extra"
    mkdir "$EXTRA"
    echo 'class Main { public static void main(String[] args){if(probe.Answer.value()!=42)throw new AssertionError();} }' > Main.java
    develop 'javac -d "$EXTRA" Main.java && java Main'
    mkdir -p src/main/java
    mv Main.java src/main/java/
    cat >pom.xml <<'XML'
<project xmlns="http://maven.apache.org/POM/4.0.0">
  <modelVersion>4.0.0</modelVersion>
  <groupId>example</groupId><artifactId>consumer</artifactId><version>1.0.0</version>
  <properties><maven.compiler.release>17</maven.compiler.release></properties>
  <dependencies><dependency><groupId>example</groupId><artifactId>probe</artifactId><version>1.0.0</version></dependency></dependencies>
</project>
XML
    mvn -B -q -Dmaven.repo.local="$root/m2" org.apache.maven.plugins:maven-install-plugin:3.1.3:install-file -Dfile="$slot/library.jar" -DgroupId=example -DartifactId=probe -Dversion=1.0.0 -Dpackaging=jar
    mvn -B -q -Dmaven.repo.local="$root/m2" org.apache.maven.plugins:maven-compiler-plugin:3.14.1:compile
    java -cp "target/classes:$root/m2/example/probe/1.0.0/probe-1.0.0.jar" Main ;;
  elixir)
    echo 'defmodule Consumer.MixProject do
  use Mix.Project
  def project, do: [app: :consumer, version: "1.0.0", deps: [{:zed_probe, path: ".zed/pkg/zed-e2e/fixture"}]]
end' >mix.exs
    mix deps.get
    mix run -e '42 = ZedProbe.value()' ;;
  gleam)
    mkdir src
    printf 'name = "consumer"\nversion = "1.0.0"\n[dependencies]\nzed_probe = { path = "%s" }\n' "$slot" >gleam.toml
    echo 'import zed_probe
pub fn main() {
  let assert 42 = zed_probe.value()
  Nil
}' >src/consumer.gleam
    gleam deps download
    gleam run ;;
esac
cmp .zpkg.lock "$root/lock"
echo "PASS $lane installed and ran"
