#!/usr/bin/env python3
# AI-hint: The drift-gate suite: planted-violation and contract cases for 98-drift-checks.sh checks that have no other negative test, one section per originating task; new cases for a drift check extend this file rather than adding a tests/test-task-* file.
# AI-related: automation/98-drift-checks.sh, tools/drift-checks.py, tests/drift-gate-negatives.sh, usr/share/mios/mios.toml [ci.tiers]
"""Run: python3 tests/test-drift-gate.py            (every section)
        python3 tests/test-drift-gate.py task_1657_Ratchet   (one class)

Each section is the body of one former per-task test file, moved here without
edits and wrapped in a function so its helpers and constants keep their names.
"""
from __future__ import annotations
import os
import subprocess
import unittest


def _tool(name, *args, **options):
    """Run a tool that is built into miosd; skip the calling case when there is no build."""
    launcher = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "tools/lib/miosd.sh")
    done = subprocess.run([launcher, name, *map(str, args)], capture_output=True, text=True, timeout=60, **options)
    if done.returncode == 127:
        raise unittest.SkipTest(done.stderr.strip())
    return done


def _adopt(tag, classes):
    """Publish a section's TestCase classes at module level under a unique name."""
    for cls in classes:
        name = f"{tag}_{cls.__name__}"
        assert name not in globals(), name
        cls.__name__ = cls.__qualname__ = name
        globals()[name] = cls


# ---- cases moved unchanged from tests/test-task-1657-bash-ratchet.py ----
def _section_task_1657():
    """task_1657: check_libexec_bash_ratchet passes at baseline, fails on growth or a lowered ceiling."""
    import os, re, shutil, subprocess, tempfile, unittest

    ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    CHECK = "check_libexec_bash_ratchet"


    def run(root):
        env = dict(os.environ, MIOS_DRIFT_CHECK_ROOT=root, MIOS_TOML_ROOT=root)
        return subprocess.run(["bash", os.path.join(root, "automation/98-drift-checks.sh"), CHECK],
                              capture_output=True, text=True, env=env, cwd=root)


    def copy_tree():
        d = tempfile.mkdtemp(prefix="mios-bash-ratchet-")
        for rel in ("automation", "usr/libexec/mios", "usr/share/mios", "usr/lib/mios"):
            src = os.path.join(ROOT, rel)
            if os.path.isdir(src):
                shutil.copytree(src, os.path.join(d, rel), symlinks=True)
        return d


    class T(unittest.TestCase):
        def test_baseline_passes(self):
            r = run(ROOT)
            print(r.stdout + r.stderr)
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertRegex(r.stdout, r"\d+ of ceiling \d+ \(\d+ remaining\)")

        def test_planted_tool_fails(self):
            d = copy_tree()
            try:
                p = os.path.join(d, "usr/libexec/mios/zz-planted")
                open(p, "w").write("#!/bin/bash\necho x\n")
                os.chmod(p, 0o755)
                r = run(d)
                print(r.stdout + r.stderr)
                self.assertNotEqual(r.returncode, 0)
                self.assertIn("libexec_bash_ceiling", r.stderr)
            finally:
                shutil.rmtree(d)

        def test_lowered_ceiling_fails(self):
            d = copy_tree()
            try:
                t = os.path.join(d, "usr/share/mios/mios.toml")
                s = open(t).read()
                s, n = re.subn(r"(?m)^libexec_bash_ceiling = \d+", "libexec_bash_ceiling = 1", s)
                self.assertEqual(n, 1)
                open(t, "w").write(s)
                r = run(d)
                print(r.stdout + r.stderr)
                self.assertNotEqual(r.returncode, 0)
            finally:
                shutil.rmtree(d)
    return [v for v in locals().values() if isinstance(v, type) and issubclass(v, unittest.TestCase)]
_adopt("task_1657", _section_task_1657())


# ---- cases moved unchanged from tests/test-task-1686-check-langx-shim-retirement.py ----
def _section_task_1686():
    """check_langx_shim_retirement: a rust-defaulted verb may not keep a fat bash body."""
    import os, re, shutil, subprocess, tempfile, unittest

    REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    GATE = os.path.join(REPO, "automation", "98-drift-checks.sh")
    TOML = os.path.join(REPO, "usr", "share", "mios", "mios.toml")
    SHIM = "#!/bin/bash\nexec /usr/libexec/mios/mios-foo \"$@\"\n"
    FAT = "#!/bin/bash\n" + "".join("echo step %d\n" % i for i in range(30))
    PORTED = ('\n[langx.ported.foo]\ntoggle = "use_compiled_ainode"\n'
              'bash = "usr/libexec/mios/foo"\nfixture = "tests/golden/foo.json"\n')


    class T(unittest.TestCase):
        def run_check(self, extra="", files=None, retired=None):
            d = tempfile.mkdtemp()
            self.addCleanup(shutil.rmtree, d, True)
            os.makedirs(os.path.join(d, "usr/share/mios"))
            txt = open(TOML).read()
            if retired is not None:
                txt = txt.replace("retired = []", "retired = %s" % retired, 1)
            open(os.path.join(d, "usr/share/mios/mios.toml"), "w").write(txt + extra)
            for rel, body in (files or {}).items():
                os.makedirs(os.path.dirname(os.path.join(d, rel)), exist_ok=True)
                open(os.path.join(d, rel), "w").write(body)
            env = dict(os.environ, MIOS_DRIFT_CHECK_ROOT=d, MIOS_DRIFT_CHECK_SOFT="0")
            r = subprocess.run(["bash", GATE, "check_langx_shim_retirement"],
                               env=env, capture_output=True, text=True, timeout=120)
            return r.returncode, r.stdout + r.stderr

        def test_current_tree_passes(self):
            rc, out = self.run_check()
            self.assertEqual(rc, 0, out)
            self.assertIn("no rust-defaulted verb", out)

        def test_shim_with_fixture_passes(self):
            rc, out = self.run_check(PORTED, {"usr/libexec/mios/foo": SHIM, "tests/golden/foo.json": "{}"})
            self.assertEqual(rc, 0, out)

        def test_fat_bash_body_fails(self):
            rc, out = self.run_check(PORTED, {"usr/libexec/mios/foo": FAT, "tests/golden/foo.json": "{}"})
            self.assertNotEqual(rc, 0, out)
            self.assertIn("shim limit", out)

        def test_missing_fixture_fails(self):
            rc, out = self.run_check(PORTED, {"usr/libexec/mios/foo": SHIM})
            self.assertNotEqual(rc, 0, out)
            self.assertIn("fixture missing", out)

        def test_retired_tool_reappearing_with_logic_fails(self):
            rc, out = self.run_check(retired='["usr/libexec/mios/gone"]',
                                     files={"usr/libexec/mios/gone": FAT})
            self.assertNotEqual(rc, 0, out)
            self.assertIn("retired tool reappeared", out)

        def test_retired_tool_absent_passes(self):
            rc, out = self.run_check(retired='["usr/libexec/mios/gone"]')
            self.assertEqual(rc, 0, out)

        def test_small_body_with_logic_fails(self):
            rc, out = self.run_check(PORTED, {"usr/libexec/mios/foo": "#!/bin/bash\nif [ -f x ]; then rm x; fi\n",
                                              "tests/golden/foo.json": "{}"})
            self.assertNotEqual(rc, 0, out)

        def test_gate_registered(self):
            self.assertRegex(open(GATE).read(), r"(?m)^    check_langx_shim_retirement$")
    return [v for v in locals().values() if isinstance(v, type) and issubclass(v, unittest.TestCase)]
_adopt("task_1686", _section_task_1686())


# ---- cases moved unchanged from tests/test-task-1694-migrate-systemd-execstart-references.py ----
def _section_task_1694():
    """Task 1694: ExecStart-resolves gate (tools/check-runtime.py exec-start-resolves)."""
    import os
    import shutil
    import subprocess
    import sys
    import tempfile
    import unittest

    ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    GATE = os.path.join(ROOT, "tools", "check-runtime.py")
    UNIT_DIR = "usr/lib/systemd/system"


    def run_gate(root):
        env = dict(os.environ, MIOS_DRIFT_ROOT=root)
        return subprocess.run([sys.executable, GATE, "exec-start-resolves"], cwd=root,
                              env=env, capture_output=True, text=True)


    class Scratch(unittest.TestCase):
        def setUp(self):
            self.root = tempfile.mkdtemp(prefix="mios-t1694-")
            os.makedirs(os.path.join(self.root, UNIT_DIR))
            os.makedirs(os.path.join(self.root, "usr/libexec/mios"))
            os.makedirs(os.path.join(self.root, "usr/share/mios"))
            self.toml('["built_libexec" = []]')

        def tearDown(self):
            shutil.rmtree(self.root, ignore_errors=True)

        def toml(self, _unused=None, built='[]'):
            with open(os.path.join(self.root, "usr/share/mios/mios.toml"), "w") as f:
                f.write("[unit_projection]\nbuilt_libexec = %s\n" % built)

        def tool(self, name, mode=0o755):
            p = os.path.join(self.root, "usr/libexec/mios", name)
            open(p, "w").write("#!/bin/sh\n")
            os.chmod(p, mode)

        def unit(self, name, line):
            with open(os.path.join(self.root, UNIT_DIR, name), "w") as f:
                f.write("[Service]\n%s\n" % line)


    class GateBehaviour(Scratch):
        def setUp(self):
            super().setUp()
            self.toml(built='[]')

        def test_resolving_prefixed_units_pass(self):
            self.tool("a")
            self.tool("b")
            self.unit("a.service", "ExecStart=-/usr/libexec/mios/a --x")
            self.unit("b.service", "ExecStartPre=+/usr/libexec/mios/b")
            r = run_gate(self.root)
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

        def test_dangling_target_fails_even_with_dash_prefix(self):
            self.unit("a.service", "ExecStart=-/usr/libexec/mios/gone")
            r = run_gate(self.root)
            self.assertEqual(r.returncode, 1)
            self.assertIn("dangling", r.stdout)

        def test_non_executable_target_fails(self):
            self.tool("a", mode=0o644)
            self.unit("a.service", "ExecStart=/usr/libexec/mios/a")
            r = run_gate(self.root)
            self.assertEqual(r.returncode, 1)
            self.assertIn("not an executable", r.stdout)

        def test_dropin_is_scanned(self):
            d = os.path.join(self.root, UNIT_DIR, "a.service.d")
            os.makedirs(d)
            open(os.path.join(d, "x.conf"), "w").write("[Service]\nExecStartPost=@/usr/libexec/mios/nope\n")
            r = run_gate(self.root)
            self.assertEqual(r.returncode, 1)

        def test_declared_built_binary_resolves_but_undeclared_does_not(self):
            self.unit("a.service", "ExecStart=/usr/libexec/mios/built")
            self.toml(built='["built"]')
            self.assertEqual(run_gate(self.root).returncode, 0)
            self.toml(built='[]')
            self.assertEqual(run_gate(self.root).returncode, 1)

        def test_link_to_a_declared_built_binary_resolves_and_other_links_do_not(self):
            self.unit("a.service", "ExecStart=/usr/libexec/mios/a")
            link = os.path.join(self.root, "usr/libexec/mios/a")
            for target, built, code in (("../../bin/miosd", '["miosd"]', 0), ("../../bin/miosd", "[]", 1),
                                        ("../../bin/other", '["miosd"]', 1), ("miosd", '["miosd"]', 1)):
                with self.subTest(target=target, built=built):
                    os.symlink(target, link)
                    self.toml(built=built)
                    r = run_gate(self.root)
                    os.remove(link)
                    self.assertEqual(r.returncode, code, r.stdout)

        def test_missing_built_list_and_empty_subject_fail(self):
            self.tool("a")
            self.unit("a.service", "ExecStart=/usr/libexec/mios/a")
            open(os.path.join(self.root, "usr/share/mios/mios.toml"), "w").write("[unit_projection]\n")
            self.assertEqual(run_gate(self.root).returncode, 1)
            self.toml(built='[]')
            os.remove(os.path.join(self.root, UNIT_DIR, "a.service"))
            self.assertEqual(run_gate(self.root).returncode, 1)


    class RealTree(unittest.TestCase):
        def test_real_tree_resolves(self):
            r = run_gate(ROOT)
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

        def test_gate_wired_into_drift_checks(self):
            src = open(os.path.join(ROOT, "automation/98-drift-checks.sh")).read()
            self.assertIn("check_exec_start_resolves\n", src)
            self.assertIn("exec-start-resolves", src)
    return [v for v in locals().values() if isinstance(v, type) and issubclass(v, unittest.TestCase)]
_adopt("task_1694", _section_task_1694())


# ---- cases moved unchanged from tests/test-task-1712-pin-audit-python-third.py ----
def _section_task_1712():
    # AI-hint: task_1712 -- 90-generate-sbom.sh freezes the agent venv into a pinned constraints.lock + CycloneDX components; SSOT [sbom.python] names the imports that need a manifest entry.
    # AI-related: automation/90-generate-sbom.sh, usr/share/mios/mios.toml, usr/lib/mios/agent-pipe/requirements.txt
    """Run: python3 tests/test-task-1712-pin-audit-python-third.py"""
    import json, os, pathlib, re, subprocess, tempfile, tomllib, unittest

    ROOT = pathlib.Path(__file__).resolve().parent.parent
    SCRIPT = ROOT / "automation" / "90-generate-sbom.sh"
    TOML = ROOT / "usr" / "share" / "mios" / "mios.toml"
    # Imports still missing from the manifest (not an owned path of this lane); the
    # test pins the gap so fixing the manifest forces this set to be emptied.
    KNOWN_UNDECLARED = set()


    def run(freeze, toml=TOML):
        with tempfile.TemporaryDirectory() as d:
            d = pathlib.Path(d)
            f = d / "freeze.txt"
            f.write_text(freeze)
            env = dict(os.environ, MIOS_USR_DIR=str(d / "usr"), MIOS_TOML=str(toml),
                       MIOS_SBOM_PY_FREEZE_FILE=str(f), MIOS_SBOM_PY_ONLY="1",
                       MIOS_VERSION_OVERRIDE="9.9.9")
            p = subprocess.run(["bash", str(SCRIPT)], env=env, capture_output=True, text=True, timeout=120)
            art = d / "usr" / "artifacts" / "sbom"
            lock = art / "constraints.lock"
            comp = art / "python-components.cyclonedx.json"
            return (p, lock.read_text() if lock.exists() else None,
                    json.loads(comp.read_text()) if comp.exists() else None)


    class SbomPythonLock(unittest.TestCase):
        def test_lock_and_components(self):
            p, lock, comp = run("fastapi==0.115.0\ncryptography==44.0.1\nuvicorn==0.30.1\n-e git+x#egg=y\nbad>=1\n")
            self.assertEqual(p.returncode, 0, p.stderr)
            pins = [l for l in lock.splitlines() if not l.startswith("#")]
            self.assertEqual(pins, ["cryptography==44.0.1", "fastapi==0.115.0", "uvicorn==0.30.1"])
            purls = {c["purl"] for c in comp["components"]}
            self.assertIn("pkg:pypi/fastapi@0.115.0", purls)
            self.assertEqual(len(purls), 3)
            sha = comp["metadata"]["properties"][0]["value"]
            self.assertRegex(sha, r"^[0-9a-f]{64}$")

        def test_empty_freeze_writes_no_lock(self):
            _, lock, comp = run("# nothing\nbad>=1\n")
            self.assertIsNone(lock)
            self.assertIsNone(comp)

        def test_missing_ssot_table_not_silent(self):
            cfg = tomllib.loads(TOML.read_text())["sbom"]["python"]
            self.assertTrue(cfg["lock_name"].endswith(".lock"))


    class ManifestCoverage(unittest.TestCase):
        def test_required_imports_declared(self):
            cfg = tomllib.loads(TOML.read_text())["sbom"]["python"]
            declared = set()
            for m in cfg["manifests"]:
                for l in (ROOT / m).read_text().splitlines():
                    l = l.split("#")[0].strip()
                    if l:
                        declared.add(re.split(r"[\[<>=~! ;]", l)[0].lower().replace("-", "_"))
            missing = {i for i in cfg["required_imports"] if i.lower() not in declared}
            self.assertEqual(missing, KNOWN_UNDECLARED)


    DRIFT = ROOT / "automation" / "98-drift-checks.sh"


    class PipAuditGate(unittest.TestCase):
        def gate(self, lock_text, audit_rc, require=False):
            with tempfile.TemporaryDirectory() as d:
                d = pathlib.Path(d)
                lock = d / "constraints.lock"
                if lock_text is not None:
                    lock.write_text(lock_text)
                stub = d / "pip-audit"
                stub.write_text(f"#!/bin/sh\ncase \"$*\" in *{d}*) echo VULN-1 found >&2; exit {audit_rc};; esac\nexit 99\n")
                stub.chmod(0o755)
                env = dict(os.environ, MIOS_DRIFT_CHECK_ROOT=str(d), MIOS_PIP_AUDIT_LOCK=str(lock),
                           MIOS_PIP_AUDIT_BIN=str(stub if audit_rc is not None else d / "absent"),
                           MIOS_DRIFT_REQUIRE_TOOLS="1" if require else "0")
                return subprocess.run(["bash", str(DRIFT), "check_pip_audit"], env=env,
                                      capture_output=True, text=True, timeout=120)

        def test_advisory_fails(self):
            p = self.gate("fastapi==0.1.0\n", 1)
            self.assertNotEqual(p.returncode, 0, p.stdout + p.stderr)

        def test_clean_passes(self):
            p = self.gate("fastapi==0.1.0\n", 0)
            self.assertEqual(p.returncode, 0, p.stdout + p.stderr)

        def test_no_lock_skips_and_missing_tool_fails_when_required(self):
            self.assertEqual(self.gate(None, 0).returncode, 0)
            self.assertNotEqual(self.gate("a==1\n", None, require=True).returncode, 0)
    return [v for v in locals().values() if isinstance(v, type) and issubclass(v, unittest.TestCase)]
