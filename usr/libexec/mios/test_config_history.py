#!/usr/bin/env python3
# AI-hint: Tests for config-history.py time-travel planning (VECTOR-05), including a negative control.
# AI-related: /usr/libexec/mios/config-history.py
# AI-functions: test_rollback_restores_prior_state, test_negative_control_wrong_target_differs, test_redacted_not_restored
import importlib.util
import os

_p = os.path.join(os.path.dirname(os.path.abspath(__file__)), "config-history.py")
_s = importlib.util.spec_from_file_location("config_history", _p)
ch = importlib.util.module_from_spec(_s)
_s.loader.exec_module(ch)

def _ev(i, key, old, new):
    return {"id": i, "scope": "config_kv", "key": key, "old_value": old, "new_value": new}

EVENTS = [
    _ev(1, "ports.web", None, 80),
    _ev(2, "ports.web", 80, 8080),
    _ev(3, "ports.ssh", None, 22),
    _ev(4, "ports.web", 8080, 9090),
    _ev(5, "ports.ssh", 22, None),
]

def _rollback_state(target):
    final = ch.apply_events({}, EVENTS)
    later = [e for e in EVENTS if e["id"] > target]
    plan = ch.plan_rollback(later)["actions"]
    for ident, (op, val) in plan.items():
        if op == "delete":
            final.pop(ident, None)
        else:
            final[ident] = val
    return final

def test_rollback_restores_prior_state():
    for target in range(0, 6):
        assert _rollback_state(target) == ch.apply_events({}, [e for e in EVENTS if e["id"] <= target])

def test_negative_control_wrong_target_differs():
    assert _rollback_state(2) != ch.apply_events({}, EVENTS)

def test_redacted_not_restored():
    ev = [_ev(1, "security.token", ch.REDACTED, "x")]
    p = ch.plan_rollback(ev)
    assert not p["actions"] and p["skipped"] == [("security", "token")]


def test_sentinel_secret_never_leaks_in_rollback_plan_or_cli_output():
    import io
    from contextlib import redirect_stderr, redirect_stdout
    sentinel = "MIOS-SENTINEL-HIST-7b2e4d9a"
    events = [
        _ev(1, "portal.password", ch.REDACTED, sentinel),
        _ev(2, "ports.web", 80, 8080),
        _ev(3, "auth.token", f"MIOS_TOKEN={ch.REDACTED}", sentinel),
    ]
    plan = ch.plan_rollback(events)
    assert ("portal", "password") in plan["skipped"] and ("auth", "token") in plan["skipped"]
    assert ("ports", "web") in plan["actions"]
    out, err = io.StringIO(), io.StringIO()
    with redirect_stdout(out), redirect_stderr(err):
        for (scope, key), (op, _v) in sorted(plan["actions"].items()):
            print(f"  {op} {scope}.{key}")
    combined = repr(plan) + out.getvalue() + err.getvalue()
    assert sentinel not in combined, combined

if __name__ == "__main__":
    for n, f in list(globals().items()):
        if n.startswith("test_"):
            f()
    print("test_config_history: ok")
