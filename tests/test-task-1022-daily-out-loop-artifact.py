#!/usr/bin/env python3
"""task_1022: ingest validator controls (both ways) and the SSOT hook."""
import hashlib, json, subprocess, sys, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOOL = ROOT / "tools" / "mios-artifact-ingest.py"
SFT = {"messages": [{"role": "user", "content": "q"}, {"role": "assistant", "content": "a"}]}
DPO = {"input": {"messages": [{"role": "user", "content": "q"}]},
       "preferred_output": [{"role": "assistant", "content": "good"}],
       "non_preferred_output": [{"role": "assistant", "content": "bad"}]}


def bundle(d, sft=SFT, dpo=DPO, tamper=False):
    d = Path(d)
    files = {"sft.jsonl": json.dumps(sft) + "\n", "dpo.jsonl": json.dumps(dpo) + "\n"}
    ents = []
    for n, t in files.items():
        (d / n).write_text(t)
        ents.append({"name": n, "media_type": "application/jsonl", "bytes": len(t.encode()),
                     "sha256": hashlib.sha256(t.encode()).hexdigest()})
    if tamper:
        ents[0]["sha256"] = "0" * 64
    (d / "manifest.json").write_text(json.dumps({"files": ents}))
    return d


def run(d):
    p = subprocess.run([sys.executable, str(TOOL), str(d)], capture_output=True, text=True)
    return p.returncode, p.stdout


class Ingest(unittest.TestCase):
    def check(self, **kw):
        with tempfile.TemporaryDirectory() as t:
            return run(bundle(t, **kw))

    def test_valid_is_accepted(self):
        rc, out = self.check()
        self.assertEqual(rc, 0, out)
        self.assertIn("VERDICT: ACCEPTED", out)

    def test_old_dpo_keys_rejected(self):
        rc, out = self.check(dpo={"prompt": "q", "chosen": "a", "rejected": "b"})
        self.assertEqual(rc, 1)
        self.assertNotIn("ACCEPTED", out)

    def test_identical_outputs_rejected(self):
        d = dict(DPO, non_preferred_output=DPO["preferred_output"])
        self.assertEqual(self.check(dpo=d)[0], 1)

    def test_bad_sft_rejected(self):
        self.assertEqual(self.check(sft={"messages": [{"role": "user", "content": "q"}]})[0], 1)

    def test_manifest_hash_mismatch_rejected(self):
        self.assertEqual(self.check(tamper=True)[0], 1)

    def test_missing_bundle_rejected(self):
        self.assertEqual(run(ROOT / "nonexistent-bundle")[0], 1)

    def test_ssot_names_validator(self):
        toml = (ROOT / "usr/share/mios/mios.toml").read_text()
        self.assertIn('ingest_validator    = "tools/mios-artifact-ingest.py"', toml)


if __name__ == "__main__":
    unittest.main()
