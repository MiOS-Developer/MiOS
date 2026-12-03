#!/usr/bin/env python3
"""Native-policy fixture and real shell helper; never modify the host policy."""
import json
import os
import pathlib
import re
import shlex
import subprocess
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
POLICY = json.loads((ROOT / 'tests/fixtures/selinux-rdp/native-policy.json').read_text())


class SelinuxRdp(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix='mios-selinux-rdp-')
        self.directory = pathlib.Path(self.tmp.name)
        self.state_file = self.directory / 'state.json'
        self.state = {'all': POLICY['base_port_table'], 'local': '', 'port': '8340',
                      'mode': 'Enforcing', 'allow': POLICY['daemon_bind_allow'], 'actions': []}
        mock = '''#!/usr/bin/env python3
import json,os,pathlib,sys
p=pathlib.Path(os.environ['MIOS_RDP_POLICY_FIXTURE']);s=json.loads(p.read_text());a=sys.argv[1:]
name=pathlib.Path(sys.argv[0]).name
if name=='getenforce':print(s['mode'])
elif name=='getter':
 if a==['remote.gnome','port_key']:print('rdp_gnome')
 elif a==['ports','rdp_gnome']:print(s['port'])
 else:sys.exit(2)
elif name=='sesearch':print(s['allow'])
elif name=='semanage':
 if a==['port','-l']:print(s['all'])
 elif a==['port','-C','-l']:print(s['local'])
 elif len(a)==7 and a[:6]==['port','-a','-t','gnome_remote_desktop_port_t','-p','tcp']:
  s['actions'].append(a);entry='gnome_remote_desktop_port_t tcp '+a[6]+'\\n'
  s['all']+=entry;s['local']+=entry;p.write_text(json.dumps(s))
 else:sys.exit(3)
else:sys.exit(4)
'''
        for name in ['getenforce', 'getter', 'sesearch', 'semanage']:
            path = self.directory / name
            path.write_text(mock)
            path.chmod(0o755)

    def tearDown(self):
        self.tmp.cleanup()

    def helper(self):
        self.state_file.write_text(json.dumps(self.state))
        env = {**os.environ, 'PATH': str(self.directory) + os.pathsep + os.environ['PATH'],
               'MIOS_RDP_POLICY_FIXTURE': str(self.state_file)}
        result = subprocess.run(['bash', '-c', 'source "$1"; mios_selinux_rdp_port "$2"',
                                 'mios-selinux-rdp', str(ROOT / 'usr/lib/mios/selinux-rdp.sh'),
                                 str(self.directory / 'getter')], env=env, text=True,
                                capture_output=True, timeout=15)
        self.state = json.loads(self.state_file.read_text())
        return result

    def test_ssot_port_is_added_once_then_idempotent(self):
        self.assertEqual(self.helper().returncode, 0)
        self.assertEqual(self.helper().returncode, 0)
        self.assertEqual(self.state['actions'], [['port', '-a', '-t',
                         'gnome_remote_desktop_port_t', '-p', 'tcp', '8340']])

    def test_other_ssot_port_is_resolved_without_a_baked_address(self):
        self.state['port'] = '14567'
        self.assertEqual(self.helper().returncode, 0)
        self.assertEqual(self.state['actions'][0][-1], '14567')

    def test_foreign_exact_or_range_ownership_is_preserved(self):
        for table, row in [('all', 'http_port_t tcp 8330-8350\n'),
                           ('local', 'http_port_t tcp 8340\n'),
                           ('local', 'unreserved_port_t tcp 8330-8350\n')]:
            with self.subTest(table=table, row=row):
                self.state['all'] = POLICY['base_port_table']
                self.state['local'] = ''
                self.state[table] += row
                self.assertNotEqual(self.helper().returncode, 0)
                self.assertEqual(self.state['actions'], [])

    def test_existing_native_owned_range_is_not_changed(self):
        self.state['all'] += 'gnome_remote_desktop_port_t tcp 8330-8350\n'
        self.state['local'] = 'gnome_remote_desktop_port_t tcp 8330-8350\n'
        self.assertEqual(self.helper().returncode, 0)
        self.assertEqual(self.state['actions'], [])

    def test_invalid_ports_and_missing_native_permission_fail_before_write(self):
        for value in ['', '0', '65536', '8340;touch /tmp/unwanted', 'port-name']:
            with self.subTest(value=value):
                self.state['port'] = value
                self.assertNotEqual(self.helper().returncode, 0)
                self.assertEqual(self.state['actions'], [])
        self.state['port'] = '8340'
        self.state['allow'] = ''
        self.assertNotEqual(self.helper().returncode, 0)
        self.assertEqual(self.state['actions'], [])

    def test_disabled_selinux_has_no_policy_mutation(self):
        self.state['mode'] = 'Disabled'
        self.assertEqual(self.helper().returncode, 0)
        self.assertEqual(self.state['actions'], [])

    def test_native_state_mapping_and_legacy_negative_control(self):
        source = (ROOT / 'automation/38-selinux.sh').read_text()
        entries = source.split("done <<'EOSEM'", 1)[1].split('\nEOSEM', 1)[0]

        def state_type(commands):
            result = POLICY['native_state_type']
            for line in commands.splitlines():
                args = shlex.split(line)
                if args[:1] == ['fcontext'] and re.fullmatch(args[-1],
                        '/var/lib/gnome-remote-desktop/.local/share/gnome-remote-desktop'):
                    result = args[args.index('-t') + 1]
            return result

        self.assertIn(state_type(entries), POLICY['daemon_writable_state_types'])
        legacy = entries + "\nfcontext -a -t xdm_var_lib_t '/var/lib/gnome-remote-desktop(/.*)?'"
        self.assertNotIn(state_type(legacy), POLICY['daemon_writable_state_types'])


class ModelStoreLabelTests(unittest.TestCase):
    STORE = '/var/lib/mios/llamacpp/models'

    @staticmethod
    def label(commands, path):
        result = None
        for line in commands.splitlines():
            args = shlex.split(line)
            if args[:1] == ['fcontext'] and re.fullmatch(args[-1], path):
                result = args[args.index('-t') + 1]
        return result

    def test_relabel_keeps_the_model_store_readable_by_the_lanes(self):
        source = (ROOT / 'automation/38-selinux.sh').read_text()
        entries = source.split("done <<'EOSEM'", 1)[1].split('\nEOSEM', 1)[0]
        for path in (self.STORE, self.STORE + '/granite-4.1-8b.gguf'):
            self.assertEqual(self.label(entries, path), 'container_ro_file_t', path)
        # Writable lane state beside the store keeps its private container label.
        self.assertIsNone(self.label(entries, '/var/lib/mios/llamacpp/slots'))
        without = '\n'.join(l for l in entries.splitlines() if 'llamacpp' not in l)
        self.assertIsNone(self.label(without, self.STORE))


if __name__ == '__main__':
    unittest.main()