_adopt("task_1712", _section_task_1712())


# ---- cases moved unchanged from tests/test-task-1736-normalize-python-shebangs-retire.py ----
def _section_task_1736():
    """Task 1736: libexec Python tools use the sanctioned shebang; the drift check enforces it."""
    import os
    import subprocess
    import tempfile
    import unittest

    ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    GATE = os.path.join(ROOT, "automation", "98-drift-checks.sh")
    CHECK = "check_libexec_python_shebangs"
    SANCTIONED = "#!/usr/bin/env python3"


    def run_check(root):
        env = dict(os.environ, MIOS_DRIFT_CHECK_ROOT=root)
        return subprocess.run(["bash", GATE, CHECK], env=env, capture_output=True, text=True)


    class ShebangTests(unittest.TestCase):
        def _scratch(self, shebang):
            tmp = tempfile.TemporaryDirectory()
            self.addCleanup(tmp.cleanup)
            d = os.path.join(tmp.name, "usr", "libexec", "mios")
            os.makedirs(d)
            with open(os.path.join(d, "mios-sample"), "w") as f:
                f.write(shebang + "\nprint(1)\n")
            return tmp.name

        def test_check_passes_on_sanctioned(self):
            r = run_check(self._scratch(SANCTIONED))
            self.assertEqual(r.returncode, 0, r.stderr)

        def test_check_fails_on_venv_shebang(self):
            r = run_check(self._scratch("#!/usr/lib/mios/agents/.venv/bin/python3"))
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("mios-sample", r.stderr)

        def test_check_fails_on_env_with_path(self):
            r = run_check(self._scratch("#!/usr/bin/env /usr/lib/mios/agents/.venv/bin/python3"))
            self.assertNotEqual(r.returncode, 0)

        def test_check_passes_on_this_tree(self):
            r = run_check(ROOT)
            self.assertEqual(r.returncode, 0, r.stderr)
    return [v for v in locals().values() if isinstance(v, type) and issubclass(v, unittest.TestCase)]
_adopt("task_1736", _section_task_1736())


# ---- cases moved unchanged from tests/test-task-1747-replace-run-tests-py.py ----
def _section_task_1747():
    # AI-hint: task_1747 - run_tests.py is a pytest shim with coverage XML, coverage floor and a drift-gate check.
    """Verify the pytest-backed run_tests.py shim and check_agentpipe_coverage."""
    import importlib.util
    import os
    import re
    import subprocess
    import sys
    import tempfile
    import unittest
    from pathlib import Path
    from unittest import mock

    ROOT = Path(__file__).resolve().parent.parent
    RUNNER = ROOT / "usr/lib/mios/agent-pipe/run_tests.py"
    DRIFT = ROOT / "automation/98-drift-checks.sh"


    def load():
        spec = importlib.util.spec_from_file_location("rt1747", RUNNER)
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        return mod


    class RunnerTests(unittest.TestCase):
        def test_command_uses_pytest_and_coverage(self):
            rt = load()
            with mock.patch.object(rt, "has_module", return_value=True):
                cmd = rt.build_pytest_command([], floor=40)
            self.assertEqual(cmd[1:4], ["-m", "pytest", "-q"])
            self.assertIn("--cov=mios_pipe", cmd)
            self.assertTrue(any(c.startswith("--cov-report=xml") for c in cmd))
            self.assertIn("--cov-fail-under=40", cmd)
            self.assertEqual(cmd[cmd.index("-n") + 1], "auto")

        def test_command_degrades_without_plugins(self):
            rt = load()
            with mock.patch.object(rt, "has_module", return_value=False):
                cmd = rt.build_pytest_command([], floor=40)
            for bad in ("-n", "--cov=mios_pipe", "--cov-fail-under=40"):
                self.assertNotIn(bad, cmd)

        def test_env_scrub(self):
            rt = load()
            out = rt.scrubbed_env({"MIOS_X": "1", "PATH": "/bin"})
            self.assertEqual(out, {"PATH": "/bin"})

        def test_floor_degrades_open_without_cov(self):
            rt = load()
            with mock.patch.object(rt, "has_module", return_value=False):
                self.assertEqual(rt.main(["--cov-fail-under", "99"]), 0)

        def test_rejects_foreign_test_file(self):
            rt = load()
            with self.assertRaises(SystemExit):
                rt.main(["../../../../etc/passwd"])


    class GateTests(unittest.TestCase):
        def _run_gate(self, py_exit, require=False, probe_exit=0):
            src = DRIFT.read_text()
            m = re.search(r"^check_agentpipe_coverage\(\) \{.*?^\}\n", src, re.S | re.M)
            self.assertIsNotNone(m, "check_agentpipe_coverage missing")
            with tempfile.TemporaryDirectory() as d:
                # bash function stub (no exec of a freshly written file: avoids ETXTBSY under load)
                script = (f'ROOT="{ROOT}"\n_violation(){{ echo "VIOLATION $*"; }}\n'
                          '_violations_from(){ echo "VIOLATION $*"; }\n'
                          f'python3(){{ if [ "$1" = -c ]; then return {probe_exit}; fi; echo "$@" >> {d}/calls; return {py_exit}; }}\n'
                          + m.group(0) + "check_agentpipe_coverage\n")
                env = {"PATH": f"{d}:/usr/bin:/bin"}
                if require:
                    env["MIOS_DRIFT_REQUIRE_TOOLS"] = "1"
                res = subprocess.run(["bash", "-c", script], env=env, capture_output=True, text=True)
                calls = Path(d, "calls").read_text() if Path(d, "calls").exists() else ""
            return res.stdout + res.stderr, calls

        def test_gate_passes(self):
            out, calls = self._run_gate(0)
            self.assertNotIn("VIOLATION", out)
            self.assertIn("--cov-fail-under", calls)

        def test_gate_fails_below_floor(self):
            out, _ = self._run_gate(1)
            self.assertIn("VIOLATION", out)

        def test_gate_degrades_open_when_pytest_absent(self):
            out, calls = self._run_gate(1, probe_exit=1)
            self.assertNotIn("VIOLATION", out)
            self.assertIn("skipping coverage gate", out)
            self.assertEqual(calls, "")

        def test_gate_required_tools_violation(self):
            out, _ = self._run_gate(0, require=True, probe_exit=1)
            self.assertIn("VIOLATION", out)

        def test_gate_is_wired_into_run_list(self):
            self.assertRegex(DRIFT.read_text(), r"(?m)^    check_agentpipe_coverage$")
    return [v for v in locals().values() if isinstance(v, type) and issubclass(v, unittest.TestCase)]
_adopt("task_1747", _section_task_1747())


# ---- cases moved unchanged from tests/test-task-1772-harden-codemode-model-controlled.py ----
def _section_task_1772():
    """task 1772: code_mode is sandbox-only, degrade-closed, and never eval/execs model output."""
    import asyncio
    import json
    import os
    import pathlib
    import shutil
    import sys
    import tempfile
    import unittest
    from unittest import mock

    ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    AP = os.path.join(ROOT, "usr/lib/mios/agent-pipe")
    sys.path[:0] = [AP, os.path.join(ROOT, "usr/lib/mios")]
    import mios_codemode as cm  # noqa: E402

    TOOLEXEC = os.path.join(AP, "mios_pipe/routing/toolexec.py")


    class Gate(unittest.TestCase):
        def test_closed_without_podman(self):
            ok, why = cm.sandbox_gate({}, which=lambda _: None)
            self.assertFalse(ok)
            self.assertIn("refusing", why)

        def test_open_with_podman(self):
            self.assertEqual(cm.sandbox_gate({}, which=lambda _: "/usr/bin/podman"), (True, ""))

        def test_default_and_junk_stay_required(self):
            self.assertTrue(cm.sandbox_required(None))
            self.assertTrue(cm.sandbox_required({}))
            self.assertTrue(cm.sandbox_required({"codemode_require_sandbox": "maybe"}))
            self.assertTrue(cm.sandbox_required({"codemode_require_sandbox": True}))

        def test_toggle_off_only_when_explicit(self):
            mig = {"codemode_require_sandbox": False}
            self.assertFalse(cm.sandbox_required(mig))
            self.assertTrue(cm.sandbox_gate(mig, which=lambda _: None)[0])

        def test_toml_declares_toggle_true(self):
            txt = open(os.path.join(ROOT, "usr/share/mios/mios.toml")).read()
            self.assertRegex(txt, r"(?m)^codemode_require_sandbox\s*=\s*true")


    class ExecPath(unittest.TestCase):
        def test_only_sandbox_containers(self):
            argv = cm.sandbox_exec_argv("mios-coderun-sandbox-cm-abc", "python", "/work/s.py")
            self.assertEqual(argv[:3], ["podman", "exec", "-i"])
            for bad in ("", "host", "mios-coderun-sandbox-", "other-mios-coderun-sandbox-x", None):
                with self.assertRaises(ValueError):
                    cm.sandbox_exec_argv(bad, "python", "/work/s.py")

        def test_profile_selection(self):
            self.assertEqual(cm.sandbox_exec_argv("mios-coderun-sandbox-a", "bash", "/w")[-2:], ["bash", "/w"])
            self.assertEqual(cm.sandbox_exec_argv("mios-coderun-sandbox-a", "ruby", "/w")[-2:], ["python3", "/w"])
            self.assertFalse(cm.net_allowed({"allow_net": False}, True))
            self.assertTrue(cm.net_allowed({"allow_net": True}, True))


    class NoDynamicExec(unittest.TestCase):
        def test_clean_modules(self):
            p = os.path.join(AP, "mios_codemode.py")
            self.assertEqual(cm.find_dynamic_exec(open(p).read()), [], p)

        def test_planted_violation_detected(self):
            self.assertEqual(cm.find_dynamic_exec("x = eval(code)\n"), [(1, "eval")])
            self.assertEqual(cm.find_dynamic_exec("import builtins\nbuiltins.exec(s)")[0][1], "exec")
            self.assertTrue(cm.find_dynamic_exec("compile(s,'f','exec')"))
            self.assertEqual(cm.find_dynamic_exec("print('eval(x)')"), [])


    class ToolexecDegradesClosed(unittest.TestCase):
        def _helper(self):
            # toolexec needs the full server deps (fastapi...); load just the gate helper.
            import ast
            src = open(TOOLEXEC).read()
            fn = next(n for n in ast.parse(src).body
                      if isinstance(n, ast.FunctionDef) and n.name == "_codemode_sandbox_gate")
            ns: dict = {}
            exec(compile(ast.Module([fn], []), TOOLEXEC, "exec"), ns)  # test-only: our own source
            return ns["_codemode_sandbox_gate"]

        def test_wired_before_dispatch(self):
            src = open(TOOLEXEC).read()
            self.assertLess(src.index("_codemode_sandbox_gate()"), src.index('dispatch_mios_verb(vname, args),\n                        timeout=READ_TOOL_ENRICH_TIMEOUT * 4'))

        def test_refuses(self):
            gate = self._helper()
            with mock.patch("mios_pipe.routing.codemode.sandbox_gate", return_value=(False, "no podman")):
                self.assertEqual(gate(), (False, "no podman"))
            with mock.patch("mios_pipe.routing.codemode.sandbox_gate", side_effect=RuntimeError("x")):
                ok, why = gate()
            self.assertFalse(ok)
            self.assertIn("refusing", why)


    class Runner(unittest.TestCase):
        """mios-coderun-codemode with a stand-in podman that records its calls and runs nothing."""

        def setUp(self):
            tmp = tempfile.TemporaryDirectory()
            self.addCleanup(tmp.cleanup)
            self.dir = pathlib.Path(tmp.name)
            self.podman = self.dir / "podman"
            self.podman.write_text(
                "#!/usr/bin/env python3\n"
                "import json, os, sys\n"
                "with open(os.environ['PODMAN_LOG'], 'a') as log:\n"
                "    log.write(json.dumps(sys.argv[1:]) + '\\n')\n"
                "print(os.environ['PODMAN_RUNNING'] if sys.argv[1] == 'container' else 'from the sandbox')\n")
            self.podman.chmod(0o755)
            self.log = self.dir / "log"
            self.work = self.dir / "work"
            self.marker = self.dir / "ran-on-the-host"

        def run_code(self, session, lang, code, podman=None, running="true", settings="enable = true",
                     required="true"):
            toml = self.dir / "mios.toml"
            toml.write_text(f"[code_mode]\n{settings}\n[migration]\ncodemode_require_sandbox = {required}\n")
            env = dict(os.environ, HOME=str(self.dir), MIOS_TOML=str(toml), PODMAN_LOG=str(self.log),
                       PODMAN_RUNNING=running, MIOS_PODMAN_BIN=podman or str(self.podman),
                       MIOS_CODERUN_SESSION_BIN="mios-no-such-session",
                       MIOS_CODEMODE_WORKSPACE_ROOT=str(self.work), MIOS_CODERUN_INIT="/usr/local/bin/exec-init")
            done = _tool("mios-coderun-codemode", "--session", session, "--lang", lang, input=code, env=env)
            self.assertFalse(self.marker.exists(), "the snippet ran outside the sandbox")
            calls = [json.loads(line) for line in self.log.read_text().splitlines()] if self.log.exists() else []
            return done.returncode, json.loads(done.stdout), [call for call in calls if call[0] != "container"]

        def test_the_snippet_only_runs_in_its_sandbox_container(self):
            for session in ("cm-abc", "host", f"x; touch {self.marker}", f"$(touch {self.marker})", "../../other"):
                for lang, code, tail in (
                        ("bash", f"touch {self.marker}\n", ["bash", "/work/snippet.sh"]),
                        ("python", f"open({str(self.marker)!r}, 'w')\n", ["python3", "/work/snippet.py"])):
                    with self.subTest(session=session, lang=lang):
                        self.log.unlink(missing_ok=True)
                        rc, reply, execs = self.run_code(session, lang, code)
                        sid = cm.session_id(session)
                        self.assertEqual((rc, reply["ok"], reply["sandboxed"], reply["stdout"]),
                                         (0, True, True, "from the sandbox\n"))
                        self.assertEqual(execs, [cm.sandbox_exec_argv(
                            f"mios-coderun-sandbox-{sid}", lang, tail[1], init="/usr/local/bin/exec-init")[1:]])
                        self.assertEqual(execs[0][-2:], tail)
                        self.assertEqual((self.work / sid / tail[1].rpartition("/")[2]).read_text(), code)

        def test_no_running_container_is_a_refusal(self):
            rc, reply, execs = self.run_code("s", "bash", f"touch {self.marker}\n", running="false")
            self.assertEqual((rc, reply["ok"], execs), (126, False, []))
            self.assertIn("refusing unsandboxed run", reply["error"])

        def test_no_podman_is_a_refusal_with_the_gate_on_or_off(self):
            for required, reason in (("true", "refusing to run model code"), ("false", "podman sandbox unavailable")):
                with self.subTest(required=required):
                    rc, reply, execs = self.run_code("s", "bash", f"touch {self.marker}\n", required=required,
                                                     podman="mios-no-such-podman")
                    self.assertEqual((rc, reply["ok"], execs), (126, False, []))
                    self.assertIn(reason, reply["error"])
                    self.assertFalse(self.work.exists())

        def test_nothing_runs_until_code_mode_is_enabled(self):
            rc, reply, execs = self.run_code("s", "bash", f"touch {self.marker}\n", settings="enable = false")
            self.assertEqual((rc, reply["ok"], execs), (0, False, []))
            self.assertIn("code_mode disabled", reply["error"])


    class Migration(unittest.TestCase):
        NEW = os.path.join(AP, "mios_pipe/routing/codemode.py")

        def test_logic_lives_in_mios_pipe_and_shim_reexports(self):
            from mios_pipe.routing import codemode as new
            self.assertTrue(os.path.isfile(self.NEW))
            self.assertIs(cm.sandbox_gate, new.sandbox_gate)
            self.assertNotIn("def sandbox_gate", open(os.path.join(AP, "mios_codemode.py")).read())

        def test_module_lint_clean_planted_flagged(self):
            self.assertEqual(cm.find_dynamic_exec(open(self.NEW).read()), [], self.NEW)
            self.assertEqual(cm.find_dynamic_exec("x = eval(code)\n")[0][1], "eval")

        def test_drift_check_registered_and_runs_lint(self):
            sh = open(os.path.join(ROOT, "automation/98-drift-checks.sh")).read()
            self.assertEqual(sh.count("check_codemode_no_dynamic_exec"), 3)  # call, def, violation prefix
            self.assertIn("find_dynamic_exec", sh)

        def test_drift_check_passes_here_and_names_a_planted_eval(self):
            gate = [os.path.join(ROOT, "automation/98-drift-checks.sh"), "check_codemode_no_dynamic_exec"]
            done = subprocess.run(["bash", *gate], capture_output=True, text=True)
            self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
            with tempfile.TemporaryDirectory() as root:
                package = pathlib.Path(root, os.path.relpath(AP, ROOT))
                shutil.copytree(AP, package, ignore=shutil.ignore_patterns("__pycache__"))
                with open(package / "mios_pipe/routing/codemode.py", "a") as source:
                    source.write("\ndef planted(x):\n    return eval(x)\n")
                done = subprocess.run(["bash", *gate], env=dict(os.environ, MIOS_DRIFT_CHECK_ROOT=root),
                                      capture_output=True, text=True)
            self.assertEqual(done.returncode, 1, done.stdout + done.stderr)
            self.assertRegex(done.stdout + done.stderr, r"codemode\.py:\d+ eval\(\)")
    return [v for v in locals().values() if isinstance(v, type) and issubclass(v, unittest.TestCase)]
