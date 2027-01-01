#!/usr/bin/env python3
# AI-hint: Two-sided unit tests for Task #3465 image-equivalence wiring across automation/88-finalize.sh, automation/99-postcheck.sh, and tests/bake-smoke.sh with stubbed mios-gate and podman.
# AI-doc: usr/share/doc/mios/manual/tests.md
# AI-related: automation/88-finalize.sh, automation/99-postcheck.sh, tests/bake-smoke.sh
"""Two-sided wiring tests for mios-gate image-equivalence in postcheck and bake-smoke (task_3465)."""

from __future__ import annotations

import json
import os
import re
import shutil
import stat
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FINALIZE = ROOT / "automation" / "88-finalize.sh"
POSTCHECK = ROOT / "automation" / "99-postcheck.sh"
BAKE_SMOKE = ROOT / "tests" / "bake-smoke.sh"


def _write_exe(path: Path, body: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(body, encoding="utf-8")
    path.chmod(stat.S_IRWXU | stat.S_IRGRP | stat.S_IXGRP | stat.S_IROTH | stat.S_IXOTH)


class TestImageEquivalenceWiring(unittest.TestCase):
    def test_scripts_syntax_and_shellcheck(self) -> None:
        for script in (FINALIZE, POSTCHECK, BAKE_SMOKE):
            self.assertTrue(script.is_file(), f"missing {script}")
            r_bash = subprocess.run(["bash", "-n", str(script)], capture_output=True, text=True)
            self.assertEqual(r_bash.returncode, 0, f"{script}: {r_bash.stderr}")
            if shutil.which("shellcheck"):
                r_sc = subprocess.run(
                    ["shellcheck", "-S", "warning", str(script)],
                    capture_output=True,
                    text=True,
                )
                self.assertEqual(r_sc.returncode, 0, f"{script}: {r_sc.stdout}\n{r_sc.stderr}")

    def test_postcheck_calls_gate_after_its_definition_guard(self) -> None:
        text = POSTCHECK.read_text(encoding="utf-8")
        guard = text.index('[[ "${BASH_SOURCE[0]}" == "$0" ]] || return 0')
        self.assertLess(text.index("mios_postcheck_image_equivalence() {"), guard)
        calls = [m.start() for m in re.finditer(r"^mios_postcheck_image_equivalence /$", text, re.M)]
        self.assertEqual(len(calls), 1, "the main body must call the gate exactly once on /")
        self.assertGreater(calls[0], guard)
        # Planted negative: the same scan rejects a body whose call was commented out.
        planted = text.replace("\nmios_postcheck_image_equivalence /\n", "\n# mios_postcheck_image_equivalence /\n")
        self.assertEqual(re.findall(r"^mios_postcheck_image_equivalence /$", planted, re.M), [])

    def _record_profile(self, osr: Path, profile: str) -> subprocess.CompletedProcess[str]:
        cmd = f'source "{FINALIZE}"\nmios_finalize_record_profile "{osr}" "{profile}"\n'
        return subprocess.run(["bash", "-c", cmd], capture_output=True, text=True, timeout=120,
                              env={"PATH": os.environ.get("PATH", "/usr/bin:/bin"),
                                   "HOME": os.environ.get("HOME", "/tmp")})

    def test_finalize_records_profile_in_os_release(self) -> None:
        text = FINALIZE.read_text(encoding="utf-8")
        self.assertIn("MIOS_PROFILES_DEFAULT=${_resolved_profile}", text)
        self.assertIn('mios_finalize_record_profile "$OSR" "$_resolved_profile"', text)
        # miosd finalize-osrelease takes no --profile; the record is ours alone.
        self.assertNotIn("--profile", text)
        with tempfile.TemporaryDirectory(prefix="mios-finalize-rec-") as td:
            osr = Path(td) / "os-release"
            osr.write_text('ID=mios\nVERSION="1"\n', encoding="utf-8")
            # Positive: appended when absent, replaced (never duplicated) when present.
            r = self._record_profile(osr, "core")
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            self.assertTrue(osr.read_text().endswith("MIOS_PROFILES_DEFAULT=core\n"))
            r = self._record_profile(osr, "dev")
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            lines = osr.read_text().splitlines()
            self.assertEqual([l for l in lines if l.startswith("MIOS_PROFILES_DEFAULT=")],
                             ["MIOS_PROFILES_DEFAULT=dev"])
            self.assertIn('VERSION="1"', lines)
            # Negative: a name that would corrupt the file is refused, file untouched.
            before = osr.read_text()
            r = self._record_profile(osr, "dev|x")
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("invalid profile name", r.stdout + r.stderr)
            self.assertEqual(osr.read_text(), before)
            # Negative: a missing os-release fails loudly instead of skipping.
            r = self._record_profile(Path(td) / "absent", "core")
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("is missing", r.stdout + r.stderr)

    def _run_postcheck_fn(
        self,
        fixture_root: Path,
        *,
        gate_bin: str | None = None,
        extra_env: dict[str, str] | None = None,
    ) -> subprocess.CompletedProcess[str]:
        env = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "HOME": os.environ.get("HOME", "/tmp"),
        }
        if gate_bin is not None:
            env["POSTCHECK_GATE_BIN"] = gate_bin
        if extra_env:
            env.update(extra_env)
        cmd = (
            f'source "{POSTCHECK}"\n'
            f'mios_postcheck_image_equivalence "{fixture_root}"\n'
        )
        return subprocess.run(
            ["bash", "-c", cmd],
            env=env,
            capture_output=True,
            text=True,
            timeout=120,
        )

    def test_postcheck_image_equivalence_positive_and_negative_controls(self) -> None:
        with tempfile.TemporaryDirectory(prefix="mios-postcheck-eq-") as td:
            base = Path(td)
            fx = base / "root"
            (fx / "usr" / "lib" / "mios").mkdir(parents=True)
            (fx / "usr" / "lib" / "mios" / "version").write_text(
                "MIOS_VERSION=0.3.1\nMIOS_PROFILES_DEFAULT=core\n",
                encoding="utf-8",
            )
            log_file = base / "gate.log"
            stub_gate = base / "bin" / "mios-gate"
            _write_exe(
                stub_gate,
                f'#!/usr/bin/env bash\n'
                f'printf "%s\\n" "$*" >> "{log_file}"\n'
                f'if [ "${{FAKE_RC:-0}}" -ne 0 ]; then\n'
                f'    echo "[image-equivalence] profile mismatch" >&2\n'
                f'    exit "${{FAKE_RC}}"\n'
                f'fi\n'
                f'echo "[image-equivalence] clean"\n'
                f'exit 0\n',
            )

            # 1. Positive clean pass reading MIOS_PROFILES_DEFAULT from version
            r_ok = self._run_postcheck_fn(fx, gate_bin=str(stub_gate))
            self.assertEqual(r_ok.returncode, 0, r_ok.stdout + r_ok.stderr)
            invocations = log_file.read_text(encoding="utf-8").splitlines()
            self.assertEqual(len(invocations), 1)
            self.assertIn("image-equivalence", invocations[0])
            self.assertIn(f"--root {fx}", invocations[0])
            self.assertIn("--profile core", invocations[0])
            self.assertIn("--allow-tree-only", invocations[0])

            # 2. Positive fallback reading MIOS_PROFILES_DEFAULT from os-release
            (fx / "usr" / "lib" / "mios" / "version").unlink()
            (fx / "usr" / "lib" / "os-release").write_text(
                'ID=mios\nMIOS_PROFILES_DEFAULT="dev"\n',
                encoding="utf-8",
            )
            r_osr = self._run_postcheck_fn(fx, gate_bin=str(stub_gate))
            self.assertEqual(r_osr.returncode, 0, r_osr.stdout + r_osr.stderr)
            invocations = log_file.read_text(encoding="utf-8").splitlines()
            self.assertIn("--profile dev", invocations[-1])

            # 3. Negative: profile mismatch / gate failure exits non-zero loudly
            r_fail = self._run_postcheck_fn(
                fx,
                gate_bin=str(stub_gate),
                extra_env={"FAKE_RC": "1"},
            )
            self.assertNotEqual(r_fail.returncode, 0)
            self.assertIn("Image equivalence gate failed", r_fail.stdout + r_fail.stderr)

            # 4. Negative: missing mios-gate binary dies loudly
            r_missing = self._run_postcheck_fn(fx, gate_bin=str(base / "absent-mios-gate"))
            self.assertNotEqual(r_missing.returncode, 0)
            self.assertIn("mios-gate binary is missing", r_missing.stdout + r_missing.stderr)

            # 5. Negative: missing recorded profile dies loudly, even with a
            #    profile in the environment (no env fallback for the record)
            (fx / "usr" / "lib" / "os-release").unlink()
            r_noprof = self._run_postcheck_fn(
                fx, gate_bin=str(stub_gate),
                extra_env={"BUILD_PROFILE": "core", "MIOS_PROFILES_DEFAULT": "full"},
            )
            self.assertNotEqual(r_noprof.returncode, 0)
            self.assertIn("MIOS_PROFILES_DEFAULT is not recorded", r_noprof.stdout + r_noprof.stderr)

    def _run_bake_smoke(
        self,
        args: list[str],
        *,
        inspect_env: str = "PATH=/usr/bin",
        recorded_profile: str = "core",
        gate_json: str = '{"check":"image-equivalence","status":"clean","summary":"ok","findings":[]}',
        gate_rc: int = 0,
        missing_gate: bool = False,
        host_gate: bool = True,
        image_gate: str = "",
        runtime_rc: int = 0,
    ) -> tuple[subprocess.CompletedProcess[str], str]:
        with tempfile.TemporaryDirectory(prefix="mios-bake-smoke-test-") as td:
            base = Path(td)
            bindir = base / "bin"
            log_file = base / "podman.log"
            stub_gate = base / "host-mios-gate"
            if not missing_gate:
                _write_exe(stub_gate, "#!/usr/bin/env bash\nexit 0\n")

            _write_exe(
                bindir / "sudo",
                '#!/usr/bin/env bash\nexec "$@"\n',
            )
            _write_exe(
                bindir / "podman",
                f'#!/usr/bin/env bash\n'
                f'printf "%s\\n" "$*" >> "{log_file}"\n'
                f'if [ "$1" = "image" ] && [ "$2" = "inspect" ]; then\n'
                f'    printf "%s\\n" "$FAKE_INSPECT_ENV"\n'
                f'    exit 0\n'
                f'fi\n'
                f'case "$*" in\n'
                f'    *"mios-gate image-equivalence"*)\n'
                f'        printf "%s\\n" "$FAKE_GATE_JSON"\n'
                f'        exit "${{FAKE_GATE_RC:-0}}"\n'
                f'        ;;\n'
                f'    *"mios-gate-probe"*)\n'
                f'        [ -n "$FAKE_IMAGE_GATE" ] || exit 1\n'
                f'        printf "%s\\n" "$FAKE_IMAGE_GATE"\n'
                f'        exit 0\n'
                f'        ;;\n'
                f'    *"SMOKE_RUN_PASS"*)\n'
                f'        if [ "${{FAKE_RUNTIME_RC:-0}}" -ne 0 ]; then echo "PY_COMPILE FAIL: /x.py"; exit "$FAKE_RUNTIME_RC"; fi\n'
                f'        echo SMOKE_RUN_PASS\n'
                f'        exit 0\n'
                f'        ;;\n'
                f'    *"MIOS_PROFILES_DEFAULT"*)\n'
                f'        if [ -n "$FAKE_RECORDED_PROFILE" ]; then\n'
                f'            printf "%s\\n" "$FAKE_RECORDED_PROFILE"\n'
                f'            exit 0\n'
                f'        fi\n'
                f'        exit 1\n'
                f'        ;;\n'
                f'esac\n'
                f'exit 0\n',
            )
            env = {
                "PATH": f"{bindir}:{os.environ.get('PATH', '/usr/bin:/bin')}",
                "HOME": os.environ.get("HOME", "/tmp"),
                "FAKE_IMAGE_GATE": image_gate,
                "FAKE_RUNTIME_RC": str(runtime_rc),
                "FAKE_INSPECT_ENV": inspect_env,
                "FAKE_RECORDED_PROFILE": recorded_profile,
                "FAKE_GATE_JSON": gate_json,
                "FAKE_GATE_RC": str(gate_rc),
            }
            if host_gate:
                env["BAKE_SMOKE_GATE_BIN"] = str(stub_gate)
            else:
                # No host build anywhere: only the image's own gate can answer.
                env["BAKE_SMOKE_GATE_SEARCH"] = str(base / "no-such-build" / "mios-gate")
            res = subprocess.run(
                ["bash", str(BAKE_SMOKE), *args],
                env=env,
                capture_output=True,
                text=True,
                timeout=120,
            )
            podman_log = log_file.read_text(encoding="utf-8") if log_file.exists() else ""
            return res, podman_log

    def test_bake_smoke_positive_explicit_and_recorded_profiles(self) -> None:
        # 1. Explicit profile arg + bind-mounted gate & SSOT read-only + clean JSON
        r, log = self._run_bake_smoke(["localhost/mios:test", "dev"])
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("PASS: image-equivalence clean for profile dev", r.stdout)
        self.assertIn(":/run/mios-gate:ro", log)
        self.assertIn(":/run/mios.toml:ro", log)
        self.assertIn("--profile dev", log)
        self.assertIn("--format json", log)

        # 2. Omitted profile arg reads recorded MIOS_PROFILES_DEFAULT from image
        r2, log2 = self._run_bake_smoke(["localhost/mios:test"], recorded_profile="core")
        self.assertEqual(r2.returncode, 0, r2.stdout + r2.stderr)
        self.assertIn("PASS: image-equivalence clean for profile core", r2.stdout)
        self.assertIn("--profile core", log2)
        self.assertIn("SMOKE_RUN_PASS", log2, "runtime probes must run")

        # 3. No host gate (the CI bake runner): the image's own gate asserts it
        r3, log3 = self._run_bake_smoke(["img", "core"], host_gate=False, image_gate="/usr/bin/mios-gate")
        self.assertEqual(r3.returncode, 0, r3.stdout + r3.stderr)
        self.assertIn("img /usr/bin/mios-gate image-equivalence", log3)
        self.assertNotIn("/run/mios-gate", log3)

        # 4. An image kind resolves to the profile that serves it (task_3547)
        r4, log4 = self._run_bake_smoke(["img", "cloud"])
        self.assertEqual(r4.returncode, 0, r4.stdout + r4.stderr)
        self.assertIn("--profile core", log4)

    def test_bake_smoke_negative_controls(self) -> None:
        # 1. Profile mismatch / violations exits with gate's rc=1
        bad_json = json.dumps({
            "check": "image-equivalence",
            "status": "violations",
            "summary": "profile mismatch",
            "findings": ["missing binary"],
        })
        r1, _ = self._run_bake_smoke(["img", "core"], gate_json=bad_json, gate_rc=1)
        self.assertEqual(r1.returncode, 1, r1.stdout + r1.stderr)

        # 2. Undeclared profile / could_not_run exits with gate's rc=2
        err_json = json.dumps({
            "check": "image-equivalence",
            "status": "could_not_run",
            "summary": "profile 'zz' is not declared",
            "findings": [],
        })
        r2, _ = self._run_bake_smoke(["img", "zz"], gate_json=err_json, gate_rc=2)
        self.assertEqual(r2.returncode, 2, r2.stdout + r2.stderr)

        # 3. Non-clean JSON with exit 0 is refused (must require status == clean)
        r3, _ = self._run_bake_smoke(["img", "core"], gate_json=bad_json, gate_rc=0)
        self.assertEqual(r3.returncode, 2, r3.stdout + r3.stderr)
        self.assertIn("expected 'clean'", r3.stderr)

        # 4. Malformed non-JSON output with exit 0 is refused
        r4, _ = self._run_bake_smoke(["img", "core"], gate_json="not-json", gate_rc=0)
        self.assertEqual(r4.returncode, 2, r4.stdout + r4.stderr)

        # 5. SOURCE_DATE_EPOCH in runtime image env fails immediately
        r5, _ = self._run_bake_smoke(["img", "core"], inspect_env="SOURCE_DATE_EPOCH=1700000000")
        self.assertEqual(r5.returncode, 1, r5.stdout + r5.stderr)
        self.assertIn("SOURCE_DATE_EPOCH", r5.stderr)

        # 6. Missing host mios-gate binary fails loudly with exit 2
        r6, _ = self._run_bake_smoke(["img", "core"], missing_gate=True)
        self.assertEqual(r6.returncode, 2, r6.stdout + r6.stderr)
        self.assertIn("mios-gate binary not found", r6.stderr)

        # 6b. No host gate and none in the image fails loudly with exit 2
        r6b, _ = self._run_bake_smoke(["img", "core"], host_gate=False, image_gate="")
        self.assertEqual(r6b.returncode, 2, r6b.stdout + r6b.stderr)
        self.assertIn("mios-gate binary not found", r6b.stderr)

        # 6c. A clean gate with a failing runtime probe still fails
        r6c, _ = self._run_bake_smoke(["img", "core"], runtime_rc=1)
        self.assertEqual(r6c.returncode, 1, r6c.stdout + r6c.stderr)
        self.assertIn("runtime probes", r6c.stderr)

        # 7. Missing recorded profile when profile arg omitted fails with exit 2
        r7, _ = self._run_bake_smoke(["img"], recorded_profile="")
        self.assertEqual(r7.returncode, 2, r7.stdout + r7.stderr)
        self.assertIn("MIOS_PROFILES_DEFAULT not recorded", r7.stderr)


if __name__ == "__main__":
    unittest.main()
