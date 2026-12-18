#!/usr/bin/env python3
"""task_1986: the greenboot AI-plane check also asserts SSOT-derived core units."""
import os, pathlib, subprocess, tempfile, textwrap, unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
CHECK = ROOT / "usr/lib/greenboot/check/required.d/40-mios-ai-plane.sh"
WIRE = ROOT / "automation/78-greenboot.sh"

SSOT = """
[units."mios-a.service".Install]
WantedBy = "multi-user.target"
[units."mios-b.timer".Install]
WantedBy = "timers.target"
[units."mios-root.target".Unit]
Description = "root"
[units."mios-c.service.d/10-x.conf".Service]
Environment = "A=1"
"""


def extract(name):
    text = CHECK.read_text()
    start = text.index(name + "() {")
    end = text.index("\n}\n", start) + 3
    return text[start:end]


class CoreUnits(unittest.TestCase):
    def run_check(self, states, ssot=SSOT):
        with tempfile.TemporaryDirectory() as d:
            d = pathlib.Path(d)
            (d / "ssot.toml").write_text(ssot)
            bindir = d / "bin"
            bindir.mkdir()
            sc = bindir / "systemctl"
            sc.write_text(textwrap.dedent("""\
                #!/usr/bin/env bash
                u="${@: -1}"
                case "$1" in
                  show) grep -q "^$u=notfound" "$STATES" && echo not-found || echo loaded ;;
                  is-enabled) s="$(sed -n "s/^$u=//p" "$STATES")"; echo "${s:-enabled}" ;;
                esac
            """))
            sc.chmod(0o755)
            (d / "states").write_text("\n".join(f"{k}={v}" for k, v in states.items()))
            script = ("log(){ echo \"$*\"; }; fail(){ echo \"$*\" >&2; }; rc=0\n"
                      + extract("_core_units") + extract("check_core_units")
                      + "check_core_units\n")
            env = dict(os.environ, PATH=f"{bindir}:{os.environ['PATH']}",
                       MIOS_CORE_UNITS_SSOT=str(d / "ssot.toml"), STATES=str(d / "states"))
            return subprocess.run(["bash", "-c", script], env=env, capture_output=True, text=True)

    def test_healthy_passes_and_list_from_ssot(self):
        r = self.run_check({})
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("2 checked", r.stdout)
    
    def test_masked_unit_fails(self):
        r = self.run_check({"mios-a.service": "masked"})
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("mios-a.service", r.stderr)

    def test_missing_unit_fails(self):
        r = self.run_check({"mios-root.target": "notfound"})
        self.assertNotEqual(r.returncode, 0)

    def test_empty_ssot_fails(self):
        self.assertNotEqual(self.run_check({}, ssot="[x]\na=1\n").returncode, 0)

    def test_timer_not_multiuser_ignored(self):
        r = self.run_check({"mios-b.timer": "masked"})
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_wired(self):
        self.assertIn("check_core_units || rc=1", CHECK.read_text())
        self.assertIn("/usr/lib/greenboot/check/required.d/*.sh", WIRE.read_text())


if __name__ == "__main__":
    unittest.main()
