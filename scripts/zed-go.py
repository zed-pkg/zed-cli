#!/usr/bin/env python3
"""Restore pinned public leaf modules and build a command using only verified inputs."""

import argparse
import base64
from contextlib import contextmanager
import hashlib
import io
import json
import os
from pathlib import Path
import re
import secrets
import stat
import subprocess
import sys
import tempfile
import urllib.request
import zipfile

MIB = 1 << 20
SEG = r"[A-Za-z0-9_][A-Za-z0-9_.-]*"
MODULE = rf"[a-z0-9-]+(?:\.[a-z0-9-]+)+(?:/{SEG})+"
NUM = r"(?:0|[1-9][0-9]*)"
VERSION = rf"v({NUM})\.{NUM}\.{NUM}"


def require(ok, msg):
    if not ok:
        raise ValueError(msg)


def read(path, limit=MIB, *, directory=None):
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=directory), "rb") as stream:
        require(stat.S_ISREG(os.fstat(stream.fileno()).st_mode), "regular file required")
        return bounded(stream, limit)


def bounded(stream, limit):
    data = stream.read(limit + 1)
    require(len(data) <= limit, "input too large")
    return data


def parse_mod(raw):
    name = version = None
    deps = {}
    block = False
    for line in raw.decode().splitlines():
        row = line.partition("//")[0].split()
        if not row:
            continue
        if not block and row == ["require", "("]:
            block = True
        elif block and row == [")"]:
            block = False
        elif not block and row[0] == "module":
            require(not name and len(row) == 2 and re.fullmatch(MODULE, row[1]), "bad module")
            name = row[1]
        elif not block and row[0] == "go":
            require(not version and len(row) == 2 and re.fullmatch(r"1\.\d+(?:\.\d+)?", row[1]), "bad go directive")
            version = row[1]
        else:
            if not block:
                require(row[0] == "require", "unsupported go.mod directive")
                row = row[1:]
            require(len(row) == 2 and re.fullmatch(MODULE, row[0]), "bad require")
            path, pin = row
            match = re.fullmatch(VERSION, pin)
            require(match and len(pin) < 64 and path not in deps and len(deps) < 32, "invalid pin")
            suffix = re.search(r"/v([0-9]+)$", path)
            major = match[1]
            require((not suffix and major in ("0", "1")) or
                    (suffix and suffix[1] == major and major not in ("0", "1")), "major suffix mismatch")
            deps[path] = pin
    require(name and version and not block and name not in deps, "invalid go.mod")
    return name, deps


def pins(raw, deps):
    result = {}
    for line in raw.decode().splitlines():
        if not line.strip():
            continue
        fields = line.split()
        require(len(fields) == 3 and re.fullmatch(r"h1:[A-Za-z0-9+/]{43}=", fields[2]), "invalid go.sum")
        key = tuple(fields[:2])
        require(key not in result, "duplicate sum")
        result[key] = fields[2]
    for path, pin in deps.items():
        for suffix in ("", "/go.mod"):
            require((path, pin + suffix) in result, "missing pinned sum")
    return result


def h1(entries):
    digest = hashlib.sha256()
    for name, data in entries:
        digest.update(hashlib.sha256(data).hexdigest().encode() + b"  " + name.encode() + b"\n")
    return "h1:" + base64.b64encode(digest.digest()).decode()


def verify(path, pin, mod, archive, sums):
    require(h1([("go.mod", mod)]) == sums[path, pin + "/go.mod"], "go.mod checksum mismatch")
    require(parse_mod(mod) == (path, {}), "requires a matching leaf module")
    prefix = path + "@" + pin + "/"
    with zipfile.ZipFile(io.BytesIO(archive)) as z:
        members = z.infolist()
        require(0 < len(members) <= 4096 and sum(i.file_size for i in members) <= 64*MIB, "zip limits")
        names = set()
        for item in members:
            name = item.filename
            parts = name.removeprefix(prefix).split("/")
            require(name.startswith(prefix) and name == item.orig_filename and
                    all(part not in ("", ".", "..") and not re.search(r"[\\:\x00-\x1f\x7f]", part)
                        for part in parts), "invalid zip path")
            require(name.casefold() not in names and stat.S_IFMT(item.external_attr >> 16) in (0, stat.S_IFREG),
                    "duplicate or nonregular zip member")
            names.add(name.casefold())
        observed = h1((name, z.read(name)) for name in sorted(z.namelist()))
        require(observed == sums[path, pin], "module checksum mismatch")
        require(z.read(prefix + "go.mod") == mod, "archive go.mod differs")


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args):
        raise ValueError("proxy redirect unsupported")


def require_private(fd):
    info = os.fstat(fd)
    require(info.st_uid == os.geteuid() and info.st_mode & 0o077 == 0,
            "shared cache must be owned by the current user and private")