_adopt("task_1772", _section_task_1772())


# ---- cases moved unchanged from tests/test-task-1782-ruff-lint-format-drift.py ----
def _section_task_1782():
    """task_1782: ruff lint+format config covers agent-pipe with a ratchet baseline."""
    import pathlib
    import re
    import tomllib
    import unittest

    ROOT = pathlib.Path(__file__).resolve().parent.parent
    REQUIRED = {"E", "F", "I", "B", "ASYNC"}
    AP = "usr/lib/mios/agent-pipe"


    def load(text=None):
        if text is None:
            text = (ROOT / "pyproject.toml").read_text()
        return tomllib.loads(text).get("tool", {}).get("ruff", {})


    def problems(ruff):
        out = []
        lint = ruff.get("lint", {})
        missing = REQUIRED - set(lint.get("select", []))
        if missing:
            out.append(f"missing rules {sorted(missing)}")
        pfi = lint.get("per-file-ignores", {})
        if not any(k.startswith(AP) for k in pfi):
            out.append("no agent-pipe per-file-ignores baseline")
        if "*" in pfi or "ALL" in sum((v for v in pfi.values()), []):
            out.append("baseline is a blanket ignore")
        if "format" not in ruff:
            out.append("no [tool.ruff.format]")
        return out


    class RuffConfig(unittest.TestCase):
        def test_repo_config_is_complete(self):
            self.assertEqual(problems(load()), [])

        def test_baseline_ignores_are_rule_codes_not_blanket(self):
            pfi = load()["lint"]["per-file-ignores"]
            for codes in pfi.values():
                self.assertTrue(codes)
                self.assertNotIn("ALL", codes)

        def test_negative_missing_async(self):
            r = load('[tool.ruff.lint]\nselect=["E","F","I","B"]\n[tool.ruff.format]\n')
            self.assertTrue(any("ASYNC" in p for p in problems(r)))

        def test_negative_no_baseline_or_format(self):
            r = load('[tool.ruff.lint]\nselect=["E","F","I","B","ASYNC"]\n')
            p = problems(r)
            self.assertTrue(any("baseline" in x for x in p))
            self.assertTrue(any("format" in x for x in p))

        def test_negative_blanket_ignore(self):
            r = load(
                '[tool.ruff.lint]\nselect=["E","F","I","B","ASYNC"]\n'
                '[tool.ruff.lint.per-file-ignores]\n"usr/lib/mios/agent-pipe/x.py"=["ALL"]\n'
                '[tool.ruff.format]\n'
            )
            self.assertTrue(any("blanket" in x for x in problems(r)))


    def wiring(drift, just):
        out = []
        m = re.search(r"check_agentpipe_ruff\(\) \{(.*?)\n\}\n", drift, re.S)
        if not m:
            out.append("no check_agentpipe_ruff function")
        else:
            if "ruff check" not in m.group(1) or "ruff format --check" not in m.group(1):
                out.append("drift check lacks lint or format leg")
        if not re.search(r"^\s+(?:_run_check\s+)?check_agentpipe_ruff$", drift, re.M):
            out.append("drift check not registered")
        j = re.search(r"^agent-pipe-check[^\n]*:.*?(?=\n\S|\Z)", just, re.S | re.M)
        if not j or "ruff check" not in j.group(0):
            out.append("no agent-pipe-check lint recipe")
        if not re.search(r"^drift-gate:[^\n]*agent-pipe-check", just, re.M):
            out.append("drift-gate does not depend on agent-pipe-check")
        return out


    class Wiring(unittest.TestCase):
        def read(self):
            return (
                (ROOT / "automation/98-drift-checks.sh").read_text(),
                (ROOT / "Justfile").read_text(),
            )

        def test_gate_wired(self):
            self.assertEqual(wiring(*self.read()), [])

        def test_negative_unregistered(self):
            d, j = self.read()
            d = d.replace("\n    _run_check check_agentpipe_ruff\n", "\n")
            self.assertIn("drift check not registered", wiring(d, j))

        def test_negative_no_format_leg(self):
            d, j = self.read()
            d = d.replace("ruff format --check", "ruff fmt")
            self.assertIn("drift check lacks lint or format leg", wiring(d, j))

        def test_negative_just_missing(self):
            d, j = self.read()
            j = j.replace("agent-pipe-check", "x")
            self.assertTrue(any("agent-pipe-check" in p for p in wiring(d, j)))
    return [v for v in locals().values() if isinstance(v, type) and issubclass(v, unittest.TestCase)]
_adopt("task_1782", _section_task_1782())


# ---- cases moved unchanged from tests/test-task-1907-cross-repo-parity-gate.py ----
def _section_task_1907():
    # AI-hint: Task 1907 -- templates-parity gate: divergence fails, absent sibling SOFT-skips, declared subsets pass.
    """Run: python3 tests/test-task-1907-cross-repo-parity-gate.py"""
    import os
    import shutil
    import subprocess
    import sys
    import tempfile
    import unittest

    ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
    TOOL = os.path.join(ROOT, "tools", "templates-parity.py")


    def run(root, sibling=None, extra_env=None):
        env = {k: v for k, v in os.environ.items() if k != "MIOS_BOOTSTRAP_ROOT"}
        cmd = [sys.executable, TOOL, "--root", root]
        if sibling:
            cmd += ["--sibling", sibling]
        return subprocess.run(cmd, capture_output=True, text=True, env=env)


    def write(path, text):
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w") as f:
            f.write(text)


    class Parity(unittest.TestCase):
        def setUp(self):
            self.tmp = tempfile.mkdtemp(prefix="t1907-")
            self.addCleanup(shutil.rmtree, self.tmp, True)
            self.a, self.b = os.path.join(self.tmp, "mios"), os.path.join(self.tmp, "bs")
            for r in (self.a, self.b):
                write(os.path.join(r, "usr/share/mios/mios.toml"), self.toml())
                write(os.path.join(r, "usr/share/mios/templates/x"), "one\n")

        @staticmethod
        def toml(extra="", keys=("x",)):
            return "".join("[templates.%s]\nmatch='a'\n" % k for k in keys) + extra

        def set_toml(self, repo, **kw):
            write(os.path.join(repo, "usr/share/mios/mios.toml"), self.toml(**kw))

        def test_identical_passes(self):
            r = run(self.a, self.b)
            self.assertEqual(r.returncode, 0, r.stderr)

        def test_absent_sibling_soft_skips(self):
            r = run(self.a, os.path.join(self.tmp, "nope"))
            self.assertEqual(r.returncode, 0)
            self.assertIn("SOFT skip", r.stdout)

        def test_file_byte_divergence_fails(self):
            write(os.path.join(self.b, "usr/share/mios/templates/x"), "two\n")
            r = run(self.a, self.b)
            self.assertEqual(r.returncode, 1)
            self.assertIn("bytes differ", r.stderr)

        def test_missing_file_fails(self):
            write(os.path.join(self.a, "usr/share/mios/templates/y"), "y\n")
            r = run(self.a, self.b)
            self.assertEqual(r.returncode, 1)
            self.assertIn("missing in mios-bootstrap", r.stderr)

        def test_key_divergence_fails(self):
            self.set_toml(self.a, keys=("x", "z"))
            r = run(self.a, self.b)
            self.assertEqual(r.returncode, 1)
            self.assertIn("[templates.z]", r.stderr)

        def test_declared_subset_passes(self):
            self.set_toml(self.a, keys=("x", "z"),
                          extra='[templates_parity]\nmios_only_keys=["z"]\ndiverged_files=["x"]\nreason="test"\n')
            write(os.path.join(self.b, "usr/share/mios/templates/x"), "two\n")
            r = run(self.a, self.b)
            self.assertEqual(r.returncode, 0, r.stderr)

        def test_declared_without_reason_fails(self):
            self.set_toml(self.a, keys=("x", "z"), extra='[templates_parity]\nmios_only_keys=["z"]\n')
            r = run(self.a, self.b)
            self.assertEqual(r.returncode, 1)
            self.assertIn("reason", r.stderr)

        def test_repo_ssot_declares_table_and_gate_is_wired(self):
            import tomllib
            with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as f:
                self.assertIn("templates_parity", tomllib.load(f))
            with open(os.path.join(ROOT, "automation/98-drift-checks.sh")) as f:
                self.assertIn("    check_templates_parity\n", f.read())
    return [v for v in locals().values() if isinstance(v, type) and issubclass(v, unittest.TestCase)]
_adopt("task_1907", _section_task_1907())


# ---- cases moved unchanged from tests/test-task-1982-extend-bare-port-literal.py ----
def _section_task_1982():
    """task_1982: check_unit_port_float flags bare mapped ports in systemd units."""
    import os, shutil, subprocess, tempfile, unittest

    ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    GATE = os.path.join(ROOT, "automation", "98-drift-checks.sh")
    TOML = """[ports]
cockpit_link = 8120
hermes = 8720
[security.nohc_allowlist]
exempt_patterns = [":8720"]
"""


    class UnitPortFloat(unittest.TestCase):
        def run_check(self, units, mode="hard", extra_toml=""):
            d = tempfile.mkdtemp(prefix="mios-t1982-")
            self.addCleanup(shutil.rmtree, d, True)
            os.makedirs(os.path.join(d, "usr/share/mios"))
            os.makedirs(os.path.join(d, "usr/lib/systemd/system"))
            with open(os.path.join(d, "usr/share/mios/mios.toml"), "w") as fh:
                fh.write(TOML + extra_toml)
            for name, body in units.items():
                with open(os.path.join(d, "usr/lib/systemd/system", name), "w") as fh:
                    fh.write(body)
            env = dict(os.environ, MIOS_DRIFT_CHECK_ROOT=d, MIOS_UNIT_PORT_FLOAT_MODE=mode)
            return subprocess.run(["bash", GATE, "check_unit_port_float"], env=env,
                                  capture_output=True, text=True)

        def test_bare_listenstream_fails_hard(self):
            r = self.run_check({"a.socket": "[Socket]\nListenStream=0.0.0.0:8120\n"})
            self.assertNotEqual(r.returncode, 0, r.stdout + r.stderr)
            self.assertIn("a.socket:2", r.stderr)

        def test_bare_environment_and_execstart_fail(self):
            r = self.run_check({"b.service": "[Service]\nEnvironment=X=http://127.0.0.1:8120\n"})
            self.assertNotEqual(r.returncode, 0)
            r = self.run_check({"c.service": "[Service]\nExecStart=/bin/x --bind 0.0.0.0:8120\n"})
            self.assertNotEqual(r.returncode, 0)

        def test_bare_numeric_listenstream_fails(self):
            self.assertNotEqual(self.run_check({"d.socket": "[Socket]\nListenStream=8120\n"}).returncode, 0)

        def test_floated_passes(self):
            r = self.run_check({"e.socket": "[Socket]\nListenStream=0.0.0.0:${MIOS_PORTS_COCKPIT_LINK}\n"})
            self.assertEqual(r.returncode, 0, r.stderr)

        def test_unmapped_port_and_comment_pass(self):
            r = self.run_check({"f.service": "[Service]\n# ExecStart=x :8120\nExecStart=/bin/x :4999\n"})
            self.assertEqual(r.returncode, 0, r.stderr)

        def test_allowlist_exemption_honored(self):
            r = self.run_check({"g.service": "[Service]\nEnvironment=U=localhost:8720\n"})
            self.assertEqual(r.returncode, 0, r.stderr)

        def test_soft_mode_reports_but_passes(self):
            r = self.run_check({"h.socket": "[Socket]\nListenStream=0.0.0.0:8120\n"}, mode="soft")
            self.assertEqual(r.returncode, 0)
            self.assertIn("h.socket:2", r.stderr)

        def test_registered_in_gate_index(self):
            src = open(GATE).read()
            self.assertIn("\n    _run_check check_unit_port_float\n", src)

        def test_shipped_mode_declared(self):
            self.assertIn("[security.unit_port_float]", open(os.path.join(ROOT, "usr/share/mios/mios.toml")).read())
    return [v for v in locals().values() if isinstance(v, type) and issubclass(v, unittest.TestCase)]
_adopt("task_1982", _section_task_1982())


# ---- cases moved unchanged from tests/test-task-2001-gate-generated-unit-through.py ----
def _section_task_2001():
    """Task 2001: check_units_verify runs systemd-analyze verify over shipped units."""
    import os, shutil, subprocess, tempfile, unittest
    from pathlib import Path

    ROOT = Path(__file__).resolve().parent.parent
    GATE = ROOT / "automation" / "98-drift-checks.sh"
    HAVE = shutil.which("systemd-analyze") is not None
    CLEAN = "[Unit]\nDescription=ok\n[Service]\nExecStart=/usr/bin/true\n"


    def run(root, env_extra=None, path=None):
        env = dict(os.environ, MIOS_DRIFT_CHECK_ROOT=str(root), MIOS_DRIFT_ROOT=str(root))
        env.pop("CI", None)
        env.update(env_extra or {})
        if path is not None:
            env["PATH"] = path
        return subprocess.run(["bash", str(GATE), "check_units_verify"], env=env,
                              capture_output=True, text=True)


    def fixture(tmp, **units):
        d = Path(tmp) / "usr/lib/systemd/system"
        d.mkdir(parents=True)
        Path(tmp, "usr/share/mios").mkdir(parents=True)
        shutil.copy(ROOT / "usr/share/mios/mios.toml", Path(tmp, "usr/share/mios/mios.toml"))
        for n, body in units.items():
            (d / n).write_text(body)
        return Path(tmp)


    class UnitsVerify(unittest.TestCase):
        def setUp(self):
            self.tmp = tempfile.mkdtemp(prefix="t2001-")
            self.addCleanup(shutil.rmtree, self.tmp, True)

        def test_registered(self):
            self.assertIn("check_units_verify", GATE.read_text())

        @unittest.skipUnless(HAVE, "systemd-analyze absent")
        def test_clean_passes(self):
            r = run(fixture(self.tmp, **{"good.service": CLEAN}))
            self.assertEqual(r.returncode, 0, r.stderr)

        @unittest.skipUnless(HAVE, "systemd-analyze absent")
        def test_bad_directive_fails_and_prints_output(self):
            r = run(fixture(self.tmp, **{"bad.service": CLEAN + "BogusDirective=1\n"}))
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("BogusDirective", r.stderr)

        @unittest.skipUnless(HAVE, "systemd-analyze absent")
        def test_dangling_requires_fails(self):
            body = CLEAN.replace("[Service]", "Requires=nope.service\n[Service]")
            r = run(fixture(self.tmp, **{"dang.service": body}))
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("nope.service", r.stderr)

        def test_soft_skip_without_tool(self):
            bindir = Path(self.tmp, "bin"); bindir.mkdir()
            for t in ("bash", "uname", "python3", "git", "mktemp", "rm", "dirname", "realpath", "cat", "grep", "sed"):
                p = shutil.which(t)
                if p:
                    (bindir / t).symlink_to(p)
            root = fixture(Path(self.tmp, "r"), **{"bad.service": CLEAN + "Bogus=1\n"})
            r = run(root, path=str(bindir))
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertIn("SKIP", r.stderr)
            r = run(root, {"CI": "true"}, path=str(bindir))
            self.assertNotEqual(r.returncode, 0)
    return [v for v in locals().values() if isinstance(v, type) and issubclass(v, unittest.TestCase)]
