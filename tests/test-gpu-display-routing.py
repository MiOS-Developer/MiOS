#!/usr/bin/env python3
# AI-hint: The two parts of the per-GPU desktop routing that need a real two-GPU desktop: which cards a session lights or leaves dark, and a login typed into the real tuigreet hosted on the dGPU's card. Everything else is in the Rust tests.
# Run: MIOS_GEN=<mios-gen> python3 -I tests/test-gpu-display-routing.py
# Changes nothing on the machine: a temporary settings root, a mock greetd socket, a private headless compositor.
# AI-related: src/mios-rs/mios-tests/src/audio_video_gpu/gpu.rs, tools/native/mios-gen/src/gpu_topology.rs, tools/native/mios-gen/src/greeter.rs, usr/libexec/mios/mios-greeter-session, tests/greeter/mock_greetd.py, tests/greeter/vkbd.py
import glob
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
GEN = os.environ.get("MIOS_GEN", os.path.join(ROOT, "tools/native/target/x86_64-unknown-linux-musl/release/mios-gen"))
LAUNCHER = os.path.join(ROOT, "usr/libexec/mios/mios-greeter-session")
MOCK = os.path.join(HERE, "greeter/mock_greetd.py")
VKBD = os.path.join(HERE, "greeter/vkbd.py")
CLEAN = {k: v for k, v in os.environ.items() if not k.startswith(("MIOS_", "ALACRITTY_")) and k not in (
    "WAYLAND_DISPLAY", "DISPLAY", "HYPRLAND_INSTANCE_SIGNATURE", "GREETD_SOCK", "TMUX", "TMUX_PANE")}


def drm_gpus():
    """{pci: [card, render node]} of this machine."""
    out = {}
    for kind, at in (("card", 0), ("renderD", 1)):
        for node in sorted(glob.glob(f"/sys/class/drm/{kind}[0-9]*")):
            name = os.path.basename(node)
            if "-" not in name:
                pci = os.path.basename(os.path.realpath(node + "/device"))
                out.setdefault(pci, [None, None])[at] = "/dev/dri/" + name
    return out


def identities():
    try:
        return {p: open(f"/etc/mios/hyprland/{p}-pci").read().strip() for p in ("igpu", "dgpu")}
    except OSError:
        return {}


GPUS = drm_gpus()
IDS = identities()
READY = len(IDS) == 2 and all(IDS[p] in GPUS for p in IDS) and os.access(GEN, os.X_OK)
HAVE_GUI = all(shutil.which(b) for b in ("cage", "alacritty")) and os.access("/usr/bin/tuigreet", os.X_OK)


def wait_for(pred, timeout):
    end = time.monotonic() + timeout
    while not pred() and time.monotonic() < end:
        time.sleep(0.1)
    return pred()


