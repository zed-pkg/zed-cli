#!/usr/bin/env python3
"""Restore pinned public modules and build a command using only verified inputs."""

import argparse
import base64
from contextlib import contextmanager
import datetime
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
VERSION = rf"v({NUM})\.({NUM})\.({NUM})(?:-(0\.)?([0-9]{{14}})-([0-9a-f]{{12}}))?"


def require(ok, msg):
    if not ok:
        raise ValueError(msg)


def version_key(pin):
    match = len(pin) < 64 and re.fullmatch(VERSION, pin)
    require(match, "invalid pin")
    major, minor, patch, zero, stamp, revision = match.groups()
    if stamp:
        require((zero and patch != "0") or (not zero and minor == patch == "0"),
                "invalid pseudo-version base")
        datetime.datetime.strptime(stamp, "%Y%m%d%H%M%S")
    return int(major), int(minor), int(patch), stamp is None, stamp or "", revision or ""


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
            key = version_key(pin)
            require(path not in deps and len(deps) < 32, "invalid pin")
            suffix = re.search(r"/v([0-9]+)$", path)
            major = str(key[0])
            require((not suffix and major in ("0", "1")) or
                    (suffix and suffix[1] == major and major not in ("0", "1")), "major suffix mismatch")
            deps[path] = pin
    require(name and version and not block and name not in deps, "invalid go.mod")
    return name, deps, version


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


def select_versions(root_name, deps, load, *, members=(), extra=()):
    # Full graph, stable and pinned pseudo-versions. Even a superseded version can
    # introduce requirements, so expand each distinct pair exactly once.
    queue = sorted(set(deps.items()).union(extra))
    visited = set()
    selected = {}
    for path, pin in queue:
        require(path != root_name and path not in members, "dependency on main module unsupported")
        if (path, pin) in visited:
            continue
        require(len(visited) < 128, "too many module versions")
        visited.add((path, pin))
        if path not in selected or version_key(pin) > version_key(selected[path]):
            selected[path] = pin
        require(len(selected) <= 64, "too many modules")
        queue.extend(sorted(load(path, pin).items()))
        require(len(queue) <= 1024, "too many module edges")
    return selected


def materialize(root, root_name, deps, sums, offline, cache, shared, cmd, *, members=(), extra=()):
    proxy = root / "proxy"
    proxy.mkdir()
    remaining = 64*MIB

    def stem(path, pin):
        escaped = re.sub("[A-Z]", lambda m: "!" + m[0].lower(), path)
        return escaped + "/@v/" + pin

    def acquire(path, pin, ext, cap):
        nonlocal remaining
        url = "https://proxy.golang.org/" + stem(path, pin) + ext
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
        return key, data, missed

    def load(path, pin):
        require((path, pin + "/go.mod") in sums, "missing transitive go.mod pin")
        key, mod, missed = acquire(path, pin, ".mod", MIB)
        require(h1([("go.mod", mod)]) == sums[path, pin + "/go.mod"], "go.mod checksum mismatch")
        name, edges, _ = parse_mod(mod)
        require(name == path, "mismatched module identity")
        base = proxy / stem(path, pin)
        base.parent.mkdir(parents=True, exist_ok=True)
        Path(str(base) + ".mod").write_bytes(mod)
        Path(str(base) + ".info").write_text(json.dumps({"Version": pin}))
        if missed:
            publish(cache, key, mod, shared)
        return edges

    selected = select_versions(root_name, deps, load, members=members, extra=extra)
    if cmd is not None:
        owners = [p for p in selected if cmd == p or cmd.startswith(p + "/")]
        require(len(owners) == 1 and selected[owners[0]] == deps.get(owners[0]),
                "ambiguous or upgraded command owner")
    for path, pin in selected.items():
        require((path, pin) in sums, "missing selected archive pin")
    for path, pin in sorted(selected.items()):
        base = proxy / stem(path, pin)
        key, data, missed = acquire(path, pin, ".zip", 16*MIB)
        verify(path, pin, Path(str(base) + ".mod").read_bytes(), data, sums)
        if missed:
            publish(cache, key, data, shared)
        Path(str(base) + ".zip").write_bytes(data)
        print("verified", path + "@" + pin)
    return proxy, selected


