#!/usr/bin/env python3
# AI-hint: Task 2002: mios-unit-gen fails on After/Before cycles and self-dependencies and emits a topo order.
import atexit, os, shutil, subprocess, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
MANIFEST = ROOT / "tools/native/mios-unit-gen/Cargo.toml"
TARGET = os.environ.get("CARGO_TARGET_DIR", "/var/tmp/mios-lane-x570-t2002/target")
TC = "/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin"


def run(root, *args):
    env = dict(os.environ, CARGO_TARGET_DIR=TARGET, PATH=TC + ":" + os.environ["PATH"])
    return subprocess.run(
        ["cargo", "run", "--offline", "-q", "--manifest-path", str(MANIFEST), "--",
         *args, "--root", str(root)],
        capture_output=True, text=True, env=env)


def fixture(units):
    d = Path(tempfile.mkdtemp())
    atexit.register(shutil.rmtree, d, True)
    (d / "usr/share/mios").mkdir(parents=True)
    body = "".join(f'[units."{n}".Unit]\n{u}\n' for n, u in units)
    (d / "usr/share/mios/mios.toml").write_text(body)
    return d


class Ordering(unittest.TestCase):
    def test_cycle_fails_with_path(self):
        d = fixture([("a.service", 'After = "b.service"'),
                     ("b.service", 'After = "c.service"'),
                     ("c.service", 'Before = "b.service"\nAfter = "a.service"')])
        r = run(d, "--ordering")
        self.assertEqual(r.returncode, 1, r.stderr)
        self.assertIn("a.service -> ", r.stderr + " ")  # path printed
        self.assertRegex(r.stderr, r"ordering cycle: \S+ -> \S+ -> \S+")
        # generation itself refuses too
        self.assertNotEqual(run(d, "--list").returncode, 0)

    def test_self_requires_fails(self):
        d = fixture([("a.service", 'Requires = "a.service"')])
        r = run(d, "--ordering")
        self.assertEqual(r.returncode, 1)
        self.assertIn("names the unit itself", r.stderr)

    def test_acyclic_orders_and_warns_race(self):
        d = fixture([("a.service", 'After = "b.service"'),
                     ("c.service", 'Requires = "b.service"')])
        r = run(d, "--ordering")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertLess(r.stdout.split().index("b.service"), r.stdout.split().index("a.service"))
        self.assertIn("RACE  c.service", r.stderr)

    def test_real_ssot_is_acyclic(self):
        r = run(ROOT, "--ordering")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertGreater(len(r.stdout.split()), 100)


if __name__ == "__main__":
    unittest.main()
