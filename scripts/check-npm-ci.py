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
            package["bin"] = {"tool": "index.js", "outside": "../../../escape"}
            buf = io.BytesIO()
            with tarfile.open(fileobj=buf, mode="w:gz") as tar:
                for path, data in [("package.json", json.dumps(package).encode()),
                                   ("index.js", b"#!/usr/bin/env node\r\nmodule.exports = 42"),
                                   ("node_modules/planted/index.js", b"module.exports = 'BAD'")]:
                    entry = tarfile.TarInfo("package/" + path)
                    entry.size = len(data)
                    tar.addfile(entry, io.BytesIO(data))
                if bad == "escape":
                    tar.addfile(tarfile.TarInfo("package/../escape"))
                if bad == "link":
                    entry = tarfile.TarInfo("package/link")
                    entry.type = tarfile.SYMTYPE
                    entry.linkname = str(root)
                    tar.addfile(entry)
                    tar.addfile(tarfile.TarInfo("package/link/through"))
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
        if case == "no-integrity":
            del packages["node_modules/@demo/b"]["integrity"]
            lock.write_text(json.dumps(dict(lockfileVersion=3, packages=packages)))
        if case == "platform":
            packages["node_modules/@demo/b"]["os"] = ["none"]
            lock.write_text(json.dumps(dict(lockfileVersion=3, packages=packages)))
        if case == "optional":
            packages["node_modules/@demo/b"]["os"] = ["none"]
            packages[""]["optionalDependencies"] = {"@demo/b": packages[""]["dependencies"].pop("@demo/b")}
            lock.write_text(json.dumps(dict(lockfileVersion=3, packages=packages)))
        project.write_text(json.dumps(packages[""]))
        if case == "foreign":
            (root / "node_modules/other").mkdir(parents=True)
        snapshot = (project.read_bytes(), lock.read_bytes())
        def run():
            return subprocess.run([binary], cwd=root, env=dict(os.environ, ZED_NPM_OFFLINE="1", PATH=""),
                                  capture_output=True, timeout=15)
        result = run()
        installed = root / "node_modules"
        if case in ("valid", "link", "optional"):
            if result.returncode:
                raise RuntimeError(case, result.stderr)
            wanted = ["a"] if case == "optional" else ["a", "@demo/b"]
            for name in wanted:
                subprocess.run(["node", "-e", f"if(require('{name}')!==42) process.exit(1)"], cwd=root, check=True)
            subprocess.run([installed / ".bin/tool"], cwd=root, check=True)
            names = sorted(path.relative_to(installed).as_posix() for path in installed.rglob("*") if not path.is_dir())
            files = [f"{name}/{file}" for name in wanted for file in ("index.js", "package.json")]
            if case == "link":
                files.append("@demo/b/link/through")
            if names != sorted([".bin/tool", ".zed-npm.json", *files]):
                raise RuntimeError("unexpected files", names)
            (installed / "stale").touch()
            if run().returncode or (installed / "stale").exists():
                raise RuntimeError("did not replace its own installation")
        elif case == "foreign":
            if result.returncode != 1 or not (installed / "other").is_dir() or b"not made by zed or npm" not in result.stderr:
                raise RuntimeError(case, result.stderr)
        elif result.returncode != 1 or installed.exists():
            raise RuntimeError(case, result.stderr)
        if snapshot != (project.read_bytes(), lock.read_bytes()) or list(root.glob(".zed-npm-*")) or any(root.rglob("BAD")) or (root / "through").exists() or (root / "escape").exists():
            raise RuntimeError("unexpected side effect")
        print("PASS", case)


for scenario in ["valid", "lock-name", "drift", "identity", "escape", "link", "tamper", "missing",
                 "no-integrity", "platform", "optional", "foreign"]:
    check(scenario)
