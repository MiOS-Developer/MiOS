#!/usr/bin/env python3
# AI-hint: Unpacks the locked Debian packages of the in-place cloud shell profile into the user-owned prefix, checking each digest.
import hashlib
import json
import lzma
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import urllib.request

P = Path('/workspace/mios-inplace-dev')
D = P/'downloads'
for name, url in [('InRelease','https://deb.debian.org/debian/dists/trixie/InRelease'), ('Packages.xz','https://deb.debian.org/debian/dists/trixie/main/binary-amd64/Packages.xz')]:
    if not (D/name).exists():
        (D/name).write_bytes(urllib.request.urlopen(url, timeout=60).read())
(P/'gnupg').mkdir(mode=0o700, exist_ok=True)
subprocess.run(['gpg', '--batch', '--homedir', str(P/'gnupg'), '--no-default-keyring', '--keyring', '/usr/share/keyrings/debian-archive-keyring.gpg', '--verify', str(D/'InRelease')], check=True)
release = (D/'InRelease').read_text()
block = release.split('SHA256:\n',1)[1].split('\n\n',1)[0]
digest,size,_ = next(line.split() for line in block.splitlines() if line.strip().endswith('main/binary-amd64/Packages.xz'))
raw = (D/'Packages.xz').read_bytes()
assert len(raw)==int(size) and hashlib.sha256(raw).hexdigest()==digest
packages = {}
for stanza in lzma.decompress(raw).decode().split('\n\n'):
    row = dict(line.split(': ',1) for line in stanza.splitlines() if line and not line.startswith(' ') and ': ' in line)
    if row.get('Package') in ['tmux','libutempter0','pkgconf-bin']:
        packages[row['Package']] = row
for name,row in packages.items():
    dest = D/(name+'.deb')
    if not dest.exists(): dest.write_bytes(urllib.request.urlopen('https://deb.debian.org/debian/'+row['Filename'],timeout=60).read())
    blob = dest.read_bytes()
    assert len(blob)==int(row['Size']) and hashlib.sha256(blob).hexdigest()==row['SHA256']
    # Verify every existing dependency path before installing only missing files.
    marker = P/'debian'/('.verified-' + name)
    if marker.exists() and marker.read_text().strip() != row['SHA256']:
        raise SystemExit('No-clobber Debian package-version conflict: ' + name)
    with tempfile.TemporaryDirectory(prefix='mios-debian-package-') as temporary:
        stage=Path(temporary)
        subprocess.run(['dpkg-deb','-x',str(dest),str(stage)], check=True)
        root=P/'debian';root.mkdir(exist_ok=True)
        if root.is_symlink(): raise SystemExit('Refusing symlinked dependency prefix')
        missing=[]
        for source in sorted(stage.rglob('*')):
            target=root/source.relative_to(stage)
            for parent in target.parents:
                if parent.is_symlink():raise SystemExit('Dependency symlink ancestor: '+str(parent))
            if os.path.lexists(target):
                same=(target.is_symlink() and os.readlink(target)==os.readlink(source)) if source.is_symlink() else (
                    target.is_dir() and not target.is_symlink() if source.is_dir() else
                    target.is_file() and not target.is_symlink() and hashlib.sha256(target.read_bytes()).digest()==hashlib.sha256(source.read_bytes()).digest())
                if not same:raise SystemExit('No-clobber dependency conflict: '+str(target))
            else:missing.append((source,target))
        for source,target in missing:
            if source.is_symlink():
                link=os.readlink(source)
                if not (target.parent/link).resolve().is_relative_to(root.resolve()):
                    raise SystemExit('Refusing dependency link outside its prefix')
                target.symlink_to(link)
            elif source.is_dir():target.mkdir(exist_ok=True)
            else:shutil.copy2(source,target)
    if not marker.exists():marker.write_text(row['SHA256']+'\n')
(D/'debian-tool-packages.json').write_text(json.dumps(packages,indent=2)+'\n')
print('Debian release signature, metadata and package SHA256 verified')