_adopt("task_2001", _section_task_2001())


# ---- cases moved unchanged from tests/test-task-2037-promote-runtime-registry-schema.py ----
def _section_task_2037():
    """task_2037: the [dotfiles.registry.*] schema invariants are a BUILD-TIME gate.

Two halves:
  1. wiring: miosd's typed registry validates tracked paths and apply.target
     safety, and automation/98-drift-checks.sh runs it (fails on the base tree,
     where only the runtime Python loader enforced them);
  2. contract: a reference validator of the same rules passes on the real
     registry and rejects each mis-authored entry (negative cases).
"""
    import re, subprocess, sys, tomllib, unittest
    from pathlib import Path

    ROOT = Path(__file__).resolve().parent.parent
    HOME_PREFIXES = ("~/", "%USERPROFILE%/", "%LOCALAPPDATA%/", "%APPDATA%/")
    MERGE = {"json-merge", "ini-merge", "registry", "ssh-merge"}


    def tracked():
        out = subprocess.run(["git", "-C", str(ROOT), "ls-files", "-z"], capture_output=True, check=True).stdout
        return set(out.decode().split("\0"))


    def target_ok(t):
        if t.startswith("HKCU\\"):
            return True
        return t.startswith(HOME_PREFIXES) and ".." not in re.split(r"[\\/]", t)


    def validate(reg, files):
        errs = []
        for name, cfg in reg.items():
            if not isinstance(cfg, dict):
                continue
            if "." in name:
                errs.append(f"{name}: dotted name")
            kind = cfg.get("kind") or "template"
            paths = [cfg.get("template"), cfg.get("target")]
            fx = cfg.get("fixture") or {}
            if kind in MERGE:
                if not fx.get("base") or not fx.get("expected"):
                    errs.append(f"{name}: merge kind without fixture pair")
                paths += [fx.get("base"), fx.get("expected")]
            for p in paths:
                if not p:
                    errs.append(f"{name}: missing path")
                elif p not in files and not (p == cfg.get("target") and kind in MERGE):
                    # a merge surface's `target` is the live-file shape, not a committed artifact
                    errs.append(f"{name}: untracked or absent path {p}")
            for plat, t in ((cfg.get("apply") or {}).get("target") or {}).items():
                if not target_ok(t):
                    errs.append(f"{name}: unsafe apply.target.{plat} {t}")
        return errs


    class RegistryGate(unittest.TestCase):
        @classmethod
        def setUpClass(cls):
            cls.reg = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())["dotfiles"]["registry"]
            cls.files = tracked()

        # --- wiring: fails until the compiled gate exists ---
        def test_miosd_validates_apply_target_and_tracked_paths(self):
            src = (ROOT / "src/mios-rs/miosd/src/dotfiles/gate.rs").read_text()
            self.assertIn("fn validate_tracked", src, "fn validate_tracked absent")
            self.assertIn("fn validate_apply_target", src, "fn validate_apply_target absent")
            self.assertIn("HKCU", src, "HKCU absent")
            main = (ROOT / "src/mios-rs/miosd/src/main.rs").read_text()
            self.assertIn("DotfilesCheckRegistry", main, "subcommand not registered")

        def test_drift_gate_runs_the_registry_check(self):
            sh = (ROOT / "automation/98-drift-checks.sh").read_text()
            self.assertTrue(re.search(r"(?m)^check_dotfiles_registry_schema\(\)", sh), "gate function missing")
            self.assertTrue(re.search(r"(?m)^\s+check_dotfiles_registry_schema\s*$", sh), "gate not invoked")
            self.assertIn("dotfiles-check-registry", sh)

        # --- contract ---
        def test_current_registry_passes_unchanged(self):
            self.assertEqual(validate(self.reg, self.files), [])

        def test_negative_cases(self):
            good = {"template": "usr/share/mios/mios.toml", "target": "usr/share/mios/mios.toml"}
            cases = {
                "missing path": {"x": {**good, "template": "no/such/file"}},
                "absolute apply target": {"x": {**good, "apply": {"target": {"linux": "/etc/passwd"}}}},
                "traversal apply target": {"x": {**good, "apply": {"target": {"linux": "~/../etc/passwd"}}}},
                "dotted name": {"a.b": good},
                "merge without fixture": {"x": {**good, "kind": "json-merge"}},
            }
            for label, reg in cases.items():
                with self.subTest(label):
                    self.assertTrue(validate(reg, self.files), label)
            ok = {"x": {**good, "apply": {"target": {"windows": "HKCU\\Console\\MiOS", "linux": "~/.a"}}}}
            self.assertEqual(validate(ok, self.files), [])

        # --- live binary against a scratch git repo (never the real root) ---
        def _bin(self):
            import os
            for c in (os.environ.get("MIOS_MIOSD_BIN"), "/var/tmp/mios-lane-x570-t2037/target/debug/miosd"):
                if c and Path(c).is_file():
                    return c
            self.skipTest("miosd binary not built")

        def _scratch(self, tmp, apply_target):
            root = Path(tmp).resolve()
            if root == Path("/"):
                raise RuntimeError("refusing to run against the system root")
            (root / "usr/share/mios").mkdir(parents=True)
            (root / "a.tmpl").write_text("x")
            (root / "a.out").write_text("x")
            (root / "usr/share/mios/mios.toml").write_text('[versions]\nfedora="43"\n' +
                '[dotfiles.registry.a]\ntemplate="a.tmpl"\ntarget="a.out"\n'
                f'[dotfiles.registry.a.apply.target]\nlinux="{apply_target}"\n')
            for cmd in (["init", "-q"], ["add", "-A"]):
                subprocess.run(["git", "-C", str(root)] + cmd, check=True, capture_output=True)
            return root

        def test_binary_accepts_safe_and_rejects_absolute_target(self):
            import tempfile
            b = self._bin()
            with tempfile.TemporaryDirectory(dir="/var/tmp") as t:
                root = self._scratch(t, "~/.a")
                r = subprocess.run([b, "dotfiles-check-registry", "--root", str(root)], capture_output=True, text=True)
                self.assertEqual(r.returncode, 0, r.stderr)
            with tempfile.TemporaryDirectory(dir="/var/tmp") as t:
                root = self._scratch(t, "/etc/passwd")
                r = subprocess.run([b, "dotfiles-check-registry", "--root", str(root)], capture_output=True, text=True)
                self.assertEqual(r.returncode, 1)
                self.assertIn("apply.target", r.stderr)
                (root / "a.out").unlink()
                r = subprocess.run([b, "dotfiles-check-registry", "--root", str(root)], capture_output=True, text=True)
                self.assertIn("absent on disk", r.stderr)
    return [v for v in locals().values() if isinstance(v, type) and issubclass(v, unittest.TestCase)]
_adopt("task_2037", _section_task_2037())


# ---- cases moved unchanged from tests/test-task-2040-law-cross-repo-equivalence.py ----
def _section_task_2040():
    """Task 2040: the Law-15 cross-repo equivalence gate detects registry/template/fixture divergence."""
    import shutil
    import subprocess
    import sys
    import tempfile
    import unittest
    from pathlib import Path

    ROOT = Path(__file__).resolve().parent.parent
    TOOL = ROOT / "tools" / "check-cross-repo-equivalence.py"
    TREES = ["usr/share/mios/theme/templates", "usr/share/mios/theme/fixtures"]
    TOML = "usr/share/mios/mios.toml"


    def run(root, boot):
        return subprocess.run([sys.executable, str(TOOL), "--root", str(root), "--bootstrap", str(boot)],
                              capture_output=True, text=True)


    class CrossRepo(unittest.TestCase):
        def setUp(self):
            self.tmp = Path(tempfile.mkdtemp())
            self.addCleanup(shutil.rmtree, self.tmp, True)
            self.a, self.b = self.tmp / "a", self.tmp / "b"
            for repo in (self.a, self.b):
                for t in TREES:
                    shutil.copytree(ROOT / t, repo / t)
                (repo / TOML).parent.mkdir(parents=True, exist_ok=True)
            # the gate config comes from the root SSOT; give both repos a small registry
            cfg = (ROOT / TOML).read_text().split("[dotfiles.cross_repo]")[1].split("\n\n")[0]
            self.reg = '[dotfiles.registry.x]\nsurface = "one"\n'
            (self.a / TOML).write_text("[dotfiles]\n[dotfiles.cross_repo]" + cfg + "\n\n" + self.reg)
            (self.b / TOML).write_text(self.reg)

        def test_identical_passes(self):
            r = run(self.a, self.b)
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

        def test_registry_divergence(self):
            (self.b / TOML).write_text(self.reg.replace("one", "two"))
            r = run(self.a, self.b)
            self.assertEqual(r.returncode, 1)
            self.assertIn("dotfiles.registry", r.stdout)

        def test_template_divergence(self):
            f = next((self.b / TREES[0]).iterdir())
            f.write_bytes(f.read_bytes() + b"x")
            r = run(self.a, self.b)
            self.assertEqual(r.returncode, 1)
            self.assertIn(f.name, r.stdout)

        def test_fixture_missing_and_extra(self):
            f = next(p for p in (self.b / TREES[1]).iterdir() if p.is_file())
            f.unlink()
            (self.b / TREES[1] / "extra.json").write_text("{}")
            r = run(self.a, self.b)
            self.assertEqual(r.returncode, 1)
            self.assertIn("only in bootstrap", r.stdout)
            self.assertIn("only in mios.git", r.stdout)

        def test_absent_sibling_skips(self):
            r = run(self.a, self.tmp / "nope")
            self.assertEqual(r.returncode, 0)
            self.assertIn("skipped", r.stdout)

        def test_wired(self):
            self.assertIn("verify-both-repos", (ROOT / "Justfile").read_text())
            self.assertIn("check_cross_repo_equivalence", (ROOT / "automation/98-drift-checks.sh").read_text())
    return [v for v in locals().values() if isinstance(v, type) and issubclass(v, unittest.TestCase)]
_adopt("task_2040", _section_task_2040())


# ---- cases moved unchanged from tests/test-task-2052-inert-migration-toggle-table.py ----
def _section_task_2052():
    """Task 2052: inert [migration] toggles and check_migration_toggles."""
    import re, subprocess, tempfile, tomllib, unittest
    from pathlib import Path

    ROOT = Path(__file__).resolve().parent.parent
    TOML = ROOT / "usr/share/mios/mios.toml"
    BASE = ROOT / "usr/share/mios/reference/env-baseline.txt"
    SCRIPT = ROOT / "automation/98-drift-checks.sh"
    INERT = ("use_rust_names_registry", "use_rust_version_check")


    def run_check(toml_path):
        """Run the real check_migration_toggles function against a given TOML."""
        src = SCRIPT.read_text()
        m = re.search(r"^check_migration_toggles\(\) \{.*?^\}\n", src, re.S | re.M)
        if not m:
            return 99, "check_migration_toggles not defined"
        prog = (
            'violations=0; _violation(){ echo "VIOLATION: $*"; violations=1; }\n'
            '_violations_from(){ while IFS= read -r l; do [ -n "$l" ] && _violation "$1$l"; done <<<"$2"; }\n'
            '_need_python(){ return 0; }\n' + m.group(0) +
            'check_migration_toggles; exit $violations\n')
        r = subprocess.run(["bash", "-c", prog], env={"PATH": "/usr/bin:/bin", "ROOT": str(ROOT),
                           "MIOS_VENDOR_TOML": str(toml_path)}, capture_output=True, text=True)
        return r.returncode, r.stdout + r.stderr


    class MigrationToggles(unittest.TestCase):
        def test_table_has_inert_defaults(self):
            t = tomllib.loads(TOML.read_text())["migration"]
            for k in INERT:
                self.assertIs(t.get(k), False, k)

        def test_baseline_lists_keys(self):
            lines = BASE.read_text().splitlines()
            for k in INERT:
                self.assertIn(f"MIOS_MIGRATION_{k.upper()}=false", lines)

        def test_check_green(self):
            rc, out = run_check(TOML)
            self.assertEqual(rc, 0, out)

        def _mutated(self, fn):
            d = tempfile.mkdtemp()
            p = Path(d) / "m.toml"
            p.write_text(fn(TOML.read_text()))
            return p

        def test_flipped_default_fails(self):
            p = self._mutated(lambda s: s.replace("use_rust_version_check = false", "use_rust_version_check = true"))
            rc, out = run_check(p)
            self.assertNotEqual(rc, 0)
            self.assertIn("use_rust_version_check", out)

        def test_missing_table_fails(self):
            p = self._mutated(lambda s: s.replace("\n[migration]\n", "\n[migration_gone]\n", 1))
            rc, _ = run_check(p)
            self.assertNotEqual(rc, 0)
    return [v for v in locals().values() if isinstance(v, type) and issubclass(v, unittest.TestCase)]
_adopt("task_2052", _section_task_2052())


# ---- cases moved unchanged from tests/test-task-2072-bring-etc-mios-install.py ----
def _section_task_2072():
    """task_2072: install.env parity + quoting-safety gate (system-sync-env.sh --verify)."""
    import os
    import stat
    import subprocess
    import tempfile
    import unittest

    ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    SYNC = os.path.join(ROOT, "usr/libexec/mios/system-sync-env.sh")

    RESOLVED = """MIOS_AI_ENDPOINT=http://localhost:8700/v1
MIOS_AI_MODEL=granite4.1:8b
MIOS_PORTS_HERMES=8642
MIOS_AGENT_CLI_SKILLS_ROOTS=/workspaces,~,~/wt/x
MIOS_USER_FULLNAME=Jane Doe
MIOS_GITHUB_TOKEN=abc123
"""


    class InstallEnvGate(unittest.TestCase):
        def setUp(self):
            self.tmp = tempfile.TemporaryDirectory()
            self.addCleanup(self.tmp.cleanup)
            self.stub = os.path.join(self.tmp.name, "mios-resolver")
            with open(self.stub, "w") as f:
                f.write("#!/bin/sh\ncat <<'EOF2'\n%sEOF2\n" % RESOLVED)
            os.chmod(self.stub, os.stat(self.stub).st_mode | stat.S_IXUSR)

        def verify(self, body):
            path = os.path.join(self.tmp.name, "install.env")
            with open(path, "w") as f:
                f.write(body)
            env = {"PATH": os.environ["PATH"], "HOME": self.tmp.name,
                   "MIOS_ROOT": ROOT, "MIOS_RESOLVER_BIN": self.stub}
            return subprocess.run(["bash", SYNC, "--verify", path], env=env,
                                  capture_output=True, text=True)

        GOOD = ("MIOS_AI_ENDPOINT=http://localhost:8700/v1\nMIOS_AI_MODEL=granite4.1:8b\n"
                "MIOS_PORTS_HERMES=8642\nMIOS_AGENT_CLI_SKILLS_ROOTS=/workspaces,~,~/wt/x\n")

        def test_lossless_projection_passes(self):
            r = self.verify("# comment\n" + self.GOOD)
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

        def test_dollar_value_fails(self):
            r = self.verify(self.GOOD.replace("8642", "${PORT}"))
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("MIOS_PORTS_HERMES", r.stdout)

        def test_space_value_fails(self):
            r = self.verify(self.GOOD + "MIOS_USER_FULLNAME=Jane Doe\n")
            self.assertNotEqual(r.returncode, 0)

        def test_leading_tilde_fails(self):
            r = self.verify(self.GOOD.replace("/workspaces,~", "~/workspaces"))
            self.assertNotEqual(r.returncode, 0)

        def test_missing_resolved_key_fails(self):
            r = self.verify(self.GOOD.replace("MIOS_AI_MODEL=granite4.1:8b\n", ""))
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("MIOS_AI_MODEL is missing", r.stdout)

        def test_stale_extra_key_fails(self):
            r = self.verify(self.GOOD + "MIOS_RETIRED_KEY=1\n")
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("MIOS_RETIRED_KEY", r.stdout)

        def test_changed_value_fails(self):
            r = self.verify(self.GOOD.replace("8642", "9999"))
            self.assertNotEqual(r.returncode, 0)

        def test_secret_key_fails_and_value_not_printed(self):
            r = self.verify(self.GOOD + "MIOS_GITHUB_TOKEN=abc123\n")
            self.assertNotEqual(r.returncode, 0)
            self.assertNotIn("abc123", r.stdout + r.stderr)

        def test_gate_registered(self):
            src = open(os.path.join(ROOT, "automation/98-drift-checks.sh")).read()
            self.assertIn("check_install_env_parity() {", src)
            self.assertIn("\n    _run_check check_install_env_parity\n", src)
    return [v for v in locals().values() if isinstance(v, type) and issubclass(v, unittest.TestCase)]
