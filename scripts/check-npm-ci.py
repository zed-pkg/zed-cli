"""Run with python3 scripts/check-npm-ci.py target/debug/zed-npm-ci."""
import base64
import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile

binary = Path(sys.argv[1]).resolve(strict=True)


def check(case):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        packages = {"": {"dependencies": {}}}
        for name in ["a", "@demo/b"]:
            packages[""]["dependencies"][name] = "1.0.0"
            bad = case if name == "@demo/b" else ""
            package = dict(name="wrong" if bad == "identity" else name,
                           version="1.0.0", scripts={"postinstall": "/usr/bin/touch BAD"})
            if bad == "transitive":
                package["dependencies"] = {"extra": "1.0.0"}
            buf = io.BytesIO()
            with tarfile.open(fileobj=buf, mode="w:gz") as tar:
                for path, data in [("package.json", json.dumps(package).encode()),
                                   ("index.js", b"module.exports = 42")]:
                    entry = tarfile.TarInfo("package/" + path)
                    entry.size = len(data)
                    tar.addfile(entry, io.BytesIO(data))
                if bad in ("escape", "link", "duplicate"):
                    entry = tarfile.TarInfo("package/../escape" if bad == "escape" else ("package/link" if bad == "link" else "package/index.js"))
                    if bad == "link":
                        entry.type = tarfile.SYMTYPE
                        entry.linkname = "/tmp"
                    tar.addfile(entry)
            blob = buf.getvalue()
            digest = hashlib.sha512(blob)
            cache = root / ".zed/npm"
            cache.mkdir(parents=True, exist_ok=True)
            if bad != "missing":
                (cache / (digest.hexdigest()+".tgz")).write_bytes(blob + (b"x" if bad == "tamper" else b""))
            packages["node_modules/"+name] = dict(
                version="1.0.0", integrity="sha512-"+base64.b64encode(digest.digest()).decode(),
                resolved=f"https://registry.npmjs.org/{name}/-/{name.split('/')[-1]}-1.0.0.tgz")
        project = root / "package.json"
        lock = root / "package-lock.json"
        lock.write_text(json.dumps(dict(lockfileVersion=3, packages=packages)))
        if case == "lock-name":
            packages["node_modules/@demo/b"]["name"] = "other"
            lock.write_text(json.dumps(dict(lockfileVersion=3, packages=packages)))
        if case == "drift":
            packages[""]["dependencies"]["a"] = "2.0.0"
        project.write_text(json.dumps(packages[""]))
        snapshot = (project.read_bytes(), lock.read_bytes())
        def run():
            return subprocess.run([binary], cwd=root, env=dict(os.environ, ZED_NPM_OFFLINE="1", PATH=""),
                                  capture_output=True, timeout=15)
        result = run()
        if case == "valid":
            if result.returncode:
                raise RuntimeError(result.stderr)
            subprocess.run(["node", "-e", "if(require('a')!==42 || require('@demo/b')!==42) process.exit(1)"],
                           cwd=root, check=True)
            if run().returncode == 0:
                raise RuntimeError("replaced existing installation")
        elif result.returncode != 1 or (root / "node_modules").exists():
            raise RuntimeError(case, result.stderr)
        if snapshot != (project.read_bytes(), lock.read_bytes()) or list(root.glob(".zed-npm-*")) or any(root.rglob("BAD")):
            raise RuntimeError("unexpected side effect")
        print("PASS", case)


for scenario in ["valid", "lock-name", "drift", "identity", "escape", "link", "duplicate", "tamper", "missing", "transitive"]:
    check(scenario)
