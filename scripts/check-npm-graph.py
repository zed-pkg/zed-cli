"""Exercise frozen lock topology without calling npm or a registry."""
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


def exercise(case):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        cache = root / ".zed/npm"
        cache.mkdir(parents=True)
        project = {"dependencies": {"@org/a": "^1.1.0", "b": "~2.1.0"},
                   "devDependencies": {"tool": "1.0.0"}}
        packages = {"": project}

        def add(slot, version, code, deps=None, peers=None):
            name = slot.split("/node_modules/")[-1]
            entry = {"version": version}
            if deps:
                entry["dependencies"] = deps
            if peers:
                entry["peerDependencies"] = peers
            data = io.BytesIO()
            with tarfile.open(fileobj=data, mode="w:gz") as tar:
                for path, content in [("package.json", json.dumps(dict(entry, name=name))),
                                      ("index.js", code)]:
                    file = tarfile.TarInfo("package/"+path)
                    file.size = len(content.encode())
                    tar.addfile(file, io.BytesIO(content.encode()))
            digest = hashlib.sha512(data.getvalue())
            artifact = cache / (digest.hexdigest()+".tgz")
            artifact.write_bytes(data.getvalue())
            if case == "cache-link" and slot == "b":
                artifact.rename(root/"outside")
                artifact.symlink_to(root/"outside")
            entry.update(integrity="sha512-"+base64.b64encode(digest.digest()).decode(),
                         resolved=f"https://registry.npmjs.org/{name}/-/{name.split('/')[-1]}-{version}.tgz")
            packages["node_modules/"+slot] = entry
            return entry

        a = add("@org/a", "1.2.0", "module.exports=require('b')+require('shared')",
                {"b": "^1.0.0", "shared": "~0.1.0"})
        add("b", "2.1.3", "module.exports=2")
        add("shared", "0.1.4", "module.exports=41", {"@org/a": "^1.0.0"})
        spec = {"peer-exact": "2.1.3", "peer-tilde": "~2.1.0"}.get(case, "^2.0.0")
        tool = add("tool", "1.0.0", "module.exports=require('b')+1",
                   {"shared": "^0.1.0"}, {"b": spec})
        tool["dev"] = True
        if case == "peer-shadow":
            add("tool/node_modules/b", "2.1.3", "module.exports=99")
        if case == "peer-version":
            tool["peerDependencies"]["b"] = "^1.0.0"
        if case == "peer-unsupported":
            tool["peerDependencies"]["b"] = ">=2"
        if case == "peer-meta":
            tool["peerDependenciesMeta"] = {"b": {"optional": True}}
        if case == "peer-transitive":
            a["peerDependencies"] = {"tool": "1.0.0"}
            del project["devDependencies"]["tool"]
            packages["node_modules/b"]["dependencies"] = {"tool": "1.0.0"}
        if case == "peer-overlap":
            tool["peerDependencies"]["shared"] = "0.1.4"
        if case == "peer-drift":
            tool["peerDependencies"]["b"] = "2.1.3"
        if case == "peer-omitted":
            del tool["peerDependencies"]
        if case == "peer-root":
            project["peerDependencies"] = {"b": "2.1.3"}
        if case != "shadow":
            add("@org/a/node_modules/b", "1.0.1", "module.exports=1")
        if case == "orphan":
            add("unused", "1.0.0", "")
        if case == "drift":
            a["dependencies"]["b"] = "~1.0.0"
        if case == "peer":
            a["peerDependencies"] = {"other": "1.0.0"}
        if case == "parent-link":
            cache.rename(root/"outside")
            cache.symlink_to(root/"outside")
        if case in ("empty-overrides", "unrelated-override"):
            project["overrides"] = {} if case == "empty-overrides" else {"shared":"0.1.4"}
            a["dependencies"]["b"] = "^2.0.0"
        if case in ("override-match", "override-drift", "peer-override-drift"):
            project["overrides"] = {"shared":"0.2.0" if case == "override-drift" else "0.1.4"}
            a["dependencies"]["shared"] = "^1.0.0"
            if case == "peer-override-drift":
                del a["dependencies"]["shared"]
                del tool["dependencies"]["shared"]
                tool["peerDependencies"]["shared"] = "0.1.4"
                project["overrides"]["shared"] = "0.2.0"
        if case == "range":
            project["dependencies"]["b"] = "~2.0.0"
        if case == "invalid-path":
            project["dependencies"]["../outside"] = "1.0.0"
        if case == "overlap":
            project["devDependencies"]["b"] = "2.1.3"
        if case == "url":
            packages["node_modules/tool"]["resolved"] = "https://example.invalid/bad"
            cache.rename(root/"absent")
        lock = {"lockfileVersion": 3, "packages": packages}
        (root/"package.json").write_text(json.dumps(project))
        (root/"package-lock.json").write_text(json.dumps(lock))
        if case == "fifo":
            (root/"package.json").unlink()
            os.mkfifo(root/"package.json")
        result = subprocess.run([binary], cwd=root, env=dict(os.environ, PATH="", ZED_NPM_OFFLINE="1"),
                                timeout=15, capture_output=True)
        expected = {"empty-overrides": "the lock has b 1.0.1", "unrelated-override": "the lock has b 1.0.1",
                    "override-drift": "the lock has shared 0.1.4", "peer-override-drift": "the lock has shared 0.1.4",
                    "shadow": "the lock has b 2.1.3", "range": "the lock has b 2.1.3",
                    "invalid-path": "invalid package name", "url": "only from registry.npmjs.org",
                    "fifo": "not a regular file", "parent-link": "cache directory", "cache-link": "cache file"}
        if case not in expected:
            if result.returncode:
                raise RuntimeError(result.stderr)
            subprocess.run(["node", "-e", "if(require('@org/a')!==42 || require('b')!==2 || require('tool')!==3) process.exit(1)"],
                           cwd=root, check=True)
            for absent in ("unused", "tool/node_modules"):
                if (root/"node_modules"/absent).exists():
                    raise RuntimeError("installed a package that nothing needs")
        elif result.returncode != 1 or (root/"node_modules").exists():
            raise RuntimeError(case, result.stderr)
        if case in expected and expected[case] not in result.stderr.decode():
            raise RuntimeError(case, result.stderr)
        if list(root.glob(".zed-npm-*")):
            raise RuntimeError("staging leak")
        print("PASS", case)


for test in ["empty-overrides", "unrelated-override", "override-match", "override-drift", "peer-override-drift",
             "nested", "shadow", "orphan", "drift", "peer", "parent-link", "cache-link", "range", "invalid-path", "fifo", "overlap", "url",
             "peer-exact", "peer-tilde", "peer-shadow", "peer-version", "peer-unsupported",
             "peer-meta", "peer-transitive", "peer-overlap", "peer-drift", "peer-omitted", "peer-root"]:
    exercise(test)
