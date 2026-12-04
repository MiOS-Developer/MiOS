#!/usr/bin/env python3
# AI-hint: Game window placement: games open centred at the window_opening size on the focused output, fixed-size games are never resized and are pinned to their size (no black regrown area), only root/oversize remaps are refused (operator and game moves partly off-screen or across outputs stand); SSOT/configurator wiring, real mios-gen/miosd binaries, and an opt-in live nested PiP session (MIOS_LIVE_NESTED=1) with XWayland, Wine and Vulkan clients.
# AI-related: src/mios-rs/miosd/src/placement.rs, tools/native/mios-resolver/src/lib.rs (window_opening::Games), tools/native/mios-gen/src/render.rs, tools/native/mios-gen/src/nested_session.rs, tests/fixtures/game-clients/x11-game-probe.py, usr/share/mios/mios.toml [desktop.hyprland.placement.games]
# AI-functions: TestGamePlacementWiring, TestGamePlacementBinaries, TestGamePlacementLive
"""Game window placement.

Unit (always): the SSOT table, its configurator inputs and the committed Hyprland projection agree.
Real binaries (MIOS_GEN / MIOSD, default the installed ones): render-hyprland projects the game rules from
an SSOT copy and drops them when the table is disabled; invalid values fail the render; miosd's rule size is
the size the game rule carries.
Live (MIOS_LIVE_NESTED=1): an owned nested PiP session (`MIOS_GEN nested-session --layout pip`) with the
placement rules of MIOS_HYPRLAND_LUA installed and `MIOSD placement serve` running inside it; X11 game probes,
Wine (winemine = fixed size, notepad = resizable; MIOS_LIVE_WINEPREFIX) and vkcube (xcb + wayland) are
placed, toggled and resized; screenshots measure black regions. Old-code controls: MIOS_GEN=/usr/bin/mios-gen
(no nested XWayland), MIOSD=/usr/bin/miosd with MIOS_HYPRLAND_LUA=<main's projection> (games left offscreen).
The primary compositor is never addressed; the nested Hyprland is SIGTERMed at the end.
"""
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import tomllib
import unittest
from pathlib import Path
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from settings_page import fields  # noqa: E402

ROOT = Path(__file__).resolve().parents[1]
SSOT = Path(os.environ.get('MIOS_VENDOR_TOML') or ROOT / 'usr/share/mios/mios.toml')
LUA = Path(os.environ.get('MIOS_HYPRLAND_LUA') or ROOT / 'usr/share/mios/hyprland/hyprland.lua')
MIOS_GEN = os.environ.get('MIOS_GEN', '/usr/bin/mios-gen')
MIOSD = os.environ.get('MIOSD', '/usr/bin/miosd')
PROBE = ROOT / 'tests/fixtures/game-clients/x11-game-probe.py'
RULE = re.compile(r'^hl\.window_rule\(.*\["name"\] = "(mios-placement[^"]*)".*\)$')
GAME_KEYS = ['enabled', 'class', 'extra_class', 'content_game', 'suppress_client_geometry', 'pin_fixed_size', 'oversize', 'tag', 'fixed_tag',
             'candidate_tag']


def clean_env(**kw):
    env = {k: v for k, v in os.environ.items() if k not in ('MIOS_TOML', 'MIOS_VENDOR_TOML')}
    env.update(kw)
    return env


def placement_rules(lua_text):
    return {m.group(1): line for line in lua_text.splitlines() if (m := RULE.match(line))}


class TestGamePlacementWiring(unittest.TestCase):
    def setUp(self):
        self.doc = tomllib.loads(SSOT.read_text())
        self.games = self.doc['desktop']['hyprland']['placement']['games']

    def test_ssot_table_is_complete_and_shares_the_game_class_list(self):
        self.assertEqual(sorted(self.games), sorted(GAME_KEYS))
        node = self.doc
        for part in self.games['class'].split('.'):
            node = node[part]
        self.assertIn('steam_app_.*', node, 'Proton games (WM_CLASS steam_app_<id>) are in the shared list')
        self.assertIn(self.games['oversize'], ('fit', 'keep'))
        self.assertEqual(len({self.games['tag'], self.games['fixed_tag'], self.games['candidate_tag']}), 3)
        self.assertIs(self.doc['desktop']['hyprland']['config']['xwayland']['force_zero_scaling'], False)

    def test_configurator_exposes_every_key(self):
        keys = [f'desktop.hyprland.placement.games.{k}' for k in GAME_KEYS] + ['desktop.hyprland.config.xwayland.force_zero_scaling']
        self.assertEqual(set(fields(*keys)), set(keys))

    def test_projection_carries_resizable_and_fixed_rules(self):
        rules = placement_rules((ROOT / 'usr/share/mios/hyprland/hyprland.lua').read_text())
        for name in ('mios-placement', 'mios-placement-games', 'mios-placement-games-fixed',
                     'mios-placement-games-content', 'mios-placement-games-content-fixed'):
            self.assertIn(name, rules)
        size = re.search(r'\["size"\] = ("[^"]+")', rules['mios-placement']).group(1)
        self.assertIn(f'["size"] = {size}', rules['mios-placement-games'], 'one opening size for every window')
        for fixed in ('mios-placement-games-fixed', 'mios-placement-games-content-fixed'):
            self.assertNotIn('["size"]', rules[fixed], 'a fixed-size game is never sized by the compositor')
            self.assertIn('["float"] = true', rules[fixed], 'matches only windows Hyprland floated itself')
            self.assertIn('["modal"] = false', rules[fixed], 'modal dialogs are never game candidates')
            self.assertNotIn('["center"]', rules[fixed], 'a floated candidate (maybe a Wine dialog) is not moved by the rule')
            self.assertIn(f'["tag"] = "+{self.games["candidate_tag"]}"', rules[fixed], 'the rule tags a candidate, never a game')
        for name, line in rules.items():
            # Suppressing every ConfigureRequest froze a game's own resolution changes; miosd refuses only remaps.
            self.assertNotIn('suppress_event', line, name)

    def test_probe_fixture_compiles(self):
        subprocess.run([sys.executable, '-m', 'py_compile', str(PROBE)], check=True)


