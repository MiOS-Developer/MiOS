#!/usr/bin/env python3
# AI-hint: Checks that mios-owui-install-skills exports exactly the shipped skill packages from their authoritative trees, by the configuration its caller may set, and that first boot and the image build keep them. The rest of the program is tested in its Rust module.
# AI-related: usr/libexec/mios/mios-owui-install-skills, usr/share/mios/mios.toml [owui.skills], .agents/skills, usr/share/mios/hermes/skills, src/mios-rs/mios-runtime/src/port/mios_owui_install_skills.rs
import json
import os
from pathlib import Path
import subprocess
import tempfile
import tomllib
import unittest

ROOT=Path(__file__).resolve().parents[1]
VENDOR=ROOT/'usr/share/mios/mios.toml'
CONFIG=tomllib.loads(VENDOR.read_text())
POLICY=CONFIG['owui']['skills']
AUTHORITATIVE=('.agents/skills','usr/share/mios/hermes/skills')


class CanonicalSkills(unittest.TestCase):
    def export(self,own=''):
        """The shipped packages, exported by a caller whose own configuration file holds `own`."""
        with tempfile.TemporaryDirectory() as temp:
            absent,user=temp+'/absent',temp+'/user.toml'
            Path(user).write_text(own)
            env={k:v for k,v in os.environ.items() if not k.startswith('MIOS_') or k in ('MIOS_MIOSD_BIN','MIOS_NATIVE_BIN_DIR')}
            env|={'MIOS_VENDOR_TOML':str(VENDOR),'MIOS_HOST_TOML':absent,'MIOS_USER_TOML':user,
                  'MIOS_VENDOR_TOML_D':absent,'MIOS_HOST_TOML_D':absent,'MIOS_USER_TOML_D':absent}
            done=subprocess.run([ROOT/'tools/lib/miosd.sh','mios-owui-install-skills','--export','--root',ROOT],
                                env=env,capture_output=True,text=True,timeout=60)
        if done.returncode==127:
            self.skipTest(done.stderr.strip())
        return done

    def test_ship_exact12_and_all_supporting_files_without_body_in_summary(self):
        self.assertEqual(POLICY['source_dirs'],['/'+d for d in AUTHORITATIVE])
        done=self.export()
        self.assertEqual(done.returncode,0,done.stderr)
        catalog=json.loads(done.stdout)
        self.assertEqual(len(catalog),12)
        self.assertEqual(sum(len(p['files']) for p in catalog),73)
        for p,slug in zip(catalog,POLICY['catalog']):
            self.assertEqual(p['id'],POLICY['id_prefix']+slug)
            self.assertLessEqual(len(p['description']),POLICY['summary_characters'])
            # Read from the authoritative tree that owns the slug, never an export snapshot.
            owners=[d for d in AUTHORITATIVE if (ROOT/d/slug).is_dir()]
            self.assertEqual(len(owners),1,slug)
            for f in p['files']:
                self.assertEqual(f['content'],(ROOT/owners[0]/slug/f['path']).read_text())
            self.assertTrue(p['is_active'])
        dev=next(p for p in catalog if p['id']=='mios-dev-loop')
        self.assertEqual(len(dev['files']),59)
        # Merged skills keep their per-topic references/ files.
        files={p['id']:sorted(f['path'] for f in p['files']) for p in catalog}
        self.assertEqual(files['mios-desktop-control'],['SKILL.md','references/linux.md','references/windows.md'])
        self.assertEqual(files['mios-find-and-launch'],['SKILL.md','references/locate-and-examples.md'])
        self.assertIn('references/protocol.md',files['mios-dev-loop'])
        self.assertNotIn('files',dev['meta'])
        self.assertNotIn('content',dev['meta'])

    def test_the_operators_own_file_decides_for_the_operator_but_never_for_root(self):
        done=self.export('[owui.skills]\ncatalog=["foreign"]\n')
        if os.geteuid()==0:
            self.assertEqual([p['id'] for p in json.loads(done.stdout)],[POLICY['id_prefix']+slug for slug in POLICY['catalog']])
        else:
            self.assertEqual((done.returncode,done.stdout),(1,''))
            self.assertIn('foreign',done.stderr)

    def test_source_and_hook_persist_but_never_bind_all_skill_bodies(self):
        hook=(ROOT/'usr/libexec/mios/mios-hermes-firstboot').read_text()
        self.assertIn('timeout 180 /usr/libexec/mios/mios-owui-install-skills --apply',hook)
        self.assertIn('reconcile read-only before retry',hook)
        source=(ROOT/'tools/native/mios-gen/src/source_stage.rs').read_text()
        preserved=source.split('pub const PRESERVED_PREFIXES:',1)[1].split('];',1)[0]
        self.assertNotIn('"SKILLS"',preserved)
        self.assertIn('mios-gen source-stage',(ROOT/'Containerfile').read_text())
        self.assertIn('tests/test-owui-canonical-skills.py',CONFIG['ci']['tiers']['unit'])


if __name__=='__main__':unittest.main()
