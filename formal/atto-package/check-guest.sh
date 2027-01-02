#!/usr/bin/env bash
# Run with an ordinary Zed binary and two independent Atto JVM classpaths.
# Each classpath starts with that compiler's target/classes directory.
set -euo pipefail
if [[ $# != 3 ]]; then
    echo 'usage: bash formal/atto-package/check-guest.sh ZED JAVA_CLASSPATH GRAAL_CLASSPATH' >&2
    exit 2
fi
oracle=$(realpath "$(dirname "$0")/package_safety.atto")
zed=$(realpath "$1")
java_cp=$2
graal_cp=$3
[[ -x "$zed" && "$java_cp" != "$graal_cp" ]]
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$work"/{registry,home,lib/src,consumer/{src,cmd}}
export HOME="$work/home" ZED_PKG_HOME="$work/store"
export ZED_PKG_REGISTRY="file://$work/registry" ZED_PKG_SOURCE_FALLBACK=false
export ZED_PKG_INTERACTIVE=false ATTO_HOME="$work/atto"
unset ZED_PKG_TOKEN GITHUB_TOKEN GH_TOKEN ATTO_PATHS ORES_PATHS ORESLANG_PATH

cd "$work/lib"
cat > .zpkg.toml <<'TOML'
[package]
org = "acme"
project = "net"
name = "safety"
language = "attolang"
version = "1.4.2"
[package.repository]
vcs = "git"
url = "https://example.invalid/acme/net"
TOML
cat > .atto.pkg.toml <<'TOML'
schema_version = "1"
[package]
name = "@acme.net.safety"
version = "1.4.2"
[namespaces]
default = "src/lib.atto"
TOML
cp "$oracle" src/lib.atto
git init -q
git remote add origin https://example.invalid/acme/net
git add .
git -c user.name=fixture -c user.email=fixture@example.invalid -c commit.gpgsign=false commit -qm fixture
git -c tag.gpgsign=false tag v1.4.2
"$zed" publish

cd "$work/consumer"
cat > .atto.cli.toml <<'TOML'
schema_version = "1"
[package]
name = "@acme.demo.cli"
version = "1.0.0"
[source]
roots = ["cmd"]
[cli]
name = "demo"
[entrypoints]
main = "cmd/main.atto"
TOML
python3 - <<'PY'
import itertools
from pathlib import Path

def boolean(value):
    return str(value).lower()

checks = [(f"{name}({', '.join(map(boolean, args))})", all(args))
          for name, arity in [("store_admitted", 3), ("frozen_install_admitted", 3), ("publish_admitted", 4)]
          for args in itertools.product([False, True], repeat=arity)]
checks.append(("self_check()", True))
calls = [f"  stdio.stdout.write(safety.{call});" for call, result in checks]
Path("cmd/main.atto").write_text("\n".join([
    "import default as safety from pkg '@acme.net.safety';",
    "pub routine main(): void {", *calls, "}", ""
]))
Path("expected").write_text("".join(boolean(result) for call, result in checks))
PY
"$zed" add atto:cli:@acme.net.safety@1.4.2
cp .atto.lock "$work/compiler.lock"
cp .zpkg.lock "$work/manager.lock"
rm -rf zed_modules .zed/atto
"$zed" install --frozen --install-mode copy
cmp .atto.lock "$work/compiler.lock"
cmp .zpkg.lock "$work/manager.lock"

cmp "$oracle" .zed/atto/acme/net/safety/src/lib.atto
cat > "$work/Run.java" <<'JAVA'
import dev.oreslang.runtime.ExecutionProfile;
import dev.oreslang.runtime.IsolatePolicy;
import dev.oreslang.runtime.LinkedProgramRunner;
import java.io.ByteArrayOutputStream;
import java.nio.charset.StandardCharsets;
import java.nio.file.Path;
import java.util.Map;
import java.util.Set;

class Run {
    public static void main(String[] args) throws Exception {
        var stdout = new ByteArrayOutputStream();
        LinkedProgramRunner.run(Path.of("cmd/main.atto").toRealPath(), IsolatePolicy.developer(),
            ExecutionProfile.serverJit(), Set.of(), Map.of("ATTO_HOME", System.getenv("ATTO_HOME")), stdout, System.err);
        var result = stdout.toString(StandardCharsets.UTF_8);
        if (!args[0].equals(result)) throw new AssertionError(result);
        System.out.println("guest output " + result);
    }
}
JAVA
for target in java graal; do
    cp_var="${target}_cp"
    java -cp "${!cp_var}" "$work/Run.java" "$(cat expected)"
    echo "$target passed 32 package admission combinations and self_check"
done
