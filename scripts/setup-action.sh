#!/usr/bin/env bash
# Used by action.yml: install a released zed on a GitHub Actions runner.
set -euo pipefail

fail() {
  echo "::error::$*" >&2
  exit 1
}

releases="https://github.com/zed-pkg/zed-cli/releases"
fetch=(curl --proto '=https' --proto-redir '=https' --tlsv1.2 -fsSL --retry 3)

case "$RUNNER_OS/$RUNNER_ARCH" in
  Linux/X64) archive=zed-x86_64-unknown-linux-musl.tar.gz ;;
  Linux/ARM64) archive=zed-aarch64-unknown-linux-musl.tar.gz ;;
  macOS/X64) archive=zed-x86_64-apple-darwin.tar.gz ;;
  macOS/ARM64) archive=zed-aarch64-apple-darwin.tar.gz ;;
  Windows/X64) archive=zed-x86_64-pc-windows-msvc.zip ;;
  *) fail "zed has no release for $RUNNER_OS on $RUNNER_ARCH" ;;
esac

tag="$ZED_SETUP_VERSION"
if [[ -z "$tag" ]]; then
  # The page redirects to the newest tag, which needs no API token.
  latest="$("${fetch[@]}" -I -o /dev/null -w '%{url_effective}' "$releases/latest")"
  tag="${latest##*/}"
fi
[[ "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] ||
  fail "$(printf '%q' "$tag") is not a release tag such as v0.3.0"

temp="${RUNNER_TEMP//\\//}"
work="$(mktemp -d "$temp/zed-setup.XXXXXX")"
cd "$work"
"${fetch[@]}" -o "$archive" "$releases/download/$tag/$archive"
"${fetch[@]}" -o "$archive.sha256" "$releases/download/$tag/$archive.sha256"

read -r expected _ <"$archive.sha256"
if command -v sha256sum >/dev/null 2>&1; then
  actual="$(sha256sum <"$archive")"
else
  actual="$(shasum -a 256 <"$archive")"
fi
actual="${actual%% *}"
[[ "$expected" =~ ^[0-9a-f]{64}$ && "$actual" == "$expected" ]] ||
  fail "$archive does not match its published SHA-256"

mkdir bin
if [[ "$archive" == *.zip ]]; then
  # The runner's bash has no unzip.
  7z e -y -obin "$archive" zed.exe >/dev/null
  folder="$(cygpath -w "$work/bin")"
else
  tar -xzf "$archive" -C bin zed
  folder="$work/bin"
fi
"$work/bin/zed" --version

echo "$folder" >>"$GITHUB_PATH"
echo "version=$tag" >>"$GITHUB_OUTPUT"
