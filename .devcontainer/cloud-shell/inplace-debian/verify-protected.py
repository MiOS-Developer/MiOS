#!/usr/bin/env python3
# AI-hint: Compares the protected host files with the baseline recorded before the in-place Debian setup.
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys

P=Path('/workspace/mios-inplace-dev')
b=json.loads((P/'protected-baseline.json').read_text())
assert os.getuid()==b['uid']==1000
assert os.path.expanduser('~')==b['home']
for path,digest in b['files'].items():
    assert hashlib.sha256(Path(path).read_bytes()).hexdigest()==digest, path
assert not Path('/.git').exists()
approved_path=P/'authorized-source-changes.json'
approved=json.loads(approved_path.read_text()) if approved_path.exists() else {}
for name in ['MiOS','mios-bootstrap','-dev-loop','mios-micro']:
    out=subprocess.check_output(['git','-C','/workspace/'+name,'status','--porcelain=v1','--untracked-files=all'],text=True)
    expected=[]
    if name=='MiOS':
        for path in approved:
            tracked=subprocess.run(['git','-C','/workspace/MiOS','ls-files','--error-unmatch','--',path],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL).returncode==0
            expected.append((' M ' if tracked else '?? ')+path)
    assert sorted(out.splitlines())==sorted(expected), (name,out)
    if name=='MiOS':
        for path,digest in approved.items():
            assert hashlib.sha256((Path('/workspace/MiOS')/path).read_bytes()).hexdigest()==digest, path
if '--negative' in sys.argv:
    # A planted digest fault must fail the same invariant comparison.
    assert hashlib.sha256(Path('/etc/os-release').read_bytes()).hexdigest()=='0'*64
print('PASS: UID/home, identity files, DNS and CA unchanged; checkouts match the exact authorized source changes; no root .git.')
