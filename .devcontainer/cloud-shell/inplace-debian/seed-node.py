#!/usr/bin/env python3
# AI-hint: Seed the exact public npm locks without replacing any existing user file.
"""Seed the exact public npm locks without replacing any existing user file."""
from pathlib import Path

source = Path(__file__).resolve().parent
target = Path('/workspace/mios-inplace-dev/node')
target.mkdir(parents=True, exist_ok=True)
for name in ['package.json', 'package-lock.json']:
    destination = target/name
    expected = (source/name).read_bytes()
    if destination.is_symlink():
        raise SystemExit('Refusing symlinked npm control file: ' + str(destination))
    if destination.exists():
        if destination.read_bytes() != expected:
            raise SystemExit('No-clobber conflict: ' + str(destination))
    else:
        with destination.open('xb') as output:
            output.write(expected)