_adopt("task_2072", _section_task_2072())


# ---- cases moved unchanged from tests/test-task-2074-namespace-bijection-collision-invariant.py ----
def _section_task_2074():
    """Task 2074: namespace bijection gate (tools/namespace-bijection.py)."""
    import os, subprocess, sys, tempfile, tomllib, unittest

    ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
    TOOL = os.path.join(ROOT, "tools", "namespace-bijection.py")
    TOML = os.path.join(ROOT, "usr/share/mios/mios.toml")


    def run(toml):
        return subprocess.run([sys.executable, TOOL, ROOT, toml], capture_output=True, text=True)


    class T(unittest.TestCase):
        def test_current_tree_green(self):
            self.assertTrue(os.path.exists(TOOL))
            r = run(TOML)
            self.assertEqual(r.returncode, 0, r.stderr)

        def test_registered_in_drift_checks(self):
            s = open(os.path.join(ROOT, "automation/98-drift-checks.sh")).read()
            self.assertIn("check_namespace_bijection() {", s)
            self.assertRegex(s, r"\n    _run_check check_namespace_bijection\n")

        def _with(self, extra=None, drop=None):
            text = open(TOML).read()
            if drop:
                text = text.replace(f'"{drop}", ', "", 1)
            with tempfile.NamedTemporaryFile("w", suffix=".toml", delete=False) as f:
                f.write(text + (extra or ""))
            self.addCleanup(os.unlink, f.name)
            return run(f.name)

        def test_planted_collision_fails(self):
            # ports.ssh and a new path both derive MIOS_REPO_URL? use a fresh pair instead:
            r = self._with('\n[ports_x]\nzz = 1\n[mios_ports_x]\nzz = 2\n')
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("MIOS_PORTS_X_ZZ", r.stderr)

        def test_removed_allowlist_entry_fails(self):
            r = self._with(drop="MIOS_REPO_URL")
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("MIOS_REPO_URL", r.stderr)

        def test_stale_allowlist_entry_fails(self):
            r = self._with(extra='\n[namespace_bijection_x]\n')  # unrelated table stays green
            self.assertEqual(r.returncode, 0, r.stderr)
            text = open(TOML).read().replace('"MIOS_REPO_URL"', '"MIOS_REPO_URL", "MIOS_NEVER_COLLIDES"', 1)
            with tempfile.NamedTemporaryFile("w", suffix=".toml", delete=False) as f:
                f.write(text)
            self.addCleanup(os.unlink, f.name)
            r = run(f.name)
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("MIOS_NEVER_COLLIDES", r.stderr)
    return [v for v in locals().values() if isinstance(v, type) and issubclass(v, unittest.TestCase)]
_adopt("task_2074", _section_task_2074())


# ---- cases moved unchanged from tests/test-task-2114-tailnet-ip-regression-fitness.py ----
def _section_task_2114():
    """task 2114: check_no_tailnet_ip_literal reds a stray 100.64.0.0/10 literal."""
    import os, subprocess, tempfile, unittest
    from pathlib import Path

    ROOT = Path(__file__).resolve().parent.parent
    SCRIPT = ROOT / "automation" / "98-drift-checks.sh"
    SSOT_IP = "100.64.7.7"


    def run(files, ssot_ip=SSOT_IP, allow='["100.100.100.100"]'):
        with tempfile.TemporaryDirectory() as d:
            d = Path(d)
            (d / "usr/share/mios").mkdir(parents=True)
            (d / "usr/share/mios/mios.toml").write_text(
                f'[network]\nwin_tailscale_ip = "{ssot_ip}"\ntailnet_literal_allow = {allow}\n')
            for rel, text in files.items():
                p = d / rel
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_text(text)
            env = dict(os.environ, MIOS_DRIFT_CHECK_ROOT=str(d), MIOS_TOML_ROOT=str(d))
            r = subprocess.run(["bash", str(SCRIPT), "check_no_tailnet_ip_literal"],
                               env=env, capture_output=True, text=True, timeout=120)
            return r.returncode, r.stdout + r.stderr


    class TailnetLiteral(unittest.TestCase):
        def test_stray_literal_reds(self):
            rc, out = run({"usr/libexec/x.sh": "ip=100.79.3.50\n"})
            self.assertEqual(rc, 1, out)
            self.assertIn("100.79.3.50", out)

        def test_ssot_value_and_allowlist_pass(self):
            rc, out = run({"usr/libexec/x.sh": f"a={SSOT_IP}\nb=100.100.100.100\n"})
            self.assertEqual(rc, 0, out)

        def test_cidr_noncgnat_and_tests_pass(self):
            rc, out = run({"usr/libexec/x.sh": "n=100.64.0.0/10\nm=100.128.0.1\nv=1100.64.0.5\n",
                           "usr/libexec/test_x.py": "ip='100.64.9.9'\n"})
            self.assertEqual(rc, 0, out)

        def test_real_tree_green(self):
            r = subprocess.run(["bash", str(SCRIPT), "check_no_tailnet_ip_literal"],
                               cwd=ROOT, capture_output=True, text=True, timeout=300)
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
    return [v for v in locals().values() if isinstance(v, type) and issubclass(v, unittest.TestCase)]
_adopt("task_2114", _section_task_2114())


# ---- cases moved unchanged from tests/test-task-2134-set-fapolicyd-integrity-sha256.py ----
def _section_task_2134():
    """task 2134: fapolicyd integrity=sha256 on both conf copies, SSOT-driven, trust DB regenerated after."""
    import os, re, shutil, subprocess, tempfile, unittest
    ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    def rd(p): return open(os.path.join(ROOT, p)).read()

    class T(unittest.TestCase):
        def test_vendor_conf(self):
            self.assertRegex(rd("usr/lib/fapolicyd/fapolicyd.conf"), r"(?m)^integrity = sha256$")
            self.assertNotRegex(rd("usr/lib/fapolicyd/fapolicyd.conf"), r"(?m)^integrity = none")
        def test_ssot_key(self):
            sec = rd("usr/share/mios/mios.toml").split("[security.fapolicyd_trust]")[1].split("\n[")[0]
            self.assertRegex(sec, r'(?m)^integrity = "sha256"')
        def test_script_order_and_degrade_open(self):
            s = rd("automation/51-hardening.sh")
            self.assertIn("/usr/lib/fapolicyd/fapolicyd.conf", s)
            self.assertIn("/etc/fapolicyd/fapolicyd.conf", s)
            self.assertLess(s.index("integrity"), s.index("fapolicyd-cli --update"))
            self.assertIn("|| true", s)
        def test_loop_behaviour(self):
            s = rd("automation/51-hardening.sh")
            m = re.search(r"(_integ=.*?\ndone\n)", s, re.S)
            self.assertTrue(m)
            for start, want in (("integrity = none\n", 1), ("permissive = 0\n", 1)):
                d = tempfile.mkdtemp()
                try:
                    cs = []
                    for sub in ("usr/lib", "etc"):
                        os.makedirs(f"{d}/{sub}/fapolicyd"); c = f"{d}/{sub}/fapolicyd/fapolicyd.conf"
                        open(c, "w").write(start); cs.append(c)
                    body = m.group(1).replace("/usr/lib/fapolicyd", d + "/usr/lib/fapolicyd").replace(" /etc/fapolicyd", " " + d + "/etc/fapolicyd")
                    r = subprocess.run(["bash", "-c", f'_h51="{ROOT}"\n' + body], capture_output=True, text=True)
                    self.assertEqual(r.returncode, 0, r.stderr)
                    for c in cs:
                        t = open(c).read()
                        self.assertEqual(len(re.findall(r"(?m)^integrity = sha256$", t)), want)
                        self.assertNotIn("integrity = none", t)
                finally: shutil.rmtree(d)
        def test_missing_conf_degrades_open(self):
            s = rd("automation/51-hardening.sh"); m = re.search(r"(_integ=.*?\ndone\n)", s, re.S)
            r = subprocess.run(["bash", "-c", f'set -e\n_h51="{ROOT}"\n' + m.group(1)], capture_output=True)
            self.assertEqual(r.returncode, 0)
        def _drift(self, conf):
            s = rd("automation/98-drift-checks.sh")
            m = re.search(r"(check_fapolicyd_integrity\(\) \{.*?\n\}\n)", s, re.S)
            self.assertTrue(m)
            self.assertIn("\n    _run_check check_fapolicyd_integrity\n", s)
            d = tempfile.mkdtemp()
            try:
                os.makedirs(d + "/usr/lib/fapolicyd"); open(d + "/usr/lib/fapolicyd/fapolicyd.conf", "w").write(conf)
                script = f'ROOT="{d}"\nV=0\n_violation(){{ V=1; }}\n' + m.group(1) + "\ncheck_fapolicyd_integrity >/dev/null\nexit $V\n"
                return subprocess.run(["bash", "-c", script], capture_output=True).returncode
            finally: shutil.rmtree(d)
        def test_drift_check(self):
            self.assertEqual(self._drift("integrity = sha256\n"), 0)
            self.assertEqual(self._drift("integrity = none\n"), 1)
            self.assertEqual(self._drift("permissive = 0\n"), 1)
    return [v for v in locals().values() if isinstance(v, type) and issubclass(v, unittest.TestCase)]
_adopt("task_2134", _section_task_2134())


# ---- cases moved unchanged from tests/test-task-2141-gate-adr-floating-binary.py ----
def _section_task_2141():
    """task_2141: the drift gate fails an automation step that fetches over the
network without recording a version row, unless SSOT-exempt."""
    import os, shutil, subprocess, tempfile, unittest
    from pathlib import Path

    ROOT = Path(__file__).resolve().parent.parent


    def run_check(extra_step=None, toml_append="", drop_exempt=None):
        tmp = Path(tempfile.mkdtemp(prefix="mios-t2141-"))
        try:
            (tmp / "automation").mkdir()
            shutil.copy(ROOT / "automation/98-drift-checks.sh", tmp / "automation")
            for f in (ROOT / "automation").glob("[0-9][0-9]-*.sh"):
                if not f.name.startswith("98-"):
                    shutil.copy(f, tmp / "automation")
            (tmp / "usr/share/mios").mkdir(parents=True)
            toml = (ROOT / "usr/share/mios/mios.toml").read_text()
            if drop_exempt:
                toml = "\n".join(l for l in toml.splitlines() if not l.startswith(f'"{drop_exempt}"'))
            (tmp / "usr/share/mios/mios.toml").write_text(toml + "\n" + toml_append)
            if extra_step:
                (tmp / "automation" / extra_step[0]).write_text(extra_step[1])
            env = dict(os.environ, MIOS_DRIFT_CHECK_ROOT=str(tmp))
            return subprocess.run(["bash", str(tmp / "automation/98-drift-checks.sh"), "check_fetch_recorded"],
                                  capture_output=True, text=True, env=env, cwd=tmp)
        finally:
            shutil.rmtree(tmp, ignore_errors=True)


    class FetchRecorded(unittest.TestCase):
        def test_tree_passes(self):
            p = run_check()
            self.assertEqual(p.returncode, 0, p.stdout + p.stderr)

        def test_unrecorded_fetch_fails(self):
            p = run_check(("88-new.sh", "scurl -fsSL https://example.invalid/tool -o /usr/bin/tool\n"))
            self.assertNotEqual(p.returncode, 0)
            self.assertIn("88-new.sh", p.stdout + p.stderr)

        def test_recorded_fetch_passes(self):
            p = run_check(("88-new.sh", "scurl -fsSL https://example.invalid/t -o /t\nmios_record_resolved t v1 u sha\n"))
            self.assertEqual(p.returncode, 0, p.stdout + p.stderr)

        def test_comment_only_fetch_ignored(self):
            p = run_check(("88-new.sh", "# scurl -fsSL https://example.invalid/t\n"))
            self.assertEqual(p.returncode, 0, p.stdout + p.stderr)

        def test_exemption_comes_from_ssot_only(self):
            step = ("88-new.sh", "curl -fsSL https://example.invalid/x -o /x\n")
            p = run_check(step, toml_append='[security.binary_fetch_exempt]\n')
            self.assertNotEqual(run_check(step).returncode, 0)
            # dropping a real exempt entry makes that step fail
            p = run_check(drop_exempt="21-virt.sh")
            self.assertNotEqual(p.returncode, 0)
            self.assertIn("21-virt.sh", p.stdout + p.stderr)

        def test_stale_exempt_entry_fails(self):
            p = run_check(drop_exempt=None, toml_append="")
            self.assertEqual(p.returncode, 0)
            shutil_toml = '[security.binary_fetch_exempt]\n"77-gone.sh" = "x"\n'
            # duplicate table is a TOML error -> also a failure, never a pass
            self.assertNotEqual(run_check(toml_append=shutil_toml).returncode, 0)
    return [v for v in locals().values() if isinstance(v, type) and issubclass(v, unittest.TestCase)]
_adopt("task_2141", _section_task_2141())


