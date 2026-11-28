#!/usr/bin/env python3
# AI-hint: Standalone unit test proving mios-daemon never enables or starts the gated heavy lane: it only reads SSOT [ai].heavy_engine (a declared [containers.mios-llm-heavy.engine.*] name) and logs a hint.
# AI-doc: usr/share/doc/mios/manual/mios.md
"""Unit test: mios-daemon ensure_gpu_heavy_lane is SSOT-gated and hint-only."""

import ctypes
import importlib.machinery
import importlib.util
import os
import sys
import types

_HERE = os.path.dirname(os.path.abspath(__file__))
_fails = 0


def check(name, cond, detail=""):
    global _fails
    if not cond:
        _fails += 1
    print(f"[{'PASS' if cond else 'FAIL'}] {name}" + (f" -- {detail}" if detail else ""))


def _load(fname):
    _orig_cdll = ctypes.CDLL

    def _cdll(name=None, *a, **k):
        try:
            return _orig_cdll(name, *a, **k)
        except OSError:
            return types.SimpleNamespace(
                inotify_init1=lambda *_: -1,
                inotify_add_watch=lambda *_: -1)
    ctypes.CDLL = _cdll
    try:
        loader = importlib.machinery.SourceFileLoader(
            "tool_" + fname.replace("-", "_"), os.path.join(_HERE, fname))
        spec = importlib.util.spec_from_loader(loader.name, loader)
        mod = importlib.util.module_from_spec(spec)
        loader.exec_module(mod)
    finally:
        ctypes.CDLL = _orig_cdll
    return mod


class _Run:
    """Fake subprocess.run: records argv, answers nvidia-smi and is-enabled."""

    def __init__(self, vram_mib=24576, unit_enabled=False):
        self.calls = []
        self.vram_mib = vram_mib
        self.unit_enabled = unit_enabled

    def __call__(self, argv, *a, **k):
        self.calls.append(list(argv))
        if argv[0] == "nvidia-smi":
            return types.SimpleNamespace(returncode=0, stdout=f"{self.vram_mib}\n", stderr="")
        if argv[:2] == ["systemctl", "is-enabled"]:
            return types.SimpleNamespace(returncode=0 if self.unit_enabled else 1, stdout="", stderr="")
        return types.SimpleNamespace(returncode=0, stdout="", stderr="")


def _run_with(mod, ssot, run):
    mod.mios_toml.load_merged = (lambda *a, **k: ssot) if not isinstance(ssot, Exception) \
        else (lambda *a, **k: (_ for _ in ()).throw(ssot))
    mod.subprocess.run = run
    mod.ensure_gpu_heavy_lane()
    return run.calls


def _mutating(calls):
    return [c for c in calls if c[:1] == ["systemctl"] and c[1:2] != ["is-enabled"]]


def main() -> int:
    mod = _load("mios-daemon")
    orig_load, orig_run = mod.mios_toml.load_merged, mod.subprocess.run
    try:
        engines = {"containers": {"mios-llm-heavy": {"engine": {
            "select": "ai.heavy_engine",
            **{e: {"Container": {}} for e in ("auto", "llamacpp", "llamacpp-vulkan", "vllm", "sglang")}}}}}

        def ssot(engine):
            return {**engines, "ai": {"heavy_engine": engine}}

        calls = _run_with(mod, ssot(""), _Run())
        check("empty [ai].heavy_engine: nothing probed or started", calls == [], repr(calls))

        calls = _run_with(mod, engines, _Run())
        check("no [ai] table: treated as off", calls == [], repr(calls))

        calls = _run_with(mod, ssot("tensorrt"), _Run())
        check("undeclared engine name: treated as off", calls == [], repr(calls))

        calls = _run_with(mod, {"ai": {"heavy_engine": "vllm"}}, _Run())
        check("no declared engine tables: treated as off", calls == [], repr(calls))

        calls = _run_with(mod, RuntimeError("unreadable"), _Run())
        check("unreadable SSOT: treated as off", calls == [], repr(calls))

        calls = _run_with(mod, ssot("auto"), _Run(unit_enabled=False))
        check("vendor default auto selects an engine: probes GPU and unit state", calls[:1] == [["nvidia-smi",
              "--query-gpu=memory.total", "--format=csv,noheader,nounits"]], repr(calls))
        check("auto: never enables or starts the unit", _mutating(calls) == [], repr(calls))

        for engine in ("llamacpp", "llamacpp-vulkan", "vllm", "sglang"):
            calls = _run_with(mod, ssot(engine), _Run(unit_enabled=True))
            check(f"{engine} selected: still hint-only", calls and _mutating(calls) == [], repr(calls))

        calls = _run_with(mod, ssot("auto"), _Run(vram_mib=4096))
        check("small GPU: no unit query", all(c[0] != "systemctl" for c in calls), repr(calls))
    finally:
        mod.mios_toml.load_merged, mod.subprocess.run = orig_load, orig_run

    src = open(os.path.join(_HERE, "mios-daemon"), encoding="utf-8").read()
    body = src.split("def ensure_gpu_heavy_lane", 1)[1].split("\ndef ", 1)[0]
    check("the gate reads [ai].heavy_engine, not the intent-only [ai.vllm|sglang].enable",
          '"heavy_engine"' in src.split("def _heavy_engine_selected", 1)[1].split("\ndef ", 1)[0]
          and '"enable"' not in src.split("def _heavy_engine_selected", 1)[1].split("\ndef ", 1)[0])
    check("no enable --now argv in ensure_gpu_heavy_lane", '"enable", "--now"' not in body)
    check("no placeholder model config written", "config.json" not in body and "write_text" not in body)

    print(f"\n{'OK' if _fails == 0 else 'FAILED'}: {_fails} failure(s)")
    return 1 if _fails else 0


if __name__ == "__main__":
    sys.exit(main())
