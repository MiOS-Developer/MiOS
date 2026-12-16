#!/usr/bin/env python3
"""Source-only tests: no network, services, credential files or home writes."""
import hashlib
import json
from pathlib import Path
import re
import subprocess
import tempfile
import unittest
import urllib.parse

B = Path(__file__).resolve().parent

class TestBundle(unittest.TestCase):
    def test_public_dependency_locks_and_source_checksums(self):
        lock = json.loads((B/'package-lock.json').read_text())
        self.assertEqual(lock['packages']['node_modules/opencode-ai']['version'], '1.19.6')
        for package in lock['packages'].values():
            if not package.get('resolved'): continue
            url = urllib.parse.urlsplit(package['resolved'])
            self.assertEqual((url.scheme, url.hostname), ('https', 'registry.npmjs.org'))
            self.assertIsNone(url.username)
            self.assertIsNone(url.password)
            self.assertTrue(package.get('integrity'))
        for line in (B/'python-requirements.lock').read_text().splitlines():
            if line and not line.startswith('#'):
                self.assertRegex(line, r'^[A-Za-z0-9_.\-\[\]]+==[A-Za-z0-9_.+\-]+$')
        for line in (B/'SHA256SUMS').read_text().splitlines():
            digest, name = line.split('  ',1)
            self.assertNotIn('/',name)
            self.assertEqual(hashlib.sha256((B/name).read_bytes()).hexdigest(), digest, name)

    def fixture(self, directory):
        prefix = Path(directory)/'prefix'
        prefix.mkdir()
        text = (B/'manage.py').read_text()
        old = "P = Path('/workspace/mios-inplace-dev')"
        self.assertIn(old, text)
        script = Path(directory)/'manage.py'
        text = text.replace("R = Path('/workspace/MiOS')", f"R = Path({str(B.parents[2])!r})")
        script.write_text(text.replace(old, f'P = Path({str(prefix)!r})'))
        return prefix, script

    def test_no_clobber_repeat_staging_and_rollback(self):
        with tempfile.TemporaryDirectory(prefix='mios-debian-review-') as directory:
            prefix, script = self.fixture(directory)
            (prefix/'bin').mkdir()
            (prefix/'bin/cargo').write_text('pre-existing user command\n')
            def run(mode):
                return subprocess.run(['python3',str(script),mode],capture_output=True)
            self.assertEqual(run('stage').returncode,2)
            entries=json.loads((prefix/'manifest.json').read_text())['entries']
            self.assertEqual(run('stage').returncode,2)
            self.assertEqual(json.loads((prefix/'manifest.json').read_text())['entries'],entries)
            (prefix/'bin/tmux').write_text('user-modified\n')
            self.assertEqual(run('rollback').returncode,1)
            self.assertEqual((prefix/'bin/tmux').read_text(),'user-modified\n')
            self.assertEqual((prefix/'bin/cargo').read_text(),'pre-existing user command\n')
            self.assertFalse((prefix/'bin/rustc').exists())

    def test_symlink_ancestor_cannot_redirect_writes(self):
        with tempfile.TemporaryDirectory(prefix='mios-debian-review-') as directory:
            prefix, script = self.fixture(directory)
            outside=Path(directory)/'outside';outside.mkdir()
            (prefix/'bin').symlink_to(outside)
            result=subprocess.run(['python3',str(script),'stage'],capture_output=True)
            self.assertNotEqual(result.returncode,0)
            self.assertIn(b'Refusing write beneath symlink ancestor',result.stderr)
            self.assertEqual(list(outside.iterdir()),[])

if __name__=='__main__': unittest.main()
