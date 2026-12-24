#!/usr/bin/env python3
# AI-hint: Task 2006 -- `mios-gen k3s --check` (and check_k3s_workloads, which calls it) fails when a pod's membership, a member's port or its image changes in mios.toml without re-projecting k3s, naming the pod and the member; a re-projection passes. Works on a temporary copy of the tree; every pod, member, port and image is read from mios.toml.
# AI-related: tools/native/mios-gen/src/k3s.rs, automation/98-drift-checks.sh, usr/share/mios/mios.toml, usr/share/mios/k3s-workloads/pod-members.tsv
"""Task 2006: the gate fails when the pods and the k3s projection disagree, naming pod and member."""
import os, re, shutil, subprocess, tempfile, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
GATE = ROOT / "automation" / "98-drift-checks.sh"
SSOT = "usr/share/mios/mios.toml"
PLANTED_IMAGE = "example.invalid/planted:0"


def gen_bin():
    """The newest mios-gen built from this tree, else the installed one (MIOS_GEN_BIN wins)."""
    if os.environ.get("MIOS_GEN_BIN"):
        return os.environ["MIOS_GEN_BIN"]
    built = [p for p in (ROOT / "tools/native/target").glob("**/mios-gen")
             if p.parent.name in ("debug", "release") and os.access(p, os.X_OK)]
    if built:
        return str(max(built, key=lambda p: p.stat().st_mtime))
    return shutil.which("mios-gen")


GEN = gen_bin()


def shell_function(name):
    m = re.search(rf"^{name}\(\) \{{.*?^\}}\n", GATE.read_text(), re.S | re.M)
    return m.group(0) if m else None


def run_gate(root, native):
    """check_k3s_workloads as the drift gate defines it, with `native` as its mios-gen (None: absent)."""
    script = (
        '_violation() { echo "VIOLATION $*"; }\n'
        + shell_function("_violations_from")
        + f"ROOT={root}\nnative_bin() {{ {'echo ' + native if native else 'return 1'}; }}\n"
        + shell_function("check_k3s_workloads") + "check_k3s_workloads\n"
    )
    env = {k: v for k, v in os.environ.items() if k != "MIOS_DRIFT_REQUIRE_TOOLS"}
    return subprocess.run(["bash", "-c", script], capture_output=True, text=True, check=False, env=env).stdout


class Tree:
    """A temporary copy of what `mios-gen k3s` reads and writes, and the edits a plant makes."""

    def __init__(self, case):
        tmp = tempfile.TemporaryDirectory(prefix="mios-pods-k3s-gate-")
        case.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.cfg = tomllib.loads((ROOT / SSOT).read_text())
        self.out = self.cfg["k3s"]["manifests"]["output_dir"]
        (self.root / SSOT).parent.mkdir(parents=True)
        shutil.copy(ROOT / SSOT, self.root / SSOT)
        shutil.copytree(ROOT / self.out, self.root / self.out)
        self.text = (ROOT / SSOT).read_text()
        # Listed members, and the containers that join a pod only through their own Pod line.
        self.pod = {m: p for p, t in self.cfg["pods"].items() for m in t["members"]}
        self.listed = set(self.pod)
        for name, c in self.cfg["containers"].items():
            joined = c.get("Container", {}).get("Pod", "").removesuffix(".pod")
            if joined and name not in self.pod:
                self.pod[name] = joined
        # The pod member a [k3s.workloads] record renders, and that record.
        self.workload, self.rendered = next(
            (name, w["container"]) for name, w in self.cfg["k3s"]["workloads"].items()
            if w.get("image_key") and w.get("container") in self.pod)

    def category(self, key):
        """The [ports.categories] entry that gives `key` its number (base + index * stride), or None."""
        for name, cat in self.cfg["ports"]["categories"].items():
            if key in cat.get("members", []):
                return name
        return None

    def ports_of(self, member):
        """The [ports] keys a member's container names whose number comes from a category base."""
        found = re.findall(r"\$\{MIOS_PORTS_([A-Z0-9_]+)", str(self.cfg["containers"][member]))
        return [k.lower() for k in dict.fromkeys(found) if self.category(k.lower())]

    def unrendered(self):
        """An unrendered member with a port in a category no rendered member's port is in, and that port's key."""
        taken = {self.category(k) for k in self.ports_of(self.rendered)}
        for member in sorted(self.listed, key=list(self.pod).index):
            keys = [k for k in self.ports_of(member) if self.category(k) not in taken]
            if member != self.rendered and keys:
                return member, keys[0]
        raise unittest.SkipTest("no unrendered pod member names a port of its own")

    def edit(self, header, pattern, replacement):
        start = self.text.index(f"\n[{header}]\n") + 1
        end = self.text.find("\n[", start + 1)
        end = len(self.text) if end < 0 else end + 1
        body, count = re.subn(pattern, replacement, self.text[start:end], count=1, flags=re.M)
        if count != 1:
            raise AssertionError(f"[{header}] has no line matching {pattern}")
        self.text = self.text[:start] + body + self.text[end:]
        tomllib.loads(self.text)
        (self.root / SSOT).write_text(self.text)

    def move_port(self, key):
        """Moves the port the way the SSOT sets it: its category's base. Returns the new number."""
        name = self.category(key)
        cat = self.cfg["ports"]["categories"][name]
        self.edit(f"ports.categories.{name}", r"^(base[ \t]*=[ \t]*)(\d+)", lambda m: m.group(1) + str(int(m.group(2)) + 1))
        return cat["base"] + cat["members"].index(key) * cat["stride"] + 1

    def drop_member(self, member):
        quoted = re.escape(f'"{member}"')
        self.edit(f"pods.{self.pod[member]}", rf"{quoted},?", "")   # a trailing comma is valid TOML

    def gen(self, *args):
        r = subprocess.run([GEN, "k3s", "--root", str(self.root), *args], capture_output=True, text=True, check=False)
        return r.returncode, r.stdout + r.stderr


