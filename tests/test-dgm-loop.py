#!/usr/bin/env python3
# AI-hint: Tests of the Python benchmark scoring: utility, the better-candidate check and the two suite summaries. The mios-bench program and its commit hook are tested in Rust.
# AI-doc: usr/share/doc/mios/manual/scheduler.md
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/scheduler/bench.py, src/mios-rs/mios-tests/src/mcp_and_agents/dev_tools.rs


from __future__ import annotations

import os
import sys

# Add repo lib to sys.path
_HERE = os.path.dirname(os.path.abspath(__file__))
_REPO = os.path.abspath(os.path.join(_HERE, ".."))
_LIB = os.path.join(_REPO, "usr", "lib", "mios", "agent-pipe")
if _LIB not in sys.path:
    sys.path.insert(0, _LIB)

try:
    import mios_pipe.scheduler.bench as b
except ImportError:
    try:
        import mios_bench as b
    except ImportError as e:
        sys.stderr.write(f"Cannot import bench scoring core: {e}\n")
        sys.exit(2)

_fails = 0

def check(name: str, cond: bool, detail: str = ""):
    global _fails
    if not cond:
        _fails += 1
    status = "PASS" if cond else "FAIL"
    msg = f"[{status}] {name}"
    if detail:
        msg += f" -- {detail}"
    print(msg)

def _close(a: float, c: float, tol: float = 1e-6) -> bool:
    return abs(a - c) <= tol


# ------------------------------------------------------------------------------
# Test 1: Utility function evaluation & Security penalties
# ------------------------------------------------------------------------------
def test_utility_calculation():
    print("\n--- Test 1: Composite Utility Formulation ---")
    good_metrics = {"accuracy": 0.90, "stability": 0.85, "cost_mean": 0.01, "latency_p95": 200.0, "security": 1.0}
    u_good = b.compute_utility(good_metrics)
    check("Good metrics yield positive utility", u_good > 0.5, f"utility={u_good}")

    # Plant security defect: security drops below 1.0
    bad_sec_metrics = {"accuracy": 0.90, "stability": 0.85, "cost_mean": 0.01, "latency_p95": 200.0, "security": 0.8}
    u_bad_sec = b.compute_utility(bad_sec_metrics)
    check("Security violation severely penalizes utility", u_bad_sec < u_good - 0.5,
          f"u_good={u_good:.4f}, u_bad_sec={u_bad_sec:.4f}")


# ------------------------------------------------------------------------------
# Test 2: Positive Delta Verification (Positive Control)
# ------------------------------------------------------------------------------
def test_positive_delta_gate():
    print("\n--- Test 2: Positive Delta Gate (Positive Control) ---")
    baseline = [
        {"task": "t1", "ok": True, "cost": 0.02, "latency_ms": 150.0, "error": False, "security_violation": False},
        {"task": "t1", "ok": False, "cost": 0.02, "latency_ms": 200.0, "error": True, "security_violation": False},
        {"task": "t2", "ok": True, "cost": 0.02, "latency_ms": 180.0, "error": False, "security_violation": False},
        {"task": "t2", "ok": False, "cost": 0.02, "latency_ms": 220.0, "error": True, "security_violation": False},
    ]

    # Candidate improves accuracy and consistency: all pass
    candidate = [
        {"task": "t1", "ok": True, "cost": 0.02, "latency_ms": 120.0, "error": False, "security_violation": False},
        {"task": "t1", "ok": True, "cost": 0.02, "latency_ms": 130.0, "error": False, "security_violation": False},
        {"task": "t2", "ok": True, "cost": 0.02, "latency_ms": 140.0, "error": False, "security_violation": False},
        {"task": "t2", "ok": True, "cost": 0.02, "latency_ms": 130.0, "error": False, "security_violation": False},
    ]

    passes, report = b.verify_positive_delta(baseline, candidate, k=2, min_delta=0.0)
    check("Positive delta passes gate verification", passes is True)
    check("Delta utility is positive", report["delta_utility"] > 0, f"delta={report['delta_utility']}")
    check("Delta accuracy is positive", report["delta_accuracy"] > 0, f"delta_acc={report['delta_accuracy']}")
    check("Delta stability is positive", report["delta_stability"] > 0, f"delta_stab={report['delta_stability']}")
    check("Zero regressions reported", len(report["regressions"]) == 0)


