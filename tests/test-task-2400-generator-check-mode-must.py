#!/usr/bin/env python3
# AI-hint: task 2400 -- --check of the verb-catalog and capability manifest generators must compare the exact bytes write mode produces.
# AI-related: usr/libexec/mios/mios-ai-manifest-gen, usr/libexec/mios/mios-ai-capabilities-gen, tools/test_generator_check_agrees_with_write.py
"""A formatting-only change to a generated manifest is drift: write mode would rewrite it."""
import json
import os
import subprocess
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
MIOSD = os.path.join(ROOT, "tools", "lib", "miosd.sh")
GENS = [
    ("mios-ai-manifest-gen", "MIOS_VERB_MANIFEST"),
    ("mios-ai-capabilities-gen", "MIOS_CAPS_OUT"),
]


def run(gen, outvar, out, *args):
    env = dict(os.environ, MIOS_TOML=os.path.join(ROOT, "usr/share/mios/mios.toml"),
               MIOS_AGENT_PIPE_DIR=os.path.join(ROOT, "usr/lib/mios/agent-pipe"))
    env[outvar] = out
    done = subprocess.run([MIOSD, gen, *args], env=env, capture_output=True, text=True)
    if done.returncode == 127:  # no build: the message names the build command
        raise unittest.SkipTest(done.stderr.strip())
    return done


class CheckComparesWrittenBytes(unittest.TestCase):
    def each(self):
        with tempfile.TemporaryDirectory() as d:
            for gen, var in GENS:
                out = os.path.join(d, gen + ".json")
                w = run(gen, var, out)
                self.assertEqual(w.returncode, 0, w.stderr)
                yield gen, var, out

    def test_fresh_write_passes_check(self):
        for gen, var, out in self.each():
            self.assertEqual(run(gen, var, out, "--check").returncode, 0, gen)

    def test_whitespace_only_drift_is_refused(self):
        for gen, var, out in self.each():
            with open(out, encoding="utf-8") as fh:
                doc = json.load(fh)
            with open(out, "w", encoding="utf-8") as fh:
                fh.write(json.dumps(doc))  # same data, not the writer's bytes
            self.assertNotEqual(run(gen, var, out, "--check").returncode, 0,
                                gen + " --check accepted a file write mode would rewrite")

    def test_trailing_garbage_drift_is_refused(self):
        for gen, var, out in self.each():
            with open(out, "a", encoding="utf-8") as fh:
                fh.write("\n\n")
            self.assertNotEqual(run(gen, var, out, "--check").returncode, 0, gen)

    def test_semantic_drift_is_refused(self):
        for gen, var, out in self.each():
            with open(out, encoding="utf-8") as fh:
                doc = json.load(fh)
            key = "data" if "data" in doc else next(k for k, v in doc.items() if isinstance(v, list))
            doc[key] = doc[key][1:]
            with open(out, "w", encoding="utf-8") as fh:
                json.dump(doc, fh, indent=2)
            self.assertNotEqual(run(gen, var, out, "--check").returncode, 0, gen)


if __name__ == "__main__":
    unittest.main(verbosity=2)
