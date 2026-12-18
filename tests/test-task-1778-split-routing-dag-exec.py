#!/usr/bin/env python3
# AI-hint: task_1778 -- dag_exec / native_loop pure helpers live in dag_plan / native_loop_step, behaviour byte-identical to the pre-split golden.
import json
import os
import pathlib
import sys
import types
import unittest
from unittest import mock

ROOT = pathlib.Path(__file__).resolve().parents[1]
PIPE = ROOT / "usr" / "lib" / "mios" / "agent-pipe"
ROUTING = PIPE / "mios_pipe" / "routing"
sys.path.insert(0, str(PIPE))
os.environ["MIOS_VERITY_ANTIFAB_ENABLE"] = "true"


class _Stub(types.ModuleType):
    def __getattr__(self, n):
        if n.startswith("__"):
            raise AttributeError(n)
        return mock.MagicMock()


try:
    import fastapi  # noqa: F401
except ImportError:
    for _n in ("fastapi", "fastapi.responses", "fastapi.middleware", "fastapi.middleware.cors",
               "fastapi.staticfiles", "starlette", "starlette.requests", "starlette.responses"):
        sys.modules.setdefault(_n, _Stub(_n))

# Golden recorded from the unsplit base tree (commit a83363d4e).
GOLDEN = json.loads(r'''{"claims": [[], [{"claim": "a", "source": "s"}], [{"claim": "x", "source": "y"}], [{"claim": "Water boils", "source": "wiki"}, {"claim": "Plain line  thing", "source": "1, b"}], [{"claim": "this line has number 12345 and is long enough ok", "source": "web_search"}]], "ent": ["2024", "Alpha", "Beta", "Corp", "Ltd", "Paris", "The"], "fab": ["done ok"], "ground": [["## Alpha Corp\nAlpha Corp Beta Ltd Gamma Inc Delta", true]], "punt": [true, true, false, false], "strip": ["hi\n\n\nrest"]}''')

CLAIM_IN = ['', '[{"claim":"a","source":"s"},{"nope":1}]', '{"claims":[{"claim":"x","source":"y"}]}',
            'Claim: Water boils Source: wiki\nPlain line [1][b] thing',
            'this line has number 12345 and is long enough ok\nshort']


def _lines(p):
    return len(p.read_text(encoding="utf-8").splitlines())


class SplitTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        from mios_pipe.routing import dag_exec, dag_plan, native_loop, native_loop_step
        cls.D, cls.P, cls.N, cls.S = dag_exec, dag_plan, native_loop, native_loop_step

    def test_original_names_resolve_to_new_modules(self):
        self.assertIs(self.D.parse_research_claims, self.P.parse_research_claims)
        for n in ("_is_punt", "_strip_synth_evidence", "_entity_tokens", "_ground_sections",
                  "_guard_fabricated_execution", "_guard_entity_grounding", "_ANTIFAB_ENABLE"):
            self.assertIs(getattr(self.N, n), getattr(self.S, n), n)

    def test_dag_transcript_byte_identical(self):
        got = [self.D.parse_research_claims(x) for x in CLAIM_IN]
        self.assertEqual(json.dumps(got, sort_keys=True), json.dumps(GOLDEN["claims"], sort_keys=True))

    def test_native_loop_transcript_byte_identical(self):
        N = self.N
        got = {
            "punt": [N._is_punt(x) for x in ['', 'I cannot help', 'I cannot help but 2025 says [1] x', 'fine answer']],
            "strip": [N._strip_synth_evidence("hi\n🤝 tool output here\n\nrest")],
            "ent": sorted(N._entity_tokens("The Alpha Corp met Beta Ltd in Paris 2024")),
            "ground": [list(N._ground_sections(
                "## Alpha Corp\nAlpha Corp Beta Ltd Gamma Inc Delta\n\n## Z\nZed Yak Xan Wolf Vee Uma",
                "alpha corp beta ltd gamma inc delta", 3, 0.34))],
            "fab": [N._guard_fabricated_execution("done ok", surfaced_raw_evidence=False, m2=[], enable=True)],
        }
        for k, v in got.items():
            self.assertEqual(json.dumps(v), json.dumps(GOLDEN[k]), k)

    def test_negative_wrong_output_is_detected(self):
        self.assertNotEqual(self.D.parse_research_claims('[{"claim":"b"}]'), GOLDEN["claims"][1])
        self.assertNotEqual(self.N._is_punt("fine answer"), True)

    def test_size_register_matches_files(self):
        import re
        toml = (ROOT / "usr" / "share" / "mios" / "mios.toml").read_text(encoding="utf-8")
        for name in ("dag_exec", "native_loop"):
            m = re.search(r'path = "mios_pipe/routing/%s\.py",\s+lines =\s+(\d+)' % name, toml)
            self.assertIsNotNone(m, name)
            self.assertEqual(int(m.group(1)), _lines(ROUTING / (name + ".py")), name)
        self.assertLess(_lines(ROUTING / "native_loop_step.py"), 800)
        self.assertLess(_lines(ROUTING / "dag_plan.py"), 800)


if __name__ == "__main__":
    unittest.main()
