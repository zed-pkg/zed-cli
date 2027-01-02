"""Run with python3 scripts/check-npm-shared-cache.py target/debug/zed.
The first two concurrent writers fetch only the pinned public ms tarball.
"""
import base64
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

binary = Path(sys.argv[1]).resolve(strict=True)
sri = "sha512-6FlzubTLZG3J2a/NVCAleEhjzq5oxgHyaCU9yYXvcLsvoVaHJq/s5xXI6/XXP6tz7R9xAOtHnSO/tXtF3WRTlA=="
digest = base64.b64decode(sri[7:], validate=True).hex()
manifest = {"dependencies": {"ms": "2.1.3"}}
lock = {"lockfileVersion": 3, "packages": {
    "": manifest,
    "node_modules/ms": {"version": "2.1.3", "integrity": sri,
                        "resolved": "https://registry.npmjs.org/ms/-/ms-2.1.3.tgz"},
}}


def install(cache, offline=True, error=None):
    project = Path(tempfile.mkdtemp(dir=root))
    files = {"package.json": manifest, "package-lock.json": lock}
    for name, contents in files.items():
        (project / name).write_text(json.dumps(contents))
    env = {"PATH": "", "HOME": str(project)}
    if "NODE_EXTRA_CA_CERTS" in os.environ:
        env["NODE_EXTRA_CA_CERTS"] = os.environ["NODE_EXTRA_CA_CERTS"]
    if cache is not None:
        env["ZED_NATIVE_CACHE"] = str(cache)
    if offline:
        env["ZED_NPM_OFFLINE"] = "1"
    result = subprocess.run([binary, "install", "--npm", "--frozen"], cwd=project,
                            env=env, timeout=60, capture_output=True, text=True)
    for name, contents in files.items():
        assert (project / name).read_text() == json.dumps(contents)
    assert not list(project.glob(".zed-npm-*"))
    if cache is not None:
        assert not (project / ".zed/npm").exists()
    if error:
        assert result.returncode != 0 and error in result.stderr, result
        assert not (project / "node_modules").exists()
        return
    assert result.returncode == 0, result.stderr
    subprocess.run(["node", "-e", 'require("node:assert/strict").equal(require("ms")("42s"),42000)'],
                   cwd=project, check=True, timeout=10)


if not __debug__:
    raise SystemExit("Assertions must be enabled")
with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp).resolve()
    base = root / "shared cache"
    base.mkdir(mode=0o700)
    npm = base / "npm"
    install(base, error="offline cache miss")
    assert not npm.exists()
    with ThreadPoolExecutor(2) as workers:
        list(workers.map(lambda _: install(base, False), range(2)))
    blob = npm / (digest + ".tgz")
    assert list(npm.iterdir()) == [blob]
    assert hashlib.sha512(blob.read_bytes()).hexdigest() == digest
    install(base)
    install(None, error="offline cache miss")
    install("relative", error="absolute")
    install("", error="absolute")
    install(root / "missing", offline=False, error="unsafe ZED_NATIVE_CACHE")
    assert not (root / "missing").exists()
    install(base / ".." / base.name, error="invalid ZED_NATIVE_CACHE")
    (root / "alias").symlink_to(root)
    install(root / "alias" / base.name, error="unsafe ZED_NATIVE_CACHE")
    for directory in (base, npm):
        directory.chmod(0o755)
        install(base, error="owner-only")
        directory.chmod(0o700)
    npm.rename(root / "outside")
    npm.symlink_to(root / "outside")
    install(base, error="unsafe cache directory")
    npm.unlink()
    (root / "outside").rename(npm)
    blob.rename(root / "original")
    blob.symlink_to(root / "original")
    install(base, error="unsafe cache file")
    blob.unlink()
    blob.write_bytes(b"corrupted")
    install(base, error="integrity mismatch")
    install(base, offline=False, error="integrity mismatch")
    assert blob.read_bytes() == b"corrupted"
    print("PASS shared npm cache, concurrent writers, isolated offline replay and refusals")
