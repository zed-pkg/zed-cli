"""Check cross-project cache replay and refusal without writing to user caches."""
import concurrent.futures
import hashlib
import os
from pathlib import Path
import subprocess
import sys
import tempfile

binary = Path(sys.argv[1]).resolve(strict=True)
digest = "3bd1574e617a9a6c1f8f8181bd7e841e1f20e4277607ef28945765188d6284d4"
lock = f'''version = 4

[[package]]
name = "itoa"
version = "1.0.19"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "{digest}"
'''
with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp)
    cache = root / "private"
    cache.mkdir(mode=0o700)
    env = dict(os.environ, ZED_NATIVE_CACHE=str(cache), PATH="")
    env.pop("ZED_CRATE_OFFLINE", None)
    offline = dict(env, ZED_CRATE_OFFLINE="1")
    offline.pop("ZED_CRATE_DIR", None)

    def run(name, settings, failure=None):
        project = root / name
        project.mkdir()
        (project / "Cargo.lock").write_text(lock)
        proc = subprocess.run([binary], env=settings, cwd=project, capture_output=True,
                              timeout=50, text=True)
        out = project / "zed-vendor"
        if list(project.glob(".zed-crates-*")) or (project / "Cargo.lock").read_text() != lock:
            raise RuntimeError("staging or lock drift", name)
        if failure is not None:
            if proc.returncode != 1 or failure not in proc.stderr or out.exists():
                raise RuntimeError("unexpected refusal", name, proc.stderr)
            return
        if proc.returncode:
            raise RuntimeError(name, proc.stderr)
        return (out / "itoa-1.0.19/src/lib.rs").read_bytes()

    run("miss", offline, "offline crate cache miss")
    first = run("one", env)
    entry = cache / "cargo" / (digest + ".crate")
    blob = entry.read_bytes()
    if hashlib.sha256(blob).hexdigest() != digest:
        raise RuntimeError("wrong cache contents")
    src = root / "seed"
    src.mkdir()
    (src / "itoa-1.0.19.crate").write_bytes(blob)
    (root / "one/zed-vendor/itoa-1.0.19/src/lib.rs").write_bytes(b"changed")
    if run("two", offline) != first:
        raise RuntimeError("consumer mutation leaked")
    entry.write_bytes(blob + b"x")
    run("corrupt", env, "cache checksum mismatch")
    entry.unlink()
    entry.symlink_to(src / "itoa-1.0.19.crate")
    run("symlink", offline, "invalid cache entry")
    entry.unlink()
    cache.chmod(0o755)
    run("perms", offline, "private and user-owned")
    cache.chmod(0o700)
    (root / "link").symlink_to(cache)
    run("parent", dict(offline, ZED_NATIVE_CACHE=str(root / "link")), "")
    run("relative", dict(offline, ZED_NATIVE_CACHE="."), "absolute path")
    seed = dict(offline, ZED_CRATE_DIR=str(src))
    with concurrent.futures.ThreadPoolExecutor(max_workers=6) as pool:
        results = list(pool.map(lambda i: run(f"race-{i}", seed), range(6)))
    if any(data != first for data in results) or list(entry.parent.iterdir()) != [entry]:
        raise RuntimeError("concurrent cache publication failed")
    if run("replay", offline) != first:
        raise RuntimeError("invalid race winner")
    print("PASS cache cold fill, offline replay, corruption, links, permissions, races")
