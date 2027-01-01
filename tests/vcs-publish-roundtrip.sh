#!/usr/bin/env bash
# Publication through the actual CLI, isolated from any configured registry.
set -euo pipefail
: "${ZED_BIN:?absolute path to zed required}"
[[ $ZED_BIN = /* && -x $ZED_BIN ]]
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
export HOME="$root/home" ZED_PKG_HOME="$root/cache" ZED_PKG_REGISTRY="file://$root/registry"
export JJ_USER=Fixture JJ_EMAIL=fixture@example.invalid HGUSER='Fixture <fixture@example.invalid>' HGRCPATH=/dev/null
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null GIT_TERMINAL_PROMPT=0
unset GH_TOKEN GITHUB_TOKEN ZED_PKG_TOKEN ZED_PKG_GITHUB_TOKEN ZED_PKG_SKIP_VCS_CHECKS ZED_PKG_ALLOW_DIRTY
mkdir -p "$HOME" "$root/registry"
for vcs in git hg jj; do
  mkdir "$root/$vcs"
  cd "$root/$vcs"
  cat >.zpkg.toml <<TOML
[package]
org = "zed-e2e"
name = "fixture-$vcs"
version = "1.0.0"
description = "Offline release"
license = "MIT"
[package.repository]
vcs = "$vcs"
url = "https://example.invalid/test/$vcs"
[publish]
tag_format = "v{version}"
TOML
  echo original > lib.txt
  case "$vcs" in
    git)
      git init -q
      git config user.name Fixture
      git config user.email fixture@example.invalid
      git add . && git commit -qm fixture
      git tag -a v1.0.0 -m release
      expected=$(git rev-parse HEAD) ;;
    hg)
      hg init
      hg add .zpkg.toml lib.txt
      hg commit -m fixture
      expected=$(hg log -r . -T '{node}')
      hg tag v1.0.0
      hg update -q -r "$expected" ;;
    jj)
      jj git init --no-colocate .
      jj commit -m fixture
      jj tag set -r @- v1.0.0
      expected=$(jj log -r @- --no-graph -T commit_id)
      test ! -e .git ;;
  esac
  echo dirty >>lib.txt
  if "$ZED_BIN" publish --dry-run >"$root/refused" 2>&1; then exit 1; fi
  grep -Fq 'worktree has uncommitted changes' "$root/refused" || { cat "$root/refused"; exit 1; }
  echo original >lib.txt
  "$ZED_BIN" publish
  grep -rFq "$expected" "$root/registry/packages/zed-e2e/fixture-$vcs"
  mkdir "$root/app-$vcs"
  cd "$root/app-$vcs"
  "$ZED_BIN" install --adapter none --install-mode copy "zed-e2e/fixture-$vcs@=1.0.0"
  dep=".zed/pkg/zed-e2e/fixture-$vcs"
  grep -Fxq original "$dep/lib.txt"
  test -z "$(find "$dep" \( -name .git -o -name .hg -o -name .jj \) -print -quit)"
  echo "PASS $vcs"
done
