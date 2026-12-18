#!/usr/bin/env python3
# AI-hint: Proves the greenboot rollback contract: the SSOT owns the attempt budget, a failed required check fails the run, and the health set is not a bare "booted".
"""Task 2504: failed health check -> red -> reboot -> boot-loader fallback, checked statically and by running the runner."""
import os, re, subprocess, tempfile, tomllib, unittest

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
def rd(p):
    with open(os.path.join(ROOT, p), encoding="utf-8") as f:
        return f.read()

def conf_attempts(text):
    m = re.search(r"^GREENBOOT_MAX_BOOT_ATTEMPTS=(\d+)$", text, re.M)
    return int(m.group(1)) if m else None

def toml_attempts(text):
    return tomllib.loads(text).get("greenboot", {}).get("max_boot_attempts")

class Rollback(unittest.TestCase):
    def test_budget_is_in_ssot_and_agrees(self):
        t = toml_attempts(rd("usr/share/mios/mios.toml"))
        self.assertIsInstance(t, int)
        self.assertGreaterEqual(t, 1)
        self.assertEqual(t, conf_attempts(rd("usr/lib/greenboot/greenboot.conf")))

    def test_negative_disagreement_detected(self):
        self.assertNotEqual(toml_attempts('[greenboot]\nmax_boot_attempts = 5\n'),
                            conf_attempts("GREENBOOT_MAX_BOOT_ATTEMPTS=3\n"))
        self.assertIsNone(toml_attempts('[greenboot]\n'))

    def test_health_set_is_not_just_booted(self):
        gb = tomllib.loads(rd("usr/share/mios/mios.toml"))["greenboot"]
        self.assertGreaterEqual(len(gb["critical_services"]), 3)
        self.assertTrue(os.path.isfile(os.path.join(ROOT, "usr/lib/greenboot/check/required.d/40-mios-ai-plane.sh")))

    def test_failed_required_check_fails_runner(self):
        """Run the real runner against a scratch tree: one failing required script must yield exit 1 and no green.d."""
        text = rd("usr/libexec/mios/mios-boot-checks")
        with tempfile.TemporaryDirectory(prefix="mios-gb-") as tmp:
            for d in ("usr/lib/greenboot/check/required.d", "usr/lib/greenboot/check/wanted.d",
                      "usr/lib/greenboot/green.d", "usr/lib/greenboot/red.d", "etc/greenboot", "etc/motd.d", "bin"):
                os.makedirs(os.path.join(tmp, d))
            def put(rel, body):
                p = os.path.join(tmp, rel)
                with open(p, "w") as f: f.write("#!/usr/bin/bash\n" + body + "\n")
                os.chmod(p, 0o755)
            put("bin/grub2-editenv", 'echo "$*" >> %s/editenv.log' % tmp)
            def run(required_rc):
                for f in os.listdir(os.path.join(tmp, "usr/lib/greenboot/green.d")): os.remove(os.path.join(tmp, "usr/lib/greenboot/green.d", f))
                put("usr/lib/greenboot/check/required.d/10-x.sh", "exit %d" % required_rc)
                put("usr/lib/greenboot/green.d/10-g.sh", "touch %s/green-ran" % tmp)
                put("usr/lib/greenboot/red.d/10-r.sh", "touch %s/red-ran" % tmp)
                for m in ("green-ran", "red-ran", "editenv.log"):
                    try: os.remove(os.path.join(tmp, m))
                    except FileNotFoundError: pass
                script = text.replace("/usr/lib/greenboot", tmp + "/usr/lib/greenboot").replace("/etc/greenboot", tmp + "/etc/greenboot").replace("/etc/motd.d", tmp + "/etc/motd.d").replace("/run/ostree-booted", tmp + "/no-ostree")
                sp = os.path.join(tmp, "runner.sh"); open(sp, "w").write(script)
                env = dict(os.environ, PATH=tmp + "/bin:" + os.environ["PATH"])
                return subprocess.run(["bash", sp], env=env, capture_output=True, text=True).returncode
            self.assertEqual(run(1), 1)
            self.assertTrue(os.path.exists(os.path.join(tmp, "red-ran")))
            self.assertFalse(os.path.exists(os.path.join(tmp, "green-ran")))
            self.assertEqual(run(0), 0)
            self.assertTrue(os.path.exists(os.path.join(tmp, "green-ran")))
            self.assertIn("boot_success=1", open(os.path.join(tmp, "editenv.log")).read())

if __name__ == "__main__":
    unittest.main()
