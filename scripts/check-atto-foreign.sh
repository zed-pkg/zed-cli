#!/usr/bin/env bash
# Opt-in, Linux, public registries. No publication outside the local test registry.
# Requires node, npm, python3, uv, cargo, go, javac, java, mvn and an ordinary zed.
set -euo pipefail
zed=$(realpath "$1")
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export ZED_PKG_HOME="$work/home" ZED_PKG_REGISTRY="file://$work/registry"
export ZED_PKG_SOURCE_FALLBACK=false ZED_PKG_INTERACTIVE=false
unset ZED_PKG_TOKEN GH_TOKEN GITHUB_TOKEN
mkdir -p "$work"/{registry,app}
cd "$work/app"
cat > .atto.toml <<'TOML'
[package]
name = "@acme.demo.app"
version = "1.0.0"
TOML
cat > .atto.foreign.toml <<'TOML'
[dependencies]
"npm/is-odd" = "3.0.1"
"pypi/idna" = "==3.10"
"crates-io/itoa" = "1.0.15"
"go-proxy/github.com/google/uuid" = "v1.6.0"
"maven/org.apache.commons:commons-lang3" = "3.17.0"
TOML
"$zed" install
cp .atto.foreign.lock "$work/expected"
rm -rf .zed/foreign
"$zed" install --frozen
cmp .atto.foreign.lock "$work/expected"
"$zed" attolang foreign --json > "$work/paths"
python3 - "$work/paths" <<'PY'
import json
import os
import sys
from pathlib import Path
paths = json.loads(Path(sys.argv[1]).read_text())
for key in ("NODE_PATH", "GOMODCACHE", "PYTHONPATH", "CLASSPATH", "ATTO_FOREIGN"):
    folder = Path(paths[key].removesuffix("*")).resolve(strict=True)
    assert folder.is_relative_to(Path.cwd() / ".zed/foreign"), (key, folder)
assert paths["GOPROXY"] == "off"
PY
environment=$("$zed" attolang foreign)
eval "$environment"
node -e 'const odd = require("is-odd"); if(!odd(7) || odd(42)) throw Error("npm graph"); console.log("Node OK")'
python3 -S -c 'import idna; assert idna.__version__ == "3.10"; print("Python OK")'
cat > Demo.java <<'JAVA'
import org.apache.commons.lang3.StringUtils;
class Demo {
    public static void main(String[] args) {
        if (!"42".equals(StringUtils.reverse("24"))) throw new AssertionError();
        System.out.println("Java OK");
    }
}
JAVA
javac Demo.java
java -cp ".:$CLASSPATH" Demo
mkdir -p rust/src
cat > rust/Cargo.toml <<'TOML'
[package]
name = "demo"
version = "1.0.0"
edition = "2021"
[dependencies]
itoa = "=1.0.15"
TOML
cat > rust/src/main.rs <<'RS'
fn main() {
    assert_eq!(itoa::Buffer::new().format(42), "42");
    println!("Rust OK");
}
RS
cargo --config "$ATTO_FOREIGN/crates-io/config.toml" run --quiet --offline --manifest-path rust/Cargo.toml
mkdir goapp
cd goapp
cat > go.mod <<'GO'
module example.invalid/consumer
go 1.21
require github.com/google/uuid v1.6.0
GO
cat > main.go <<'GO'
package main
import ("fmt"; "github.com/google/uuid")
func main() {
    if uuid.Nil.String() != "00000000-0000-0000-0000-000000000000" { panic("uuid") }
    fmt.Println("Go OK")
}
GO
GOWORK=off go run -mod=mod .