class GateFunction(unittest.TestCase):
    def test_gate_defined_and_called(self):
        self.assertIsNotNone(shell_function("check_k3s_workloads"))
        self.assertRegex(GATE.read_text(), r"(?m)^\s+(?:_run_check )?check_k3s_workloads$")

    def test_soft_skip_without_native_gen(self):
        out = run_gate(ROOT, None)
        self.assertNotIn("VIOLATION", out)
        self.assertIn("skipped", out)

    def test_generator_failure_is_a_violation_that_shows_its_output(self):
        with tempfile.TemporaryDirectory() as d:
            for code in (1, 0):
                stub = os.path.join(d, f"gen{code}")
                with open(stub, "w") as fh:
                    fh.write(f"#!/bin/sh\necho 'pod stub-pod member stub-member moved'\nexit {code}\n")
                os.chmod(stub, 0o755)
                out = run_gate(ROOT, stub)
                self.assertEqual("VIOLATION" in out, code == 1, out)
                if code:
                    self.assertIn("VIOLATION check_k3s_workloads: pod stub-pod member stub-member moved", out)


@unittest.skipUnless(GEN and os.access(GEN, os.X_OK), "no native mios-gen")
class PodsProjectToK3s(unittest.TestCase):
    def setUp(self):
        self.t = Tree(self)
        code, out = self.t.gen("--check")
        self.assertEqual(code, 0, "the clean tree must pass before a plant means anything:\n" + out)

    def fails_naming(self, member, *words):
        who = f"pod {self.t.pod[member]} member {member}"
        code, out = self.t.gen("--check")
        self.assertEqual(code, 1, out)
        self.assertIn(who, out)
        for word in words:
            self.assertIn(str(word), out)
        gate = run_gate(self.t.root, GEN)
        self.assertRegex(gate, rf"VIOLATION check_k3s_workloads: .*{re.escape(who)}")
        return out

    def reprojected_passes(self):
        code, out = self.t.gen()
        self.assertEqual(code, 0, out)
        code, out = self.t.gen("--check")
        self.assertEqual(code, 0, out)
        self.assertNotIn("VIOLATION", run_gate(self.t.root, GEN))

    def test_clean_tree_passes_and_the_ledger_lists_every_member(self):
        self.assertNotIn("VIOLATION", run_gate(self.t.root, GEN))
        ledger = self.t.root / self.t.out / self.t.cfg["k3s"]["pod_projection"]["ledger"]
        rows = [l.split("\t") for l in ledger.read_text().splitlines() if l and not l.startswith("#")]
        self.assertEqual({(r[0], r[1]) for r in rows}, {(p, m) for m, p in self.t.pod.items()})
        self.assertEqual({r[1] for r in rows if r[2] == rows[0][2]}, self.t.listed, "the first row is a listed member")
        self.assertEqual([r[3] for r in rows if r[1] == self.t.rendered], [f"workload:{self.t.workload}"])
        declared = set(self.t.cfg["k3s"]["pod_projection"]["not_projected"])
        self.assertEqual({r[1] for r in rows if r[3] != f"workload:{self.t.workload}"}, declared)

    def test_membership_change_of_a_rendered_member_fails(self):
        self.t.drop_member(self.t.rendered)
        self.fails_naming(self.t.rendered, "in mios.toml", "projected")

    def test_membership_change_of_an_unrendered_member_fails(self):
        member, _ = self.t.unrendered()
        self.t.drop_member(member)
        self.fails_naming(member, "in mios.toml", "projected")
        self.reprojected_passes()

    def test_port_change_of_a_rendered_member_fails_until_reprojected(self):
        key = self.t.ports_of(self.t.rendered)[-1]
        new = self.t.move_port(key)
        self.fails_naming(self.t.rendered, f"port {key} is {new} in mios.toml, {new - 1} projected")
        self.reprojected_passes()

    def test_port_change_of_an_unrendered_member_fails_until_reprojected(self):
        member, key = self.t.unrendered()
        new = self.t.move_port(key)
        out = self.fails_naming(member, f"port {key} is {new} in mios.toml, {new - 1} projected")
        self.assertNotIn(f"{self.t.workload}.yaml", out, "no manifest depends on this member")
        self.reprojected_passes()

    def test_image_change_of_a_rendered_member_fails(self):
        table, _, key = self.t.cfg["k3s"]["workloads"][self.t.workload]["image_key"].rpartition(".")
        self.t.edit(table, rf'^({re.escape(key)}[ \t]*=[ \t]*)"[^"]*"', rf'\g<1>"{PLANTED_IMAGE}"')
        self.fails_naming(self.t.rendered, "Image is", f'renders "{PLANTED_IMAGE}"')

    def test_image_change_of_an_unrendered_member_fails_until_reprojected(self):
        member, _ = self.t.unrendered()
        self.t.edit(f"containers.{member}.Container", r'^(Image[ \t]*=[ \t]*)"[^"]*"', rf'\g<1>"{PLANTED_IMAGE}"')
        self.fails_naming(member, f"image is {PLANTED_IMAGE} in mios.toml")
        self.reprojected_passes()

    def test_a_member_must_be_a_workload_or_declared_not_projected(self):
        member, _ = self.t.unrendered()
        self.t.edit("k3s.pod_projection.not_projected", rf'^"?{re.escape(member)}"?[ \t]*=.*\n', "")
        self.fails_naming(member, "is not declared")

    def test_every_shared_name_is_placed_and_the_clean_tree_places_all_of_them(self):
        k3s = self.t.cfg["k3s"]
        placed = ([w["tailscale_service"] for w in k3s["workloads"].values()] + list(k3s["per_blade"])
                  + [r["service"] for r in k3s["stateful"].values() if isinstance(r, dict) and "service" in r])
        shared = [n for n, v in self.t.cfg["tailscale"]["services"].items() if isinstance(v, dict)]
        self.assertEqual(sorted(n for n in placed if n in shared), sorted(shared), "each shared name is placed exactly once")
        # Taking a per-Blade name out of its table leaves it placed nowhere.
        name = next(iter(k3s["per_blade"]))
        self.t.edit("k3s.per_blade", rf"^{re.escape(name)}[ \t]*=.*\n", "")
        code, out = self.t.gen("--check")
        self.assertEqual(code, 1, out)
        self.assertIn(f"shared name {name} is placed nowhere", out)

    def test_a_per_blade_name_is_refused_as_a_workload(self):
        k3s = self.t.cfg["k3s"]
        name = next(iter(k3s["per_blade"]))
        # Both kinds of record are refused: the one that renders and one that does not yet.
        records = [self.t.workload, next(w for w, r in k3s["workloads"].items() if not r["image_key"])]
        for record in records:
            tree = Tree(self)
            tree.edit(f"k3s.workloads.{record}", r'^(tailscale_service[ \t]*=[ \t]*)".*"', rf'\1"{name}"')
            code, out = tree.gen("--check")
            self.assertEqual(code, 1, out)
            self.assertIn(f"k3s.workloads.{record}: shared name {name} is per-Blade", out)

    def test_a_record_that_does_not_render_says_why(self):
        record = next(w for w, r in self.t.cfg["k3s"]["workloads"].items() if not r["image_key"])
        self.t.edit(f"k3s.workloads.{record}", r"^not_rendered[ \t]*=.*\n", "")
        code, out = self.t.gen("--check")
        self.assertEqual(code, 1, out)
        self.assertIn(f"k3s.workloads.{record}: image_key is empty, so not_rendered must say why", out)

    def test_the_checkout_is_never_changed(self):
        before = (ROOT / SSOT).read_bytes()
        self.t.move_port(self.t.ports_of(self.t.rendered)[-1])
        self.t.gen()
        self.assertEqual((ROOT / SSOT).read_bytes(), before)


if __name__ == "__main__":
    unittest.main()
