#!/usr/bin/env python3
# AI-hint: The pre-commit hook refuses a commit that drops a gate registration, naming the check, and refuses when it cannot run.
# AI-related: .githooks/pre-commit, tools/lib/native.sh, src/mios-rs/mios-gate/src/port/registrations.rs
"""Run: python3 tests/test-task-2346-stop-concurrent-writers-silently.py"""
import os
import shutil
import subprocess
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
HOOK = ".githooks/pre-commit"
GATE = "gate.sh"
NATIVE = "tools/lib/native.sh"
FILES = {
    GATE: "check_a() {\n    tools/check-a.sh\n}\nmain() {\n    _run_check check_a\n}\n",
    "neg.sh": "",
    "tools/check-a.sh": "",
    # The checker of this checkout, run on the scratch repository.
    NATIVE: '#!/bin/sh\nexec "%s/%s" "$@"\n' % (ROOT, NATIVE),
    "usr/share/mios/mios.toml": '[tests.registration]\ngate = "gate.sh"\nharness = "neg.sh"\n'
                                'tool_globs = ["tools/check-*.sh"]\nconsumers = ["*.sh"]\n',
}


def sh(cwd, *cmd, env=None):
    e = dict(os.environ, GIT_CONFIG_GLOBAL="/dev/null", GIT_CONFIG_SYSTEM="/dev/null",
             MIOS_DRIFT_ROOT=ROOT)
    e.pop("MIOS_ALLOW_UNREGISTER", None)
    e.update(env or {})
    return subprocess.run(cmd, cwd=cwd, capture_output=True, text=True, env=e)


class PreCommit(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp(prefix="mios-pre-commit-")
        self.addCleanup(shutil.rmtree, self.d, True)
        for rel, text in FILES.items():
            path = os.path.join(self.d, rel)
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w") as fh:
                fh.write(text)
        os.chmod(os.path.join(self.d, NATIVE), 0o755)
        os.mkdir(os.path.join(self.d, ".githooks"))
        shutil.copy2(os.path.join(ROOT, HOOK), os.path.join(self.d, HOOK))
        sh(self.d, "git", "init", "-q")
        sh(self.d, "git", "add", "-A")
        r = self.commit("base")
        self.assertEqual(r.returncode, 0, r.stderr)
        sh(self.d, "git", "config", "core.hooksPath", ".githooks")

    def commit(self, *args, **env):
        return sh(self.d, "git", "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", *args, env=env)

    def drop_dispatch(self):
        with open(os.path.join(self.d, GATE), "w") as fh:
            fh.write(FILES[GATE].replace("    _run_check check_a\n", ""))

    def test_a_commit_that_keeps_every_registration_passes(self):
        with open(os.path.join(self.d, "note"), "w") as fh:
            fh.write("x")
        sh(self.d, "git", "add", "note")
        r = self.commit("clean")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_a_dropped_dispatch_is_refused_by_name_unless_it_is_allowed(self):
        self.drop_dispatch()
        # Naming the file commits it through a temporary index, which the hook must read.
        r = self.commit("drop", GATE)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("check_a was dispatched at HEAD", r.stdout + r.stderr)
        r = self.commit("drop", GATE, MIOS_ALLOW_UNREGISTER="check_a")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_the_hook_refuses_when_the_checker_is_gone(self):
        os.remove(os.path.join(self.d, NATIVE))
        r = self.commit("unchecked", "--allow-empty")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn(NATIVE, r.stderr)


if __name__ == "__main__":
    unittest.main()