# ---- cases moved unchanged from tests/test-task-2148-no-curl-pipe-sh.py ----
def _section_task_2148():
    """task_2148: no curl|sh in the bake; syft/rekor-cli/cosign resolve from [security.toolchain].

Run: python3 tests/test-task-2148-no-curl-pipe-sh.py
Stub curl/git/install first on PATH log their argv; nothing is downloaded or installed.
"""
    import hashlib, io, os, subprocess, tarfile, tempfile, tomllib, unittest
    from pathlib import Path

    ROOT = Path(__file__).resolve().parent.parent


    def _extract_check():
        src = (ROOT / "automation/98-drift-checks.sh").read_text()
        i = src.find("check_no_curl_pipe_sh() {")
        if i < 0:
            return None
        j = src.index("\n}\n", i) + 3
        return src[i:j]


    def run_check(tree: Path):
        fn = _extract_check()
        if fn is None:
            return None, "check_no_curl_pipe_sh missing"
        script = f'ROOT="{tree}"\nV=0\n_violation() {{ echo "VIOLATION: $*" >&2; V=1; }}\n{fn}\ncheck_no_curl_pipe_sh\nexit $V\n'
        p = subprocess.run(["bash", "-c", script], capture_output=True, text=True)
        return p.returncode, p.stdout + p.stderr


    def make_tree(tmp: Path, body: str, rel="automation/50-x.sh"):
        f = tmp / rel
        f.parent.mkdir(parents=True, exist_ok=True)
        f.write_text("#!/bin/bash\n" + body)
        (tmp / "automation").mkdir(exist_ok=True)
        (tmp / "usr/libexec").mkdir(parents=True, exist_ok=True)


    class FitnessFunction(unittest.TestCase):
        def check(self, body, rel="automation/50-x.sh"):
            with tempfile.TemporaryDirectory() as d:
                make_tree(Path(d), body, rel)
                return run_check(Path(d))

        def test_flags_pipe_forms(self):
            for body in (
                "curl -sSfL https://x/install.sh | sh -s -- -b /usr/local/bin\n",
                "wget -qO- https://x/i | sudo bash\n",
                "curl -fsSL https://x/i \\\n   | sh\n",
                'bash -c "$(curl -fsSL https://x/i)"\n',
                "sh <(curl -fsSL https://x/i)\n",
            ):
                rc, out = self.check(body)
                self.assertEqual(rc, 1, body + out)
            rc, out = self.check("curl -fsSL https://x/i | bash\n", "usr/libexec/mios-thing")
            self.assertEqual(rc, 1, out)

        def test_allows_verified_download_and_comments(self):
            rc, out = self.check(
                "# never curl https://x | sh\n"
                "curl -fsSL https://x/a -o a\necho \"$sum  a\" | sha256sum -c -\n"
                "curl -s https://x/list | grep shell\n")
            self.assertEqual(rc, 0, out)

        def test_real_tree_is_clean(self):
            rc, out = run_check(ROOT)
            self.assertEqual(rc, 0, out)


    class Ssot(unittest.TestCase):
        def test_toolchain_table(self):
            t = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())["security"]["toolchain"]
            for tool in ("cosign", "syft", "rekor-cli"):
                self.assertTrue(t[tool]["release_url"].startswith("https://github.com/"), tool)
            for tool in ("syft", "rekor-cli"):
                for k in ("tag_re", "asset", "checksums"):
                    self.assertTrue(t[tool][k], f"{tool}.{k}")

        def test_no_hardcoded_fallback_or_pipe(self):
            sbom = (ROOT / "automation/90-generate-sbom.sh").read_text()
            cos = (ROOT / "automation/49-cosign-policy.sh").read_text()
            self.assertNotIn("install.sh", sbom)
            self.assertNotIn("v1.19.0", sbom)
            self.assertNotIn("v2.6.4", cos)
            self.assertNotIn("MIOS_SECURITY_SIGSTORE_COSIGN_RELEASE_URL", cos)


    class SyftStage(unittest.TestCase):
        """Run 90-generate-sbom.sh with stub curl/git/install first on PATH."""

        def run_stage(self, tamper=False):
            tmp = Path(tempfile.mkdtemp(prefix="mios-t2148-"))
            self.addCleanup(lambda: subprocess.run(["rm", "-rf", str(tmp)]))
            bio = io.BytesIO()
            with tarfile.open(fileobj=bio, mode="w:gz") as tf:
                data = b"#!/bin/sh\necho syft\n"
                ti = tarfile.TarInfo("syft"); ti.size = len(data); ti.mode = 0o755
                tf.addfile(ti, io.BytesIO(data))
            blob = bio.getvalue()
            asset = "syft_9.9.9_linux_amd64.tar.gz"
            sums = f"{hashlib.sha256(blob).hexdigest()}  {asset}\n"
            if tamper:
                blob += b"x"
            (tmp / "fx").mkdir()
            (tmp / "fx" / asset).write_bytes(blob)
            (tmp / "fx" / "syft_9.9.9_checksums.txt").write_text(sums)
            bindir = tmp / "bin"; bindir.mkdir()
            log = tmp / "argv.log"
            stubs = {
                "curl": 'echo "curl $*" >> "$LOG"\nout="";url=""\nwhile [ $# -gt 0 ]; do case "$1" in -o) out="$2"; shift;; http*) url="$1";; esac; shift; done\n'
                        '[ -n "$out" ] && cp "$FX/${url##*/}" "$out"\nexit 0\n',
                "git": 'echo "git $*" >> "$LOG"\nprintf "abc\\trefs/tags/v9.9.9\\nabc\\trefs/tags/v1.0.0\\n"\n',
                "install": 'echo "install $*" >> "$LOG"\nexit 0\n',
                "sh": 'echo "SHELL-INVOKED $*" >> "$LOG"\nexit 0\n',
            }
            for n, b in stubs.items():
                (bindir / n).write_text("#!/bin/bash\n" + b); (bindir / n).chmod(0o755)
            env = dict(os.environ, PATH=f"{bindir}:{os.environ['PATH']}", LOG=str(log), FX=str(tmp / "fx"),
                       MIOS_USR_DIR=str(tmp / "usr"), MIOS_SBOM_DIR=str(tmp / "sbom"),
                       MIOS_VERSION_MANIFEST=str(tmp / "versions.tsv"), MIOS_TOML_ROOT=str(ROOT), MIOS_VENDOR_TOML=str(ROOT / "usr/share/mios/mios.toml"))
            p = subprocess.run(["bash", str(ROOT / "automation/90-generate-sbom.sh")], env=env,
                               capture_output=True, text=True, cwd=tmp)
            return p, log.read_text() if log.exists() else "", tmp

        def test_installs_verified_and_records(self):
            if subprocess.run(["bash", "-c", "command -v syft"], capture_output=True).returncode == 0:
                self.skipTest("real syft on PATH")
            p, log, tmp = self.run_stage()
            self.assertEqual(p.returncode, 0, p.stdout + p.stderr)
            self.assertIn("syft_9.9.9_linux_amd64.tar.gz", log)
            self.assertIn("syft_9.9.9_checksums.txt", log)
            self.assertNotIn("install.sh", log)
            self.assertNotIn("SHELL-INVOKED", log)
            self.assertIn("install -D -m 0755", log)
            # mios_record_resolved is the sole binaries.tsv writer; common.sh's userenv resets
            # MIOS_SBOM_DIR to the image path, so assert the manifest row plus the recorder call.
            rows = (tmp / "versions.tsv").read_text().split("\n")
            self.assertTrue(any(r.startswith("syft\tv9.9.9\t") for r in rows), rows)
            self.assertIn("resolved syft = v9.9.9", p.stderr + p.stdout)
            for f in ("90-generate-sbom.sh", "49-cosign-policy.sh"):
                self.assertIn("mios_record_resolved", (ROOT / "automation" / f).read_text())

        def test_checksum_mismatch_installs_nothing(self):
            if subprocess.run(["bash", "-c", "command -v syft"], capture_output=True).returncode == 0:
                self.skipTest("real syft on PATH")
            p, log, tmp = self.run_stage(tamper=True)
            self.assertEqual(p.returncode, 3, p.stdout + p.stderr)
            self.assertNotIn("install -D", log)
            self.assertFalse((tmp / "versions.tsv").exists())
    return [v for v in locals().values() if isinstance(v, type) and issubclass(v, unittest.TestCase)]
_adopt("task_2148", _section_task_2148())


# ---- cases moved unchanged from tests/test-task-2183-check-migration-ratchet-bash.py ----
def _section_task_2183():
    """task_2183: check_migration_ratchet fails when bash grows or cargo tests shrink."""
    import pathlib, subprocess, tempfile, unittest

    ROOT = pathlib.Path(__file__).resolve().parent.parent
    DRIFT = ROOT / "automation" / "98-drift-checks.sh"


    def run(root, *extra):
        script = (
            '_violation(){ echo "VIOLATION: $*"; return 1; }\n'
            'source <(sed -n "/^check_migration_ratchet()/,/^}/p" "$1")\n'
            'check_migration_ratchet "$2" "${@:3}"\n'
        )
        return subprocess.run(["bash", "-c", script, "x", str(DRIFT), str(root), *extra],
                              capture_output=True, text=True)


    def scratch(td, bash_max, test_min):
        r = pathlib.Path(td)
        (r / "usr/share/mios").mkdir(parents=True)
        (r / "automation").mkdir()
        (r / "usr/libexec/mios").mkdir(parents=True)
        (r / "src").mkdir()
        (r / "usr/share/mios/mios.toml").write_text(
            f"[migration]\nmax_bash_scripts = {bash_max}\nmin_cargo_tests = {test_min}\n[other]\nx = 1\n")
        (r / "automation/a.sh").write_text("#!/bin/bash\n" + "echo hi\n" * 20)
        (r / "usr/libexec/mios/shim").write_text("#!/bin/bash\nexec /usr/bin/true \"$@\"\n")
        (r / "src/t.rs").write_text("#[test]\nfn a(){}\n#[test]\nfn b(){}\n")
        return r


    class Ratchet(unittest.TestCase):
        def test_function_present(self):
            self.assertIn("check_migration_ratchet()", DRIFT.read_text())

        def test_real_tree_within_baseline(self):
            out = run(ROOT)
            self.assertIn("migration ratchet:", out.stdout)
            self.assertNotIn("VIOLATION", out.stdout)

        def test_counts_skip_shim(self):
            with tempfile.TemporaryDirectory() as td:
                r = scratch(td, 1, 2)
                self.assertEqual(run(r, "--count").stdout.split(), ["1", "2"])
                self.assertNotIn("VIOLATION", run(r).stdout)

        def test_new_bash_script_fails(self):
            with tempfile.TemporaryDirectory() as td:
                r = scratch(td, 1, 2)
                (r / "automation/new.sh").write_text("#!/usr/bin/env bash\n" + "echo x\n" * 20)
                self.assertIn("VIOLATION", run(r).stdout)

        def test_deleted_cargo_test_fails(self):
            with tempfile.TemporaryDirectory() as td:
                r = scratch(td, 1, 2)
                (r / "src/t.rs").write_text("#[test]\nfn a(){}\n")
                self.assertIn("VIOLATION", run(r).stdout)

        def test_missing_baseline_fails(self):
            with tempfile.TemporaryDirectory() as td:
                r = scratch(td, 1, 2)
                (r / "usr/share/mios/mios.toml").write_text("[migration]\n")
                self.assertIn("VIOLATION", run(r).stdout)
    return [v for v in locals().values() if isinstance(v, type) and issubclass(v, unittest.TestCase)]
_adopt("task_2183", _section_task_2183())


