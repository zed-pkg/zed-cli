#!/usr/bin/env bash
set -euo pipefail
# Build it first: cargo build --locked --bin zed-go
tool="$(realpath "${ZED_GO:-target/debug/zed-go}")"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
cd "$tmp"
mkdir producer consumer
mkdir -m 700 shared
export ZED_NATIVE_CACHE="$tmp/shared"
cat >producer/go.mod <<'MOD'
module example.com/producer

go 1.21

require github.com/joho/godotenv v1.5.1
MOD
# From cli/cli@960767c64680acbbe65c36e9c5bc742ef035048f go.sum.
cat >producer/go.sum <<'SUM'
github.com/joho/godotenv v1.5.1 h1:7eLL/+HRGLY0ldzfGMeQkb7vMd0as4CfYvUVzLqw0N0=
github.com/joho/godotenv v1.5.1/go.mod h1:f4LDr5Voq0i2e/R5DDNOoa2zzDfwtkZa6DnEwAbqwq4=
SUM
sed 's/producer/consumer/' producer/go.mod >consumer/go.mod
cp producer/go.sum consumer/
cd producer
run() { "$tool" "$@"; }
reject() {
    if run "$@" >out 2>err; then exit 1; fi
    test ! -s out
    grep -q '^zed-go:' err
}
ZED_NATIVE_CACHE=relative reject
ZED_NATIVE_CACHE="$tmp/absent" reject
test ! -e "$tmp/absent"
ln -s "$tmp" "$tmp/redirect"
ZED_NATIVE_CACHE="$tmp/redirect/shared" reject
chmod 755 "$ZED_NATIVE_CACHE"
reject
chmod 700 "$ZED_NATIVE_CACHE"
reject --offline
test ! -e "$ZED_NATIVE_CACHE/go"
ln -s "$tmp" "$ZED_NATIVE_CACHE/go"
reject
unlink "$ZED_NATIVE_CACHE/go"
run &
first=$!
run &
second=$!
wait "$first"
wait "$second"
test ! -e .zed-go-cache
cd ../consumer
cache="$ZED_NATIVE_CACHE/go"
test "$(stat -c %a "$cache")" = 700
test "$(find "$cache" -type f | wc -l)" = 2
sha256sum "$cache"/* >cache.before
sha256sum go.mod go.sum >before
export HTTPS_PROXY=http://127.0.0.1:1 NO_PROXY='' no_proxy=''
run
run --offline
test ! -e .zed-go-cache
echo 'PASS two concurrent writers and second project no-network replay'
chmod 750 "$cache"
reject
chmod 700 "$cache"
entry="$(find "$cache" -type f -print -quit)"
mv "$entry" backup
reject --offline
grep 'offline cache miss' err
ln -s "$tmp/consumer/backup" "$entry"
reject
unlink "$entry"
printf 'tamper' >"$entry"
reject --offline
test "$(cat "$entry")" = tamper
mv backup "$entry"
sed -i 's/h1:7eLL/h1:8eLL/' go.sum
reject
grep 'module checksum mismatch' err
cp ../producer/go.sum .
sha256sum -c before
sha256sum -c cache.before
echo 'PASS private cache checks, cross-project checksum enforcement and no silent rewrites'
if [[ "${1:-}" == --build ]]; then
    run --offline --install github.com/joho/godotenv/cmd/godotenv
    echo 'ZED_GO_VALUE=42' >fixture.env
    test "$(zed-go-bin/godotenv -f fixture.env printenv ZED_GO_VALUE)" = 42
    echo 'PASS cross-project offline install returned 42'
fi
