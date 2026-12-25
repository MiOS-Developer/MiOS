#!/usr/bin/env python3
# AI-hint: The ShaderGlass checks that need the network (MIOS_TEST_OFFLINE=1 skips) or a live desktop (MIOS_SHADERGLASS_LIVE_RENDER=1). Upstream: the WineCap patch applies to ShaderGlass HEAD, its newest tag and the pinned release, and hyprglass takes live_resample_fps = 0 as uncapped. Live: what a pane really renders and captures. Everything else is in the Rust test tables.
# AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/shaderglass.rs, src/mios-rs/miosd/src/shaderglass.rs, usr/share/mios/shaderglass/patches/winecap-mios-portal.patch, usr/share/mios/mios.toml [desktop.shaderglass]
"""ShaderGlass and Hyprglass checks against upstream and a live desktop."""

from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import tempfile
import time
import tomllib
import unittest

ROOT = os.environ.get("MIOS_TEST_ROOT") or os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
SSOT = os.environ.get("MIOS_VENDOR_TOML") or os.path.join(ROOT, "usr", "share", "mios", "mios.toml")
OFFLINE = os.environ.get("MIOS_TEST_OFFLINE") == "1"


def read(path: str) -> str:
    with open(path, encoding="utf-8") as f:
        return f.read()


def ssot() -> dict:
    with open(SSOT, "rb") as f:
        return tomllib.load(f)


def run(cmd: list[str], env: dict | None = None, cwd: str | None = None, timeout: int = 120) -> subprocess.CompletedProcess:
    return subprocess.run(cmd, capture_output=True, text=True, env=env, cwd=cwd, timeout=timeout)


def clone(url: str, dest: str, ref: str | None = None) -> bool:
    args = ["git", "-c", "advice.detachedHead=false", "clone", "--quiet", "--depth", "1"]
    if ref:
        args += ["--branch", ref]
    return run(args + [url, dest], timeout=300).returncode == 0


def fps_registered(src: str) -> list[str]:
    """Why hyprglass at `src` would not honour live_resample_fps = 0 for windows and layers (empty = it does)."""
    errors = []
    hpp = read(os.path.join(src, "src", "PluginConfig.hpp"))
    cpp = read(os.path.join(src, "src", "PluginConfig.cpp"))
    for group, key in (("windows", "WINDOWS_LIVE_RESAMPLE_FPS"), ("layers", "LAYERS_LIVE_RESAMPLE_FPS")):
        if not re.search(rf'{key}\s*=\s*"plugin:hyprglass:{group}:live_resample_fps"', hpp):
            errors.append(f"no option plugin:hyprglass:{group}:live_resample_fps")
        if not re.search(rf"addConfigValue<Config::Values::Int>\(handle, ConfigKeys::{key},", cpp):
            errors.append(f"{key} not registered as an int")
    if '"plugin:hyprglass:" + dotted' not in cpp or "std::replace(optionPath.begin(), optionPath.end(), '.', ':')" not in cpp:
        errors.append("hg.config no longer maps nested tables to plugin:hyprglass:<group>:<key>")
    for f, field in (("GlassDecoration.cpp", "windowsLiveResampleFps"), ("GlassLayerSurface.cpp", "layersLiveResampleFps")):
        body = read(os.path.join(src, "src", f))
        # v0.10.0: `if (fps > 0 && now - last < 1/fps) return;` -- v0.11.0+: `if (fps > 0) { ... defer ... }`.
        if field not in body or not re.search(r"\bfps\s*>\s*0\b", body):
            errors.append(f"{f}: the throttle no longer treats 0 as uncapped")
    return errors