# ---- cases moved unchanged from tests/test-task-225-vector-db-ssot-export.py ----
def _section_task_225():
    # AI-hint: Two-sided unittest suite for the task_225 DB-SSOT export contract -- proves the generated mios.toml projection is deterministic and lossless (positive controls) and that stale, divergent, secret-leaking and injection-bearing inputs are refused or classified (negative controls).
    # AI-related: usr/lib/mios/mios_db_ssot_export.py, usr/share/mios/postgres/schema-init.sql, tests/credential-ssot-checklist.md
    # AI-functions: TestDeterministicExport, TestLosslessRoundTrip, TestDriftClassification, TestSecretRefusal, TestUnrepresentableValues, TestRowDecoding
    """Two-sided tests for the V5 DB-SSOT export contract (task_225).

The database ``config_kv`` rows are the source of truth; ``mios.toml`` is a
generated, stamped projection. These tests pin the contract from both sides:

positive controls -- the export is deterministic (row order cannot change a
byte), lossless (parsing it back reproduces the projection with JSON types
intact), carries exactly one valid stamp, honours the layer overlay rules,
and classifies as ``in_sync``.

negative controls -- stale exports, edited (divergent) exports, non-canonical
exports, hand-written files and unparseable files are classified correctly;
credential leaves and credential-shaped values are refused (fail closed when
no secret policy exists); a value that tries to forge a table or the stamp
line stays a string; JSON null, non-finite floats, out-of-range integers and
lone surrogates are refused rather than coerced; corrupt, duplicate or
malformed rows are errors.

The suite is self-contained: it loads the module by path, needs only the
standard library, no database and no network.
"""


    import importlib.util
    import json
    import pathlib
    import tomllib
    import unittest

    MODULE_PATH = (pathlib.Path(__file__).resolve().parent.parent
                   / "usr" / "lib" / "mios" / "mios_db_ssot_export.py")


    def _load_module():
        if not MODULE_PATH.is_file():
            # A missing module must FAIL (collection error / nonzero exit), never skip.
            raise ImportError(f"contract module missing: {MODULE_PATH}")
        spec = importlib.util.spec_from_file_location(
            "mios_db_ssot_export_under_test", MODULE_PATH)
        module = importlib.util.module_from_spec(spec)
        # dataclasses resolves annotations through sys.modules[cls.__module__].
        __import__("sys").modules[spec.name] = module
        spec.loader.exec_module(module)
        return module


    mod = _load_module()

    # In-tree secret policy: [security.secret_keys].keys makes every export below
    # satisfy the fail-closed rule without per-call arguments. The listed name
    # deliberately matches no leaf in the fixture tree.
    POLICY_KEYS = ["MIOS_IDENTITY_OWNER_PASSWORD"]

    BASE_ROWS = [
        ("identity", "username", "mios", 0),
        ("packages", "editor.pkgs", ["helix", "ripgrep"], 0),
        ("settings", "terminal.dims", [80, 40], 0),
        ("settings", "terminal.alpha", 0.92, 0),
        ("settings", "terminal.beta", True, 0),
        ("theme", "accent", "#ff00aa", 0),
        ("security", "secret_keys",
         {"keys": POLICY_KEYS, "min_keys": 1}, 0),
    ]
    BASE_LEAVES = 8  # 6 scalar leaves + secret_keys.keys + secret_keys.min_keys


    def encoded(rows, layer=None):
        """Rows as they arrive from PostgreSQL: value as jsonb::text."""
        out = []
        for scope, key, value, row_layer in rows:
            out.append((scope, key, json.dumps(value),
                        row_layer if layer is None else layer))
        return out


    def decoded(rows):
        return mod.decode_rows(encoded(rows))


    def base_text():
        return mod.export(decoded(BASE_ROWS))


    class TestDeterministicExport(unittest.TestCase):
        """Positive: same rows, byte-identical export, whatever the order."""

        def test_byte_identical_across_row_order(self):
            text = base_text()
            for permutation in (list(reversed(BASE_ROWS)), BASE_ROWS[3:] + BASE_ROWS[:3]):
                with self.subTest(permutation=len(permutation)):
                    self.assertEqual(mod.export(decoded(permutation)), text)

        def test_repeat_export_is_stable(self):
            self.assertEqual(base_text(), base_text())

        def test_header_and_exactly_one_stamp(self):
            text = base_text()
            self.assertTrue(text.startswith("# GENERATED FILE -- DO NOT EDIT."))
            self.assertEqual(text.count(mod.STAMP_PREFIX), 1)

        def test_stamp_shape_and_leaf_count(self):
            tree = mod.project(decoded(BASE_ROWS))
            schema, digest, leaves = mod.parse_stamp(base_text())
            self.assertEqual(schema, mod.SCHEMA_VERSION)
            self.assertEqual(digest, mod.canonical_digest(tree))
            self.assertEqual(leaves, BASE_LEAVES)

        def test_digest_is_order_independent(self):
            tree_a = mod.project(decoded(BASE_ROWS))
            tree_b = mod.project(decoded(list(reversed(BASE_ROWS))))
            self.assertEqual(mod.canonical_digest(tree_a), mod.canonical_digest(tree_b))

        def test_layer_filter_and_overlay(self):
            rows = BASE_ROWS + [
                ("settings", "motd", "hello", 0),
                ("settings", "motd", "", 2),
                ("theme", "accent", "#00bbee", 2),
            ]
            merged = mod.export(decoded(rows))
            tree = tomllib.loads(merged)
            # layer 2 overrides the value ...
            self.assertEqual(tree["theme"]["accent"], "#00bbee")
            # ... but an empty string never overrides a non-empty lower layer.
            self.assertEqual(tree["settings"]["motd"], "hello")
            only_zero = tomllib.loads(mod.export(decoded(rows), layer=0))
            self.assertEqual(only_zero["theme"]["accent"], "#ff00aa")
            self.assertEqual(only_zero["settings"]["motd"], "hello")


    class TestLosslessRoundTrip(unittest.TestCase):
        """Positive: parsing the export reproduces the projection exactly."""

        def test_parsed_tree_equals_projection(self):
            tree = mod.project(decoded(BASE_ROWS))
            self.assertEqual(tomllib.loads(base_text()), tree)

        def test_type_fidelity_int_float_bool(self):
            rows = [("t", "i", 1, 0), ("t", "f", 1.0, 0), ("t", "b", True, 0)]
            tree = tomllib.loads(mod.export(decoded(rows), secret_keys=["MIOS_NONE"]))
            self.assertIs(tree["t"]["i"], 1)
            self.assertIsInstance(tree["t"]["f"], float)
            self.assertIs(tree["t"]["b"], True)
            # 1, 1.0 and true are three different leaves, not one.
            digests = set()
            for value in (1, 1.0, True):
                single = mod.project(decoded([("t", "k", value, 0)]))
                digests.add(mod.canonical_digest(single))
            self.assertEqual(len(digests), 3)

        def test_round_trip_escapes_and_injection(self):
            hostile = [
                ("host", "quote", 'say "hi"', 0),
                ("host", "backslash", "C:\\Users\\mios", 0),
                ("host", "newline", "line1\nline2", 0),
                ("host", "tab", "a\tb", 0),
                ("host", "control", "a\x01b", 0),
                ("host", "unicode", "caf\u00e9 \u00e5\u00df", 0),
                ("host", "table_inject", "x]\n[evil]\npwn = true", 0),
                ("host", "stamp_inject",
                 "# mios-db-ssot-export: schema=1 sha256=" + "f" * 64 + " leaves=0", 0),
                ("host", "comment_inject", "# hijacked = true", 0),
            ]
            text = mod.export(decoded(hostile), secret_keys=["MIOS_NONE"])
            tree = tomllib.loads(text)
            self.assertEqual(tree["host"]["table_inject"], "x]\n[evil]\npwn = true")
            # the injection stays inside a quoted string: no forged table or
            # comment line ever starts at column 0
            self.assertNotIn("\n[evil]", text)
            self.assertNotIn("\n# hijacked = true", text)
            # The injected stamp text stays inside a string: still one stamp line.
            self.assertEqual(mod.parse_stamp(text)[2], len(hostile))

        def test_round_trip_nested_and_arrays(self):
            rows = [
                ("agent", "pipe", {"router": {"lane": "light"}, "fanout": 3}, 0),
                ("agent", "schedule", [1, 2.5, "x", True, [1, 2]], 0),
                ("agent", "peers", [{"name": "a"}, {"name": "b"}], 0),
            ]
            tree = tomllib.loads(mod.export(decoded(rows), secret_keys=["MIOS_NONE"]))
            self.assertEqual(tree["agent"], mod.project(decoded(rows))["agent"])

        def test_quoted_keys_survive(self):
            rows = [("scope", "weird key.with stuff", 1, 0),
                    ("scope", "uni\u00e9", 2, 0)]
            tree = tomllib.loads(mod.export(decoded(rows), secret_keys=["MIOS_NONE"]))
            self.assertEqual(tree["scope"]["weird key.with stuff"], 1)
            self.assertEqual(tree["scope"]["uni\u00e9"], 2)


    class TestDriftClassification(unittest.TestCase):
        """Both sides: in_sync / stale / divergent / unmanaged / invalid."""

        def test_in_sync(self):
            report = mod.check_export(decoded(BASE_ROWS), base_text())
            self.assertEqual(report.status, mod.IN_SYNC)
            self.assertTrue(report.ok)
            self.assertEqual((report.added, report.removed, report.changed),
                             ((), (), ()))

        def test_stale_when_db_moves_on(self):
            text = base_text()
            rows2 = BASE_ROWS + [("extra", "newkey", 1, 0)]
            report = mod.check_export(decoded(rows2), text)
            self.assertEqual(report.status, mod.STALE)
            self.assertEqual(report.removed, ("extra.newkey",))

        def test_stale_on_value_change_reports_path_only(self):
            rows2 = []
            for scope, key, value, layer in BASE_ROWS:
                if (scope, key) == ("theme", "accent"):
                    value = "#00ffaa"
                rows2.append((scope, key, value, layer))
            report = mod.check_export(decoded(rows2), base_text())
            self.assertEqual(report.status, mod.STALE)
            self.assertEqual(report.changed, ("theme.accent",))
            # drift is reported as paths, never as values
            self.assertNotIn("00ffaa", str(report))
            self.assertNotIn("#ff00aa", str(report))

        def test_divergent_edited_after_generation(self):
            text = base_text()
            self.assertIn(" = true", text)
            edited = text.replace(" = true", " = false", 1)
            report = mod.check_export(decoded(BASE_ROWS), edited)
            self.assertEqual(report.status, mod.DIVERGENT)
            self.assertIn("edited", report.detail)

        def test_divergent_noncanonical_bytes(self):
            text = base_text()
            head, *blocks = text.split("\n\n")
            # same tree, different byte order: valid TOML, not the canonical export
            shuffled = "\n\n".join([head, blocks[1], blocks[0]] + blocks[2:])
            report = mod.check_export(decoded(BASE_ROWS), shuffled)
            self.assertEqual(report.status, mod.DIVERGENT)
            self.assertIn("canonical", report.detail)

        def test_unmanaged_hand_written_file(self):
            report = mod.check_export(decoded(BASE_ROWS),
                                      '[identity]\nusername = "mios"\n')
            self.assertEqual(report.status, mod.UNMANAGED)

        def test_invalid_not_toml(self):
            report = mod.check_export(decoded(BASE_ROWS), "not toml at all {{{")
            self.assertEqual(report.status, mod.INVALID)

        def test_invalid_malformed_stamp(self):
            text = base_text().replace(
                mod.STAMP_PREFIX + " schema=1",
                mod.STAMP_PREFIX + " schema=x", 1)
            report = mod.check_export(decoded(BASE_ROWS), text)
            self.assertEqual(report.status, mod.INVALID)

        def test_invalid_unknown_schema(self):
            stamp = ("# mios-db-ssot-export: schema=99 sha256="
                     + "0" * 64 + " leaves=0")
            text = "\n".join([mod.HEADER_LINES[0], stamp,
                              '[identity]\nusername = "mios"\n'])
            report = mod.check_export(decoded(BASE_ROWS), text)
            self.assertEqual(report.status, mod.INVALID)
            self.assertIn("schema 99", report.detail)

        def test_invalid_second_stamp_line(self):
            forged = (mod.STAMP_PREFIX + " schema=1 sha256="
                      + "0" * 64 + " leaves=0")
            report = mod.check_export(decoded(BASE_ROWS), base_text() + forged + "\n")
            self.assertEqual(report.status, mod.INVALID)
            self.assertIn("more than one", report.detail)

        def test_assert_fresh_raises_drift_error(self):
            rows2 = BASE_ROWS + [("extra", "newkey", 1, 0)]
            with self.assertRaises(mod.DriftError) as ctx:
                mod.assert_fresh(decoded(rows2), base_text())
            self.assertEqual(ctx.exception.report.status, mod.STALE)
            self.assertTrue(mod.assert_fresh(decoded(BASE_ROWS), base_text()).ok)


    class TestSecretRefusal(unittest.TestCase):
        """Negative: credentials never reach the export; fail closed."""

        def test_secret_named_leaf_refused(self):
            rows = BASE_ROWS + [("identity", "owner_password", "hunter2", 0)]
            with self.assertRaises(mod.SecretLeakError) as ctx:
                mod.export(decoded(rows))
            self.assertIn("identity.owner_password", str(ctx.exception))

        def test_secret_named_leaf_refused_via_caller_policy(self):
            rows = [("identity", "owner_password", "hunter2", 0)]
            with self.assertRaises(mod.SecretLeakError):
                mod.export(decoded(rows), secret_keys=["MIOS_IDENTITY_OWNER_PASSWORD"])

        def test_secret_value_shape_refused(self):
            leaky = [
                ("forge", "token", "ghp_" + "a" * 36, 0),
                ("forge", "key", "-----BEGIN OPENSSH PRIVATE KEY-----\nAA==", 0),
                ("forge", "url", "postgres://admin:hunter2@db:5432/mios", 0),
            ]
            for scope, key, value, _ in leaky:
                with self.subTest(key=key):
                    rows = BASE_ROWS + [(scope, key, value, 0)]
                    with self.assertRaises(mod.SecretLeakError):
                        mod.export(decoded(rows))

        def test_placeholder_reference_is_allowed(self):
            rows = BASE_ROWS + [
                ("forge", "url", "postgres://admin:${PGPASSWORD}@db:5432/mios", 0),
            ]
            text = mod.export(decoded(rows))
            self.assertIn("${PGPASSWORD}", text)

        def test_fail_closed_without_policy(self):
            rows = [("identity", "username", "mios", 0)]
            with self.assertRaises(mod.SecretLeakError):
                mod.export(decoded(rows))  # no in-tree policy, no caller keys

        def test_policy_floor_from_min_keys(self):
            rows = [("identity", "username", "mios", 0),
                    ("security", "secret_keys", {"keys": [], "min_keys": 2}, 0)]
            with self.assertRaises(mod.SecretLeakError):
                mod.export(decoded(rows))

        def test_check_export_enforces_secrets_too(self):
            rows = BASE_ROWS + [("identity", "owner_password", "hunter2", 0)]
            with self.assertRaises(mod.SecretLeakError):
                mod.check_export(decoded(rows), base_text())

        def test_canonical_env_name(self):
            self.assertEqual(mod.canonical_env_name("identity.owner_password"),
                             "MIOS_IDENTITY_OWNER_PASSWORD")
            self.assertEqual(mod.canonical_env_name("MIOS_X-Y"), "MIOS_X_Y")


    class TestUnrepresentableValues(unittest.TestCase):
        """Negative: values without a lossless TOML form are refused, never coerced."""

        def test_json_null_refused(self):
            rows = [("x", "y", None, 0)]
            with self.assertRaises(mod.UnrepresentableValueError):
                mod.export(decoded(rows))

        def test_nonfinite_float_refused(self):
            with self.assertRaises(mod.UnrepresentableValueError):
                mod.export([("x", "y", float("nan"), 0)])
            with self.assertRaises(mod.UnrepresentableValueError):
                mod.export([("x", "y", float("inf"), 0)])

        def test_out_of_range_integer_refused(self):
            with self.assertRaises(mod.UnrepresentableValueError):
                mod.export([("x", "y", 2 ** 63, 0)])
            text = mod.export(decoded([("x", "y", 2 ** 63 - 1, 0)]),
                              secret_keys=["MIOS_NONE"])
            self.assertIn(str(2 ** 63 - 1), text)

        def test_lone_surrogate_refused(self):
            with self.assertRaises(mod.UnrepresentableValueError):
                mod.export([("x", "y", "bad \ud800 surrogate", 0)])

        def test_unsupported_type_refused(self):
            with self.assertRaises(mod.UnrepresentableValueError):
                mod.emit_toml({"x": b"bytes"})


    class TestRowDecoding(unittest.TestCase):
        """Negative: corrupt, duplicate or malformed rows are errors, not exports."""

        def test_corrupt_json_refused(self):
            for bad in ("not json", "[1,", "{'a': 1}", "NaN", "Infinity"):
                with self.subTest(bad=bad):
                    with self.assertRaises(mod.ExportError):
                        mod.decode_rows([("x", "y", bad, 0)])

        def test_non_text_value_refused(self):
            with self.assertRaises(mod.ExportError):
                mod.decode_rows([("x", "y", 123, 0)])

        def test_duplicate_row_refused(self):
            rows = [("x", "y", json.dumps(1), 0), ("x", "y", json.dumps(2), 0)]
            with self.assertRaises(mod.ExportError):
                mod.project(decoded(rows))

        def test_bad_layer_refused(self):
            with self.assertRaises(mod.ExportError):
                mod.project([("x", "y", 1, "high")])
            with self.assertRaises(mod.ExportError):
                mod.project([("x", "y", 1, True)])

        def test_bad_row_shape_refused(self):
            with self.assertRaises(mod.ExportError):
                mod.project([("x", "y", 1)])
            with self.assertRaises(mod.ExportError):
                mod.project([("x", 1, "null", 0)])


    REPO = pathlib.Path(__file__).resolve().parent.parent
    CLI = REPO / "usr" / "libexec" / "mios" / "mios-db-export"
    DRIFT_SH = REPO / "automation" / "98-drift-checks.sh"


    class TestMaterializeCli(unittest.TestCase):
        """The mios-db-export CLI, run as a real process on fixture rows."""

        def test_cli_present(self):
            self.assertEqual(CLI.resolve(), (REPO / "usr/bin/miosd").resolve())

        def setUp(self):
            import tempfile
            self._tmp = tempfile.TemporaryDirectory()
            self.addCleanup(self._tmp.cleanup)
            self.dir = pathlib.Path(self._tmp.name)
            self.fixture = self.dir / "rows.json"
            self.out = self.dir / "mios.toml"
            self.rows = [[s, k, v, layer] for s, k, v, layer in BASE_ROWS]
            self.fixture.write_text(json.dumps(self.rows))

        def run_cli(self, *args):
            return _tool("mios-db-export", *args)

        def export(self):
            r = self.run_cli("export", "--out", self.out, "--fixture", self.fixture)
            self.assertEqual(r.returncode, 0, r.stderr)

        def test_export_then_check_in_sync(self):
            self.export()
            self.assertEqual(tomllib.loads(self.out.read_text())["identity"]["username"], "mios")
            r = self.run_cli("check", "--file", self.out, "--fixture", self.fixture)
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertIn("in sync", r.stdout)

        def test_export_requires_explicit_path(self):
            r = self.run_cli("export", "--fixture", self.fixture)
            self.assertEqual(r.returncode, 2)

        def test_altered_row_is_stale_and_named(self):
            self.export()
            self.rows[0][2] = "someone-else"
            self.fixture.write_text(json.dumps(self.rows))
            r = self.run_cli("check", "--file", self.out, "--fixture", self.fixture)
            self.assertEqual(r.returncode, 1)
            self.assertIn("DRIFT stale", r.stderr)
            self.assertIn("changed: identity.username", r.stderr)
            self.assertNotIn("someone-else", r.stderr + r.stdout)

        def test_edited_toml_is_divergent_and_named(self):
            self.export()
            self.out.write_text(self.out.read_text().replace('"mios"', '"edited"'))
            r = self.run_cli("check", "--file", self.out, "--fixture", self.fixture)
            self.assertEqual(r.returncode, 1)
            self.assertIn("DRIFT divergent", r.stderr)
            self.assertIn("identity.username", r.stderr)

        def test_hand_written_file_is_unmanaged(self):
            self.out.write_text('[identity]\nusername = "mios"\n')
            r = self.run_cli("check", "--file", self.out, "--fixture", self.fixture)
            self.assertEqual(r.returncode, 1)
            self.assertIn("DRIFT unmanaged", r.stderr)

        def test_planted_secret_refused_and_not_written(self):
            self.rows.append(["identity", "owner_password", "hunter2-planted", 0])
            self.fixture.write_text(json.dumps(self.rows))
            r = self.run_cli("export", "--out", self.out, "--fixture", self.fixture)
            self.assertEqual(r.returncode, 3)
            self.assertFalse(self.out.exists())
            self.assertNotIn("hunter2-planted", r.stderr + r.stdout)

        def test_bad_fixture_is_error(self):
            self.fixture.write_text('{"not": "a list"}')
            r = self.run_cli("check", "--file", self.out, "--fixture", self.fixture)
            self.assertEqual(r.returncode, 2)

        def test_gate_passes_in_sync_and_reports_an_edited_export(self):
            self.export()
            env = dict(os.environ, MIOS_DB_EXPORT_FIXTURE=str(self.fixture), MIOS_DB_EXPORT_FILE=str(self.out))
            gate = ["bash", str(DRIFT_SH), "check_db_ssot_export"]
            r = subprocess.run(gate, env=env, capture_output=True, text=True, timeout=60)
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            self.assertIn("in sync", r.stdout)
            self.out.write_text(self.out.read_text().replace('"mios"', '"edited"'))
            r = subprocess.run(gate, env=env, capture_output=True, text=True, timeout=60)
            self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
            self.assertIn("DRIFT divergent", r.stdout + r.stderr)


    class TestDriftHook(unittest.TestCase):
        def test_hook_registered_and_skips_explicitly(self):
            text = DRIFT_SH.read_text()
            self.assertIn("check_db_ssot_export()", text)
            self.assertIn("    check_db_ssot_export\n", text)
            self.assertIn("SKIPPED: no row source", text)
            self.assertIn("mios-db-export", text)
    return [v for v in locals().values() if isinstance(v, type) and issubclass(v, unittest.TestCase)]
_adopt("task_225", _section_task_225())


