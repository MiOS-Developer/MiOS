#!/usr/bin/env python3
# AI-hint: Characterization golden for agent-pipe verb dispatch: verb+args -> exact argv, adversarial args stay inert, zero eval on the path.
# AI-related: usr/share/mios/mios.toml [tests.dispatch_golden], usr/lib/mios/agent-pipe/mios_pipe/routing/dispatch_cmd.py
"""task_2172: the golden lives in mios.toml [[tests.dispatch_golden.case]]."""
import io, contextlib, pathlib, re, shlex, sys, tomllib, unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
AP = ROOT / "usr/lib/mios/agent-pipe"
sys.path.insert(0, str(AP))
TOML = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
GOLD = TOML.get("tests", {}).get("dispatch_golden", {})
CASES = GOLD.get("case", [])
EVAL_RE = re.compile(r"(?<![\w.])(eval|exec)\s*\(|\bos\.system\b|\bshell\s*=\s*True")


def build(verb, args):
    with contextlib.redirect_stderr(io.StringIO()), contextlib.redirect_stdout(io.StringIO()):
        from mios_pipe.routing import dispatch_cmd as dc
        dc.configure(verb_catalog=TOML["verbs"])
        return dc._build_dispatch_cmd(verb, dict(args))


def tokens(cmd):
    return shlex.split(cmd)


def check_case(c, cmd):
    """Return an error string, or None when `cmd` satisfies the golden case."""
    if c.get("reject"):
        return None if cmd is None else f"{c['verb']}: expected reject, got {cmd!r}"
    if cmd is None:
        return f"{c['verb']}: expected {c['argv']}, got reject"
    if tokens(cmd) != c["argv"]:
        return f"{c['verb']}: {tokens(cmd)} != {c['argv']}"
    return None


class Golden(unittest.TestCase):
    def test_golden_present(self):
        self.assertGreaterEqual(len(CASES), 20, "mios.toml [[tests.dispatch_golden.case]] missing")
        self.assertTrue(any(c.get("reject") for c in CASES))
        self.assertTrue(any(not c.get("reject") for c in CASES))

    def test_every_case(self):
        self.assertTrue(CASES)
        for c in CASES:
            with self.subTest(verb=c["verb"], args=c["args"]):
                self.assertIsNone(check_case(c, build(c["verb"], c["args"])))

    def test_injection_is_one_inert_token(self):
        meta = re.compile(r"[;&|`$\n]")
        seen = 0
        for c in CASES:
            payload = next((str(v) for v in c["args"].values() if isinstance(v, str) and meta.search(v)), None)
            if payload is None or c.get("reject") or not c["verb"].startswith(("web_", "open_", "pc_key", "pkg", "text_create")):
                continue
            seen += 1
            cmd = build(c["verb"], c["args"])
            self.assertIn(payload, tokens(cmd), c["verb"])  # whole payload is a single argv word
        self.assertGreaterEqual(seen, 5)

    def test_zero_eval_on_dispatch_path(self):
        files = GOLD.get("no_eval_files", [])
        self.assertTrue(files)
        for f in files:
            code = "\n".join(l.split("#", 1)[0] for l in (ROOT / f).read_text().splitlines())
            self.assertIsNone(EVAL_RE.search(code), f)

    # negative controls: the oracle itself must catch a regression
    def test_negative_mutated_expectation_is_caught(self):
        c = dict(next(x for x in CASES if x["verb"] == "pc_key" and x["args"]["key"] == "Enter"))
        c["argv"] = ["mios-pc-control", "key", "Enter", "extra"]
        self.assertIsNotNone(check_case(c, build(c["verb"], c["args"])))

    def test_negative_unquoted_injection_is_caught(self):
        c = {"verb": "web_search", "argv": ["mios-web-search", "-n", "5", "--fanout", "2", "a; rm -rf /"]}
        self.assertIsNotNone(check_case(c, "mios-web-search -n 5 --fanout 2 a; rm -rf /"))

    def test_negative_accepting_a_rejected_verb_is_caught(self):
        self.assertIsNotNone(check_case({"verb": "x", "reject": True}, "mios-x"))

    def test_negative_eval_detector_fires(self):
        for bad in ("eval(cmd)", "os.system(c)", "subprocess.run(c, shell=True)"):
            self.assertTrue(EVAL_RE.search(bad), bad)


if __name__ == "__main__":
    unittest.main()
