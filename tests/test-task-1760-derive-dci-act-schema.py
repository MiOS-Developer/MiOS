#!/usr/bin/env python3
# AI-hint: task 1760 -- the DCI act wire schema is derived from a pydantic model and stays byte-identical to the pinned golden.
"""Run as `python3 tests/test-task-1760-derive-dci-act-schema.py`."""
import json
import shutil
import subprocess
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PIPE = ROOT / "usr/lib/mios/agent-pipe"
DCI = PIPE / "mios_pipe/routing/dci.py"
sys.path.insert(0, str(PIPE))

import mios_pipe.routing.dci as dci  # noqa: E402

GOLDEN = (
    '{"type": "object", "properties": {"act": {"type": "string", "enum": ["ask", "bridge", "challenge", '
    '"clarify", "extend", "frame", "ground", "propose", "recall", "recommend", "reframe", "spawn", '
    '"synthesize", "update"], "description": "Which of the 14 DCI epistemic acts you are emitting."}, '
    '"content": {"type": "string", "description": "Free-form payload, 1-3 sentences. Mirror the chat '
    'language."}, "confidence": {"type": "number", "minimum": 0.0, "maximum": 1.0, "description": "0.0 = '
    'highly uncertain; 1.0 = certain."}, "targets": {"type": "array", "items": {"type": "string"}, '
    '"description": "Optional list of prior act-ids this act addresses (Phase B.2 tension tracking)."}}, '
    '"required": ["act", "content", "confidence"]}'
)


class DciActSchemaDerived(unittest.TestCase):
    def test_schema_byte_identical_to_golden(self):
        self.assertEqual(json.dumps(dci._DCI_ACT_SCHEMA), GOLDEN)

    def test_schema_is_derived_from_model(self):
        self.assertTrue(hasattr(dci, "_DciActModel"))
        self.assertEqual(dci._derive_act_schema(dci._DciActModel), dci._DCI_ACT_SCHEMA)

    def test_model_validates_acts(self):
        ok = dci._DciActModel(act="frame", content="x", confidence=0.5)
        self.assertEqual(ok.targets, [])
        with self.assertRaises(Exception):
            dci._DciActModel(act="frame", content="x", confidence=1.5)
        with self.assertRaises(Exception):
            dci._DciActModel(act="frame", content="x")

    def test_new_model_field_reaches_schema(self):
        # negative: a field added to a model shows up in the derived schema,
        # so it cannot be left out of what the model is told.
        class Extra(dci._DciActModel):
            note: str = ""
        derived = dci._derive_act_schema(Extra)
        self.assertIn("note", derived["properties"])
        self.assertNotEqual(json.dumps(derived), GOLDEN)

    def test_enum_tracks_act_vocabulary(self):
        self.assertEqual(dci._DCI_ACT_SCHEMA["properties"]["act"]["enum"], sorted(dci._DCI_ACTS))
        self.assertEqual(len(dci._DCI_ACTS), 14)

    def test_configure_seam_kept(self):
        dci.configure(db_post=None)
        self.assertTrue(callable(dci.configure))

    def test_server_free_boundary(self):
        import re
        imports = re.findall(r"^\s*(?:from|import)\s+(\S+)", DCI.read_text(), re.M)
        self.assertNotIn("server", imports)

    @unittest.skipUnless(shutil.which("mypy") or subprocess.run(
        [sys.executable, "-m", "mypy", "--version"], capture_output=True).returncode == 0, "mypy missing")
    def test_mypy_strict_clean(self):
        r = subprocess.run([sys.executable, "-m", "mypy", "--strict", "--follow-imports=silent", str(DCI)],
                           capture_output=True, text=True, cwd=PIPE)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)


if __name__ == "__main__":
    unittest.main()
