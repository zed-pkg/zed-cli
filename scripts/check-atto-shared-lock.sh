#!/usr/bin/env bash
# Check two independent Atto JVM classpaths, or the Graal Native Image CLI.
# Each classpath starts with that compiler's target/classes directory.
set -euo pipefail
if [[ $# != 3 ]]; then
    echo 'usage: bash scripts/check-atto-shared-lock.sh ZED JAVA_CLASSPATH GRAAL_CLASSPATH' >&2
    echo '   or: bash scripts/check-atto-shared-lock.sh ZED --graal-native ORES_AOT' >&2
    exit 2
fi
zed=$(realpath "$1")
[[ -x "$zed" ]]
if [[ $2 == --graal-native ]]; then
    native_cp=$(realpath "$3")
    [[ -x "$native_cp" ]]
    "$native_cp" --build-info | grep -F '"build_mode":"aot"'
    sha256sum "$native_cp"
    targets=(native)
else
    java_cp=$2
    graal_cp=$3
    [[ "$java_cp" != "$graal_cp" ]]
    targets=(java graal)
fi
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
name = "numbers"
language = "attolang"
version = "1.4.2"
[package.repository]
vcs = "git"
url = "https://example.invalid/acme/net"
TOML
cat > .atto.pkg.toml <<'TOML'
schema_version = "1"
[package]
name = "@acme.net.numbers"
version = "1.4.2"
[namespaces]
default = "src/lib.atto"
TOML
echo 'pub fnc value(): int { return 41; }' > src/lib.atto
git init -q
git remote add origin https://example.invalid/acme/net
git add .
git -c user.name=fixture -c user.email=fixture@example.invalid -c commit.gpgsign=false commit -qm fixture
git -c tag.gpgsign=false tag v1.4.2
"$zed" publish
sed -i 's/1\.4\.2/1.4.3/g' .atto.pkg.toml .zpkg.toml
echo 'pub fnc value(): int { return 50; }' > src/lib.atto
git add .
git -c user.name=fixture -c user.email=fixture@example.invalid -c commit.gpgsign=false commit -qm update
git -c tag.gpgsign=false tag v1.4.3
"$zed" publish

cd "$work/consumer"
cat > .atto.pkg.toml <<'TOML'
schema_version = "1"
[package]
name = "@acme.demo.lib"
version = "1.0.0"
[namespaces]
default = "src/lib.atto"
TOML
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
[dependencies]
"@acme.demo.lib" = { path = ".", version = "1.0.0" }
TOML
cat > src/lib.atto <<'ATTO'
import default as numbers from pkg '@acme.net.numbers';
pub fnc answer(): int { return numbers.value() + 1; }
ATTO
cat > cmd/main.atto <<'ATTO'
import default as demo from pkg '@acme.demo.lib';
pub routine main(): void { stdio.stdout.write(demo.answer()); }
ATTO
"$zed" add atto:pkg:@acme.net.numbers@1.4.2
grep -Fx 'root = "@acme.demo.cli@1.0.0,@acme.demo.lib@1.0.0"' .atto.lock
cp .atto.lock "$work/compiler.lock"
cp .zpkg.lock "$work/manager.lock"
rm -rf zed_modules .zed/atto
"$zed" install --frozen --install-mode copy
cmp .atto.lock "$work/compiler.lock"
cmp .zpkg.lock "$work/manager.lock"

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
run_guest() {
    if [[ $target == native ]]; then
        local got
        got=$("$1" --mode=aot --no-prompt --allow-read --allow-env=ATTO_HOME --allow-import cmd/main.atto) || return $?
        printf 'native guest output %s\n' "$got"
        [[ "$got" == "${2:-42}" ]]
    else
        java -cp "$1" "$work/Run.java" "${2:-42}"
    fi
}
for target in "${targets[@]}"; do
    cp_var="${target}_cp"
    echo "running $target against the frozen Zed graph"
    run_guest "${!cp_var}"
done
"$zed" attolang deps
grep -Fx 'source = "deps:acme/net/numbers/1.4.2"' .atto.lock
link="$ATTO_HOME/deps/acme/net/numbers/1.4.2"
test -L "$link"
test ! -e .zed/atto
cp .atto.lock "$work/dependency.lock"
rm "$link"
"$zed" install --frozen --install-mode copy
test -L "$link"
cmp .atto.lock "$work/dependency.lock"
for target in "${targets[@]}"; do
    cp_var="${target}_cp"
    echo "running $target against the dependency link"
    run_guest "${!cp_var}"
done
"$zed" attolang vendor
cmp .atto.lock "$work/compiler.lock"
cmp .zpkg.lock "$work/manager.lock"
cat >> .atto.cli.toml <<'TOML'
[overrides]
"@acme.net.numbers" = "1.4.3"
TOML
"$zed" install --install-mode copy
grep -F '@acme.demo.lib =1.4.2' .zpkg.lock
"$zed" install --frozen --install-mode copy
for target in "${targets[@]}"; do
    cp_var="${target}_cp"
    echo "running $target against the shared override"
    run_guest "${!cp_var}" 51
done
echo '// changed' >> .zed/atto/acme/net/numbers/src/lib.atto
for target in "${targets[@]}"; do
    cp_var="${target}_cp"
    if run_guest "${!cp_var}" 51 > "$work/rejected" 2>&1; then
        echo "$target accepted modified vendor bytes" >&2
        exit 1
    fi
    grep -F 'E_PACKAGE_DIGEST:' "$work/rejected"
    echo "$target rejected modified vendor bytes"
done
