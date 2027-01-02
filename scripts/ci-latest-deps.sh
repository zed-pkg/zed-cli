#!/usr/bin/env bash
# Run the full hook on the public registry first. On a missing package only,
# resolve against the latest public source manifests in a disposable registry.
set -euo pipefail
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export ZED_PKG_HOME="$tmp/home"
if bash .githooks/pre-push --ci 2>&1 | tee "$tmp/public.log"; then
  exit 0
fi
grep -qx 'error: registry error 404: http_404' "$tmp/public.log" || exit 1
echo '::warning::Registry graph incomplete (404). Checking current public source snapshots including frozen replay.'
cargo build --locked --example ci_source_registry
builder="$PWD/target/debug/examples/ci_source_registry"
mkdir "$tmp/registry"
export ZED_PKG_REGISTRY="file://$tmp/registry"
export ZED_PKG_HOME="$tmp/source-home"
export ZED_PKG_SOURCE_FALLBACK=false
export GIT_TERMINAL_PROMPT=0
unset GITHUB_TOKEN GH_TOKEN ZED_PKG_GITHUB_TOKEN ZED_PKG_TOKEN
# These are source snapshots, never tag releases. Keep every pack and upload
# in the fresh file registry, with no forge identity or network write.
for repo in ores-otel/ores-interfaces ores-otel/ores.otel.log \
            zed-pkg/zed-interfaces zed-pkg/zed-clients zed-pkg/zed-lib-core zed-pkg/zed-lock; do
  git clone --depth 1 "https://github.com/$repo.git" "$tmp/$repo"
  (
    cd "$tmp/$repo"
    printf '%s %s\n' "$repo" "$(git rev-parse HEAD)"
    test "$ZED_PKG_REGISTRY" = "file://$tmp/registry"
    CI_SOURCE_ROOT="$tmp" CI_SOURCE_COMMIT="$(git rev-parse HEAD)" "$builder"
  )
done
bash .githooks/pre-push --ci