@unittest.skipUnless(Path(MIOS_GEN).is_file(), 'mios-gen binary missing')
class TestGamePlacementBinaries(unittest.TestCase):
    def render(self, mutate=None):
        d = Path(tempfile.mkdtemp(prefix='mios-game-render-'))
        self.addCleanup(shutil.rmtree, d, True)
        text = SSOT.read_text()
        if mutate:
            text = mutate(text)
        (d / 'usr/share/mios').mkdir(parents=True)
        (d / 'usr/share/mios/mios.toml').write_text(text)
        r = subprocess.run([MIOS_GEN, 'render-hyprland', '--root', str(d)], capture_output=True, text=True,
                           env=clean_env(), timeout=120)
        out = d / 'usr/share/mios/hyprland/hyprland.lua'
        return r, (out.read_text() if out.is_file() else '')

    def test_render_projects_game_rules(self):
        r, lua = self.render()
        self.assertEqual(r.returncode, 0, r.stderr)
        rules = placement_rules(lua)
        self.assertIn('mios-placement-games-fixed', rules)
        self.assertEqual(rules, placement_rules((ROOT / 'usr/share/mios/hyprland/hyprland.lua').read_text()),
                         'committed projection is current')

    def test_disabled_table_projects_no_game_rules(self):
        r, lua = self.render(lambda t: t.replace('[desktop.hyprland.placement.games]\nenabled = true',
                                                 '[desktop.hyprland.placement.games]\nenabled = false'))
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(sorted(placement_rules(lua)), ['mios-placement'])

    def test_invalid_oversize_fails_the_render(self):
        r, _ = self.render(lambda t: t.replace('oversize = "fit"', 'oversize = "stretch"'))
        self.assertNotEqual(r.returncode, 0)
        self.assertIn('oversize', r.stdout + r.stderr)

    @unittest.skipUnless(Path(MIOSD).is_file(), 'miosd binary missing')
    def test_miosd_rule_size_is_the_game_rule_size(self):
        r = subprocess.run([MIOSD, 'placement', 'rule-size'], capture_output=True, text=True,
                           env=clean_env(MIOS_VENDOR_TOML=str(SSOT)), timeout=30)
        self.assertEqual(r.returncode, 0, r.stderr)
        rules = placement_rules((ROOT / 'usr/share/mios/hyprland/hyprland.lua').read_text())
        self.assertIn(f'["size"] = "{r.stdout.strip()}"', rules['mios-placement-games'])


# ------------------------------------------------------------------------------------------------ live

# A compositor-grown area the client never painted renders near-black through the glass tint, e.g. (6, 5, 15).
BLACK = 24


def black_fraction(png, box, scale):
    from PIL import Image
    im = Image.open(png).convert('RGB')
    x, y, w, h = [int(round(v * scale)) for v in box]
    x0, y0, x1, y1 = max(x + 2, 0), max(y + 2, 0), min(x + w - 2, im.width), min(y + h - 2, im.height)
    if x1 <= x0 or y1 <= y0:
        return None
    px = list(im.crop((x0, y0, x1, y1)).get_flattened_data() if hasattr(im, 'get_flattened_data') else im.crop((x0, y0, x1, y1)).getdata())
    return round(sum(1 for p in px if max(p) < BLACK) / len(px), 3)