@contextmanager
def cache_directory(offline):
    value = os.environ.get("ZED_NATIVE_CACHE")
    flags = os.O_DIRECTORY | os.O_RDONLY | os.O_NOFOLLOW
    if value is None:
        local = Path(".zed-go-cache")
        if not offline:
            local.mkdir(mode=0o700, exist_ok=True)
        require(not local.is_symlink() and local.is_dir(), "missing or invalid cache")
        fd = os.open(local, flags)
    else:
        path = Path(value)
        require(path.is_absolute() and ".." not in path.parts and len(path.parts) > 1,
                "ZED_NATIVE_CACHE requires an absolute non-root directory")
        # Walk from / using directory descriptors. Never resolve a user-supplied
        # ancestor symlink, even if the destination is itself private.
        fd = os.open("/", flags)
    try:
        if value is not None:
            for component in path.parts[1:]:
                child = os.open(component, flags, dir_fd=fd)
                os.close(fd)
                fd = child
            require_private(fd)
            if not offline:
                try:
                    os.mkdir("go", 0o700, dir_fd=fd)
                except FileExistsError:
                    pass
            child = os.open("go", flags, dir_fd=fd)
            os.close(fd)
            fd = child
            require_private(fd)
        yield fd, value is not None
    finally:
        os.close(fd)


def publish(directory, key, data, shared):
    tmp = ".pending-" + secrets.token_hex(16)
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600, dir_fd=directory)
    try:
        with os.fdopen(fd, "wb") as out:
            out.write(data)
            out.flush()
            os.fsync(out.fileno())
        if shared:
            try:
                os.link(tmp, key, src_dir_fd=directory, dst_dir_fd=directory)
            except FileExistsError:
                require(read(key, len(data), directory=directory) == data, "cache publication conflict")
        else:
            os.replace(tmp, key, src_dir_fd=directory, dst_dir_fd=directory)
    finally:
        try:
            os.unlink(tmp, dir_fd=directory)
        except FileNotFoundError:
            pass


def materialize(root, deps, sums, offline, cache, shared):
    proxy = root / "proxy"
    proxy.mkdir()
    remaining = 64*MIB
    for path, pin in sorted(deps.items()):
        escaped = re.sub("[A-Z]", lambda m: "!" + m[0].lower(), path)
        stem = escaped + "/@v/" + pin
        files = {}
        for ext, cap in ((".mod", MIB), (".zip", 16*MIB)):
            url = "https://proxy.golang.org/" + stem + ext
            key = hashlib.sha256(url.encode()).hexdigest()
            limit = min(remaining, cap)
            data = None
            if offline or shared:
                try:
                    data = read(key, limit, directory=cache)
                except FileNotFoundError:
                    require(not offline, "offline cache miss")
            missed = data is None
            if missed:
                with urllib.request.build_opener(NoRedirect).open(url, timeout=30) as stream:
                    require(stream.status == 200, "proxy error")
                    data = bounded(stream, limit)
            remaining -= len(data)
            files[ext] = (key, data, missed)
        verify(path, pin, files[".mod"][1], files[".zip"][1], sums)
        base = proxy / stem
        base.parent.mkdir(parents=True, exist_ok=True)
        for ext, (key, data, missed) in files.items():
            if missed:
                publish(cache, key, data, shared)
            Path(str(base) + ext).write_bytes(data)
        Path(str(base) + ".info").write_text(json.dumps({"Version": pin}))
        print("verified", path + "@" + pin)
    return proxy


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--offline", action="store_true")
    parser.add_argument("--install", metavar="MODULE/CMD")
    args = parser.parse_args()
    require(not Path("go.work").exists(), "workspaces unsupported")
    mod, raw_sums = read("go.mod"), read("go.sum")
    _, deps = parse_mod(mod)
    require(deps, "no requirements")
    sums = pins(raw_sums, deps)
    cmd = args.install
    if cmd is not None:
        require(re.fullmatch(MODULE, cmd) and
                sum(cmd == p or cmd.startswith(p + "/") for p in deps) == 1, "unpinned command")
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        with cache_directory(args.offline) as (cache, shared):
            proxy = materialize(root, deps, sums, args.offline, cache, shared)
        if cmd is None:
            return
        (root / "go.mod").write_bytes(mod)
        (root / "go.sum").write_bytes(raw_sums)
        env = dict(PATH=os.environ["PATH"], HOME=str(root), GOENV="off", GOWORK="off",
                   GOPATH=str(root / "go"), GOCACHE=str(root / "build-cache"), GOTOOLCHAIN="local",
                   GOPROXY=proxy.as_uri(), GONOPROXY="none", GOSUMDB="off", GOVCS="*:off",
                   GOFLAGS="", CGO_ENABLED="0")
        output = root / "command"
        subprocess.run(["go", "build", "-mod=readonly", "-trimpath", "-o", str(output), cmd],
                       env=env, cwd=root, check=True, timeout=180)
        require(output.stat().st_mode & 0o111 and (root / "go.sum").read_bytes() == raw_sums
                and (root / "go.mod").read_bytes() == mod, "not a command or input drift")
        dest = Path("zed-go-bin")
        dest.mkdir(mode=0o700, exist_ok=True)
        require(not dest.is_symlink(), "invalid destination")
        with tempfile.TemporaryDirectory(dir=dest) as stage:
            binary = Path(stage) / "command"
            binary.write_bytes(output.read_bytes())
            binary.chmod(0o755)
            os.link(binary, dest / cmd.split("/")[-1])


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, KeyError, subprocess.SubprocessError, zipfile.BadZipFile) as error:
        sys.exit("zed-go: " + str(error))
