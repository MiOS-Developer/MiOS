#!/usr/bin/env python3
# AI-hint: Synthetic canary for the MiOS-Xbox join step (owner_password.py), for a DISPOSABLE guest only: a made-up owner password (never a real one, never printed) goes through a run stopped after the desktop step, a full run, a re-run, and a reboot, and each stage must prove the admin sign-in and AutoLogon's LSA secret; after the reboot the desktop account must actually be signed in by AutoLogon (its explorer.exe). It refuses unless --disposable names the guest's own computer name.
# AI-related: usr/libexec/mios/win/xbox/owner_password.py, usr/libexec/mios/win/xbox/probe.py, tests/test-mios-xbox-owner-password.py
# AI-functions: run, main
"""Synthetic canary for owner_password.py on a disposable MiOS-Xbox guest.

  owner_password_canary.py --spec build-<ts>/xbox-spec.json --address IP --disposable <GUEST COMPUTER NAME>

Use a throwaway VM made from the build under test; the guest ends with a password nobody knows. Nothing real is
typed: the canary makes its own owner password and never shows it."""

from __future__ import annotations

import argparse
import os
import secrets
import sys
import time
from typing import Any, Callable, List, Optional

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import owner_password as O  # noqa: E402
import spec_items as S  # noqa: E402

EXPLORER_OWNERS = (
    "Get-CimInstance Win32_Process -Filter \"Name='explorer.exe'\" | "
    "ForEach-Object { (Invoke-CimMethod -InputObject $_ -MethodName GetOwner).User }"
)


def _out(r: Any) -> List[str]:
    return (r.std_out or b"").decode("utf-8", "replace").split()


def run(
    factory: Callable[[str, str], Any],
    acc: dict,
    one_off: str,
    disposable: str,
    reboot_wait_s: int = 900,
    autologon_wait_s: int = 300,
    sleep: Callable[[float], None] = time.sleep,
    say: Callable[[str], None] = print,
) -> bool:
    """Every stage prints PASS or FAIL with what was checked; True when all pass."""
    ok = True

    def check(name: str, good: bool, why: str = "") -> bool:
        nonlocal ok
        ok = ok and good
        say(f"[{'PASS' if good else 'FAIL'}] {name}" + ("" if good else f" -- {why}"))
        return good

    first = O._signs_in(factory, acc["admin"], one_off)
    if not check(
        "the guest signs in with the build's one-off admin password",
        first is not None,
        "use a fresh disposable guest of this build",
    ):
        return False
    name = "".join(_out(first.run_ps("$env:COMPUTERNAME"))).upper()
    if not check(
        "the guest is the one named disposable", name == disposable.upper()[:15], f"it is {name!r}"
    ):
        return False

    synthetic = secrets.token_urlsafe(18) + "-Sy1"
    quiet = lambda _m: None  # noqa: E731

    wrong = O.apply(factory, acc, one_off, synthetic, steps=("desktop",), say=quiet)
    s = O._signs_in(factory, acc["admin"], one_off)
    proof = _out(s.run_ps(O.verify_script(acc))) if s else []
    check(
        "stopped after the desktop step: the admin is unchanged and AutoLogon's secret already works",
        not wrong and s is not None and "autologon:ok" in proof,
        " ".join(proof) or "no admin session",
    )

    wrong = O.apply(factory, acc, one_off, synthetic, say=quiet)
    check(
        "the full run: the admin signs in with the new password and AutoLogon's secret works",
        not wrong,
        "; ".join(wrong),
    )
    check(
        "the build's one-off password no longer signs the admin in",
        O._signs_in(factory, acc["admin"], one_off) is None,
    )

    wrong = O.apply(factory, acc, one_off, synthetic, say=quiet)
    check(
        "a re-run (after one that stopped late) repairs and verifies again",
        not wrong,
        "; ".join(wrong),
    )

    s = O._signs_in(factory, acc["admin"], synthetic)
    try:
        s.run_ps("Restart-Computer -Force")
    except Exception:  # noqa: BLE001 -- the connection may drop as Windows goes down
        pass
    sleep(30)
    end, back = time.monotonic() + reboot_wait_s, None
    while time.monotonic() < end and back is None:
        back = O._signs_in(factory, acc["admin"], synthetic)
        if back is None:
            sleep(10)
    if not check(
        "after the reboot the admin signs in with the new password",
        back is not None,
        f"not within {reboot_wait_s}s",
    ):
        return False
    end, owners = time.monotonic() + autologon_wait_s, []
    while time.monotonic() < end:
        owners = [o.lower() for o in _out(back.run_ps(EXPLORER_OWNERS))]
        if acc["desktop"].lower() in owners:
            break
        sleep(10)
    check(
        "after the reboot AutoLogon signed the desktop account in",
        acc["desktop"].lower() in owners,
        f"desktop sessions: {owners or 'none'} after {autologon_wait_s}s",
    )
    wrong = O.verify(factory, acc, synthetic)
    check(
        "after the reboot AutoLogon's secret still signs the desktop account in",
        not wrong,
        "; ".join(wrong),
    )
    return ok


def main(argv: Optional[List[str]] = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--spec", required=True, help="the build's full xbox-spec.json")
    ap.add_argument("--address", help="the disposable guest's IPv4 address")
    ap.add_argument("--endpoint", help="WinRM URL instead of --address")
    ap.add_argument(
        "--disposable",
        required=True,
        help="the guest's own computer name: proves it is the throwaway one",
    )
    ap.add_argument("--reboot-wait-s", type=int, default=900)
    ap.add_argument("--autologon-wait-s", type=int, default=300)
    a = ap.parse_args(argv)
    try:
        _doc, acc, one_off, settings, endpoint = O.load(a.spec, a.address or "", a.endpoint or "")
        factory = O.winrm_factory(endpoint, settings)
    except (S.SpecError, ImportError) as e:
        print(f"owner_password_canary: {e}", file=sys.stderr)
        return 2
    return 0 if run(factory, acc, one_off, a.disposable, a.reboot_wait_s, a.autologon_wait_s) else 1


if __name__ == "__main__":
    sys.exit(main())
