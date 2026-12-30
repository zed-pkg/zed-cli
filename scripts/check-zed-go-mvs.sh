#!/usr/bin/env bash
set -euo pipefail
tool="$(realpath "$(dirname "$0")/zed-go.py")"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
cd "$tmp"
export ZED_NATIVE_CACHE="$tmp/cache"
mkdir -m 700 cache

# Exercise numeric order, a cycle, and a requirement contributed only by
# a superseded version. No network or compiler needed for this check.
python3 -I - "$tool" <<'PY'
import runpy, sys
select = runpy.run_path(sys.argv[1])["select_versions"]
graph = {
    ("a", "v1.9.0"): {"c": "v1.0.0"},
    ("a", "v1.10.0"): {},
    ("b", "v1.0.0"): {"a": "v1.10.0"},
    ("c", "v1.0.0"): {"b": "v1.0.0"},
}
seen = set()
def load(path, pin):
    assert (path, pin) not in seen
    seen.add((path, pin))
    return graph[path, pin]
assert select("root", {"a":"v1.9.0", "b":"v1.0.0"}, load) == {
    "a":"v1.10.0", "b":"v1.0.0", "c":"v1.0.0"}
assert seen == set(graph)
try:
    select("root", {"0":"v1.0.0"}, lambda p, v: {str(int(p)+1):v})
except ValueError as e:
    assert "too many modules" in str(e)
else:
    raise AssertionError("unbounded graph")
print("PASS numeric selection, superseded edges, cycle and bound")
PY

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
python="$(command -v python3)"
PATH="" "$python" -I "$tool" >selection
cat >expected <<'END'
verified github.com/mattn/go-colorable@v0.1.14
verified github.com/mattn/go-isatty@v0.0.20
verified golang.org/x/sys@v0.29.0
END
diff -u expected selection
test "$(find cache/go -type f | wc -l)" = 7
export HTTPS_PROXY=http://127.0.0.1:1 NO_PROXY='' no_proxy=''
reject() {
    if python3 -I "$tool" --offline --install "$cmd" >out 2>err; then exit 1; fi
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
    python3 -I "$tool" --offline --install "$cmd" >offline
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
