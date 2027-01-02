"""Run python3 scripts/check-cargo-vendor.py target/debug/zed-cargo-vendor.
Set ZED_CRATE_DIR to an existing directory of .crate files for offline replay.
"""
import hashlib
import io
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile

binary = Path(sys.argv[1]).resolve(strict=True)
sri = '8f42a60cbdf9a97f5d2305f08a87dc4e09308d1276d28c869c684d7777685682'
lock = f'''version = 4

[[package]]
name = "consumer"
version = "0.1.0"
dependencies = [
 "itoa",
]

[[package]]
name = "itoa"
version = "1.0.18"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "{sri}"
'''


def invoke(root, env, error=None):
    result = subprocess.run([binary], env=dict(env, PATH=""), cwd=root,
                            timeout=45, capture_output=True, text=True)
    if error is None:
        if result.returncode:
            raise RuntimeError(result.stderr)
    elif result.returncode != 1 or error not in result.stderr:
        raise RuntimeError(error, result.stderr)
    if list(root.glob('.zed-crates-*')):
        raise RuntimeError("staging leak")


with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp)
    (root / 'Cargo.lock').write_text(lock)
    (root / 'Cargo.toml').write_text(
        '[package]\nname="consumer"\nversion="0.1.0"\nedition="2021"\n'
        '[dependencies]\nitoa="=1.0.18"\n')
    (root / 'src').mkdir()
    (root / 'src/main.rs').write_text(
        'fn main(){println!("{}", itoa::Buffer::new().format(42));}')
    def install(name, error=None):
        result = subprocess.run([binary, "--install-bin", name], cwd=root,
                                capture_output=True, timeout=120)
        if error is None and result.returncode:
            raise RuntimeError(result.stderr)
        if error and (result.returncode == 0 or error not in result.stderr):
            raise RuntimeError(error, result.stderr)
        if list(root.glob('.zed-install-*')) or list(root.glob('.zed-crates-*')):
            raise RuntimeError('staging leak')

    install('../escape', b'invalid binary name')
    install('consumer')
    exe = root / 'zed-rust-bin/consumer'
    if subprocess.check_output([exe], cwd=root, timeout=10) != b'42\n':
        raise RuntimeError('wrong installed executable output')
    install('consumer', b'destination exists')
    if (root / '.cargo').exists() or (root / 'zed-vendor').exists():
        raise RuntimeError('unexpected project changes')
    print('PASS frozen Cargo binary install RESULT:42 and no-clobber')
    invoke(root, os.environ)
    invoke(root, os.environ, "destination exists")
    (root / '.cargo').mkdir()
    (root / '.cargo/config.toml').write_text(
        '[source.crates-io]\nreplace-with="zed"\n[source.zed]\ndirectory="zed-vendor"\n')
    env = dict(os.environ, CARGO_HOME=str(root/'empty'), CARGO_NET_OFFLINE="true",
               CARGO_TARGET_DIR=str(root/'target'))
    cmd = ['cargo', 'run', '--offline', '--locked', '--quiet']
    result = subprocess.run(cmd, env=env, cwd=root, check=True, capture_output=True, timeout=90)
    if result.stdout != b'42\n' or (root/'Cargo.lock').read_text() != lock:
        raise RuntimeError("unexpected consumer result")
    source = root / 'zed-vendor/itoa-1.0.18/src/lib.rs'
    source.write_bytes(source.read_bytes()+b'\n')
    env['CARGO_TARGET_DIR'] = str(root/'fresh')
    result = subprocess.run(cmd, env=env, cwd=root, capture_output=True, timeout=90)
    if result.returncode == 0 or b'checksum' not in result.stderr:
        raise RuntimeError("Cargo did not reject modified source", result.stderr)
    print('PASS real offline consumer, collision refusal and tamper rejection')

for case in ['checksum mismatch', 'unsupported source', 'invalid archive path',
             'expected regular file', 'identity mismatch', 'duplicate package']:
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        blob = root/'itoa-1.0.18.crate'
        with tarfile.open(blob, 'w:gz') as archive:
            data = b'[package]\nname="wrong"\nversion="1.0.18"'
            name = '../outside' if case == 'invalid archive path' else 'Cargo.toml'
            member = tarfile.TarInfo('itoa-1.0.18/'+name)
            if case == 'expected regular file':
                member.type = tarfile.SYMTYPE
                member.linkname = '../outside'
                archive.addfile(member)
            else:
                member.size = len(data)
                archive.addfile(member, io.BytesIO(data))
        doc = lock.replace(sri, hashlib.sha256(blob.read_bytes()).hexdigest())
        if case == 'checksum mismatch':
            doc = lock
        if case == 'unsupported source':
            doc = doc.replace('github.com', 'example.invalid')
        if case == 'duplicate package':
            doc += doc[doc.rindex('[[package]]'):]
        (root/'Cargo.lock').write_text(doc)
        invoke(root, dict(os.environ, ZED_CRATE_DIR=tmp), case)
        if (root/'zed-vendor').exists() or (root/'outside').exists():
            raise RuntimeError('partial publication')
        print('PASS', case)