@unittest.skipUnless(os.environ.get('MIOS_LIVE_NESTED') == '1', 'live nested session test (MIOS_LIVE_NESTED=1)')
class TestGamePlacementLive(unittest.TestCase):
    """One owned nested PiP session for every scenario (setUpClass), SIGTERMed in tearDownClass."""

    @classmethod
    def setUpClass(cls):
        # Evidence is opt-in: a caller-supplied MIOS_LIVE_OUT is kept; the temporary default
        # is removed after tearDownClass (and when setUpClass fails).
        cls.out = Path(os.environ.get('MIOS_LIVE_OUT') or tempfile.mkdtemp(prefix='mios-game-live-'))
        if not os.environ.get('MIOS_LIVE_OUT'):
            cls.addClassCleanup(shutil.rmtree, cls.out, True)
        cls.out.mkdir(parents=True, exist_ok=True)
        cls.procs = []
        cls.launcher = subprocess.Popen([MIOS_GEN, 'nested-session', '--layout', 'pip'],
                                        stdout=open(cls.out / 'launcher.log', 'w'), stderr=subprocess.STDOUT,
                                        env=clean_env(MIOS_VENDOR_TOML=str(SSOT)))
        d = Path(os.environ['XDG_RUNTIME_DIR']) / f'mios-nested-desktop-{cls.launcher.pid}'
        cls.session = None
        for _ in range(300):
            if (d / 'session.json').is_file():
                cls.session = json.loads((d / 'session.json').read_text())
                break
            time.sleep(0.2)
        if cls.session is None:
            cls.tearDownClass()
            raise RuntimeError(f'nested session did not start; see {cls.out}/launcher.log')
        inst = cls.session['instance']
        cls.env = clean_env(XDG_RUNTIME_DIR=str(d), HYPRLAND_INSTANCE_SIGNATURE=inst['instance'],
                            WAYLAND_DISPLAY=inst['wl_socket'], MIOS_VENDOR_TOML=str(SSOT))
        cls.env.pop('DISPLAY', None)
        cls.x11 = cls.session.get('x11_display')
        if cls.x11:
            cls.env['DISPLAY'] = cls.x11
        cls.rules = placement_rules(LUA.read_text())
        cls.rule_results = {n: cls.ctl('eval', line).strip() for n, line in cls.rules.items()}
        cls.daemon = subprocess.Popen([MIOSD, 'placement', 'serve'], env=cls.env,
                                      stdout=open(cls.out / 'placement.log', 'w'), stderr=subprocess.STDOUT)
        # The nested fit scale can land seconds after session.json (observed 1280x800 at scale 1, then 1392x1002
        # logical): wait until the output and its reserved area hold still, then sample. Assertions re-sample too
        # (refresh), since the PiP parent can still be resized mid-run.
        last, since, end = None, time.monotonic(), time.monotonic() + 30
        while time.monotonic() < end:
            try:
                m = json.loads(cls.ctl('-j', 'monitors'))[0]
                key = (m['width'], m['height'], m['scale'], tuple(m.get('reserved', [])))
            except (ValueError, IndexError, KeyError):
                key = None
            if key != last:
                last, since = key, time.monotonic()
            elif key is not None and time.monotonic() - since >= 3.0:
                break
            time.sleep(0.25)
        cls.refresh()
        (cls.out / 'setup.json').write_text(json.dumps({'session': cls.session, 'rules': cls.rule_results,
                                                        'geometry': cls.geometry, 'output': cls.output}, indent=1))

    @classmethod
    def refresh(cls):
        """Live output and policy geometry: a placement is judged against the output it was made on."""
        geo = subprocess.run([MIOSD, 'placement', 'geometry'], env=cls.env, capture_output=True, text=True, timeout=30)
        cls.geometry = json.loads(geo.stdout)[0]
        mon = json.loads(cls.ctl('-j', 'monitors'))[0]
        cls.scale = mon['scale']
        cls.output = (mon['x'], mon['y'], mon['width'] / mon['scale'], mon['height'] / mon['scale'])

    @classmethod
    def tearDownClass(cls):
        for p in getattr(cls, 'procs', []) + [getattr(cls, 'daemon', None)]:
            if p and p.poll() is None:
                p.terminate()
                try:
                    p.wait(5)
                except subprocess.TimeoutExpired:
                    p.kill()
        prefix = os.environ.get('MIOS_LIVE_WINEPREFIX')
        if prefix:
            subprocess.run(['wineserver', '-k'], env=dict(os.environ, WINEPREFIX=prefix), capture_output=True)
        s = getattr(cls, 'session', None)
        if s:
            try:
                os.kill(s['instance']['pid'], signal.SIGTERM)
            except ProcessLookupError:
                pass
        try:
            cls.launcher.wait(20)
        except subprocess.TimeoutExpired:
            cls.launcher.terminate()

    @classmethod
    def ctl(cls, *a):
        return subprocess.run(['hyprctl', *a], env=cls.env, capture_output=True, text=True, timeout=20).stdout

    def clients(self):
        try:
            return json.loads(self.ctl('-j', 'clients'))
        except ValueError:
            return []

    def wait_for(self, pred, timeout=15.0):
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            for c in self.clients():
                if pred(c) and c['size'][0] > 1:
                    return c
            time.sleep(0.1)
        return None

    def spawn(self, argv, env=None, log=None):
        p = subprocess.Popen(argv, env=env or self.env, stdout=open(log, 'w') if log else subprocess.DEVNULL,
                             stderr=subprocess.STDOUT)
        self.procs.append(p)
        return p

    def stop(self, p):
        p.terminate()
        try:
            p.wait(5)
        except subprocess.TimeoutExpired:
            p.kill()

    def probe(self, cls_name, *args, seconds=12):
        log = self.out / f'{cls_name}.jsonl'
        p = self.spawn([sys.executable, str(PROBE), '--class', cls_name, '--seconds', str(seconds), '--log', str(log), *args])
        c = self.wait_for(lambda c: c['class'] == cls_name)
        self.assertIsNotNone(c, f'{cls_name} never mapped')
        return p, log

    def settled(self, pred, secs=1.6):
        time.sleep(secs)
        return self.wait_for(pred, 3)

    def policy(self):
        self.refresh()
        g = self.geometry['geometry']
        return (g['x'], g['y'], g['w'], g['h'])

    def assert_centred(self, c, tol=3):
        px, py, pw, ph = self.policy()
        cx, cy = c['at'][0] + c['size'][0] / 2, c['at'][1] + c['size'][1] / 2
        self.assertLessEqual(abs(cx - (px + pw / 2)), tol, f'{c["class"]} at {c["at"]} {c["size"]}, policy {self.policy()}')
        self.assertLessEqual(abs(cy - (py + ph / 2)), tol, f'{c["class"]} at {c["at"]} {c["size"]}, policy {self.policy()}')

    def assert_inside_output(self, c):
        self.refresh()
        ox, oy, ow, oh = self.output
        x, y = c['at']
        w, h = c['size']
        self.assertTrue(x >= ox - 1 and y >= oy - 1 and x + w <= ox + ow + 1 and y + h <= oy + oh + 1,
                        f'{c["class"]} {c["at"]} {c["size"]} leaves the output {self.output}')

    def shot(self, name):
        p = self.out / f'{name}.png'
        subprocess.run(['grim', str(p)], env=self.env, capture_output=True, timeout=20)
        return p

    # -------------------------------------------------------------------------------- scenarios

    def test_00_nested_session_has_xwayland_and_rules(self):
        self.assertTrue(self.x11, 'nested session publishes no x11_display: X11 games cannot run in it')
        self.assertTrue(self.rules, f'no placement rules in {LUA}')
        for n, r in self.rule_results.items():
            self.assertEqual(r, 'ok', f'{n}: {r}')

    def require_x11(self):
        if not self.x11:
            self.fail('no nested XWayland')

    def test_10_fixed_size_game_offscreen_request_is_centred_at_its_own_size(self):
        self.require_x11()
        ox, oy, ow, oh = self.output
        p, _ = self.probe('steam_app_4101', '--fixed', '--size', '480x320', '--pos', f'{int(ow) - 100},{int(oh) - 80}')
        c = self.settled(lambda c: c['class'] == 'steam_app_4101')
        self.assertEqual(c['size'], [480, 320], 'fixed-size game must keep its size')
        self.assert_inside_output(c)
        self.assert_centred(c)
        self.stop(p)

    def test_11_fixed_size_game_larger_than_the_output_is_fit(self):
        self.require_x11()
        ox, oy, ow, oh = self.output
        p, log = self.probe('steam_app_4102', '--fixed', '--wine-hints', '--size', f'{int(ow) + 600}x{int(oh) + 200}', '--pos', '0,0')
        c = self.settled(lambda c: c['class'] == 'steam_app_4102')
        px, py, pw, ph = self.policy()
        self.assertEqual((c['size'][0], c['size'][1]), (pw, ph), 'oversize = fit: the opening size')
        self.assert_centred(c)
        time.sleep(0.5)
        conf = [json.loads(l) for l in open(log) if '"configure"' in l]
        self.assertEqual((conf[-1]['w'], conf[-1]['h']), tuple(c['size']), 'client acknowledged the compositor size')
        self.stop(p)

    def test_12_wine_style_root_remap_is_refused_and_acknowledged(self):
        self.require_x11()
        p, log = self.probe('steam_app_4103', '--wine-hints', '--borderless', '--size', '480x320', '--remap-root', '900')
        time.sleep(2.6)
        c = self.wait_for(lambda c: c['class'] == 'steam_app_4103', 3)
        events = [json.loads(l) for l in open(log)]
        self.assertTrue(any(e['event'] == 'request' for e in events), 'probe issued its root-size request')
        self.assertEqual(c['size'], [480, 320], f'remap to the X root was honoured: {c["at"]} {c["size"]}')
        self.assert_centred(c)
        last = [e for e in events if e['event'] == 'configure'][-1]
        self.assertEqual((last['w'], last['h']), (480, 320), 'refusal answered with the real geometry')
        self.stop(p)

    def test_13_resizable_game_takes_the_opening_size(self):
        self.require_x11()
        p, _ = self.probe('steam_app_4104', '--size', '1600x1000', '--pos', '0,0')
        c = self.settled(lambda c: c['class'] == 'steam_app_4104')
        self.assertEqual(tuple(c['at'] + c['size']), self.policy())
        self.stop(p)

    def test_14_non_game_fixed_window_is_left_alone(self):
        # Scope control: only game classes are touched (dialogs and ordinary fixed windows keep their request).
        self.require_x11()
        ox, oy, ow, oh = self.output
        pos = (int(ow) - 300, int(oh) - 200)
        p, _ = self.probe('mios-not-a-game', '--fixed', '--size', '480x320', '--pos', f'{pos[0]},{pos[1]}')
        c = self.settled(lambda c: c['class'] == 'mios-not-a-game')
        self.assertEqual(tuple(c['at']), pos)
        self.stop(p)

    def test_15_fixed_game_changes_its_own_resolution(self):
        # A windowed game applying 640x400 from its menu: hints re-pinned, then a size-only ConfigureRequest. Rejected
        # lane (every ConfigureRequest suppressed): stays 480x320, renders 640x400 into it (cropped).
        self.require_x11()
        p, log = self.probe('steam_app_4201', '--fixed', '--size', '480x320', '--change-size', '640x400', '--change-at', '3500')
        c0 = self.settled(lambda c: c['class'] == 'steam_app_4201')
        self.assertEqual(c0['size'], [480, 320])
        time.sleep(3.5)
        c = self.settled(lambda c: c['class'] == 'steam_app_4201', 1.5)
        events = [json.loads(l) for l in open(log)]
        (self.out / 'resolution.json').write_text(json.dumps({'placed': c0, 'after': c, 'events': events}, indent=1))
        self.assertTrue(any(e['event'] == 'request' and e['w'] == 640 for e in events), 'probe issued its resolution change')
        self.assertEqual(c['size'], [640, 400], f'the game could not change its own size: {c["at"]} {c["size"]}')
        last = [e for e in events if e['event'] == 'configure'][-1]
        self.assertEqual((last['w'], last['h']), (640, 400), 'the client was configured to the size it asked for')
        self.assert_inside_output(c)
        self.stop(p)

    def test_16_wine_dialog_is_not_a_game(self):
        # A resizable WM_TRANSIENT_FOR dialog of a Wine application (class setup.exe matches the game list's .+\.exe):
        # Hyprland floats it, but it is no game. Rejected lane: tagged fixed, re-centred, pinned, resizes reverted.
        self.require_x11()
        p, _ = self.probe('setup.exe', '--transient', '--title', 'app dialog', '--size', '420x300', '--pos', '120,90', seconds=25)
        d0 = self.wait_for(lambda c: c['class'] == 'setup.exe' and c['title'] == 'app dialog', 15)
        self.assertIsNotNone(d0)
        d1 = self.settled(lambda c: c['address'] == d0['address'], 2.0)
        bare = [t.rstrip('*') for t in d1['tags']]
        self.assertNotIn('mios-place-game-fixed', bare, d1['tags'])
        self.assertNotIn('mios-place-game', bare, d1['tags'])
        self.assertEqual((d1['at'], d1['size']), (d0['at'], d0['size']), 'the dialog was moved or resized')
        self.ctl('eval', f"hl.dispatch(hl.dsp.window.resize({{x=700, y=500, window='address:{d0['address']}'}}))")
        samples = []
        t0 = time.monotonic()
        while time.monotonic() - t0 < 4.0:
            c = self.wait_for(lambda c: c['address'] == d0['address'], 1)
            samples.append([round(time.monotonic() - t0, 2), c['size']])
            time.sleep(0.25)
        (self.out / 'dialog.json').write_text(json.dumps({'mapped': d0, 'settled': d1, 'samples': samples}, indent=1))
        self.assertTrue(all(s[1] == [700, 500] for s in samples[2:]), f'the dialog resize was reverted: {samples}')
        self.stop(p)

    def test_17_resizable_game_root_remap_is_refused(self):
        self.require_x11()
        p, log = self.probe('steam_app_4107', '--size', '1600x1000', '--pos', '0,0', '--remap-root', '2500')
        c0 = self.settled(lambda c: c['class'] == 'steam_app_4107')
        time.sleep(2.0)
        c = self.settled(lambda c: c['class'] == 'steam_app_4107', 1.0)
        events = [json.loads(l) for l in open(log)]
        self.assertTrue(any(e['event'] == 'request' for e in events), 'probe issued its root-size request')
        self.assertEqual(tuple(c['at'] + c['size']), tuple(c0['at'] + c0['size']), f'remap honoured: {c["at"]} {c["size"]}')
        last = [e for e in events if e['event'] == 'configure'][-1]
        self.assertEqual((last['w'], last['h']), tuple(c['size']), 'refusal answered with the real geometry')
        self.stop(p)

    def test_20_toggle_never_resizes_a_fixed_game(self):
        # Super+V (miosd placement toggle) on a fixed-size game that never re-renders at another size.
        self.require_x11()
        p, _ = self.probe('steam_app_4105', '--fixed', '--no-adapt', '--size', '480x320', '--color', 'e04040')
        c = self.settled(lambda c: c['class'] == 'steam_app_4105')
        before = black_fraction(self.shot('toggle-before'), c['at'] + c['size'], self.scale)
        t = subprocess.run([MIOSD, 'placement', 'toggle', '--window', c['address']], env=self.env,
                           capture_output=True, text=True, timeout=30)
        self.assertEqual(t.returncode, 0, t.stderr)
        c = self.settled(lambda c: c['class'] == 'steam_app_4105')
        after = black_fraction(self.shot('toggle-after'), c['at'] + c['size'], self.scale)
        (self.out / 'toggle.json').write_text(json.dumps({'before': before, 'after': after, 'client': c}))
        self.assertEqual(c['size'], [480, 320], f'toggle resized a fixed-size game to {c["size"]}')
        self.assertLess(after, 0.05, f'black area after toggle: {after}')
        self.stop(p)

    def test_21_fixed_game_cannot_be_grown_past_its_swapchain(self):
        # pin_fixed_size: a scripted resize (the same core path as a drag) of a placed fixed-size game that never
        # re-renders leaves it at its size, so no black area appears. Old miosd: the window grows and shows black.
        self.require_x11()
        p, _ = self.probe('steam_app_4106', '--fixed', '--no-adapt', '--size', '480x320', '--color', '40a0e0')
        c = self.settled(lambda c: c['class'] == 'steam_app_4106')
        self.ctl('eval', f"hl.dispatch(hl.dsp.window.resize({{x=840, y=600, window='address:{c['address']}'}}))")
        # The restore waits for settle_ms and for every pointer button (the host's evdev) to be released, so allow a
        # few seconds; the old code never restores at all.
        t0, latency = time.monotonic(), None
        while time.monotonic() - t0 < 4.0:
            c = self.wait_for(lambda c: c['class'] == 'steam_app_4106', 1)
            if c['size'] == [480, 320] and time.monotonic() - t0 > 0.1:
                latency = round(time.monotonic() - t0, 2)
                break
            time.sleep(0.05)
        c = self.settled(lambda c: c['class'] == 'steam_app_4106', 0.5)
        frac = black_fraction(self.shot('pin-after'), c['at'] + c['size'], self.scale)
        (self.out / 'pin.json').write_text(json.dumps({'black': frac, 'restore_latency_s': latency, 'client': c}))
        self.assertEqual(c['size'], [480, 320], f'fixed-size game grown to {c["size"]} (black {frac})')
        self.assertLess(frac, 0.05, f'black area after resize: {frac}')
        self.stop(p)

    # Operator moves (verifier round-2 regression): the daemon cannot tell who moved a window, so position alone is
    # never a remap. A keyboard move binding or a released drag is a dispatch with no button held at the next poll.

    def sample(self, address, secs=3.0):
        samples, t0 = [], time.monotonic()
        while time.monotonic() - t0 < secs:
            c = self.wait_for(lambda c: c['address'] == address, 1)
            samples.append([round(time.monotonic() - t0, 2), c['at'], c['size'], c['floating'], c['tags']])
            time.sleep(0.2)
        return samples

    def log_mark(self):
        """Offset into placement.log: Hyprland reuses a closed window's address, so a later window must not be
        judged by an earlier one's log lines."""
        return (self.out / 'placement.log').stat().st_size

    def refused_in_log(self, address, mark=0):
        with open(self.out / 'placement.log', 'rb') as f:
            f.seek(mark)
            lines = f.read().decode(errors='replace').splitlines()
        return [l for l in lines if address in l and 'refused' in l]

    def restart_daemon(self, log):
        """`miosd placement serve` restarted (per-window state lost): what is mapped is adopted again."""
        d = type(self).daemon
        d.terminate()
        d.wait(5)
        type(self).daemon = subprocess.Popen([MIOSD, 'placement', 'serve'], env=self.env,
                                             stdout=open(self.out / log, 'w'), stderr=subprocess.STDOUT)
        time.sleep(2.0)

    def operator_move(self, name, cls_name, args, target):
        self.require_x11()
        self.mark = self.log_mark()
        p, _ = self.probe(cls_name, *args, seconds=20)
        c0 = self.settled(lambda c: c['class'] == cls_name, 2.0)
        self.ctl('eval', f"hl.dispatch(hl.dsp.window.move({{x={target[0]}, y={target[1]}, window='address:{c0['address']}'}}))")
        samples = self.sample(c0['address'])
        (self.out / f'move-{name}.json').write_text(json.dumps({'placed': [c0['at'], c0['size'], c0['tags']], 'target': target,
                                                               'output': self.output, 'samples': samples}, indent=1))
        self.stop(p)
        return c0, samples

    def test_22_operator_move_of_resizable_exe_window_partly_offscreen(self):
        # A resizable Wine application window (<app>.exe is a resizable game) moved past the right edge: the move
        # stands, and tile-on-move treats it like every placed window. Round-2 code: jumped back to its placement.
        self.refresh()
        ox, oy, ow, oh = self.output
        target = (int(ox + ow - 300), int(oy + 60))
        c0, samples = self.operator_move('resizable-exe', 'editor.exe', ['--size', '900x600'], target)
        last = samples[-1]
        self.assertFalse(last[3] and (last[1], last[2]) == (c0['at'], c0['size']), f'operator move undone: {samples}')
        self.assertTrue(not last[3] or last[1] == list(target), f'neither at the drop point nor tiled: {samples}')
        self.assertEqual(self.refused_in_log(c0['address'], self.mark), [])

    def test_23_operator_move_of_fixed_game_partly_offscreen(self):
        self.refresh()
        ox, oy, ow, oh = self.output
        target = (int(ox + ow - 200), int(oy + 60))
        c0, samples = self.operator_move('fixed-game', 'steam_app_4301', ['--fixed', '--size', '480x320'], target)
        self.assertTrue(all(s[1] == list(target) and s[2] == [480, 320] and s[3] for s in samples[2:]),
                        f'fixed game not left where the operator put it: {samples}')
        self.assertEqual(self.refused_in_log(c0['address'], self.mark), [])

    def test_24_game_moving_itself_partly_offscreen_stands(self):
        # Position alone is never refused, whoever moved it (the round-2 code refused this and the operator's moves).
        self.require_x11()
        self.refresh()
        ox, oy, ow, oh = self.output
        to = (int(ox + ow - 160), int(oy + 40))
        p, log = self.probe('steam_app_4302', '--fixed', '--size', '480x320', '--remap-root', '2500',
                            '--remap-to', f'{to[0]},{to[1]},480x320', seconds=12)
        c0 = self.settled(lambda c: c['class'] == 'steam_app_4302', 1.5)
        time.sleep(2.0)
        samples = self.sample(c0['address'], 2.0)
        events = [json.loads(l) for l in open(log)]
        (self.out / 'self-move.json').write_text(json.dumps({'placed': [c0['at'], c0['size']], 'to': to, 'samples': samples}, indent=1))
        self.stop(p)
        self.assertTrue(any(e['event'] == 'request' for e in events), 'probe issued its move')
        self.assertTrue(all(s[1] == list(to) and s[2] == [480, 320] for s in samples), f'self-move undone: {samples}')

    def test_25_oversize_remap_that_is_not_the_root_is_refused(self):
        # Negative control for 22-24: a size no output can hold is still a remap, refused back to the placement.
        self.require_x11()
        self.refresh()
        ox, oy, ow, oh = self.output
        mark = self.log_mark()
        p, log = self.probe('steam_app_4303', '--size', '1600x1000', '--pos', '0,0', '--remap-root', '2500',
                            '--remap-to', f'40,0,{int(ow) + 300}x{int(oh) - 100}', seconds=12)
        c0 = self.settled(lambda c: c['class'] == 'steam_app_4303')
        time.sleep(2.0)
        c = self.settled(lambda c: c['class'] == 'steam_app_4303', 1.0)
        events = [json.loads(l) for l in open(log)]
        self.stop(p)
        self.assertTrue(any(e['event'] == 'request' and e['w'] == int(ow) + 300 for e in events), 'probe issued its remap')
        self.assertEqual(tuple(c['at'] + c['size']), tuple(c0['at'] + c0['size']), f'oversize remap honoured: {c["at"]} {c["size"]}')
        self.assertTrue(self.refused_in_log(c0['address'], mark), 'no refusal logged')

    def test_26_fixed_game_readopted_after_daemon_restart(self):
        # A placed fixed game is watched again after `miosd placement serve` restarts (a grow is restored).
        self.require_x11()
        p, _ = self.probe('steam_app_4401', '--fixed', '--no-adapt', '--size', '480x320', seconds=25)
        c = self.settled(lambda c: c['class'] == 'steam_app_4401')
        self.restart_daemon('placement-restarted.log')
        self.ctl('eval', f"hl.dispatch(hl.dsp.window.resize({{x=840, y=600, window='address:{c['address']}'}}))")
        time.sleep(4.0)
        c2 = self.wait_for(lambda x: x['address'] == c['address'], 2)
        (self.out / 'readopt.json').write_text(json.dumps({'before': [c['at'], c['size']], 'after': [c2['at'], c2['size']]}))
        self.stop(p)
        self.assertEqual(c2['size'], [480, 320], 'not re-adopted after restart')

    def test_27_toggle_after_tile_and_refloat_keeps_fixed_size(self):
        self.require_x11()
        p, _ = self.probe('steam_app_4402', '--fixed', '--no-adapt', '--size', '480x320', seconds=25)
        c = self.settled(lambda c: c['class'] == 'steam_app_4402')
        w = f"'address:{c['address']}'"
        self.ctl('eval', f"hl.dispatch(hl.dsp.window.float({{action='disable', window={w}}}))")
        time.sleep(1.0)
        self.ctl('eval', f"hl.dispatch(hl.dsp.window.float({{action='enable', window={w}}}))")
        time.sleep(1.5)
        t = subprocess.run([MIOSD, 'placement', 'toggle', '--window', c['address']], env=self.env, capture_output=True,
                           text=True, timeout=30)
        time.sleep(1.5)
        c2 = self.wait_for(lambda x: x['address'] == c['address'], 2)
        (self.out / 'retoggle.json').write_text(json.dumps({'after': [c2['at'], c2['size'], c2['floating'], c2['tags']], 'rc': t.returncode}))
        self.stop(p)
        self.assertEqual(t.returncode, 0, t.stderr)
        self.assertTrue(c2['floating'] and c2['size'] == [480, 320], f'toggle tiled/resized it: {c2["size"]} floating={c2["floating"]}')

    def test_70_shaderglass_pane_over_fullscreen_target_after_daemon_restart(self):
        # Verifier round-2 defect A: the ShaderGlass pane (Wine class shaderglass.exe, which the games rule tags;
        # pinned by its own rule) follows its target exactly, and over a fullscreen target on one output that box is
        # the output = the XWayland root. A fresh map never watched it (pinned), but adopt() after a daemon restart
        # had no pinned/exclude gate and refused the follower's placement. One gate now decides both.
        self.require_x11()
        self.refresh()
        ox, oy, ow, oh = (int(round(v)) for v in self.output)
        sg = [l.strip() for l in LUA.read_text().splitlines()
              if re.match(r'^\s*hl\.window_rule\(\{\["name"\] = "mios-shaderglass(-glass)?"', l)]
        self.assertTrue(sg, f'no mios-shaderglass rule in {LUA}')
        evals = [self.ctl('eval', l).strip() for l in sg]
        mark = self.log_mark()
        p, _ = self.probe('shaderglass.exe', '--title', 'ShaderGlass (live)', '--size', '800x600', seconds=40)
        c0 = self.settled(lambda c: c['class'] == 'shaderglass.exe', 1.6)
        a = c0['address']
        place = lambda x, y, w, h: self.ctl('eval', f"hl.dispatch(hl.dsp.window.resize({{x={w}, y={h}, window='address:{a}'}})); "
                                                 f"hl.dispatch(hl.dsp.window.move({{x={x}, y={y}, window='address:{a}'}}))")
        rec = {'evals': evals, 'output': [ox, oy, ow, oh], 'mapped': [c0['at'], c0['size'], c0['floating'], c0['pinned'], c0['tags']]}
        place(ox, oy, ow, oh)  # in-run control: before a restart, the follower's full-output placement stands
        rec['before_restart'] = self.sample(a, 2.0)
        place(ox + 100, oy + 120, 800, 600)
        time.sleep(1.0)
        self.restart_daemon('placement-sg-restarted.log')
        place(ox, oy, ow, oh)
        rec['after_restart'] = self.sample(a, 3.0)
        with open(self.out / 'placement.log', 'rb') as f:
            f.seek(mark)
            before = f.read().decode(errors='replace').splitlines()
        after = (self.out / 'placement-sg-restarted.log').read_text().splitlines()
        rec['log'] = [l for l in before + after if a in l]
        (self.out / 'shaderglass-restart.json').write_text(json.dumps(rec, indent=1))
        self.stop(p)
        self.assertTrue(rec['mapped'][3], f'pane not pinned by the shaderglass rule: {rec["mapped"]}')
        self.assertTrue(any(t.startswith('mios-place-game') for t in rec['mapped'][4]),
                        f'precondition: the games rule tags the pane: {rec["mapped"][4]}')
        near = lambda s: all(abs(u - v) <= 2 for u, v in zip(s[1] + s[2], [ox, oy, ow, oh]))
        self.assertTrue(all(near(s) for s in rec['before_restart'][2:]), f'before restart: {rec["before_restart"]}')
        self.assertEqual([l for l in rec['log'] if 'refused' in l], [], f'pane fought after restart: {rec["log"]}')
        self.assertTrue(all(near(s) for s in rec['after_restart'][2:]),
                        f'after restart the pane was moved off its target box: {rec["after_restart"]}')

    def test_90_operator_move_straddling_two_outputs(self):
        # Runs last: adds a headless output to the OWN nested compositor, to the right of the first, then releases a
        # fixed game and a resizable Wine window straddling both (a drag from one output to the next).
        self.require_x11()
        self.refresh()
        ox, oy, ow, oh = self.output
        self.ctl('output', 'create', 'headless', 'MIOS-TEST-2')
        mons = []
        for mode in ('1280x720', '1920x1080@60', 'preferred'):
            self.ctl('eval', f"hl.monitor({{output='MIOS-TEST-2', mode='{mode}', position='{int(ox + ow)}x0', scale=1}})")
            for _ in range(12):
                time.sleep(0.25)
                mons = json.loads(self.ctl('-j', 'monitors'))
                if len(mons) >= 2 and all(m['width'] > 0 for m in mons):
                    break
            if len(mons) >= 2 and all(m['width'] > 0 for m in mons):
                break
        (self.out / 'second-output.json').write_text(json.dumps(mons, indent=1))
        if not (len(mons) >= 2 and all(m['width'] > 0 for m in mons)):
            self.skipTest(f'no second sized output in the nested compositor: {[(m["name"], m["width"]) for m in mons]}')
        right = max(mons, key=lambda m: m['x'])
        for name, cls_name, args in (('straddle-fixed', 'steam_app_4501', ['--fixed', '--size', '480x320']),
                                     ('straddle-exe', 'mover.exe', ['--size', '900x600'])):
            target = (int(right['x'] - 200), 80)
            c0, samples = self.operator_move(name, cls_name, args, target)
            last = samples[-1]
            self.assertFalse(last[3] and last[1] == c0['at'], f'{name}: drag across outputs undone: {samples}')
            self.assertEqual(self.refused_in_log(c0['address'], self.mark), [], name)

    def wine(self, exe, cls_name):
        prefix = os.environ.get('MIOS_LIVE_WINEPREFIX')
        if not (prefix and shutil.which('wine') and self.x11):
            self.skipTest('MIOS_LIVE_WINEPREFIX / wine / nested XWayland unavailable')
        env = dict(self.env, WINEPREFIX=prefix, WINEDEBUG='-all', WINEDLLOVERRIDES='mscoree,mshtml=')
        self.spawn(['wine', exe], env=env, log=self.out / f'wine-{exe}.log')
        c = self.wait_for(lambda c: c['class'].lower() == cls_name, 40)
        self.assertIsNotNone(c, f'{exe} never mapped')
        return self.settled(lambda c: c['class'].lower() == cls_name, 2.5)

    def test_30_wine_fixed_size_window_is_centred_at_its_own_size(self):
        c = self.wine('winemine', 'winemine.exe')
        self.assertIn('mios-place-game-fixed', [t.rstrip('*') for t in c['tags']], c['tags'])
        self.assertNotIn('mios-place-game', [t.rstrip('*') for t in c['tags']], 'winemine declares a fixed size')
        self.assert_inside_output(c)
        self.assert_centred(c)

    def test_31_wine_resizable_window_takes_the_opening_size(self):
        c = self.wine('notepad', 'notepad.exe')
        self.assertIn('mios-place-game', [t.rstrip('*') for t in c['tags']], c['tags'])
        self.assertEqual(tuple(c['at'] + c['size']), self.policy())

    def vk_resize(self, wsi):
        if wsi == 'xcb':
            self.require_x11()
        if not shutil.which('vkcube'):
            self.skipTest('vkcube missing')
        p = self.spawn(['vkcube', '--wsi', wsi], log=self.out / f'vkcube-{wsi}.log')
        c = self.wait_for(lambda c: c['title'].lower().startswith('vkcube'), 20)
        self.assertIsNotNone(c, f'vkcube {wsi} never mapped')
        time.sleep(1.0)
        rows = []
        for i, (w, h) in enumerate([(520, 360), (760, 520), (430, 300)]):
            self.ctl('eval', f"local w='address:{c['address']}'; hl.dispatch(hl.dsp.window.float({{action='enable', window=w}})); hl.dispatch(hl.dsp.window.resize({{x={w}, y={h}, window=w}}))")
            time.sleep(1.2)
            c2 = self.wait_for(lambda x: x['address'] == c['address'], 3)
            frac = black_fraction(self.shot(f'vkcube-{wsi}-{i}'), c2['at'] + c2['size'], self.scale)
            rows.append({'requested': [w, h], 'size': c2['size'], 'black': frac})
        (self.out / f'vkcube-{wsi}.json').write_text(json.dumps(rows))
        self.stop(p)
        for r in rows:
            self.assertEqual(r['size'], r['requested'], f'{wsi}: configure not applied {rows}')
            self.assertLess(r['black'], 0.05, f'{wsi}: black after resize {rows}')

    def test_40_vulkan_xcb_swapchain_follows_resizes(self):
        self.vk_resize('xcb')

    def test_41_vulkan_wayland_swapchain_follows_resizes(self):
        self.vk_resize('wayland')


if __name__ == '__main__':
    unittest.main(verbosity=2)
