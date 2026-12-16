"""Package an already-built pair. Signing is a separate offline operation."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
os.chdir(ROOT)
VERSION = tomllib.loads(Path('Cargo.toml').read_text())['package']['version']
DIST = ROOT / 'dist'
FILES = Path('packaging/linux/files.txt').read_text().splitlines()


def digest(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def linux(stage, out):
    shutil.copyfile('target/release/voxel-dicom', stage / 'voxel')
    (stage / '.universal').write_text(VERSION + '\n')
    shutil.copyfile('packaging/flatpak/org.voxeldicom.Viewer.desktop', stage / FILES[2])
    shutil.copyfile('platform/android/res/drawable-nodpi/voxel.png', stage / FILES[3])
    archive = stage.parent / 'payload.tar'
    with tarfile.open(archive, 'w', format=tarfile.USTAR_FORMAT) as tar:
        for name in FILES:
            path = stage / name
            info = tarfile.TarInfo('Voxel/' + name)
            info.mode = 0o755 if name == 'voxel' else 0o644
            info.size = path.stat().st_size
            with path.open('rb') as stream:
                tar.addfile(info, stream)
    subprocess.run(['zstd', '-T1', '-12', '-f', archive, '-o', out], check=True)


def windows(stage, out):
    shutil.copyfile('target/x86_64-pc-windows-gnullvm/release/voxel-dicom.exe', stage / 'Voxel.exe')
    runtime = Path(os.environ['LLVM_MINGW']) / 'x86_64-w64-mingw32/bin'
    for name in ['libc++.dll', 'libunwind.dll']:
        shutil.copyfile(runtime / name, stage / name)
    subprocess.run(['makensis', '-V3', f'-DVERSION={VERSION}',
                    '-DNUMERIC=' + VERSION.split('-')[0].split('+')[0],
                    f'-DOUTPUT={out}', f'-DPAYLOAD={stage}',
                    f'-DICON={ROOT}/assets/voxel.ico', 'packaging/windows/Voxel.nsi'], check=True)


def main():
    DIST.mkdir(exist_ok=True)
    records = []
    for system, suffix, package in [('windows', 'setup.exe', windows), ('linux', '.tar.zst', linux)]:
        filename = f'Voxel-{VERSION}-{system}-x64' + ('-' if system == 'windows' else '') + suffix
        out = DIST / filename
        with tempfile.TemporaryDirectory() as temp:
            stage = Path(temp) / 'Voxel'
            for name in FILES[4:]:
                dest = stage / name
                dest.parent.mkdir(parents=True, exist_ok=True)
                src = 'docs/licenses/FidelityFX-FSR-MIT.txt' if name.endswith('MIT.txt') else name
                shutil.copyfile(src, dest)
            for name in ['README.md', 'README_RU.md']:
                text = (stage / name).read_text()
                for link in ['packaging/README.md', 'RELEASE_1.0_REPORT.md', 'docs/RELEASE.md', 'SECURITY.md']:
                    text = text.replace(f'({link})', f'(https://github.com/Nick-Rashevsky/voxel/blob/v{VERSION}/{link})')
                (stage / name).write_text(text)
            package(stage, out)
        records.append(dict(os=system, arch='x86_64', name=filename,
                            size=out.stat().st_size, sha256=digest(out)))
    changes = Path('CHANGELOG.md').read_text().split('## ' + VERSION + ' ', 1)[1].split('\n## ', 1)[0].strip()
    manifest = dict(version=VERSION, changes=changes, artifacts=records)
    (DIST / 'manifest.json').write_text(json.dumps(manifest, indent=2) + '\n')
    (DIST / 'SHA256SUMS.txt').write_text(''.join(f"{r['sha256']}  {r['name']}\n" for r in records))


if __name__ == '__main__':
    main()
