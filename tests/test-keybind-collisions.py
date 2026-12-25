#!/usr/bin/env python3
# AI-hint: Real-binary positive/negative verification of global keybind collisions and compositor projection drift.
# AI-related: src/mios-rs/mios-gate/src/keybinds.rs, usr/share/mios/keybinds/chord-vectors.json, usr/share/doc/mios/keybinds.md
import json
import os
import re
from pathlib import Path
import shutil
import subprocess
import tempfile
import tomllib
import unittest

ROOT = Path(os.environ.get('MIOS_TEST_ROOT', Path(__file__).resolve().parents[1]))
SSOT = ROOT / 'usr/share/mios/mios.toml'
LUA = ROOT / 'usr/share/mios/hyprland/hyprland.lua'
VECTORS = ROOT / 'usr/share/mios/keybinds/chord-vectors.json'


def gate():
    explicit = os.environ.get('MIOS_GATE')
    candidates = [Path(explicit)] if explicit else [ROOT / 'usr/libexec/mios/mios-gate', ROOT / 'usr/bin/mios-gate', ROOT / 'src/mios-rs/target/release/mios-gate', ROOT / 'src/mios-rs/target/debug/mios-gate']
    for path in candidates:
        if path.is_file() and os.access(path, os.X_OK):
            result = subprocess.run([str(path), 'no-such-check'], capture_output=True, text=True, timeout=5)
            if 'keybind-collisions' in result.stdout + result.stderr:
                return path
    raise AssertionError('required mios-gate with keybind-collisions is missing; set MIOS_GATE to the built binary')


# Every device column as "none": a fixture row written for one rule is then not also a coverage finding.
COLS = 'mouse="none"\ntouch="none"\ntouchpad="none"\ncontroller="none"\nconsole="none"\n'


# A fixture row running hypr:killactive states the console projection controller.nav.console_actions gives that action:
# console="none" would declare no VT projection while mios-inputd still dispatches one.
CLOSE_COLS = COLS.replace('console="none"', 'console={tmux="none",native="tmux:desktop close",plain="none"}')


def row(ident, chord, extra='', cols=COLS, action='exec:x'):
    return f'[[keybindings.global.bindings]]\nid="{ident}"\ntier=1\nchord="{chord}"\naction="{action}"\npassthrough=["vm-passthrough"]\n{cols}{extra}'


def run_gate(binary, root):
    return subprocess.run([str(binary), 'keybind-collisions', '--root', str(root)], capture_output=True, text=True, timeout=5)


class Contract(unittest.TestCase):
    def test_vectors_have_positive_and_negative_controls(self):
        cases = json.loads(VECTORS.read_text())['cases']
        self.assertGreaterEqual(len(cases), 12)
        self.assertTrue(any('expect' not in c for c in cases))
        self.assertTrue(any(c['input'].startswith('BTN_') and 'expect' in c for c in cases))
        # Device-column vectors: every device has an accepted and a rejected input, and "none" is the unbind word.
        device = json.loads(VECTORS.read_text())['device_cases']
        for name in ('mouse', 'touch', 'touchpad', 'controller'):
            mine = [c for c in device if c['device'] == name]
            self.assertTrue(any(isinstance(c.get('expect'), str) for c in mine), name)
            self.assertTrue(any('expect' not in c for c in mine), name)
        self.assertTrue(all(c['expect'] is None for c in device if c['input'] == 'none'))
        self.assertTrue(any(c['input'] == 'none' for c in device))
        for case in cases:
            self.assertIsInstance(case['input'], str)
            if 'expect' in case:
                self.assertTrue(case['expect'])
                self.assertTrue(all(isinstance(step, str) and step for step in case['expect']))

    def test_ssot_declares_global_contract(self):
        data = tomllib.loads(SSOT.read_text())['keybindings']['global']
        self.assertTrue(data['bypass_mod'].startswith('SUPER'))
        self.assertTrue({'hypr', 'exec', 'quickshell', 'mios', 'tmux', 'readline'} <= set(data['action_namespaces']))
        self.assertGreaterEqual(len(data['reserved_terminal']), 5)
        self.assertTrue({1, 2, 3} <= {b['tier'] for b in data['bindings']})
        ids = [b['id'] for b in data['bindings']]
        self.assertEqual(len(ids), len(set(ids)))
        self.assertIn('BTN_TL', data['controller']['system_layer'])
        # Every host row carries every device column (a binding or "none"), the console projection included.
        for b in data['bindings']:
            if b.get('scope', 'host') != 'app':
                self.assertTrue({'mouse', 'touch', 'touchpad', 'controller', 'console'} <= set(b), b['id'])
        self.assertIsInstance(data['controller']['exclusive_grab'], bool)
        self.assertNotIn('recovery_argv', data['controller'], 'I1 retired the recovery owner: serve exits or idles instead')