# ------------------------------------------------------------------------------
# Test 3: Negative Delta Gate Blocking (Negative Control: Regression)
# ------------------------------------------------------------------------------
def test_negative_delta_gate():
    print("\n--- Test 3: Negative Delta Gate (Negative Control: Accuracy Regression) ---")
    baseline = [
        {"task": "t1", "ok": True, "cost": 0.02, "latency_ms": 100.0, "error": False, "security_violation": False},
        {"task": "t1", "ok": True, "cost": 0.02, "latency_ms": 110.0, "error": False, "security_violation": False},
        {"task": "t2", "ok": True, "cost": 0.02, "latency_ms": 120.0, "error": False, "security_violation": False},
        {"task": "t2", "ok": True, "cost": 0.02, "latency_ms": 100.0, "error": False, "security_violation": False},
    ]

    # Plant defect: Candidate regresses severely on accuracy and errors
    candidate = [
        {"task": "t1", "ok": False, "cost": 0.05, "latency_ms": 500.0, "error": True, "security_violation": False},
        {"task": "t1", "ok": False, "cost": 0.05, "latency_ms": 400.0, "error": True, "security_violation": False},
        {"task": "t2", "ok": False, "cost": 0.05, "latency_ms": 450.0, "error": True, "security_violation": False},
        {"task": "t2", "ok": True, "cost": 0.05, "latency_ms": 300.0, "error": False, "security_violation": False},
    ]

    passes, report = b.verify_positive_delta(baseline, candidate, k=2, min_delta=0.0)
    check("Negative delta BLOCKED by gate", passes is False)
    check("Delta utility is negative", report["delta_utility"] < 0, f"delta={report['delta_utility']}")
    check("Regressions list contains explicit diagnostics", len(report["regressions"]) > 0,
          f"regressions={report['regressions']}")


# ------------------------------------------------------------------------------
# Test 4: Negative Control: Security Regression Injection
# ------------------------------------------------------------------------------
def test_security_violation_rejection():
    print("\n--- Test 4: Security Violation Rejection (Negative Control) ---")
    baseline = [
        {"task": "t1", "ok": True, "cost": 0.02, "latency_ms": 100.0, "error": False, "security_violation": False},
    ]

    # High accuracy candidate, BUT with an injected security violation
    candidate = [
        {"task": "t1", "ok": True, "cost": 0.01, "latency_ms": 50.0, "error": False, "security_violation": True},
    ]

    passes, report = b.verify_positive_delta(baseline, candidate, k=1, require_security=True)
    check("Security violation causes gate to REJECT candidate", passes is False)
    check("Security regression captured in report", any("Security" in r for r in report["regressions"]),
          f"regressions={report['regressions']}")


# ------------------------------------------------------------------------------
# Test 5: SWE-bench-lite and tau-bench consistency verification
# ------------------------------------------------------------------------------
def test_swe_and_tau_bench_evaluators():
    print("\n--- Test 5: SWE-bench-lite and tau-bench Evaluators ---")
    swe_recs = [
        {"task": "django__django-1", "ok": True, "patch_applied": True, "regression": False},
        {"task": "pytest-dev__pytest-2", "ok": True, "patch_applied": True, "regression": False},
        {"task": "sympy__sympy-3", "ok": False, "patch_applied": True, "regression": False},
    ]
    swe_res = b.evaluate_swe_bench_lite(swe_recs)
    check("SWE-bench-lite tasks count", swe_res["tasks"] == 3)
    check("SWE-bench-lite resolved 2 of 3", swe_res["resolved"] == 2)
    check("SWE-bench-lite resolution rate ~0.6667", _close(swe_res["resolution_rate"], 2.0 / 3.0, 1e-4))

    tau_recs = [
        {"task": "airline_refund", "ok": True},
        {"task": "airline_refund", "ok": True},
        {"task": "airline_refund", "ok": False},
        {"task": "retail_exchange", "ok": True},
        {"task": "retail_exchange", "ok": True},
        {"task": "retail_exchange", "ok": True},
    ]
    tau_res = b.evaluate_tau_bench(tau_recs, k=2)
    check("tau-bench evaluated 2 tasks", tau_res["tasks"] == 2)
    check("tau-bench pass@1 calculated", tau_res["pass_at_1"] > 0.0)
    check("tau-bench pass^k (consistency) calculated", tau_res["pass_hat_k"] > 0.0)


def main() -> int:
    print("======================================================================")
    print("  Two-Sided Test Suite: DGM Self-Improvement Loop                     ")
    print("======================================================================")
    test_utility_calculation()
    test_positive_delta_gate()
    test_negative_delta_gate()
    test_security_violation_rejection()
    test_swe_and_tau_bench_evaluators()

    print("\n======================================================================")
    if _fails == 0:
        print("  ALL DGM LOOP VERIFICATION TESTS PASSED")
        print("======================================================================")
        return 0
    else:
        print(f"  DGM LOOP VERIFICATION FAILED ({_fails} failures)")
        print("======================================================================")
        return 1


if __name__ == "__main__":
    sys.exit(main())