@unittest.skipIf(OFFLINE, "MIOS_TEST_OFFLINE=1")
class Upstream(unittest.TestCase):
    def test_winecap_patch_applies_to_shaderglass_head_and_newest_release(self) -> None:
        sg = ssot()["desktop"]["shaderglass"]
        repo = sg["source_repository"]
        with tempfile.TemporaryDirectory() as t:
            if not clone(repo, os.path.join(t, "head")):
                self.skipTest(f"{repo} unreachable")
            tags = run(["git", "ls-remote", "--tags", "--refs", repo], timeout=120).stdout.split()
            versions = sorted({x.rsplit("/", 1)[1] for x in tags if x.startswith("refs/tags/")},
                              key=lambda v: [int(n) for n in re.findall(r"\d+", v)])
            self.assertTrue(versions, "no release tags")
            newest = versions[-1]
            self.assertTrue(clone(repo, os.path.join(t, "rel"), newest), newest)
            for tree in ("head", "rel"):
                for p in sg["winecap"]["patches"]:
                    r = run(["git", "-C", os.path.join(t, tree), "apply", "--check", os.path.join(ROOT, p)])
                    self.assertEqual(r.returncode, 0, f"{p} on {tree} ({newest}): {r.stderr}")
            # Negative control: the same check fails on a patch whose context no longer exists.
            bad = os.path.join(t, "bad.patch")
            with open(bad, "w", encoding="utf-8") as f:
                f.write(read(os.path.join(ROOT, sg["winecap"]["patches"][0])).replace(" #include <gio/gunixfdlist.h>", " #include <gio/gunixfdlist2.h>", 1))
            self.assertNotEqual(run(["git", "-C", os.path.join(t, "head"), "apply", "--check", bad]).returncode, 0)

    def test_the_pinned_release_takes_the_winecap_patches(self) -> None:
        d = ssot()
        sg = d["desktop"]["shaderglass"]
        pin = d["build"]["pins"][sg["bake"]["pin"]]
        tag = pin.get("tag_prefix", "") + pin["version"]
        with tempfile.TemporaryDirectory() as t:
            if not clone(sg["source_repository"], os.path.join(t, "pin"), tag):
                self.skipTest(f"{sg['source_repository']} {tag} unreachable")
            for p in sg["winecap"]["patches"]:
                r = run(["git", "-C", os.path.join(t, "pin"), "apply", "--check", os.path.join(ROOT, p)])
                self.assertEqual(r.returncode, 0, f"{p} on the pinned {tag}: {r.stderr}")

    def test_hyprglass_honours_live_resample_fps_zero(self) -> None:
        g = ssot()["desktop"]["hyprland"]["hyprglass"]
        with tempfile.TemporaryDirectory() as t:
            head = os.path.join(t, "head")
            if not clone(g["source_repository"], head):
                self.skipTest("hyprglass unreachable")
            self.assertEqual(fps_registered(head), [], "hyprglass HEAD")
            # The commit the build takes for the held Hyprland release (hyprpm.toml commit_pins of HEAD).
            ls = run(["git", "ls-remote", g["hyprland_repository"], f"refs/tags/v{g['hyprland_version']}^{{}}",
                      f"refs/tags/v{g['hyprland_version']}"], timeout=120).stdout.splitlines()
            hl = next((l.split()[0] for l in ls if l.endswith("^{}")), ls[0].split()[0] if ls else None)
            pins = tomllib.loads(read(os.path.join(head, "hyprpm.toml")))["repository"].get("commit_pins", [])
            pinned = next((p for h, p in pins if h == hl), None)
            if pinned:
                r = run(["git", "-C", head, "fetch", "--quiet", "--depth", "1", "origin", pinned], timeout=300)
                self.assertEqual(r.returncode, 0, r.stderr)
                pin = os.path.join(t, "pin")
                run(["git", "-C", head, "worktree", "add", "--quiet", "--detach", pin, pinned])
                self.assertEqual(fps_registered(pin), [], f"hyprglass {pinned} (pinned for Hyprland {g['hyprland_version']})")
            # Negative control: a renamed option is caught.
            mut = os.path.join(t, "mut")
            shutil.copytree(head, mut, ignore=shutil.ignore_patterns(".git"))
            hpp = os.path.join(mut, "src", "PluginConfig.hpp")
            with open(hpp, "w", encoding="utf-8") as f:
                f.write(read(os.path.join(head, "src", "PluginConfig.hpp")).replace("windows:live_resample_fps", "windows:resample_rate"))
            self.assertTrue(fps_registered(mut))



@unittest.skipUnless(os.environ.get("MIOS_SHADERGLASS_LIVE_RENDER") == "1",
                     "live desktop rendering is opt-in (MIOS_SHADERGLASS_LIVE_RENDER=1)")