# ---- cases moved unchanged from tests/test-task-2342-find-gate-skips-where.py ----
def _section_task_2342():
    """Task 2342: gate guards that skip on a missing prerequisite must fail under
MIOS_DRIFT_REQUIRE_TOOLS=1 and only warn without it."""
    import os
    import shutil
    import subprocess
    import tempfile
    import unittest
    from pathlib import Path

    REPO = Path(__file__).resolve().parent.parent
    GATE = REPO / "automation" / "98-drift-checks.sh"


    def run(check, root, require, path=None):
        env = dict(os.environ, MIOS_DRIFT_CHECK_ROOT=str(root))
        env.pop("MIOS_DRIFT_REQUIRE_TOOLS", None)
        env.pop("BOOTSTRAP_DIR", None)
        if require:
            env["MIOS_DRIFT_REQUIRE_TOOLS"] = "1"
        if path:
            env["PATH"] = path
        p = subprocess.run(["bash", str(GATE), check], env=env, cwd=root,
                           capture_output=True, text=True, timeout=300)
        return p.returncode, p.stdout + p.stderr


    class GateSkips(unittest.TestCase):
        def setUp(self):
            self.tmp = Path(tempfile.mkdtemp(prefix="mios-2342-"))
            self.addCleanup(shutil.rmtree, self.tmp, True)

        def test_deploy_plane_missing_deploy_files(self):
            rc, out = run("check_deploy_plane", self.tmp, True)
            self.assertNotEqual(rc, 0, out)
            self.assertIn("mios-kickstart.cfg not found", out)
            self.assertIn("ventoy.json not found", out)
            self.assertIn("MIOS_DRIFT_REQUIRE_TOOLS=1", out)

        def test_deploy_plane_warns_without_require(self):
            rc, out = run("check_deploy_plane", self.tmp, False)
            self.assertIn("WARNING: mios-kickstart.cfg not found", out)
            self.assertNotIn("never asserted", out)

        def _path_without_pwsh(self):
            d = self.tmp / "bin"
            d.mkdir()
            for entry in ("/usr/bin", "/bin"):
                for f in os.listdir(entry):
                    if f in ("pwsh", "powershell", "powershell.exe") or (d / f).exists():
                        continue
                    os.symlink(os.path.join(entry, f), d / f)
            return str(d)

        def _ps_root(self):
            for c in ("/mnt/c", "/c", "C:"):
                if os.path.isfile(c + "/Windows/System32/WindowsPowerShell/v1.0/powershell.exe"):
                    self.skipTest("host has an absolute-path powershell the gate always finds")
            root = self.tmp / "root"
            (root / "automation").mkdir(parents=True)
            (root / "automation" / "verify-ps-signatures.ps1").write_text("")
            return root

        def test_ps_signatures_absent_powershell_fails_closed(self):
            rc, out = run("check_ps_signatures", self._ps_root(), True, self._path_without_pwsh())
            self.assertNotEqual(rc, 0, out)
            self.assertIn("powershell absent under MIOS_DRIFT_REQUIRE_TOOLS=1", out)

        def test_ps_signatures_absent_powershell_warns_otherwise(self):
            rc, out = run("check_ps_signatures", self._ps_root(), False, self._path_without_pwsh())
            self.assertEqual(rc, 0, out)
            self.assertIn("WARNING: powershell absent", out)
    return [v for v in locals().values() if isinstance(v, type) and issubclass(v, unittest.TestCase)]
_adopt("task_2342", _section_task_2342())


# ---- cases moved unchanged from tests/test-task-236-task-cat-ssot-block.py ----
def _section_task_236():
    """task_236: the [cat] SSOT block exists and check_cat_ssot fails when a key goes missing."""
    import os, re, subprocess, tempfile, tomllib, unittest

    ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    TOML = os.path.join(ROOT, "usr/share/mios/mios.toml")
    DRIFT = os.path.join(ROOT, "automation/98-drift-checks.sh")


    def drift(toml_path):
        env = dict(os.environ, MIOS_CAT_TOML=toml_path, MIOS_DRIFT_ROOT=ROOT)
        return subprocess.run(["bash", DRIFT, "check_cat_ssot"], cwd=ROOT, env=env,
                              capture_output=True, text=True, timeout=120)


    class CatSsot(unittest.TestCase):
        def setUp(self):
            self.d = tomllib.load(open(TOML, "rb"))
            self.text = open(TOML).read()

        def test_block_values(self):
            c = self.d["cat"]
            for k in ("drivepath", "medicatver", "cache_path"):
                self.assertTrue(c[k])
            self.assertEqual(c["repo_partition"]["label"], "MiOS-Repo")
            self.assertEqual(c["data_partition"]["label"], "MiOS-Data")
            self.assertEqual(c["data_partition"]["min_disk_gb"], 512)
            self.assertEqual(c["models"], "ai.bake_models")

        def test_real_ssot_passes(self):
            r = drift(TOML)
            self.assertEqual(r.returncode, 0, r.stderr + r.stdout)

        def _mutated(self, old, new):
            self.assertIn(old, self.text)
            with tempfile.NamedTemporaryFile("w", suffix=".toml", delete=False) as f:
                f.write(self.text.replace(old, new, 1))
            self.addCleanup(os.unlink, f.name)
            return drift(f.name)

        def test_missing_key_fails(self):
            r = self._mutated('[cat]\n', '[catx]\n')
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("[cat]", r.stderr)

        def test_missing_subkey_fails(self):
            r = self._mutated('[cat.data_partition]\nlabel             = "MiOS-Data"\nmin_disk_gb       = 512',
                              '[cat.data_partition]\nlabel             = "MiOS-Data"')
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("min_disk_gb", r.stderr)

        def test_divergence_from_field_fails(self):
            r = self._mutated('medicatver        = "21.12"\ncache_path        = "M:\\\\MediCat',
                              'medicatver        = "99.9"\ncache_path        = "M:\\\\MediCat')
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("medicatver", r.stderr)
    return [v for v in locals().values() if isinstance(v, type) and issubclass(v, unittest.TestCase)]
_adopt("task_236", _section_task_236())


# ---- cases moved unchanged from tests/test-task-3533-bake-lint-no-drift.py ----
def _section_task_3533():
    """task_3533: the bake runs no drift gate and ends in a fatal-warnings lint with [build.lint] skips."""
    import os, re, subprocess, tempfile, shutil, unittest, tomllib

    ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


    def code_lines(text):
        return [l for l in text.splitlines() if not l.lstrip().startswith("#")]


    class T(unittest.TestCase):
        def cf(self):
            return open(os.path.join(ROOT, "Containerfile")).read()

        def test_no_drift_check_in_bake(self):
            self.assertNotRegex("\n".join(code_lines(self.cf())), r"drift-check")

        def test_fatal_warnings_lint(self):
            self.assertIn("bootc container lint --fatal-warnings", "\n".join(code_lines(self.cf())))

        def test_lint_skip_list_in_ssot(self):
            t = tomllib.load(open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb"))
            self.assertIsInstance(t["build"]["lint"]["skip"], list)

        def test_runner_image(self):
            y = open(os.path.join(ROOT, ".github/workflows/mios-ci.yml")).read()
            self.assertNotIn("ubuntu-24.04", y)
            self.assertIn("runs-on: ubuntu-26.04", y)

        def _gate(self, containerfile):
            d = tempfile.mkdtemp()
            try:
                open(os.path.join(d, "Containerfile"), "w").write(containerfile)
                script = os.path.join(ROOT, "automation/98-drift-checks.sh")
                src = open(script).read()
                self.assertIn("check_bake_containerfile", src)
                r = subprocess.run(["bash", "-c",
                    f'MIOS_DRIFT_CHECK_ROOT={d} source <(sed -n "/^_violation()/,/^}}/p;/^check_bake_containerfile()/,/^}}/p" {script}); '
                    f'ROOT={d}; V=0; _violation(){{ echo "VIOLATION $*"; }}; check_bake_containerfile'],
                    capture_output=True, text=True, executable="/bin/bash")
                return r.stdout + r.stderr
            finally:
                shutil.rmtree(d)

        def test_gate_leg_negative_and_positive(self):
            good = "RUN bootc container lint --fatal-warnings\n"
            self.assertNotIn("VIOLATION", self._gate(good))
            self.assertRegex(self._gate(good + "RUN miosd drift-check\n"), r"VIOLATION.*drift-check")
            self.assertRegex(self._gate("RUN bootc container lint\n"), r"VIOLATION.*fatal-warnings")
            self.assertNotIn("VIOLATION", self._gate("# miosd drift-check\n" + good))
    return [v for v in locals().values() if isinstance(v, type) and issubclass(v, unittest.TestCase)]
_adopt("task_3533", _section_task_3533())


# ---- cases moved unchanged from tests/test-task-3589-register-unchecked-projections-k3s.py ----
def _section_task_3589():
    # AI-hint: Task 3589 -- the k3s manifests and the wsl.conf reference copy are on the Law 8 projection
    # registry with a real, wired check each; the checks pass on the shipped tree and fail on a hand edit.
    # AI-related: usr/share/mios/mios.toml, automation/98-drift-checks.sh, tools/native/mios-gen/src/k3s.rs
    """Registry rows and checks for the k3s manifests and usr/lib/wsl.conf."""
    import re
    import shutil
    import subprocess
    import tempfile
    import tomllib
    import unittest
    from pathlib import Path

    ROOT = Path(__file__).resolve().parents[1]
    DRIFT = (ROOT / "automation/98-drift-checks.sh").read_text(encoding="utf-8")
    SURFACES = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))[
        "laws"]["projection_registry"]["surfaces"]
    ROWS = {
        "check_k3s_manifests": "tools/native/mios-gen/src/k3s.rs",
        "check_wsl_conf_reference": "tools/native/mios-gen/src/sync.rs",
    }


    def _gen():
        for c in (ROOT / "tools/native/target/release/mios-gen", Path("/usr/bin/mios-gen")):
            if c.is_file():
                return str(c)
        return shutil.which("mios-gen")


    def _scratch():
        d = Path(tempfile.mkdtemp(prefix="mios-3589-"))
        for rel in ("usr/share/mios/mios.toml", "etc/wsl.conf", "usr/lib/wsl.conf"):
            (d / rel).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy(ROOT / rel, d / rel)
        shutil.copytree(ROOT / "usr/share/mios/k3s-workloads", d / "usr/share/mios/k3s-workloads")
        return d


    def _run(*args):
        return subprocess.run([_gen(), *args], capture_output=True, text=True, timeout=120)


    class Registry(unittest.TestCase):
        def test_rows_registered_with_existing_generator_and_wired_check(self):
            for chk, gen in ROWS.items():
                rows = [s for s in SURFACES if s["check"] == chk]
                self.assertEqual(len(rows), 1, chk)
                self.assertEqual(rows[0]["generator"], gen)
                self.assertTrue((ROOT / gen).is_file())
                self.assertRegex(DRIFT, rf"(?m)^{chk}\s*\(\)")
                self.assertRegex(DRIFT, rf"(?m)^    {chk}$", "check is in the run list")

        def test_a_missing_check_function_would_be_caught(self):
            self.assertNotRegex(DRIFT, r"(?m)^check_no_such_k3s_check\s*\(\)")


    @unittest.skipUnless(_gen(), "mios-gen not built")
    class Checks(unittest.TestCase):
        def setUp(self):
            self.d = _scratch()
            self.addCleanup(shutil.rmtree, self.d, True)

        def test_clean_scratch_tree_passes(self):
            self.assertEqual(_run("k3s", "--root", str(self.d), "--check").returncode, 0)
            self.assertEqual(_run("sync", "--root", str(self.d), "--check-copies").returncode, 0)

        def test_hand_edited_manifest_fails_naming_k3s(self):
            files = [p for p in (self.d / "usr/share/mios/k3s-workloads").rglob("*.yaml")]
            if not files:
                self.fail("no rendered manifest is committed")
            files[0].write_text(files[0].read_text() + "# edit\n")
            r = _run("k3s", "--root", str(self.d), "--check")
            self.assertNotEqual(r.returncode, 0)
            self.assertRegex(r.stdout + r.stderr, r"k3s")

        def test_orphan_manifest_fails(self):
            g = self.d / "usr/share/mios/k3s-workloads"
            (g / "orphan.yaml").write_text("kind: Pod\n")
            self.assertNotEqual(_run("k3s", "--root", str(self.d), "--check").returncode, 0)

        def test_hand_edited_wsl_conf_copy_fails(self):
            p = self.d / "usr/lib/wsl.conf"
            p.write_text(p.read_text() + "# edit\n")
            r = _run("sync", "--root", str(self.d), "--check-copies")
            self.assertNotEqual(r.returncode, 0)
            self.assertRegex(r.stdout + r.stderr, r"wsl\.conf")
    return [v for v in locals().values() if isinstance(v, type) and issubclass(v, unittest.TestCase)]
_adopt("task_3589", _section_task_3589())


# ---- check_powershell_parse runs PSScriptAnalyzer behind [drift].powershell_analyzer ----
def _section_powershell_analyzer():
    """check_powershell_parse runs automation/lint-ps-analyzer.sh unless the SSOT switch is off;
exit 2 (tool absent) is a named skip, and a violation under MIOS_DRIFT_REQUIRE_TOOLS=1."""
    import os
    import shutil
    import subprocess
    import tempfile
    import tomllib
    import unittest
    from pathlib import Path

    REPO = Path(__file__).resolve().parent.parent
    GATE = REPO / "automation" / "98-drift-checks.sh"

    class PowershellAnalyzer(unittest.TestCase):
        def setUp(self):
            self.root = Path(tempfile.mkdtemp(prefix="mios-ps-analyzer-"))
            self.addCleanup(shutil.rmtree, self.root, True)
            auto = self.root / "automation"
            auto.mkdir()
            (auto / "lint-powershell.sh").write_text("exit 0\n")
            self.marker = self.root / "analyzer-ran"

        def run_gate(self, analyzer_rc, switch=None, require=False):
            (self.root / "automation" / "lint-ps-analyzer.sh").write_text(
                f"touch '{self.marker}'\nexit {analyzer_rc}\n")
            env = dict(os.environ, MIOS_DRIFT_CHECK_ROOT=str(self.root))
            for k in ("MIOS_DRIFT_REQUIRE_TOOLS", "MIOS_DRIFT_POWERSHELL_ANALYZER", "BOOTSTRAP_DIR"):
                env.pop(k, None)
            if switch is not None:
                env["MIOS_DRIFT_POWERSHELL_ANALYZER"] = switch
            if require:
                env["MIOS_DRIFT_REQUIRE_TOOLS"] = "1"
            p = subprocess.run(["bash", str(GATE), "check_powershell_parse"], env=env,
                               cwd=self.root, capture_output=True, text=True, timeout=300)
            return p.returncode, p.stdout + p.stderr

        def test_ssot_switch_defaults_on(self):
            t = tomllib.loads((REPO / "usr/share/mios/mios.toml").read_text())
            self.assertIs(t["drift"]["powershell_analyzer"], True)

        def test_clean_analyzer_passes(self):
            rc, out = self.run_gate(0)
            self.assertEqual(rc, 0, out)
            self.assertTrue(self.marker.exists(), out)
            self.assertIn("no Error-severity findings", out)

        def test_findings_fail(self):
            rc, out = self.run_gate(1)
            self.assertNotEqual(rc, 0, out)
            self.assertIn("PSScriptAnalyzer Error-severity check failed", out)

        def test_absent_tool_skips_by_name(self):
            rc, out = self.run_gate(2)
            self.assertEqual(rc, 0, out)
            self.assertIn("WARNING: PSScriptAnalyzer gate could not run", out)
            self.assertIn("skipped: check_powershell_parse: PSScriptAnalyzer", out)

        def test_absent_tool_fails_under_require_tools(self):
            rc, out = self.run_gate(2, require=True)
            self.assertNotEqual(rc, 0, out)
            self.assertIn("PSScriptAnalyzer Error-severity check failed (exit 2)", out)

        def test_switch_off_does_not_run_analyzer(self):
            rc, out = self.run_gate(1, switch="false")
            self.assertEqual(rc, 0, out)
            self.assertFalse(self.marker.exists(), out)
            self.assertIn("PSScriptAnalyzer gate disabled", out)

        def test_missing_adapter_fails(self):
            rc, out = self.run_gate(0)
            (self.root / "automation" / "lint-ps-analyzer.sh").unlink()
            env = dict(os.environ, MIOS_DRIFT_CHECK_ROOT=str(self.root))
            env.pop("MIOS_DRIFT_POWERSHELL_ANALYZER", None)
            p = subprocess.run(["bash", str(GATE), "check_powershell_parse"], env=env,
                               cwd=self.root, capture_output=True, text=True, timeout=300)
            self.assertNotEqual(p.returncode, 0, p.stdout + p.stderr)
            self.assertIn("lint-ps-analyzer.sh missing", p.stdout + p.stderr)
    return [v for v in locals().values() if isinstance(v, type) and issubclass(v, unittest.TestCase)]
_adopt("powershell_analyzer", _section_powershell_analyzer())


if __name__ == "__main__":
    unittest.main()
