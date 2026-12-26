from pathlib import Path
import subprocess as sp, hashlib, zipfile, tarfile, io, re, sys, os, shutil
V='1.1.1-beta.1'
D=Path('../handoff111')
P='Voxel-1.1.1-Beta1'
D.mkdir(exist_ok=True)
Path('../check').mkdir(exist_ok=True)
if Path('BETA_REVISION.txt').is_file():
    rev=re.search(r'^Commit ([a-f0-9]{40})$',Path('BETA_REVISION.txt').read_text(),re.M)[1]
else:
    rev=sp.check_output(['git','rev-parse','HEAD'],text=True).strip()
def digest(data):
    return hashlib.sha256(data).hexdigest()

if 'source' in sys.argv:
    files=sp.check_output(['git','-c','core.quotePath=false','ls-tree','-r','--name-only','HEAD'],text=True).splitlines()
    assert not any(x.lower().endswith(('.log','.vxl','.dcm','.key','.pem','.pyc')) for x in files)
    checks=[]
    base=P+'-FULL-SOURCE'
    dest=D/(base+'.zip')
    with zipfile.ZipFile(dest,'w',zipfile.ZIP_DEFLATED,compresslevel=9) as z:
        for name in files:
            assert not Path(name).is_symlink()
            data=sp.check_output(['git','show','HEAD:'+name])
            assert data==Path(name).read_bytes(),name
            checks.append(digest(data)+'  '+name+'\n')
            z.writestr(base+'/'+name,data)
        z.writestr(base+'/SOURCE_MANIFEST.sha256',''.join(checks))
        z.writestr(base+'/BETA_REVISION.txt',f'Version {V}\nBranch release/1.1.1\nCommit {rev}\nBase c20d9661b5f282a6daa2b889472cf6ef83251dcf\nSOURCE_REVISION.txt and WBVR_02_SOURCE_MANIFEST.sha256 refer to a historical milestone.\n')
    with zipfile.ZipFile(dest) as z:
        assert not z.testzip()
        for row in z.read(base+'/SOURCE_MANIFEST.sha256').decode().splitlines():
            h,n=row.split('  ',1)
            assert digest(z.read(base+'/'+n))==h
    print(len(checks),'source files verified')
    sys.exit()

common={name:Path(name.replace('docs/FidelityFX','docs/licenses/FidelityFX')).read_bytes() for name in Path('packaging/linux/files.txt').read_text().splitlines()[4:]}
common['BETA.txt']=(f'Voxel {V} / {rev}\nТолько техническая проверка на синтетических или обезличенных данных. Используйте копию Vault. Не заменяйте стабильную установку.\nTechnical evaluation only. Use synthetic or de-identified studies and a copy of the Vault. Extract into a separate directory.\n').encode()
win=Path('target/x86_64-pc-windows-gnu/release/voxel-dicom.exe')
linux=Path('target/x86_64-unknown-linux-gnu/release/voxel-dicom')
def imports(path):
    out=sp.check_output(['x86_64-w64-mingw32-objdump','-p',path],text=True)
    return set(re.findall(r'DLL Name: (\S+)',out))
if 'windows' in sys.argv:
    files=dict(common)
    files['Voxel-Beta.exe']=win.read_bytes()
    queue=[win]
    while queue:
        thing=queue.pop()
        dlls=imports(thing)
        print(thing.name, sorted(dlls))
        for dll in dlls:
            if dll.startswith(('libgcc','libstdc++','libwinpthread','libssp','libatomic')) and dll not in files:
                orig=Path(sp.check_output(['x86_64-w64-mingw32-g++','-print-file-name='+dll],text=True).strip())
                if not orig.is_file(): orig=next(Path('../ming/usr').rglob(dll))
                copy=Path('../check')/dll
                sp.run(['x86_64-w64-mingw32-strip','--strip-unneeded','-o',copy,orig],check=True)
                files[dll]=copy.read_bytes()
                queue.append(copy)
    files['licenses/mingw-w64.txt']=next(p for p in (Path('../ming/usr/share/doc/mingw-w64-common/copyright'),Path('/usr/share/doc/mingw-w64-common/copyright')) if p.is_file()).read_bytes()
    files['licenses/gcc-runtime.txt']=Path('/usr/share/doc/gcc-14-base/copyright').read_bytes()
    dest=D/(P+'-Windows-x64-Portable.zip')
    with zipfile.ZipFile(dest,'w',zipfile.ZIP_DEFLATED,compresslevel=9) as z:
        for name,data in files.items():
            z.writestr(P+'/'+name,data)
    with zipfile.ZipFile(dest) as z:
        assert not z.testzip() and z.read(P+'/Voxel-Beta.exe')==win.read_bytes()
if 'linux' in sys.argv:
    files=dict(common)
    files['voxel-beta']=linux.read_bytes()
    desktop=Path('packaging/flatpak/org.voxeldicom.Viewer.desktop').read_text().replace('Name=Voxel\n','Name=Voxel Beta\n').replace('Name[ru]=Voxel\n','Name[ru]=Voxel Beta\n').replace('org.voxeldicom.Viewer','org.voxeldicom.Viewer.Beta').replace('MimeType=application/dicom;\n','')
    files['org.voxeldicom.Viewer.Beta.desktop']=desktop.replace('Exec=voxel %F','Exec=voxel-beta %F').encode()
    files['org.voxeldicom.Viewer.Beta.png']=Path('platform/android/res/drawable-nodpi/voxel.png').read_bytes()
    tar=Path('../linux111.tar')
    with tarfile.open(tar,'w') as archive:
        for name,data in files.items():
            info=tarfile.TarInfo(P+'/'+name)
            info.size=len(data)
            info.mode=0o755 if name=='voxel-beta' else 0o644
            archive.addfile(info,io.BytesIO(data))
    dest=D/(P+'-Linux-x64.tar.zst')
    sp.run(['zstd','-T1','-12','-f',tar,'-o',dest],check=True)
    sp.run(['zstd','-t',dest],check=True)
    root=Path('../check')
    root.mkdir(exist_ok=True)
    sp.run(['tar','--zstd','-xf',dest,'-C',root],check=True)
    exe=root/P/'voxel-beta'
    assert exe.read_bytes()==linux.read_bytes()
    sp.run([exe,'--voxel-check='+V],check=True)
    assert sp.run([exe,'--voxel-check=1.0.0']).returncode==1
    print(sp.check_output(['ldd',exe],text=True))
