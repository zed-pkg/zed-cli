#!/usr/bin/env bash
set -euo pipefail
tool="$(realpath "$(dirname "$0")/zed-go.py")"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
cd "$tmp"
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
expect_error() {
  local reason="$1"
  shift
  if python3 "$tool" "$@" >out 2>err; then exit 1; fi
  grep -F "$reason" err
  test ! -e zed-go-bin/godotenv
}
expect_error 'missing or invalid cache' --offline
expect_error 'unpinned command' --install example.org/unpinned
cp go.mod mod.bak
echo 'replace github.com/joho/godotenv => ./local' >>go.mod
expect_error 'unsupported go.mod directive'
mv mod.bak go.mod
# Acquisition must not invoke Go.
python="$(command -v python3)"
PATH="" "$python" "$tool"
# Offline build with ambient proxy and Go settings poisoned.
export HTTPS_PROXY=http://127.0.0.1:1 GOPROXY=off GOFLAGS=-bogus
python3 "$tool" --offline --install "$cmd"
echo 'ZED_GO_VALUE=42' >fixture.env
test "$(zed-go-bin/godotenv -f fixture.env printenv ZED_GO_VALUE)" = 42
echo 'PASS pinned executable returned 42'
mv zed-go-bin/godotenv verified
cp go.sum sum.bak
sed -i 's/h1:7eLL/h1:8eLL/' go.sum
expect_error 'module checksum mismatch' --offline --install "$cmd"
sed -i 's/h1:f4LD/h1:f5LD/' go.sum
expect_error 'go.mod checksum mismatch' --offline
mv sum.bak go.sum
for entry in .zed-go-cache/*; do
  if [[ "$(head -c 2 "$entry")" == PK ]]; then
    printf 'tamper' >"$entry"
  fi
done
expect_error 'not a zip file' --offline --install "$cmd"
sha256sum -c before
echo 'PASS tamper rejection and frozen inputs'
