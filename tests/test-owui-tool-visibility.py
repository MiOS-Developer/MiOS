# AI-hint: How MiOS AI is set up on an installed machine: its launcher, microphone and model addresses, and the scripts around mios-owui-apply-system-prompt (whose own rules are tested in its Rust module).
# AI-related: usr/share/mios/mios.toml [owui]
import json
from pathlib import Path
import subprocess
import tempfile
import tomllib
import unittest

ROOT=Path(__file__).resolve().parents[1]


class MiosAiOnAnInstalledMachine(unittest.TestCase):
    """What a person at the machine opens, and what keeps it answering after an update."""

    @classmethod
    def setUpClass(cls):
        cls.config=tomllib.loads((ROOT/'usr/share/mios/mios.toml').read_text())

    def test_mios_ai_has_a_pinned_launcher_that_opens_the_chat(self):
        launchers=self.config['desktop']['launchers']
        chat=[name for name,entry in launchers.items() if entry['title']=='MiOS AI']
        self.assertEqual([launchers[name]['port_key'] for name in chat],['open_webui'])
        self.assertIn(chat[0],self.config['theme']['shell']['dock_pinned'])

    def test_the_microphone_uses_the_local_speech_service(self):
        env=dict(row.strip('"').split('=',1) for row in self.config['containers']['mios-open-webui']['Container']['Environment'])
        self.assertEqual(env.get('AUDIO_STT_ENGINE'),'openai')
        self.assertEqual(env.get('AUDIO_STT_OPENAI_API_BASE_URL'),env['OPENAI_API_BASE_URL'])

    def test_the_terminal_coding_assistant_reaches_the_local_models(self):
        for path in ('usr/share/mios/opencode/opencode.json','etc/mios/opencode/opencode.json'):
            with self.subTest(path=path):
                address=json.loads((ROOT/path).read_text())['provider']['local']['options']['baseURL']
                self.assertEqual(address,f"http://localhost:{self.config['ports']['llm_light']}/v1")

    def test_no_launcher_opens_an_api_base(self):
        # GET /v1 on the Hermes gateway is a bare 404.
        self.assertEqual([name for name,entry in self.config['desktop']['launchers'].items()
                          if str(entry.get('path','')).rstrip('/').endswith('/v1')],[])


class CompatibilityInstaller(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)

    def test_compatibility_installer_delegates_and_firstboot_retains_native_tools(self):
        script = (ROOT/'usr/libexec/mios/mios-owui-install-pipe').read_text()
        stub = Path(self.tmp.name)/'canonical-helper'
        stub.write_text('#!/bin/sh\nprintf "%s\\n" "$@"\nexit 7\n')
        stub.chmod(0o755)
        projected = Path(self.tmp.name)/'compat-installer'
        projected.write_text(script.replace('/usr/libexec/mios/mios-owui-apply-system-prompt',str(stub)))
        run = subprocess.run(['bash',str(projected),'--identity-plan'],capture_output=True,text=True)
        self.assertEqual(run.returncode,7)
        self.assertEqual(run.stdout.strip(),'--identity-plan')
        self.assertNotIn('api_key',script)
        self.assertNotIn('sqlite3',script)
        firstboot = (ROOT/'usr/libexec/mios/mios-hermes-firstboot').read_text()
        self.assertLess(firstboot.index('if [[ -x /usr/libexec/mios/mios-owui-bootstrap-admin'),
                        firstboot.index('if [[ -x /usr/libexec/mios/mios-owui-install-pipe'))
        for name in ('mios-owui-install-tools','mios-owui-install-computer-use'):
            self.assertIn(name,firstboot)


if __name__=='__main__':unittest.main(verbosity=2)
