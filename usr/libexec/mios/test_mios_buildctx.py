#!/usr/bin/env python3
# AI-hint: Tests for build-context materialization and artifact handoff between build phases.
"""
Workflow 4 Verification Test Suite: Build Context & Artifact Handoff
Tests all 6 task implementations:
1. Syntax typo fix in mios-build-driver:25 ($(date -Iseconds))
2. Staging /etc/mios and invoking materialize-build-ctx.py when MIOS_REPO=/
3. Variable evaluation order in 02-materialize-build-ctx.sh (export before log)
4. materialize-build-ctx.py exits non-zero and writes nothing without a database
5. tools/mios-overlay.sh binary protection in sed normalization
6. Justfile:preflight on-demand cargo build and bootstrap fallback
"""

import os
import socket
import tempfile
import subprocess
import unittest
import shutil

REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "../../.."))

def find_bash():
    for c in [
        r"C:\Program Files\Git\usr\bin\bash.exe",
        r"C:\Program Files\Git\bin\bash.exe",
        r"C:\Program Files\Git\bin\sh.exe",
    ]:
        if os.path.isfile(c):
            return c
    w = shutil.which("bash")
    if w and "system32" not in w.lower():
        return w
    return "bash"

class TestWorkflow4BuildContext(unittest.TestCase):

    def test_task1_build_driver_syntax_typo(self):
        """Task 1: Verify line 25 in mios-build-driver prints current timestamp."""
        driver_path = os.path.join(REPO_ROOT, "usr/libexec/mios/mios-build-driver")
        self.assertTrue(os.path.isfile(driver_path), f"File not found: {driver_path}")
        with open(driver_path, "r", encoding="utf-8") as f:
            lines = f.readlines()
        
        # Verify line 25 syntax
        self.assertGreaterEqual(len(lines), 25)
        line25 = lines[24] # 0-indexed
        self.assertIn("$(date -Iseconds)", line25)
        self.assertNotIn("starting at $\"", line25)

        # Run bash -n
        rel_driver = os.path.relpath(driver_path, REPO_ROOT).replace("\\", "/")
        res = subprocess.run([find_bash(), "-n", rel_driver], capture_output=True, text=True, cwd=REPO_ROOT)
        self.assertEqual(res.returncode, 0, f"bash -n failed on {rel_driver}: {res.stderr}")

    def test_task2_build_driver_context_materialization(self):
        """Task 2: Verify /etc/mios staging and materialize-build-ctx.py invocation when MIOS_REPO=/."""
        driver_path = os.path.join(REPO_ROOT, "usr/libexec/mios/mios-build-driver")
        with open(driver_path, "r", encoding="utf-8") as f:
            content = f.read()

        self.assertIn('if [ -d /etc/mios ]; then', content)
        self.assertIn('staging /etc/mios configuration into $BUILD_CTX', content)
        self.assertIn('materialize-build-ctx.py', content)
        self.assertIn('MIOS_BUILD_CTX="$BUILD_CTX" "$_mat_py"', content)

    def test_task3_materialize_build_ctx_script_order(self):
        """Task 3: Verify MIOS_BUILD_CTX is exported before mios_log in 02-materialize-build-ctx.sh."""
        script_path = os.path.join(REPO_ROOT, "automation/02-materialize-build-ctx.sh")
        self.assertTrue(os.path.isfile(script_path), f"File not found: {script_path}")
        
        with open(script_path, "r", encoding="utf-8") as f:
            content = f.read()

        export_pos = content.find('export MIOS_BUILD_CTX=')
        log_pos = content.find('materialize build-ctx into ${MIOS_BUILD_CTX}')

        self.assertNotEqual(export_pos, -1, "export MIOS_BUILD_CTX not found")
        self.assertNotEqual(log_pos, -1, "log referencing MIOS_BUILD_CTX not found")
        self.assertLess(export_pos, log_pos, "export MIOS_BUILD_CTX must appear before log usage")

        # Test bash -u execution without MIOS_BUILD_CTX
        rel_script = os.path.relpath(script_path, REPO_ROOT).replace("\\", "/")
        res = subprocess.run(
            [find_bash(), "-c", f'env -u MIOS_BUILD_CTX bash -u "{rel_script}"'],
            capture_output=True,
            text=True,
            cwd=REPO_ROOT
        )
        self.assertEqual(res.returncode, 0, f"bash -u failed: {res.stderr}")
        self.assertNotIn("unbound variable", res.stderr.lower())

    def test_task4_materialize_build_ctx_without_database(self):
        """Task 4: without a database materialize-build-ctx.py fails and says why, so its callers fall back."""
        # The files it writes, build_phases.json beside mios.toml included, are tested with the tool.
        with tempfile.TemporaryDirectory() as tmp, socket.socket() as closed:
            closed.bind(("127.0.0.2", 0))  # bound but not listening: every connection is refused
            ctx = os.path.join(tmp, "ctx")
            env = dict(os.environ, MIOS_BUILD_CTX=ctx, TOML_PATH=os.path.join(tmp, "mios.toml"),
                       MIOS_PGVECTOR_HOST="127.0.0.2", MIOS_PORTS_PGVECTOR=str(closed.getsockname()[1]))
            res = subprocess.run(
                [os.path.join(REPO_ROOT, "tools/lib/miosd.sh"), "materialize-build-ctx.py"],
                capture_output=True, text=True, env=env
            )
            if res.returncode == 127:  # no build: the message names the build command
                self.skipTest(res.stderr.strip())
            self.assertEqual(res.returncode, 1, res.stderr)
            self.assertIn("Database materialization failed", res.stderr)
            self.assertEqual(os.listdir(ctx), [])
            self.assertEqual(os.listdir(tmp), ["ctx"])

    def test_task5_overlay_binary_protection(self):
        """Task 5: tools/mios-overlay.sh restricts sed -i to text files."""
        overlay_path = os.path.join(REPO_ROOT, "tools/mios-overlay.sh")
        self.assertTrue(os.path.isfile(overlay_path), f"File not found: {overlay_path}")

        with open(overlay_path, "r", encoding="utf-8") as f:
            content = f.read()

        # Check line 65 contains file extension filter
        self.assertIn(r'\( -name "*.sh" -o -name "*.py" -o -name "*.env" \)', content)
        self.assertIn("sed -i 's/\\r$//'", content)

        # Check bash -n
        rel_overlay = os.path.relpath(overlay_path, REPO_ROOT).replace("\\", "/")
        res = subprocess.run([find_bash(), "-n", rel_overlay], capture_output=True, text=True, cwd=REPO_ROOT)
        self.assertEqual(res.returncode, 0, f"bash -n failed on {rel_overlay}: {res.stderr}")

        # Functional test: binary file containing \r bytes is not touched
        with tempfile.TemporaryDirectory() as tmpdir:
            posix_tmpdir = tmpdir.replace("\\", "/")
            bin_file = os.path.join(tmpdir, "my_binary")
            txt_file = os.path.join(tmpdir, "script.sh")
            binary_data = b"\x7fELF\x02\x01\x01\x00\r\x00\r\n\x00\xff"
            text_data = "echo hello\r\n"

            with open(bin_file, "wb") as f:
                f.write(binary_data)
            with open(txt_file, "w", newline="", encoding="utf-8") as f:
                f.write(text_data)

            # Run find command as written in mios-overlay.sh
            cmd = f'find "{posix_tmpdir}" -type f \\( -name "*.sh" -o -name "*.py" -o -name "*.env" \\) -exec sed -i \'s/\\r$//\' {{}} +'
            res = subprocess.run([find_bash(), "-c", cmd], capture_output=True, text=True)
            self.assertEqual(res.returncode, 0)

            # Check binary is intact byte-for-byte
            with open(bin_file, "rb") as f:
                self.assertEqual(f.read(), binary_data, "Binary file was modified or corrupted!")

            # Check text file has CRLF normalized to LF
            with open(txt_file, "rb") as f:
                self.assertEqual(f.read(), b"echo hello\n", "Text file line endings were not normalized!")

            # Negative control: running unconstrained sed without file filters DOES modify/corrupt binary
            bad_bin = os.path.join(tmpdir, "bad_binary")
            with open(bad_bin, "wb") as f:
                f.write(binary_data)
            unconstrained_cmd = f'find "{posix_tmpdir}" -name "bad_binary" -exec sed -i \'s/\\r$//\' {{}} +'
            res_bad = subprocess.run([find_bash(), "-c", unconstrained_cmd], capture_output=True, text=True)
            self.assertEqual(res_bad.returncode, 0)
            with open(bad_bin, "rb") as f:
                bad_content = f.read()
                self.assertNotEqual(bad_content, binary_data, "Negative control failed: unconstrained sed was expected to alter binary")

    def test_task6_justfile_preflight_on_demand_and_fallback(self):
        """Task 6: Justfile preflight builds mios-probe on demand via cargo and falls back in bootstrap."""
        justfile_path = os.path.join(REPO_ROOT, "Justfile")
        self.assertTrue(os.path.isfile(justfile_path), f"File not found: {justfile_path}")

        with open(justfile_path, "r", encoding="utf-8") as f:
            content = f.read()

        self.assertIn("preflight:", content)
        self.assertIn("attempting on-demand build via cargo", content)
        self.assertIn("cargo build --release -p mios-probe", content)
        self.assertIn("MIOS_BOOTSTRAP", content)
        self.assertIn("WARNING: mios-probe is not available; continuing in fallback mode", content)


if __name__ == "__main__":
    unittest.main()
