#!/usr/bin/env bash
set -euo pipefail
# Build it first: cargo build --locked --bin zed-go
tool="$(realpath "${ZED_GO:-target/debug/zed-go}")"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
cd "$tmp"
export ZED_NATIVE_CACHE="$tmp/cache"
mkdir -m 700 cache

cat >go.mod <<'MOD'
module example.com/consumer

go 1.21

require github.com/mattn/go-colorable v0.1.14
MOD
# Pins from hashicorp/terraform@ff79b3b490ca06ec4acc0003212f46a0e89c9008
# and mattn/go-colorable@v0.1.14, go.sum. Only the winning sys archive is pinned.
cat >go.sum <<'SUM'
github.com/mattn/go-colorable v0.1.14 h1:9A9LHSqF/7dyVVX6g0U9cwm9pG3kP9gSzcuIPHPsaIE=
github.com/mattn/go-colorable v0.1.14/go.mod h1:6LmQG8QLFO4G5z1gPvYEzlUgJ2wF+stgPZH1UqBm1s8=
github.com/mattn/go-isatty v0.0.20 h1:xfD0iDuEKnDkl03q4limB+vH+GxLEtL/jb4xVJSWWEY=
github.com/mattn/go-isatty v0.0.20/go.mod h1:W+V8PltTTMOvKvAeJH7IuucS94S2C6jfK/D7dTCTo3Y=
golang.org/x/sys v0.6.0/go.mod h1:oPkhp1MJrh7nUepCBck5+mAzfO9JrbApNNgaTdGDITg=
golang.org/x/sys v0.29.0 h1:TPYlXGxvx1MGTn2GiZDhnjPA9wZzZeGKHHmKhHYvgaU=
golang.org/x/sys v0.29.0/go.mod h1:/VUhepiaJMQUp4+oa/7Zr1D23ma6VTLIYjOOTFZPUcA=
SUM
sha256sum go.mod go.sum >before
cp go.sum original
cmd=github.com/mattn/go-colorable/cmd/colorable
PATH="" "$tool" >selection
cat >expected <<'END'
verified github.com/mattn/go-colorable@v0.1.14
verified github.com/mattn/go-isatty@v0.0.20
verified golang.org/x/sys@v0.29.0
END
diff -u expected selection
test "$(find cache/go -type f | wc -l)" = 7
export HTTPS_PROXY=http://127.0.0.1:1 NO_PROXY='' no_proxy=''
reject() {
    if "$tool" --offline --install "$cmd" >out 2>err; then exit 1; fi
    grep -F "$1" err
    test ! -e zed-go-bin/colorable
}
sed '/v0.6.0/d' original >go.sum
reject 'missing transitive go.mod pin'
sed 's/h1:oPkh/h1:pPkh/' original >go.sum
reject 'go.mod checksum mismatch'
sed '/v0.29.0 h1:/d' original >go.sum
reject 'missing selected archive pin'
sed 's/h1:TPYl/h1:XPYl/' original >go.sum
reject 'module checksum mismatch'
cp original go.sum
if [[ "${1:-}" == --build ]]; then
    "$tool" --offline --install "$cmd" >offline
    diff -u expected offline
    test "$(echo 42 | zed-go-bin/colorable)" = 42
    echo 'PASS multi-module offline binary returned 42'
    if [[ -n "${ZED_TEST_CLI:-}" ]]; then
        mv zed-go-bin helper-bin
        "$ZED_TEST_CLI" install --ecosystem go --go-offline --install-bin "$cmd" >cli-replay
        diff -u expected cli-replay
        test "$(echo 42 | "$ZED_TEST_CLI" exec colorable)" = 42
        echo 'PASS Zed installed and ran the same Go graph offline'
    fi
fi
sha256sum -c before

# The older sys version is required only by isatty. A root exclusion
# removes that edge before it can require a go.sum row or a cached manifest.
(
mkdir exclusions
cd exclusions
cp ../go.mod .
echo 'exclude golang.org/x/sys v0.6.0' >>go.mod
sed '/v0.6.0/d' ../original >go.sum
sha256sum go.mod go.sum >before
"$tool" --offline >selection
diff -u ../expected selection
if [[ "${1:-}" == --build ]]; then
    "$tool" --offline --install "$cmd" >replay
    diff -u ../expected replay
    test "$(echo 42 | zed-go-bin/colorable)" = 42
    echo 'PASS excluded older transitive version and ran offline command'
fi
sha256sum -c before
rm -f zed-go-bin/colorable
echo 'exclude golang.org/x/sys v0.29.0' >>go.mod
reject 'excluded dependency has no remaining requirement'
echo 'exclude github.com/mattn/go-colorable v0.1.14' >>go.mod
reject 'excluded direct requirement'
)

# Two workspace members contribute different direct sys versions.
mkdir -p work/{app,tools}
(
cd work
cat >go.work <<'WORK'
go 1.21
use (
    ./tools
    ./app
)
WORK
cp ../go.mod app/go.mod
echo 'require golang.org/x/sys v0.6.0' >>app/go.mod
printf 'module example.com/tools\n\ngo 1.21\n\nrequire golang.org/x/sys v0.29.0\n' >tools/go.mod
grep '^github.com/' ../original >app/go.sum
grep '^golang.org/x/sys v0.29.0' ../original >tools/go.sum
grep '^golang.org/x/sys v0.6.0/' ../original >go.work.sum
sha256sum go.work go.work.sum app/go.* tools/go.* >before
"$tool" --offline >selected
diff -u ../expected selected
cp go.work clean
echo 'replace example.com/x => ./app' >>go.work
reject 'unsupported go.work directive'
cp clean go.work
echo 'use ../outside' >>go.work
reject 'unsupported workspace path'
cp clean go.work
sed 's/h1:TPYl/h1:XPYl/' tools/go.sum >>app/go.sum
reject 'conflicting workspace checksums'
grep '^github.com/' ../original >app/go.sum
mv tools original-tools
ln -s original-tools tools
if "$tool" --offline >out 2>err; then exit 1; fi
grep -F 'tools' err
unlink tools
mv original-tools tools
if [[ "${1:-}" == --build && -n "${ZED_TEST_CLI:-}" ]]; then
    "$ZED_TEST_CLI" install --ecosystem go --go-offline --install-bin "$cmd" >replay
    diff -u ../expected replay
    test "$(echo 42 | "$ZED_TEST_CLI" exec colorable)" = 42
    echo 'PASS workspace offline command returned 42'
fi
sha256sum -c before
test ! -e go.mod && test ! -e go.sum
)
