#!/usr/bin/env python3
# AI-hint: Heavy-lane AWQ payload is opt-in; the bake gate states the decision and never downloads unless engine+model are set.
# AI-related: automation/73-model-prep.sh, usr/share/mios/mios.toml [ai.sglang], ADR-0016 D7
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def run(engine, model):
    with tempfile.TemporaryDirectory() as d:
        root = Path(d)
        (root / "automation/lib").mkdir(parents=True)
        (root / "automation/lib/common.sh").write_text(
            'mios_log(){ echo "$*"; }; mios_ok(){ echo "$*"; }; mios_skip(){ echo "$*"; }; '
            'mios_warn(){ echo "$*"; }; mios_err(){ echo "$*"; }\n')
        src = (ROOT / "automation/73-model-prep.sh").read_text()
        for p in ("/usr/share/mios", "/var/lib/mios", "/usr/lib/mios"):
            src = src.replace(p, str(root / p.lstrip("/")))
        (root / "automation/73-model-prep.sh").write_text(src)
        (root / "usr/share/mios").mkdir(parents=True)
        (root / "models").mkdir()
        (root / "models/a.gguf").write_bytes(b"x")
        b = root / "bin"
        b.mkdir()
        log = root / "py.log"
        for n in ("python3", "curl"):
            (b / n).write_text(f"#!/bin/bash\necho {n} >> {log}\nexit 0\n")
            (b / n).chmod(0o755)
        env = {**os.environ, "PATH": f"{b}:{os.environ['PATH']}", "MIOS_LLAMACPP_BAKE_MODELS": "a.gguf=o/r:a",
               "MIOS_LLAMACPP_MODELS_DIR": str(root / "models"),
               "MIOS_SGLANG_BAKE_MODEL": model}
        env.pop("MIOS_AI_HEAVY_ENGINE", None)
        if engine:
            env["MIOS_AI_HEAVY_ENGINE"] = engine
        r = subprocess.run(["bash", str(root / "automation/73-model-prep.sh")],
                           capture_output=True, text=True, env=env)
        calls = log.read_text() if log.exists() else ""
        return r.stdout + r.stderr, calls


class TestHeavyPayloadOptIn(unittest.TestCase):
    M = "stelterlab/Qwen3-30B-A3B-Instruct-2507-AWQ"

    def test_default_is_opt_in_and_says_so(self):
        for engine in ("", "auto", "llamacpp"):
            out, calls = run(engine, self.M)
            self.assertIn("opt-in", out)
            self.assertIn("egress", out)
            self.assertNotIn("Baked " + self.M, out)

    def test_engine_without_model_not_baked(self):
        out, _ = run("vllm", "")
        self.assertIn("opt-in", out)

    def test_opt_in_runs_the_download(self):
        out, calls = run("vllm", self.M)
        self.assertNotIn("opt-in", out)
        self.assertIn("python3", calls)

    def test_ssot_and_adr_record_decision(self):
        toml = (ROOT / "usr/share/mios/mios.toml").read_text()
        self.assertIn("OPT-IN payload", toml)
        adr = (ROOT / "usr/share/doc/mios/adr/0016-blade-node-topology.md").read_text()
        self.assertIn("option (a), opt-in", adr)


if __name__ == "__main__":
    unittest.main()