@unittest.skipUnless(READY, "needs mios-gen and a host with an iGPU and a dGPU identity")
class TwoGpuDesktop(unittest.TestCase):
    def folder(self, **kw):
        path = tempfile.mkdtemp(prefix="mios-routing-", **kw)
        self.addCleanup(shutil.rmtree, path, True)
        return path

    def dry_run(self, command, *args, change=("", "")):
        """The plan of `mios-gen COMMAND` for this machine's GPUs and the settings of this checkout."""
        root = self.folder()
        with open(os.path.join(ROOT, "usr/share/mios/mios.toml")) as f:
            text = f.read()
        self.assertIn(change[0], text)
        files = {"usr/share/mios/mios.toml": text.replace(*change, 1)}
        files.update({f"etc/mios/hyprland/{p}-pci": pci + "\n" for p, pci in IDS.items()})
        files.update(dict.fromkeys(("usr/libexec/mios/mios-greeter-session", "usr/bin/cage", "usr/bin/alacritty"), "#!/bin/sh\n"))
        for name, content in files.items():
            path = os.path.join(root, name)
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w") as f:
                f.write(content)
            os.chmod(path, 0o755)
        done = subprocess.run([GEN, command, "--root", root, *args, "--dry-run"], capture_output=True, text=True,
                              env=dict(CLEAN, HOME=root), timeout=120)
        self.assertEqual(done.returncode, 0, done.stderr)
        return json.loads(done.stdout)

    def test_a_session_lights_its_own_card_and_leaves_the_other_dark(self):
        (igpu, _), (dgpu, dgpu_render) = GPUS[IDS["igpu"]], GPUS[IDS["dgpu"]]
        plan = self.dry_run("hyprland-session", "--hardware-profile", "dgpu")
        self.assertEqual((plan["devices"], plan["headless_devices"], plan["render_node"]), ([dgpu], [igpu], dgpu_render))
        self.assertEqual(self.dry_run("hyprland-session", "--hardware-profile", "igpu")["devices"], [igpu])
        after = "\n# The login greeter on this GPU"
        both = ("include_other_devices = false" + after, "include_other_devices = true" + after)
        plan = self.dry_run("hyprland-session", "--hardware-profile", "dgpu", change=both)
        self.assertEqual((plan["devices"], plan["headless_devices"]), ([dgpu, igpu], []))

    @unittest.skipUnless(HAVE_GUI, "cage, alacritty or tuigreet missing")
    def test_a_login_typed_into_the_hosted_tuigreet_starts_the_session(self):
        tmp, card = self.folder(), GPUS[IDS["dgpu"]][0]
        runtime = self.folder(dir=os.environ.get("XDG_RUNTIME_DIR") or "/tmp")  # socket paths must stay short
        sock, transcript, config = (os.path.join(d, n) for d, n in (
            (runtime, "greetd.sock"), (tmp, "transcript.jsonl"), (tmp, "terminal.toml")))
        with open(config, "w") as f:
            f.write(self.dry_run("hyprland-greeter", "--kind", "tuigreet", "--hardware-profile", "dgpu")["terminal_config_text"])
        log = open(os.path.join(tmp, "launcher.log"), "w+")
        self.addCleanup(log.close)

        def output():
            log.seek(0)
            return log.read()

        def start(*argv, **env):
            proc = subprocess.Popen(argv, env=dict(CLEAN, XDG_RUNTIME_DIR=runtime, **env), start_new_session=True,
                                    stdout=log, stderr=subprocess.STDOUT)

            def stop():
                try:
                    os.killpg(proc.pid, signal.SIGKILL)  # only the group started here
                except ProcessLookupError:
                    pass
                proc.wait(5)
            self.addCleanup(stop)
            return proc

        start(sys.executable, "-I", MOCK, sock, transcript, "--user", "mios=hunter2")
        self.assertTrue(wait_for(lambda: os.path.exists(sock), 5), "mock greetd did not start")
        launcher = start(
            "/bin/sh", LAUNCHER, "--client", "terminal", "--terminal", shutil.which("alacritty"), "--terminal-config", config,
            "--drm-device", card, "--", "/usr/bin/tuigreet", "--time", "--asterisks",
            "--cmd", "/usr/bin/mios-gen hyprland-session --hardware-profile dgpu",
            WLR_BACKENDS="headless", WLR_LIBINPUT_NO_DEVICES="1", GREETD_SOCK=sock, MIOS_GREETER_HOST_CHILD=GEN)
        status = os.path.join(runtime, "mios-greeter.*/status")
        self.assertTrue(wait_for(lambda: any(open(p).read().strip() == "ready" for p in glob.glob(status)), 25), output())
        time.sleep(2)
        typed = subprocess.run([sys.executable, "-I", VKBD, "--allow-close", "text:mios", "key:Enter", "sleep:800",
                                "text:hunter2", "key:Enter"], timeout=60, capture_output=True, text=True,
                               env=dict(CLEAN, XDG_RUNTIME_DIR=runtime, WAYLAND_DISPLAY="wayland-0"))
        self.assertEqual(typed.returncode, 0, typed.stderr)
        self.assertEqual(launcher.wait(30), 0, output())
        with open(transcript) as f:
            rows = [json.loads(line) for line in f if line.strip()]
        started = [r["msg"]["cmd"] for r in rows if r["dir"] == "in" and r["msg"].get("type") == "start_session"]
        self.assertEqual(len(started), 1, rows)
        self.assertIn("hyprland-session", " ".join(started[0]))
        said = output()
        self.assertIn("started terminal greeter", said)
        self.assertIn(f"DRM {card}", said)
        self.assertNotIn("starting text greeter", said, "no console fallback after a login")


if __name__ == "__main__":
    unittest.main(verbosity=2)
