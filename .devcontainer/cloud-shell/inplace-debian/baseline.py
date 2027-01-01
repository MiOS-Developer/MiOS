#!/usr/bin/env python3
# AI-hint: Validate this development profile and record only non-secret host invariants.
"""Validate this development profile and record only non-secret host invariants."""
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess

P = Path('/workspace/mios-inplace-dev')
bundle = Path(__file__).resolve().parent
source = Path('/workspace/MiOS')
for relative, digest in json.loads((bundle/'source-checksums.json').read_text()).items():
    if hashlib.sha256((source/relative).read_bytes()).hexdigest() != digest:
        raise SystemExit('Reviewed source does not match this setup bundle: ' + relative)
if os.getuid() != 1000 or platform.machine() != 'x86_64':
    raise SystemExit('This verified profile requires the existing UID 1000 on Linux amd64; no account changes are made.')
release = dict(line.split('=', 1) for line in Path('/etc/os-release').read_text().splitlines() if '=' in line)
if release.get('ID', '').strip('"') != 'debian' or release.get('VERSION_ID', '').strip('"') != '13':
    raise SystemExit('This source profile was validated for the managed Debian 13 shell.')
missing = [name for name in ['git', 'curl', 'tar', 'dpkg-deb', 'gpg', 'uv', 'node', 'npm', 'cc', 'make', 'pkgconf'] if not shutil.which(name)]
if missing:
    raise SystemExit('Required control-host tools missing: ' + ', '.join(missing))
if shutil.disk_usage('/workspace').free < 16 * 1024**3:
    raise SystemExit('Less than the conservative 16 GiB workspace safety reserve; installation stopped.')
if P.is_symlink():
    raise SystemExit('Refusing a symlinked development prefix')
P.mkdir(exist_ok=True)
if P.stat().st_uid != os.getuid() or P.stat().st_mode & 0o022:
    raise SystemExit('Development prefix must belong to this account and not be group/other writable')
paths = ['/etc/passwd', '/etc/group', '/etc/resolv.conf', '/etc/os-release', '/etc/ssl/certs/ca-certificates.crt']
baseline = P/'protected-baseline.json'
if not baseline.exists():
    data = {'uid': os.getuid(), 'home': os.path.expanduser('~'),
            'files': {p: hashlib.sha256(Path(p).read_bytes()).hexdigest() for p in paths},
            'source_head': subprocess.check_output(['git', '-C', '/workspace/MiOS', 'rev-parse', 'HEAD'], text=True).strip()}
    with baseline.open('x') as output:
        json.dump(data, output, indent=2)
        output.write('\n')
print('Debian development preflight passed; private credentials and network settings were not inspected.')