class LiveRendering(unittest.TestCase):
    """Check real rendered coverage, not just equal compositor rectangles."""

    def test_four_corners_remain_visible_after_wide_and_portrait_resizes(self):
        import sys
        import uuid
        from pathlib import Path
        from PIL import Image

        binary = os.environ.get("MIOS_SHADERGLASS_MIOSD") or "/usr/bin/miosd"
        evidence = Path(os.environ.get("MIOS_SHADERGLASS_RENDER_EVIDENCE") or
                        ("/tmp/mios-render-probe-" + uuid.uuid4().hex[:8]))
        evidence.mkdir(mode=0o700)
        evidence.chmod(0o700)
        name = "mios-render-probe-" + uuid.uuid4().hex[:8]
        target = None
        child = None
        log = (evidence / "mios-window.log").open("w")

        def checked(args):
            result = run(args, timeout=30)
            self.assertEqual(result.returncode, 0, result.stderr)
            return result.stdout

        def clients():
            return json.loads(checked(["hyprctl", "-j", "clients"]))

        def wait_for(predicate, timeout=12):
            until = time.monotonic() + timeout
            while time.monotonic() < until:
                value = predicate()
                if value:
                    return value
                time.sleep(0.1)
            self.fail("render probe did not reach its expected state")

        def corner_counts(path):
            counts = dict(red=0, blue=0, green=0, yellow=0)
            with Image.open(path) as image:
                for r, g, b in image.convert("RGB").get_flattened_data():
                    counts["red"] += r > 50 and r > 3*g and r > 3*b
                    counts["blue"] += b > 70 and b > 2*r and g > 2*r and b > g
                    counts["green"] += g > 50 and g > 3*r and g > 3*b
                    counts["yellow"] += r > 70 and g > 70 and b < min(r, g)/2 and 0.5 < r/g < 2
            return counts

        chart = """import os,signal
def draw(*unused):
 cols,rows=os.get_terminal_size()
 esc=chr(27);s=esc+'[0m'+esc+'[2J'+esc+'[H'
 for row,col,color in ((3,3,(255,25,25)),(3,max(3,cols-12),(15,120,255)),(max(3,rows-5),3,(25,255,25)),(max(3,rows-5),max(3,cols-12),(255,255,25))):
  for dy in (0,1,2):
   s+=esc+f'[{row+dy};{col}H'+esc+'[48;2;%d;%d;%dm'%color+' '*10+esc+'[0m'
 os.write(1,s.encode())
signal.signal(signal.SIGWINCH,draw)
draw()
while True:signal.pause()
"""
        results = []
        try:
            child = subprocess.Popen(
                ["alacritty", "--class", name, "--title", "MiOS render probe",
                 "-o", "window.opacity=1.0", "-e", sys.executable, "-c", chart],
                stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
            window = wait_for(lambda: next((c for c in clients() if c.get("class") == name), None))
            target = window["address"]
            window_ref = "address:" + target
            checked(["hyprctl", "eval",
                     f"hl.dispatch(hl.dsp.window.float({{action='enable',window='{window_ref}'}}))"])
            checked(["hyprctl", "eval",
                     f"hl.dispatch(hl.dsp.window.resize({{x=1100,y=700,window='{window_ref}'}}));"
                     f"hl.dispatch(hl.dsp.window.move({{x=400,y=180,window='{window_ref}'}}))"])
            time.sleep(0.8)
            checked([binary, "shaderglass", "attach", "--window", target])
            time.sleep(5)  # Allow capture, swapchain, and shader to become visible.
            # This private target is the only window the test ever detaches/closes.
            for label, width, height, x, y in (("wide", 1100, 700, 400, 180),
                                               ("portrait", 700, 950, 80, 60)):
                checked(["hyprctl", "eval",
                         f"hl.dispatch(hl.dsp.window.resize({{x={width},y={height},window='{window_ref}'}}));"
                         f"hl.dispatch(hl.dsp.window.move({{x={x},y={y},window='{window_ref}'}}))"])
                time.sleep(3)  # Do not sample the unshaded frame while resizing.
                image = evidence / ("mios-" + label + ".png")
                counts = {}
                rendered = False
                until = time.monotonic() + 12
                while time.monotonic() < until:
                    current = next((c for c in clients() if c.get("address") == target), None)
                    self.assertIsNotNone(current, "the owned probe window disappeared")
                    at, size = current["at"], current["size"]
                    checked(["grim", "-g", f"{at[0]},{at[1]} {size[0]}x{size[1]}", str(image)])
                    counts = corner_counts(image)
                    if all(value >= 50 for value in counts.values()):
                        # Require the shader pane to have mapped, so the unshaded
                        # source cannot make this check pass during startup.
                        panes = (json.loads(checked([binary, "shaderglass", "status"])).get("supervisor") or {}).get("panes", [])
                        if any(p.get("target") == target and p.get("window") for p in panes):
                            rendered = True
                            break
                    time.sleep(0.2)
                results.append(dict(layout=label, counts=counts, image=str(image)))
                (evidence / "mios-render-result.json").write_text(json.dumps(results, indent=2))
                self.assertTrue(rendered and all(value >= 50 for value in counts.values()),
                                f"{label}: missing captured corners: {counts}; evidence={evidence}")
            # Setup temporarily restores input; returning to overlay must fit again.
            for entering in (True, False):
                reply = json.loads(checked([binary, "shaderglass", "setup", "--window", target]))
                self.assertEqual(reply.get("setup"), entering)
                time.sleep(2)
                panes = (json.loads(checked([binary, "shaderglass", "status"])).get("supervisor") or {}).get("panes", [])
                pane = next(p for p in panes if p.get("target") == target)
                self.assertEqual(pane["state"], "setup" if entering else "overlay")
                overlay = next(c for c in clients() if c.get("address") == pane["window"])
                passthrough = any(tag.rstrip("*") == "mios-shaderglass-passthrough"
                                  for tag in overlay.get("tags", []))
                self.assertEqual(passthrough, not entering)
            current = next(c for c in clients() if c.get("address") == target)
            at, size = current["at"], current["size"]
            image = evidence / "mios-resumed.png"
            checked(["grim", "-g", f"{at[0]},{at[1]} {size[0]}x{size[1]}", str(image)])
            self.assertTrue(all(value >= 50 for value in corner_counts(image).values()),
                            f"resumed overlay lost a captured corner; evidence={evidence}")
            # Closing the owned source must close its overlay without a global stop.
            overlay_address = pane["window"]
            child.terminate()
            child.wait(timeout=10)
            wait_for(lambda: not any(c.get("address") == overlay_address for c in clients()))
        finally:
            if target:
                run([binary, "shaderglass", "detach", "--window", target], timeout=30)
            if child is not None:
                if child.poll() is None:
                    child.terminate()
                try:
                    child.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait(timeout=5)
            log.close()



@unittest.skipUnless(os.environ.get("MIOS_SHADERGLASS_LIVE_RENDER") == "1",
                     "live desktop capture is opt-in (MIOS_SHADERGLASS_LIVE_RENDER=1)")
class LiveCaptureIsolation(unittest.TestCase):
    """A restored capture must not redirect the next window's picker."""

    def test_restored_pane_does_not_steal_the_next_target(self):
        import sys
        import uuid
        from pathlib import Path
        from PIL import Image, ImageStat

        binary = os.environ.get("MIOS_SHADERGLASS_MIOSD") or "/usr/bin/miosd"
        evidence = Path(os.environ.get("MIOS_SHADERGLASS_RENDER_EVIDENCE") or
                        ("/tmp/mios-capture-isolation-" + uuid.uuid4().hex[:8]))
        evidence.mkdir(mode=0o700)
        evidence.chmod(0o700)
        suffix = uuid.uuid4().hex[:8]
        targets, children, records = [], [], []
        log = (evidence / "mios-window.log").open("w")

        def checked(args):
            result = run(args, timeout=30)
            self.assertEqual(result.returncode, 0, result.stderr)
            return result.stdout

        def clients():
            return json.loads(checked(["hyprctl", "-j", "clients"]))

        def panes():
            return (json.loads(checked([binary, "shaderglass", "status"])).get("supervisor") or {}).get("panes", [])

        def wait_for(predicate, timeout=20):
            until = time.monotonic() + timeout
            while time.monotonic() < until:
                result = predicate()
                if result:
                    return result
                time.sleep(0.1)
            self.fail("capture isolation did not reach its expected state")

        def mapped(target):
            return next((p for p in panes() if p.get("target") == target and
                         p.get("window") and p.get("state") == "overlay"), None)

        chart = """import os,signal
def draw(*unused):
 os.write(1,(chr(27)+'[48;2;'+os.environ['MIOS_PROBE_COLOR']+'m'+chr(27)+'[2J'+chr(27)+'[H').encode())
signal.signal(signal.SIGWINCH,draw)
draw()
while True:signal.pause()
"""
        try:
            self.assertFalse(panes(), "capture isolation requires an idle overlay supervisor")
            for index, color in enumerate(("255;15;15", "15;255;15")):
                name = "mios-capture-probe-" + suffix + "-" + str(index)
                child = subprocess.Popen(
                    ["alacritty", "--class", name, "--title", "MiOS capture isolation",
                     "-o", "window.opacity=1.0", "-e", sys.executable, "-c", chart],
                    env={**os.environ, "MIOS_PROBE_COLOR": color},
                    stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
                children.append(child)
                window = wait_for(lambda: next((c for c in clients() if c.get("class") == name), None))
                target = window["address"]
                targets.append(target)
                ref = "address:" + target
                checked(["hyprctl", "eval",
                         f"hl.dispatch(hl.dsp.window.float({{action='enable',window='{ref}'}}));"
                         f"hl.dispatch(hl.dsp.window.resize({{x=800,y=650,window='{ref}'}}));"
                         f"hl.dispatch(hl.dsp.window.move({{x={80+index*960},y=160,window='{ref}'}}))"])
            time.sleep(1)
            # Issue a restore token for this exact live source before reattaching it.
            checked([binary, "shaderglass", "attach", "--window", targets[0]])
            wait_for(lambda: mapped(targets[0]))
            time.sleep(5)
            checked([binary, "shaderglass", "detach", "--window", targets[0]])
            wait_for(lambda: not any(p.get("target") == targets[0] for p in panes()))
            checked([binary, "shaderglass", "attach", "--window", targets[0]])
            wait_for(lambda: mapped(targets[0]))
            time.sleep(3)
            picks = Path(os.environ["XDG_RUNTIME_DIR"]) / "mios/shaderglass/picks"
            pending_after_restore = len(list(picks.glob("*.json")))
            (evidence / "mios-request-state.json").write_text(json.dumps(
                dict(pending_after_restore=pending_after_restore), indent=2))
            checked([binary, "shaderglass", "attach", "--window", targets[1]])
            wait_for(lambda: mapped(targets[1]))
            time.sleep(5)
            for index, target in enumerate(targets):
                current = next(c for c in clients() if c.get("address") == target)
                at, size = current["at"], current["size"]
                image = evidence / ("mios-target-" + str(index) + ".png")
                checked(["grim", "-g", f"{at[0]},{at[1]} {size[0]}x{size[1]}", str(image)])
                with Image.open(image) as pixels:
                    width, height = pixels.size
                    center = pixels.convert("RGB").crop((width//4, height//4, 3*width//4, 3*height//4))
                    rgb = ImageStat.Stat(center).mean
                records.append(dict(target=target, expected=("red", "green")[index],
                                    mean_rgb=rgb, image=str(image)))
                (evidence / "mios-isolation-result.json").write_text(json.dumps(records, indent=2))
                primary, other = (rgb[0], rgb[1]) if index == 0 else (rgb[1], rgb[0])
                self.assertGreater(primary, max(30, 3*other),
                                   f"target {index} captured another window: {rgb}; evidence={evidence}")
            self.assertEqual(pending_after_restore, 0, "restored capture left a request for another picker")
            self.assertEqual(list(picks.glob("*.json")), [], "completed captures left unconsumed requests")
        finally:
            for target in targets:
                run([binary, "shaderglass", "detach", "--window", target], timeout=30)
            for child in children:
                if child.poll() is None:
                    child.terminate()
                try:
                    child.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait(timeout=5)
            log.close()


if __name__ == "__main__":
    unittest.main()