def workspace(raw):
    # Only direct child directories. No ancestor lookup or toolchain switching.
    version = None
    paths = set()
    block = False
    for line in raw.decode().splitlines():
        row = line.partition("//")[0].split()
        if not row:
            continue
        if not block and row[0] == "go":
            require(not version and len(row) == 2 and re.fullmatch(r"1\.[0-9]{1,3}(?:\.[0-9]{1,3})?", row[1]),
                    "bad workspace go version")
            version = row[1]
        elif not block and row == ["use", "("]:
            block = True
        elif block and row == [")"]:
            block = False
        else:
            if not block:
                require(row[0] == "use", "unsupported go.work directive")
                row = row[1:]
            require(len(row) == 1 and re.fullmatch(r"\./[A-Za-z0-9_][A-Za-z0-9_.-]{0,127}", row[0]),
                    "unsupported workspace path")
            require(row[0] not in paths and len(paths) < 32, "duplicate or excessive workspace members")
            paths.add(row[0])
    require(version and not block and paths, "invalid go.work")

    def go_key(v):
        parts = tuple(map(int, v.split(".")))
        return parts + (0,) * (3 - len(parts))

    require(go_key(version) >= (1, 18, 0), "unsupported workspace version")
    members, direct, requirements, sums = set(), {}, set(), {}

    def merge_sums(path, directory=None):
        try:
            data = read(path, directory=directory)
        except FileNotFoundError:
            return
        for key, digest in pins(data, {}).items():
            require(sums.setdefault(key, digest) == digest, "conflicting workspace checksums")
            require(len(sums) <= 16384, "too many workspace checksums")

    merge_sums("go.work.sum")
    for path in sorted(paths):
        fd = os.open(path, os.O_DIRECTORY | os.O_NOFOLLOW | os.O_RDONLY)
        try:
            name, deps, minimum = parse_mod(read("go.mod", directory=fd))
            require(name not in members, "duplicate workspace module")
            require(go_key(minimum) <= go_key(version), "workspace go version too low")
            members.add(name)
            merge_sums("go.sum", fd)
        finally:
            os.close(fd)
        for dep, pin in deps.items():
            requirements.add((dep, pin))
            if dep not in direct or version_key(pin) > version_key(direct[dep]):
                direct[dep] = pin
    require(members.isdisjoint(direct), "local workspace dependency unsupported")
    require(all((p, v + "/go.mod") in sums for p, v in requirements), "missing workspace go.mod pin")
    combined = "".join(f"{p} {v} {digest}\n" for (p, v), digest in sorted(sums.items())).encode()
    require(len(combined) <= 4*MIB, "workspace sums too large")
    return min(members), direct, version, combined, members, requirements


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--offline", action="store_true")
    parser.add_argument("--install", metavar="MODULE/CMD")
    args = parser.parse_args()
    if os.path.lexists("go.work"):
        require(not os.path.lexists("go.mod"), "workspace root module unsupported")
        root_name, deps, go_version, raw_sums, members, extra = workspace(read("go.work"))
    else:
        raw_sums = read("go.sum")
        root_name, deps, go_version = parse_mod(read("go.mod"))
        members, extra = (), ()
    require(deps, "no requirements")
    sums = pins(raw_sums, deps)
    cmd = args.install
    if cmd is not None:
        require(re.fullmatch(MODULE, cmd) and
                sum(cmd == p or cmd.startswith(p + "/") for p in deps) == 1, "unpinned command")
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        with cache_directory(args.offline) as (cache, shared):
            proxy, selected = materialize(root, root_name, deps, sums, args.offline, cache, shared, cmd,
                                          members=members, extra=extra)
        if cmd is None:
            return
        # Pin the complete selection in a private build manifest. The user's
        # go.mod and go.sum remain read-only, even on pre-pruning graphs.
        lines = [f"module {root_name}", "", f"go {go_version}", ""]
        lines.extend(f"require {p} {v}" for p, v in sorted(selected.items()))
        mod = ("\n".join(lines) + "\n").encode()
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
