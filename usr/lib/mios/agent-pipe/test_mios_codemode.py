# AI-hint: Stdlib unit tests for mios_codemode (the [code_mode].enable gate).
# AI-related: usr/lib/mios/agent-pipe/mios_codemode.py
# AI-doc: usr/share/doc/mios/manual/agent-pipe.md
"""Standalone unit test for mios_codemode / mios_pipe.routing.codemode (WS-2 Code Mode gate).

Pure stdlib + the sibling module only -- no server.py / podman / DB import, so it
runs on any Python 3.10+ without the agent-pipe runtime deps. Mirrors the
test_mios_sched / test_mios_evict pattern: explicit asserts + a PASS/FAIL summary;
exit code != 0 on any failure.

Run:  python test_mios_codemode.py
"""

import sys

import mios_codemode as cm

_RESULTS: list = []

def _check(name: str, ok: bool, detail: str = "") -> None:
    _RESULTS.append((name, ok, detail))
    print(f"[{'PASS' if ok else 'FAIL'}] {name}" + (f" -- {detail}" if detail else ""))

def t_gating() -> None:
    _check("enable: missing -> off", cm.is_enabled({}) is False)
    _check("enable: None -> off", cm.is_enabled(None) is False)
    _check("enable: false -> off", cm.is_enabled({"enable": False}) is False)
    _check("enable: 'false' str -> off", cm.is_enabled({"enable": "false"}) is False)
    _check("enable: true -> on", cm.is_enabled({"enable": True}) is True)
    _check("enable: 'true' str -> on", cm.is_enabled({"enable": "true"}) is True)
    _check("enable: 1 -> on", cm.is_enabled({"enable": 1}) is True)

def main() -> int:
    t_gating()
    passed = sum(1 for _, ok, _ in _RESULTS if ok)
    total = len(_RESULTS)
    print(f"\n{passed}/{total} checks passed")
    return 0 if passed == total else 1

if __name__ == "__main__":
    sys.exit(main())