class Gate(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.binary = gate()  # A missing required artifact is a failure, never a skip.

    def tmp_root(self, extra='', lua=None):
        temp = tempfile.TemporaryDirectory(prefix='mios-keybind-test-')
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        target = root / 'usr/share/mios/hyprland'
        target.mkdir(parents=True)
        (root / 'usr/share/mios/mios.toml').write_text(SSOT.read_text() + '\n' + extra)
        (target / 'hyprland.lua').write_text(LUA.read_text() if lua is None else lua)
        return root

    def bad(self, extra, needle):
        result = run_gate(self.binary, self.tmp_root(extra))
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn(needle, result.stdout + result.stderr)

    def good(self, extra):
        result = run_gate(self.binary, self.tmp_root(extra))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn('0 finding(s)', result.stdout)

    def mutated(self, old, new, count=1):
        root = self.tmp_root()
        path = root / 'usr/share/mios/mios.toml'
        text, n = re.subn(old, new, path.read_text(), count=count, flags=re.M)
        self.assertEqual(n, count, f'negative control must mutate a real declaration: {old}')
        path.write_text(text)
        result = run_gate(self.binary, root)
        return result.returncode, result.stdout + result.stderr

    def test_row_missing_a_device_column_fails(self):
        # Positive: the same row with every column passes; negative: each column removed in turn is named.
        self.good(row('covered', 'SUPER+F9'))
        for col in ('mouse', 'touch', 'touchpad', 'controller', 'console'):
            cols = ''.join(line + '\n' for line in COLS.splitlines() if not line.startswith(col + '='))
            self.bad(row('uncovered', 'SUPER+F9', cols=cols), f'uncovered: no {col} column')

    # Fixture chords are ones the vendor rows leave free (the Dock and 3D rows own SUPER[+SHIFT]+mouse:274 and the
    # 4-finger swipes).
    def test_unknown_device_token_fails(self):
        self.good(row('tok', 'SUPER+F9', cols=COLS.replace('touchpad="none"', 'touchpad={chord="touchpad:swipe:5:up",passthrough=["vm-passthrough"]}')))
        self.bad(row('tok', 'SUPER+F9', cols=COLS.replace('mouse="none"', 'mouse="SUPER+middle"')), 'is not a mouse token')
        self.bad(row('tok', 'SUPER+F9', cols=COLS.replace('touch="none"', 'touch="touch:swipe:9:up"')), 'touch:swipe takes 3..=5 fingers')
        self.bad(row('tok', 'SUPER+F9', cols=COLS.replace('controller="none"', 'controller="guide:triple"')), 'tok: controller "guide:triple"')
        self.bad(row('tok', 'SUPER+F9', cols=COLS.replace('mouse="none"', 'mouse=""')), 'use "none" to unbind')

    def test_mouse_chord_leaking_to_vm_fails(self):
        # A non-bypass mouse chord with no passthrough of its own reaches the host over a VM client. The row is not
        # realized_by the compositor here: a realized row's mouse chord also needs its bind in the generated session.
        mouse = lambda value: COLS.replace('mouse="none"', f'mouse={value}')
        self.bad(row('mleak', 'SUPER+F9', cols=mouse('"SUPER+mouse:275"')), 'mleak: mouse chord SUPER+mouse:275 is host-bound in vm-passthrough')
        self.good(row('mleak', 'SUPER+F9', cols=mouse('{chord="SUPER+mouse:275",passthrough=["vm-passthrough"]}')))
        self.good(row('mleak', 'SUPER+F9', cols=mouse('"SUPER+CTRL+mouse:275"')))
        self.bad(row('mleak', 'SUPER+F9', cols=mouse('{chord="mouse:275",passthrough=["vm-passthrough"]}')), 'has no modifier')
        realized = row('mreal', 'SUPER+F7', extra='realized_by="hyprland"\n', cols=mouse('{chord="SUPER+mouse:275",passthrough=["vm-passthrough"]}').replace(COLS.splitlines()[-1], CLOSE_COLS.splitlines()[-1]), action='hypr:killactive')
        lua = LUA.read_text() + '\nhl.bind("SUPER + F7", hl.dsp.window.close())\n'
        result = run_gate(self.binary, self.tmp_root(realized, lua=lua))
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn('mreal#mouse: realized_by hyprland but no compositor binding for SUPER+mouse:275', result.stdout + result.stderr)
        result = run_gate(self.binary, self.tmp_root(realized, lua=lua + 'hl.bind("SUPER + mouse:275", hl.dsp.window.close())\n'))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_device_chord_collision_fails(self):
        mouse = COLS.replace('mouse="none"', 'mouse={chord="SUPER+SHIFT+mouse:275",passthrough=["vm-passthrough"]}')
        self.good(row('one', 'SUPER+F8', cols=mouse))
        self.bad(row('one', 'SUPER+F8', cols=mouse) + row('two', 'SUPER+F9', cols=mouse), 'collision chord SUPER+SHIFT+mouse:275')

    def test_one_gesture_has_one_row_and_a_realizer(self):
        def pad(value):
            return COLS.replace('touchpad="none"', f'touchpad={value}')

        def swipe(direction, more=''):
            return f'{{chord="touchpad:swipe:5:{direction}",passthrough=["vm-passthrough"]{more}}}'

        def touch(chord):
            return COLS.replace('touch="none"', f'touch={{chord="{chord}",passthrough=["vm-passthrough"]}}')

        # Opposite directions on one axis are two gestures; the same gesture on a second row is not, in any contexts.
        self.good(row('g1', 'SUPER+F8', cols=pad(swipe('up'))) + row('g2', 'SUPER+F9', cols=pad(swipe('down'))))
        self.bad(row('g1', 'SUPER+F8', cols=pad(swipe('up'))) + row('g2', 'SUPER+F9', cols=pad(swipe('up'))),
                 'collision gesture touchpad:swipe:5:up: g1 vs g2')
        self.bad(row('g1', 'SUPER+F8', cols=pad(swipe('up', ',contexts=["desktop-2d"]')))
                 + row('g2', 'SUPER+F9', cols=pad(swipe('up', ',contexts=["desktop-3d"]'))),
                 'collision gesture touchpad:swipe:5:up: g1 vs g2')
        # The vendor Dock row owns the 4-finger swipe up.
        self.bad(row('g1', 'SUPER+F8', cols=pad('{chord="touchpad:swipe:4:up",passthrough=["vm-passthrough"]}')),
                 'collision gesture touchpad:swipe:4:up: app-drawer vs g1')
        # A gesture nothing can sense is a finding: the compositor binds no holds, the shell senses one edge swipe.
        self.bad(row('g1', 'SUPER+F8', cols=pad('{chord="touchpad:hold:3",passthrough=["vm-passthrough"]}')), 'has no realizer')
        self.bad(row('g1', 'SUPER+F8', cols=touch('touch:swipe:3:down')), 'has no realizer')
        self.bad(row('g1', 'SUPER+F8', cols=touch('touch:edge:top:down')), 'has no realizer')

    def test_a_realized_rows_gesture_is_registered_by_the_session_and_only_that(self):
        cols = COLS.replace('touchpad="none"', 'touchpad={chord="touchpad:swipe:5:up",passthrough=["vm-passthrough"]}')
        realized = row('greal', 'SUPER+F7', extra='realized_by="hyprland"\n', cols=cols.replace(COLS.splitlines()[-1], CLOSE_COLS.splitlines()[-1]), action='hypr:killactive')
        lua = LUA.read_text() + '\nhl.bind("SUPER + F7", hl.dsp.window.close())\n'
        gesture = ' mios_native_hl.gesture({fingers=5,direction="%s",action={finish=function(e) end}})\n'
        result = run_gate(self.binary, self.tmp_root(realized, lua=lua))
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn('greal#touchpad: realized_by hyprland but hyprland.lua registers no hl.gesture for touchpad:swipe:5:up', result.stdout + result.stderr)
        result = run_gate(self.binary, self.tmp_root(realized, lua=lua + gesture % 'up'))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        result = run_gate(self.binary, self.tmp_root(realized, lua=lua + gesture % 'up' + gesture % 'up'))
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn('touchpad:swipe:5:up', result.stdout + result.stderr)
        self.assertIn('twice', result.stdout + result.stderr)
        result = run_gate(self.binary, self.tmp_root(realized, lua=lua + gesture % 'up' + gesture % 'left'))
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn('registers gesture touchpad:swipe:5:left, which no realized_by', result.stdout + result.stderr)
        # The vendor session without its own gestures: each of the four realized rows reports its missing one.
        stripped = ''.join(line for line in LUA.read_text().splitlines(keepends=True) if 'hl.gesture({' not in line)
        self.assertNotEqual(stripped, LUA.read_text())
        result = run_gate(self.binary, self.tmp_root(lua=stripped))
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        for chord in ('touchpad:swipe:4:up', 'touchpad:swipe:4:down', 'touchpad:swipe:3:left', 'touchpad:swipe:3:right'):
            self.assertIn(f'registers no hl.gesture for {chord}', result.stdout + result.stderr)

    def test_console_column_is_validated(self):
        console = lambda value: COLS.replace('console="none"', f'console={value}')
        self.good(row('con', 'SUPER+F9', cols=console('{tmux="M-F9",native="tmux:keymap",plain="none"}')))
        self.bad(row('con', 'SUPER+F9', cols=console('{tmux="M-F9",native="hypr:killactive",plain="none"}')), 'cannot run on the console')
        self.bad(row('con', 'SUPER+F9', cols=console('{tmux="F9",native="none",plain="none"}')), 'needs C- or M-')
        self.bad(row('con', 'SUPER+F9', cols=console('{tmux="none",native="none"}')), 'con: console.plain is missing')
        self.bad(row('con', 'SUPER+F9', cols=console('{tmux="none",native="none",plain="tmux:menu"}')), 'needs a tmux client')
        # the Dock already owns M-Space in the tmux root table
        self.bad(row('con', 'SUPER+F9', cols=console('{tmux="M-Space",native="none",plain="none"}')), 'collision console.tmux M-Space')

    def test_guide_keys_are_checked(self):
        # Positive control is the live tree (test_live_ssot_and_generated_lua_are_clean). Each negative mutates one
        # real declaration under [keybindings.global.controller].
        code, out = self.mutated(r'^guide_double_press_action\s*=\s*"[^"]+"', 'guide_double_press_action = "mios:not-an-action"')
        self.assertEqual(code, 1, out)
        self.assertIn('controller.guide_double_press_action: "mios:not-an-action" is not a known action', out)
        # mios-inputd loads only an action it resolves to a command; a verb of another known namespace with no argv
        # stops the daemon ("must name a resolved desktop action"), so the gate refuses it too.
        for dead in ('exec:whatever', 'tmux:bogus'):
            code, out = self.mutated(r'^guide_double_press_action\s*=\s*"[^"]+"', f'guide_double_press_action = "{dead}"')
            self.assertEqual(code, 1, out)
            self.assertIn(f'controller.guide_double_press_action: "{dead}" is not a known action', out)
        code, out = self.mutated(r'^guide_double_press_ms\s*=\s*\d+', 'guide_double_press_ms = 5')
        self.assertEqual(code, 1, out)
        self.assertIn('controller.guide_double_press_ms: 5 must be 0 (off) or 80..=1000 ms', out)
        code, out = self.mutated(r'^guide_button\s*=\s*"[^"]+"', 'guide_button = "BTN_GUIDE"')
        self.assertEqual(code, 1, out)
        self.assertIn('controller.guide_button', out)

    def test_console_none_must_agree_with_console_actions(self):
        # The short form console = "none" is native "none": it cannot stand on a row whose action
        # controller.nav.console_actions still projects on a VT. Positive control: the live row (clean-tree test).
        code, out = self.mutated(r'^console = \{ tmux = "none", native = "tmux:desktop new", plain = "none" \}', 'console = "none"')
        self.assertEqual(code, 1, out)
        self.assertIn('terminal: console.native "none" but controller.nav.console_actions.new_terminal projects exec:mios-terminal as "tmux:desktop new"', out)

    def test_doc_matrix_is_checked_against_the_registry(self):
        # A binding matrix (a table with an Id header and a device column) built from the live registry passes; a
        # stale cell, a row for an id the registry lacks, and a missing host row each fail.
        rows = tomllib.loads(SSOT.read_text())['keybindings']['global']['bindings']
        line = lambda r: '| `%s` | %s |' % (r['id'], ', '.join(f'`{c}`' for c in [r['chord'], *r.get('also', []), *([r['bypass']] if 'bypass' in r else [])]))
        lines = [line(r) for r in rows if r.get('scope') != 'app']
        self.assertGreater(len(lines), 3)

        def with_doc(body):
            root = self.tmp_root()
            doc = root / 'usr/share/doc/mios'
            doc.mkdir(parents=True)
            (doc / 'keybinds.md').write_text('# Bindings\n\n| Id | Keyboard |\n|---|---|\n' + '\n'.join(body) + '\n')
            result = run_gate(self.binary, root)
            return result.returncode, result.stdout + result.stderr

        code, out = with_doc(lines)
        self.assertEqual(code, 0, out)
        self.assertIn('0 finding(s)', out)
        first = rows[0]['id']
        code, out = with_doc([lines[0].replace(f'`{rows[0]["chord"]}`', '`SUPER+F24`'), *lines[1:]])
        self.assertEqual(code, 1, out)
        self.assertIn(f'keybinds.md:5: binding matrix {first}.keyboard says', out)
        code, out = with_doc([*lines, '| `no-such-row` | `SUPER+F24` |'])
        self.assertEqual(code, 1, out)
        self.assertIn('binding matrix row "no-such-row" is not a [[keybindings.global.bindings]] id (stale row)', out)
        code, out = with_doc(lines[1:])
        self.assertEqual(code, 1, out)
        self.assertIn(f'binding matrix has no row for {first}', out)

    def test_guide_single_tap_must_be_the_dock_action(self):
        # nav.desktop is the first profile after [keybindings.global.controller.nav.desktop]; move its Guide tap.
        text = SSOT.read_text()
        head, sep, tail = text.partition('[keybindings.global.controller.nav.desktop]')
        self.assertTrue(sep)
        moved, n = re.subn(r'^BTN_MODE\s*=\s*"quickshell:drawer-toggle"', 'BTN_MODE = "quickshell:keymap-toggle"', tail, count=1, flags=re.M)
        self.assertEqual(n, 1)
        root = self.tmp_root()
        (root / 'usr/share/mios/mios.toml').write_text(head + sep + moved)
        result = run_gate(self.binary, root)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn('the Guide single tap on the desktop must be the Dock action "quickshell:drawer-toggle"', result.stdout + result.stderr)

    def test_registry_chord_on_a_launcher_chord_fails(self):
        # [[keybindings.actions]] binds desktop_modifier + key; a registry row may not take one of those chords.
        data = tomllib.loads(SSOT.read_text())['keybindings']
        modifier = '+'.join(data['desktop_modifier'].split())
        key = data['actions'][0]['key']
        ident = data['actions'][0]['id']
        self.bad(row('steal', f'{modifier}+{key}'), f'keybindings.actions:{ident} [keybindings.actions]')
        used = {a['key'] for a in data['actions']}
        free = next(k for k in 'yzjqk' if k not in used)
        result = run_gate(self.binary, self.tmp_root(row('free', f'{modifier}+{free}')))
        self.assertNotIn('[keybindings.actions]', result.stdout + result.stderr)

    def test_live_ssot_and_generated_lua_are_clean(self):
        result = run_gate(self.binary, ROOT)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn('0 finding(s)', result.stdout)
        count=re.search(r'(\d+) declared binding\(s\)',result.stdout)
        self.assertIsNotNone(count)
        self.assertGreater(int(count.group(1)),0)

    def test_literal_concatenation_is_evaluated(self):
        # A controlled concatenated chord exercises the real parser without
        # assuming the generator's spelling/case for the production launcher.
        # The row's action is what the literal runs (window.close realizes hypr:killactive): a realized row on a
        # literal that runs anything else is a dead row the gate reports (V1), shown by the exec:x variant.
        fixture=lambda action: f'[[keybindings.global.bindings]]\nid="concat-fixture"\ntier=1\nchord="SUPER+F7"\naction="{action}"\nrealized_by="hyprland"\npassthrough=["vm-passthrough"]\n{CLOSE_COLS if action == "hypr:killactive" else COLS}'
        text=LUA.read_text()+'\nhl.bind("SUPER" .. " + " .. "F7", hl.dsp.window.close())\n'
        result = run_gate(self.binary, self.tmp_root(fixture('hypr:killactive'),lua=text))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        result = run_gate(self.binary, self.tmp_root(fixture('exec:x'),lua=text))
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn('concat-fixture: realized_by hyprland on SUPER+f7 but hyprland.lua binds that chord to hl.dsp.window.close(), which does not run exec:x', result.stdout + result.stderr)

    def test_duplicate_of_compositor_chord_fails(self):
        self.bad('[[keybindings.global.bindings]]\nid="dup"\ntier=1\nchord="super+C"\naction="hypr:killactive"\npassthrough=["vm-passthrough"]\n', 'collision')

    def test_reserved_terminal_chord_fails(self):
        self.bad('[[keybindings.global.bindings]]\nid="steal"\ntier=3\nchord="CTRL+c"\naction="exec:x"\ncontexts=["terminal"]\n', 'reserved terminal chord')

    def test_tmux_root_key_on_a_reserved_chord_fails_but_the_prefix_is_exempt(self):
        # MiOS-Tmux tier 3: a root-table key (the agent accept chord) taken from every terminal must not be a
        # reserved terminal chord; the prefix is the tier-3 owner's own chord and stays legal.
        text = SSOT.read_text()
        self.assertIn('accept_chord = "S-Enter"', text)
        root = self.tmp_root()
        (root / 'usr/share/mios/mios.toml').write_text(text.replace('accept_chord = "S-Enter"', 'accept_chord = "C-a"', 1))
        result = run_gate(self.binary, root)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn('tmux root key C-a shadows reserved terminal chord', result.stdout + result.stderr)
        prefix = re.search(r'^tmux_prefix\s*=\s*"([^"]+)"', text, re.M).group(1)
        (root / 'usr/share/mios/mios.toml').write_text(text.replace('accept_chord = "S-Enter"', f'accept_chord = "{prefix}"', 1))
        result = run_gate(self.binary, root)
        self.assertNotIn('tmux root key', result.stdout + result.stderr)

    def test_host_binding_leaking_to_vm_fails(self):
        self.bad('[[keybindings.global.bindings]]\nid="leak"\ntier=1\nchord="SUPER+F9"\naction="exec:x"\n', 'vm-passthrough')

    def test_invalid_bypass_fails(self):
        self.bad('[[keybindings.global.bindings]]\nid="badbypass"\ntier=1\nchord="SUPER+F8"\nbypass="SUPER+SHIFT+F8"\naction="exec:x"\npassthrough=["vm-passthrough"]\n', 'bypass_mod')

    def test_declared_realized_binding_without_projection_fails(self):
        self.bad('[[keybindings.global.bindings]]\nid="ghost"\ntier=1\nchord="SUPER+F7"\naction="exec:x"\nrealized_by="hyprland"\npassthrough=["vm-passthrough"]\n', 'realized_by hyprland but no compositor binding')

    def test_removed_real_lua_line_fails_even_with_ssot_declaration(self):
        text = LUA.read_text()
        lines = [line for line in text.splitlines() if not ('hl.bind(' in line and 'drawer toggle' in line)]
        self.assertLess(len(lines), len(text.splitlines()), 'the drawer bind line must exist so removing it is a real defect')
        result = run_gate(self.binary, self.tmp_root(lua='\n'.join(lines)))
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn('app-drawer: realized_by hyprland but no compositor binding', result.stdout + result.stderr)

    def test_unknown_native_action_realizer_fails(self):
        # [keybindings.global].native_actions names the backend that realizes a
        # mios: action natively. Re-pointing the real declaration at a backend the
        # gate does not support must fail, so the check is shown to read the table.
        root = self.tmp_root()
        path = root / 'usr/share/mios/mios.toml'
        text, n = re.subn(r'("mios:vm-command-modifier"\s*=\s*)"hyprland"', r'\1"shell"', path.read_text(), count=1)
        self.assertEqual(n, 1, 'native-realizer negative control must mutate a real declaration')
        path.write_text(text)
        result = run_gate(self.binary, root)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn('native action realizer: mios:vm-command-modifier', result.stdout + result.stderr)

    def test_duplicate_literal_lua_binding_fails(self):
        text = LUA.read_text() + '\nhl.bind("SUPER + F11", hl.dsp.window.fullscreen({mode="fullscreen",action="toggle"}))\n'
        result = run_gate(self.binary, self.tmp_root(lua=text))
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn('collision', result.stdout + result.stderr)

    def test_missing_projection_fails(self):
        root = self.tmp_root()
        (root / 'usr/share/mios/hyprland/hyprland.lua').unlink()
        result = run_gate(self.binary, root)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('required compositor projection', result.stdout + result.stderr)

    def test_missing_ssot_fails(self):
        root = self.tmp_root()
        (root / 'usr/share/mios/mios.toml').unlink()
        result = run_gate(self.binary, root)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('missing', result.stdout + result.stderr)


if __name__ == '__main__':
    unittest.main()
