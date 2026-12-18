#!/usr/bin/env python3
# AI-hint: Task 1921 gate -- every [templates.X] generated=true must name a real generator and a runnable byte-diff check.
# AI-related: usr/share/mios/mios.toml, usr/share/mios/templates/quadlet, tools/native/mios-gen/src/pod_quadlets.rs
"""generated=true is verified, not asserted: each such template declares
`generator` (an existing source file) and `generator_check` (a `{root}`
command that exits non-zero on byte divergence). The audit and a stub
regenerate-and-diff run are exercised with negative cases."""
import os, shlex, subprocess, sys, tempfile, tomllib, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
QUADLET_SPLIT = {"quadlet", "quadlet-container", "quadlet-pod", "quadlet-network", "quadlet-volume"}


def audit(templates, root):
    """Violation strings for generated=true templates lacking a verifiable generator."""
    bad = []
    for name, t in sorted(templates.items()):
        if not isinstance(t, dict) or t.get("generated") is not True:
            continue
        gen, chk = t.get("generator"), t.get("generator_check")
        if not isinstance(gen, str) or not os.path.isfile(os.path.join(root, gen)):
            bad.append(f"{name}: generator missing or not a file")
        if not isinstance(chk, str) or "{root}" not in chk or "--check" not in chk:
            bad.append(f"{name}: generator_check must be a '{{root}}' command ending in --check")
    return bad


def run_check(cmd, root):
    return subprocess.run(shlex.split(cmd.replace("{root}", root)), capture_output=True).returncode


class GeneratedTemplates(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as f:
            cls.templates = tomllib.load(f)["templates"]

    def test_every_generated_template_is_verifiable(self):
        self.assertEqual(audit(self.templates, ROOT), [])

    def test_quadlet_split_scaffolds_are_covered(self):
        gen = {n for n, t in self.templates.items() if isinstance(t, dict) and t.get("generated") is True}
        self.assertTrue(QUADLET_SPLIT <= gen)
        for n in QUADLET_SPLIT:
            self.assertTrue(os.path.isfile(os.path.join(ROOT, "usr/share/mios/templates", n)), n)

    def test_audit_goes_red_on_missing_or_weak_declaration(self):
        base = dict(self.templates)
        for key in ("generator", "generator_check"):
            t = dict(base["quadlet"]); t.pop(key)
            self.assertTrue(audit({**base, "quadlet": t}, ROOT), key)
        t = dict(base["quadlet-pod"], generator="tools/no-such-generator.rs")
        self.assertTrue(audit({**base, "quadlet-pod": t}, ROOT))
        t = dict(base["quadlet-pod"], generator_check="mios-gen pod-quadlets")
        self.assertTrue(audit({**base, "quadlet-pod": t}, ROOT))
        # a non-generated template is not required to declare one
        self.assertEqual(audit({"x": {"generated": False}}, ROOT), [])

    def test_regenerate_and_diff_goes_red_then_green(self):
        with tempfile.TemporaryDirectory() as d:
            shipped, golden = os.path.join(d, "quadlet"), os.path.join(d, "golden")
            for p in (shipped, golden):
                open(p, "w").write("[Container]\nImage=x@sha256:abc\n")
            chk = f"cmp -s {shlex.quote(shipped)} {shlex.quote(golden)} {{root}} --check"
            cmd = chk.replace(" {root} --check", "")
            self.assertEqual(run_check(cmd, d), 0)
            open(shipped, "w").write("[Container]\nImage=x\n")  # stripped @sha256
            self.assertNotEqual(run_check(cmd, d), 0)
            open(shipped, "w").write(open(golden).read())  # regenerate
            self.assertEqual(run_check(cmd, d), 0)

    def _gate(self, toml_text, check_ok):
        """Run check_generated_templates from 98-drift-checks.sh against a scratch root."""
        src = open(os.path.join(ROOT, "automation/98-drift-checks.sh")).read()
        i = src.find("check_generated_templates() {")
        self.assertGreaterEqual(i, 0, "gate function missing")
        fn = src[i:src.index("\ncheck_egress_firewall() {", i)]
        with tempfile.TemporaryDirectory() as d:
            real = os.path.realpath(d)
            self.assertNotEqual(real, "/")
            os.makedirs(os.path.join(d, "usr/share/mios"))
            open(os.path.join(d, "usr/share/mios/mios.toml"), "w").write(toml_text)
            open(os.path.join(d, "gen.rs"), "w").write("//\n")
            script = (f'ROOT={shlex.quote(d)}\n[[ "$ROOT" == /var/tmp/* || "$ROOT" == /tmp/* ]] || exit 9\n'
                      '_need_python(){ :; }\nnative_bin(){ return 1; }\n'
                      '_violation(){ echo "VIOLATION $*"; }\n' + fn + "\ncheck_generated_templates\n")
            out = subprocess.run(["bash", "-c", script], capture_output=True, text=True)
            return out.stdout

    def test_drift_gate_function_red_and_green(self):
        t = '[templates.x]\ngenerated = true\ngenerator = "gen.rs"\ngenerator_check = "%s {root} --check"\n'
        self.assertNotIn("VIOLATION", self._gate(t % "true", True))
        self.assertIn("diverges", self._gate(t % "false", False))
        self.assertIn("generator missing", self._gate(t.replace("gen.rs", "nope.rs") % "true", True))
        self.assertIn("must be a", self._gate('[templates.x]\ngenerated = true\ngenerator = "gen.rs"\n', True))
        self.assertNotIn("VIOLATION", self._gate('[templates.x]\ngenerated = false\n', True))

    def test_gate_is_wired_into_the_drift_runner(self):
        src = open(os.path.join(ROOT, "automation/98-drift-checks.sh")).read()
        self.assertIn("\n    check_generated_templates\n", src)


if __name__ == "__main__":
    unittest.main()
