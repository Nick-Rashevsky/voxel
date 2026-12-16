"""Rebuild the Voxel desktop notices with Python 3.11+, offline Cargo and extracted crates.
Set RUST_NOTICES and LLVM_NOTICES to the matching standard-library HTML and LLVM LICENSE.TXT.
"""
from pathlib import Path
import zipfile,re,tomllib,subprocess,os

reg=Path(os.environ['CARGO_HOME'])/'registry/src'
d={}
for label,target in [('Linux','x86_64-unknown-linux-gnu'),('Windows','x86_64-pc-windows-gnullvm')]:
    rows=subprocess.check_output(['cargo','tree','--locked','--offline','--features','jpeg-ls',
        '--target',target,'--edges','normal,build','--prefix','none','--format','{p}@@{l}'],text=True)
    for line in sorted(set(rows.replace(' (*)','').splitlines())):
        if line.startswith('voxel-dicom '):continue
        name,v=line.split('@@')
        name=name.split(' (')[0].replace(' v','-')
        crate,=reg.glob('*/'+name)
        meta=tomllib.loads((crate/'Cargo.toml').read_text())['package']
        assert meta.get('license')==v,name
        d.setdefault(name,[v,meta.get('repository',''),[],crate])[2].append(label)
header="""Voxel Desktop 0.9.0-beta.2 • GPL-3.0-only
This software is based in part on the work of the Independent JPEG Group.
Third-party works retain their respective copyrights and licences.
See licenses/third-party.zip for original notices, fonts, Rust, LLVM and theme terms.
Inventory includes build-time dependencies for both desktop targets with jpeg-ls.
Legacy slash-separated alternatives in Cargo metadata are preserved as supplied.
For dual MIT OR Apache-2.0 packages, redistribution may use Apache-2.0.
Fonts are redistributed unchanged under their own terms, including the Ubuntu Font Licence.
A dash in the notices column means the crate ships no separate matched licence file.
Consult the Cargo.toml attribution, upstream and the common texts in the notice archive.
This inventory is not a certificate of compliance.

Package | SPDX as declared | Targets | Notices | Upstream
"""
extras={'rust/std.html':os.environ['RUST_NOTICES'],'llvm/LICENSE.TXT':os.environ['LLVM_NOTICES'],
        'fonts/Cantarell-OFL.txt':'packaging/linux/Cantarell-OFL.txt','themes/NOTICE.md':'docs/THEME-LICENSES.md',
        'FidelityFX-FSR-MIT.txt':'docs/licenses/FidelityFX-FSR-MIT.txt'}
for key in ('Apache-2.0','BSL-1.0','CC0-1.0'):
    extras['common/'+key+'.txt']='/usr/share/common-licenses/'+key
rows=[]
Path('licenses').mkdir(exist_ok=True)
with zipfile.ZipFile('licenses/third-party.zip','w') as z:
    def add(name,path):
        z.writestr(zipfile.ZipInfo(name),Path(path).read_bytes(),compress_type=zipfile.ZIP_DEFLATED)
    for key,value in extras.items():add(key,value)
    for name,(v,repo,targets,p) in sorted(d.items()):
        files=[f for f in sorted(p.rglob('*')) if f.is_file() and
               (re.match(r'^(licen[cs]e|notice|copyright|copying|unlicen[cs]e|ofl|ufl)([-._].*)?$',f.name,re.I)
                or ('fonts' in f.parts and f.suffix=='.txt'))]
        for f in files:add(name+'/'+str(f.relative_to(p)),f)
        if not files:add(name+'/Cargo.toml',p/'Cargo.toml')
        rows.append(' | '.join((name,v,','.join(targets),str(len(files)) if files else '-',repo)))
Path('THIRD_PARTY_LICENSES').write_text(header+'\n'.join(rows)+'\n')
print(len(rows),'packages')
