#!/usr/bin/env python3
"""Check the same package ownership cases with Zed and both Atto JVM readers."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

VECTORS = Path(__file__).resolve().parents[1] / "tests/fixtures/several-packages-v1.json"
PROBE = """
import dev.oreslang.config.OresProjectConfig;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Map;

class Ownership {
    public static void main(String[] args) throws Exception {
        for (String row : Files.readAllLines(Path.of(args[0]))) {
            String[] parts = row.split("\\\\t", -1);
            Path path = Path.of(parts[0]);
            String actual;
            try {
                var config = OresProjectConfig.discover(path, Map.of());
                actual = config.manifestPath().orElseThrow().getFileName().toString();
            } catch (IllegalArgumentException e) {
                actual = e.getMessage().split(":", 2)[0];
            }
            if (!actual.equals(parts[1])) {
                throw new AssertionError(path + " expected " + parts[1] + " got " + actual);
            }
        }
    }
}
"""


def check(zed, classpaths, work):
    cases = json.loads(VECTORS.read_text())["cases"]
    rows = []
    for case in cases:
        directory = work / case["id"]
        directory.mkdir()
        for file, member in case["manifests"].items():
            text = f'[package]\nname = {json.dumps(member["name"])}\nversion = "1.0.0"\n'
            if "roots" in member:
                text += f'[source]\nroots = {json.dumps(member["roots"])}\n'
            (directory / file).write_text(text)
        status = subprocess.run(
            [zed, "validate"], cwd=directory, capture_output=True, text=True,
            env={**os.environ, "ZED_PKG_HOME": str(work / "store")},
        )
        result = status.stdout + status.stderr
        if "error" in case:
            if status.returncode == 0 or case["error"] not in result:
                raise RuntimeError(f"{case['id']} expected {case['error']}, got {result}")
            sources = {"probe.atto": case["error"]}
        else:
            if status.returncode:
                raise RuntimeError(f"{case['id']} failed validation: {result}")
            sources = case["owners"]
        for source, expected in sources.items():
            path = directory / source
            path.parent.mkdir(parents=True, exist_ok=True)
            path.touch()
            rows.append(f"{path}\t{expected or 'E_FOLDER_FILE'}\n")

    probe = work / "Ownership.java"
    probe.write_text(PROBE)
    targets = work / "owners.tsv"
    targets.write_text("".join(rows))
    print(f"Zed validated {len(cases)} folder cases")
    for compiler, cp in zip(("java", "graal"), classpaths, strict=True):
        subprocess.run(["java", "-cp", cp, probe, targets], check=True)
        print(f"{compiler} matched {len(rows)} ownership and error checks")


if __name__ == "__main__":
    if len(sys.argv) != 4 or sys.argv[2] == sys.argv[3]:
        raise SystemExit("expected ZED JAVA_CLASSPATH GRAAL_CLASSPATH")
    with tempfile.TemporaryDirectory() as folder:
        check(Path(sys.argv[1]).resolve(strict=True), sys.argv[2:], Path(folder))
