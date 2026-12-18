#!/usr/bin/env python3
# AI-hint: Asserts mios.toml [ci.scheduled] declares fleet health, the manual-only live harness and the daily artifact-prompt check with runnable commands and no secret values.
# AI-related: usr/share/mios/mios.toml, .github/workflows/
"""task_1020: MiOS hosts every scheduled CI job in the SSOT."""
import re
import sys
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
REQUIRED = ("fleet-health", "live-harness", "artifact-prompt")
SECRET_VALUE = re.compile(r"(ghp_|github_pat_|-----BEGIN|password\s*=|token\s*=)", re.I)


def load(text=None):
    if text is None:
        text = (ROOT / "usr/share/mios/mios.toml").read_text()
    return tomllib.loads(text).get("ci", {}).get("scheduled", {})


def problems(jobs, root=ROOT):
    out = []
    for name in REQUIRED:
        job = jobs.get(name)
        if not isinstance(job, dict):
            out.append(f"{name}: not declared")
            continue
        cmd = job.get("command", "")
        if not cmd:
            out.append(f"{name}: no command")
        if SECRET_VALUE.search(cmd) or any(not re.fullmatch(r"[A-Z0-9_]+", str(x)) for x in job.get("secrets", [])):
            out.append(f"{name}: a secret value, not a secret name")
        if name == "live-harness" and "cron" in job:
            out.append("live-harness: must have no schedule")
        if name != "live-harness" and not re.fullmatch(r"(\S+ ){4}\S+", job.get("cron", "")):
            out.append(f"{name}: needs a five-field cron")
        if not isinstance(job.get("timeout_minutes"), int):
            out.append(f"{name}: no timeout_minutes")
        for tok in cmd.split():
            if "/" in tok and not tok.startswith("-") and not (root / tok).exists():
                out.append(f"{name}: command path {tok} missing")
    return out


class ScheduledCi(unittest.TestCase):
    def test_declared_and_clean(self):
        self.assertEqual(problems(load()), [])

    def test_live_harness_manual_only(self):
        jobs = load()
        self.assertNotIn("cron", jobs["live-harness"])
        self.assertTrue(all("cron" in jobs[n] for n in REQUIRED if n != "live-harness"))

    def test_negative_missing_job(self):
        jobs = load()
        del jobs["fleet-health"]
        self.assertIn("fleet-health: not declared", problems(jobs))

    def test_negative_scheduled_live_harness(self):
        jobs = load()
        jobs["live-harness"]["cron"] = "0 0 * * *"
        self.assertIn("live-harness: must have no schedule", problems(jobs))

    def test_negative_secret_value_and_bad_path(self):
        jobs = load()
        jobs["fleet-health"]["command"] = "bash tools/nope.sh token=abc"
        jobs["artifact-prompt"]["secrets"] = ["ghp_abc123x"]
        p = "\n".join(problems(jobs))
        self.assertIn("fleet-health: a secret value", p)
        self.assertIn("tools/nope.sh missing", p)
        self.assertIn("artifact-prompt: a secret value", p)


if __name__ == "__main__":
    sys.exit(0 if unittest.main(exit=False).result.wasSuccessful() else 1)
