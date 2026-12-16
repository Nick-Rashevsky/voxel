"""Verify an offline Voxel release using Python 3.11+ and OpenSSL 3."""
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile


def verify(folder, version, public_hex):
    if not re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+(?:-[a-zA-Z0-9.-]+)?', version):
        raise ValueError('Specify the exact expected version without v')
    public = bytes.fromhex(public_hex)
    if len(public) != 32:
        raise ValueError('Expected 32-byte Ed25519 public key')
    manifest = folder / 'manifest.json'
    signature = folder / 'manifest.json.sig'
    with tempfile.TemporaryDirectory() as temp:
        key = Path(temp) / 'public.der'
        key.write_bytes(bytes.fromhex('302a300506032b6570032100') + public)
        subprocess.run(['openssl', 'pkeyutl', '-verify', '-pubin', '-keyform', 'DER',
                        '-inkey', key, '-rawin', '-in', manifest, '-sigfile', signature],
                       check=True)
    data = json.loads(manifest.read_bytes())
    if data['version'] != version or len(data['artifacts']) != 2:
        raise ValueError('Wrong version or incomplete release')
    for system, suffix in [('linux', 'linux-x64.tar.zst'), ('windows', 'windows-x64-setup.exe')]:
        name = f'Voxel-{version}-{suffix}'
        asset = next(a for a in data['artifacts'] if a['os'] == system)
        path = folder / name
        if asset['name'] != name or asset['arch'] != 'x86_64' or path.is_symlink():
            raise ValueError(name)
        with path.open('rb') as stream:
            digest = hashlib.file_digest(stream, 'sha256').hexdigest()
        if path.stat().st_size != asset['size'] or digest != asset['sha256']:
            raise ValueError(name)
        print('Verified', name)


if __name__ == '__main__':
    if len(sys.argv) != 4:
        sys.exit('Usage: python tools/verify.py DIRECTORY EXPECTED_VERSION TRUSTED_PUBLIC_HEX')
    verify(Path(sys.argv[1]), sys.argv[2], sys.argv[3])
