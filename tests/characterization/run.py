#!/usr/bin/env python3
# AI-hint: Golden characterization runner: executes each case in cases.json with a scrubbed env and scratch HOME (a tool built into miosd starts through tools/lib/miosd.sh), records rc/stdout/stderr, compares to goldens/<id>.json (--record rewrites them).
# AI-related: tools/lib/miosd.sh, tests/characterization/cases.json, tests/test-task-1739-build-golden-characterization-harness.py
"""usage: run.py [--record] [case-id ...]   exit 0 = all match, 1 = mismatch, 127 = a case needs miosd and none is built."""
import json, os, subprocess, sys, tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))
GOLD = os.path.join(HERE, "goldens")


def load_cases():
    with open(os.path.join(HERE, "cases.json"), encoding="utf-8") as f:
        return json.load(f)["cases"]


class NotBuilt(Exception):
    """A case needs miosd and no build has the tool; the message names the build command."""


def command(argv, root):
    """How to start argv: a link in the checkout is a tool built into miosd, anything else is a Python file."""
    if os.path.islink(os.path.join(root, argv[0])):
        return ["bash", os.path.join(root, "tools/lib/miosd.sh"), os.path.basename(argv[0])] + argv[1:]
    return [sys.executable, "-E", "-s"] + argv


def run_case(case, root=ROOT):
    with tempfile.TemporaryDirectory(prefix="mios-char-") as home:
        env = {"PATH": "/usr/bin:/bin", "HOME": home, "LANG": "C.UTF-8", "PYTHONDONTWRITEBYTECODE": "1"}
        # Where miosd.sh looks for a build.
        env.update({k: os.environ[k] for k in ("MIOS_MIOSD_BIN", "MIOS_NATIVE_BIN_DIR") if k in os.environ})
        cmd = command(case["argv"], root)
        p = subprocess.run(cmd, cwd=root, env=env,
                           capture_output=True, text=True, timeout=60, stdin=subprocess.DEVNULL)
    if p.returncode == 127 and "needs miosd" in p.stderr:
        raise NotBuilt(p.stderr.strip())
    norm = lambda s: s.replace(root, "[CWD]").replace(home, "[HOME]")
    return {"id": case["id"], "argv": case["argv"], "rc": p.returncode,
            "stdout": norm(p.stdout), "stderr": norm(p.stderr)}


def golden_path(cid):
    return os.path.join(GOLD, cid + ".json")


def main(argv):
    record = "--record" in argv
    ids = [a for a in argv[1:] if not a.startswith("--")]
    bad = 0
    not_built = False
    for case in load_cases():
        if ids and case["id"] not in ids:
            continue
        try:
            got = run_case(case)
        except NotBuilt as why:  # the cases that need no miosd still run
            not_built = True
            print("SKIP", case["id"], why, file=sys.stderr)
            continue
        gp = golden_path(case["id"])
        if record:
            os.makedirs(GOLD, exist_ok=True)
            with open(gp, "w", encoding="utf-8") as f:
                json.dump(got, f, indent=2, sort_keys=True)
                f.write("\n")
            print("recorded", case["id"], "rc=%d" % got["rc"])
            continue
        try:
            want = json.load(open(gp, encoding="utf-8"))
        except OSError:
            want = None
        ok = want == got
        bad += not ok
        print(("ok  " if ok else "DIFF"), case["id"])
    return 1 if bad else 127 if not_built else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
