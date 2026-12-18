#!/usr/bin/env python3
# AI-hint: Characterization probe for mios-daemon: loads the tool with the LLM call mocked and prints the pure-function results as JSON.
# AI-related: tests/characterization/run.py, usr/libexec/mios/mios-daemon
"""Prints deterministic mios-daemon behaviour; every model call is mocked."""
import ctypes, importlib.machinery, importlib.util, json, os, sys, types

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))


def load():
    orig = ctypes.CDLL

    def cdll(name=None, *a, **k):
        try:
            return orig(name, *a, **k)
        except OSError:
            return types.SimpleNamespace(inotify_init1=lambda *_: -1, inotify_add_watch=lambda *_: -1)
    ctypes.CDLL = cdll
    try:
        path = os.path.join(ROOT, "usr/libexec/mios/mios-daemon")
        ld = importlib.machinery.SourceFileLoader("mios_daemon_char", path)
        spec = importlib.util.spec_from_loader(ld.name, ld)
        mod = importlib.util.module_from_spec(spec)
        ld.exec_module(mod)
        return mod
    finally:
        ctypes.CDLL = orig


def main():
    m = load()
    out = {"match_excludes": {n: m._match_excludes(n, p) for n, p in
                              [("a.pyc", ["*.pyc"]), ("a.py", ["*.pyc"]), ("x", []), ("x", None)]}.__repr__()}
    m.LAUNCH_CLAIM_DETECT = "model"
    replies = {"claim": '{"app": "firefox"}', "none": "{}", "down": "", "junk": "no json"}
    res = {}
    for key, reply in replies.items():
        m.llm_chat = lambda *a, _r=reply, **k: _r
        res[key] = m._classify_launch_claim("I opened Firefox for you")
    m.llm_chat = lambda *a, **k: "unused"
    res["empty_text"] = m._classify_launch_claim("   ")
    m.LAUNCH_CLAIM_DETECT = "off"
    res["detector_off"] = m._classify_launch_claim("I opened Firefox")
    out["launch_claim"] = res
    json.dump(out, sys.stdout, indent=2, sort_keys=True)
    print()
    return 0


if __name__ == "__main__":
    sys.exit(main())
