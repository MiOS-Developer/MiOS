#!/usr/bin/env python3
# AI-hint: MiOS-Xbox join step for images that bake no password: the owner types their real password once at a MiOS host, and this signs in to the guest over WinRM with the build's one-off admin password (from that build's 0600 xbox-spec.json) and gives the desktop and admin accounts the owner's password, plus Winlogon's AutoLogon password when AutoLogon signs the desktop account in; then it proves the new password by signing in with it. The password is typed twice at a terminal, never an argument, never printed or logged.
# AI-related: usr/libexec/mios/win/xbox/render_spec.py (ONE_OFF_REF), usr/libexec/mios/win/xbox/probe.py (WinRM settings, credentials), usr/share/mios/mios.toml [windows.xbox.users], [windows.xbox.probe], [accounts].owner_password_min_length
# AI-functions: accounts_to_set, guest_script, set_password, verify, ask, main
"""Gives a MiOS-Xbox guest the owner's own password (the join step of an image that bakes none).

  owner_password.py --spec build-<ts>/xbox-spec.json [--address IP | --endpoint URL]

The image's accounts carry a random password made by its build (render_spec ONE_OFF_REF); only that build's spec
knows it. This signs in with it once, sets the owner's password on the desktop and admin accounts (and on Winlogon's
AutoLogon, so Xbox mode keeps signing in by itself), and proves the new one. Afterwards the build's spec no longer
signs in; the probe then needs the owner's password."""

from __future__ import annotations

import argparse
import base64
import getpass
import os
import re
import sys
from typing import Any, Callable, Dict, List, Optional

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
sys.path.insert(0, os.path.join(HERE, "..", "..", "..", "..", "lib", "mios"))
import probe as P  # noqa: E402
import spec_items as S  # noqa: E402

DEFAULT_MIN_LENGTH = 8
_NAME = re.compile(r"[A-Za-z0-9._ -]{1,20}")


def accounts_to_set(doc: Dict[str, Any]) -> Dict[str, Any]:
    """{"names": [...], "desktop": name, "admin": name or ""} from the full build spec; refuses a spec whose accounts
    are not one-off (their password is an SSOT value, not this step's to change) or the guest projection."""
    if doc.get("projection") == "guest":
        raise S.SpecError(
            "the guest projection carries no credentials: use the build's full xbox-spec.json"
        )
    if doc.get("in_memory"):
        raise S.SpecError(
            "a spec rendered now does not know the image's one-off passwords: use the build's xbox-spec.json"
        )
    users = doc.get("users") or {}
    desk, adm = users.get("desktop") or {}, users.get("admin") or {}
    if not desk.get("name"):
        raise S.SpecError("users.desktop: no account in the spec")
    if not desk.get("one_off"):
        raise S.SpecError(
            "users.desktop: this image's password comes from the SSOT, not a one-off: nothing to set"
        )
    names = [desk["name"]] + ([adm["name"]] if adm.get("name") else [])
    for n in names:
        if not _NAME.fullmatch(str(n)):
            raise S.SpecError(f"account name {n!r} is not a plain Windows account name")
    return {"names": names, "desktop": desk["name"], "admin": adm.get("name", "")}


def _ps(text: str) -> str:
    return "'" + str(text).replace("'", "''") + "'"


def guest_script(acc: Dict[str, Any], password: str) -> str:
    """The PowerShell the guest runs: the desktop account first, the admin (the one signed in) last, then AutoLogon's
    password when Winlogon signs the desktop account in. The password travels base64 inside the WinRM message (NTLM
    message encryption), never on a command line of its own."""
    b64 = base64.b64encode(password.encode("utf-8")).decode("ascii")
    order = [acc["desktop"]] + [n for n in acc["names"] if n != acc["desktop"]]
    lines = [
        "$ErrorActionPreference = 'Stop'",
        f"$pw = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{b64}'))",
        "$sec = ConvertTo-SecureString -String $pw -AsPlainText -Force",
        "$wl = 'HKLM:\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Winlogon'",
        "$v = Get-ItemProperty -LiteralPath $wl",
        f"if ([string]$v.AutoAdminLogon -eq '1' -and ([string]$v.DefaultUserName).Split('\\')[-1] -ieq {_ps(acc['desktop'])}) {{",
        "    Set-ItemProperty -LiteralPath $wl -Name DefaultPassword -Value $pw -Type String",
        "    'autologon'",
        "}",
    ]
    for n in order:
        lines.append(f"Set-LocalUser -Name {_ps(n)} -Password $sec; 'set:' + {_ps(n)}")
    lines.append("'done'")
    return "\n".join(lines)


def set_password(session: Any, acc: Dict[str, Any], password: str) -> List[str]:
    """Runs guest_script; returns its output lines. A transport error after the admin's own password changed can come
    from the session re-authenticating with the old one, so the caller always verifies with the new password."""
    r = session.run_ps(guest_script(acc, password))
    out = (r.std_out or b"").decode("utf-8", "replace").split()
    if r.status_code != 0:
        raise RuntimeError("the guest refused the change (exit %s)" % r.status_code)
    return out


def verify(session_factory: Callable[[str, str], Any], acc: Dict[str, Any], password: str) -> bool:
    """Signs in as the admin (or the desktop account of a single-account spec) with the NEW password."""
    user = acc["admin"] or acc["desktop"]
    r = session_factory(user, password).run_ps("whoami")
    return r.status_code == 0


def ask(min_length: int, prompt: Callable[[str], str] = getpass.getpass) -> str:
    """The owner's password, typed twice at a terminal; "" when not at one (a piped password was written down)."""
    if prompt is getpass.getpass and not (os.isatty(0) and os.isatty(2)):
        return ""
    for _ in range(3):
        first = prompt("The owner's password for this Windows machine: ")
        if len(first) < min_length:
            print(f"At least {min_length} characters.", file=sys.stderr)
            continue
        if prompt("The same again: ") != first:
            print("The two were not the same.", file=sys.stderr)
            continue
        return first
    return ""


def _min_length() -> int:
    try:
        import mios_toml  # noqa: PLC0415

        return int(
            mios_toml.get("accounts", "owner_password_min_length", DEFAULT_MIN_LENGTH)
            or DEFAULT_MIN_LENGTH
        )
    except Exception:  # noqa: BLE001 -- the SSOT is optional here; the floor stays
        return DEFAULT_MIN_LENGTH


def main(
    argv: Optional[List[str]] = None,
    prompt: Callable[[str], str] = getpass.getpass,
    session_factory: Optional[Callable[[str, str], Any]] = None,
) -> int:
    raw = list(sys.argv[1:] if argv is None else argv)
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--spec", required=True, help="the build's full xbox-spec.json (mode 0600)")
    ap.add_argument("--address", help="the guest's IPv4 address")
    ap.add_argument(
        "--endpoint",
        help="WinRM URL (default http://<address>:<[windows.xbox.probe].winrm_port>/wsman)",
    )
    a = ap.parse_args(raw)
    try:
        doc = _load(a.spec)
        acc = accounts_to_set(doc)
        user, one_off = P._credentials(doc)
        settings = P.probe_settings(doc)
    except S.SpecError as e:
        print(f"owner_password: {e}", file=sys.stderr)
        return 2
    endpoint = a.endpoint or (
        f"http://{a.address}:{int(settings['winrm_port'])}/wsman" if a.address else ""
    )
    if not endpoint:
        print("owner_password: give --address or --endpoint", file=sys.stderr)
        return 2
    if session_factory is None:
        try:
            import winrm  # type: ignore
        except ImportError:
            P._reexec_with_winrm(doc, raw)
            print(
                "owner_password: pywinrm is not available ([windows.xbox.probe].python)",
                file=sys.stderr,
            )
            return 2
        st = {k: (int(v) if k.endswith("_s") else v) for k, v in settings.items()}

        def session_factory(u: str, p: str) -> Any:  # noqa: F811
            return winrm.Session(
                endpoint,
                auth=(u, p),
                transport=st["transport"],
                operation_timeout_sec=st["operation_timeout_s"],
                read_timeout_sec=st["read_timeout_s"],
            )

    password = ask(_min_length(), prompt)
    if not password:
        print("owner_password: no password typed at a terminal: nothing changed", file=sys.stderr)
        return 3
    try:
        out = set_password(session_factory(user, one_off), acc, password)
        print("owner_password: " + ", ".join(x for x in out if x != "done"))
    except Exception as ex:  # noqa: BLE001 -- never print the secret; the verify below decides
        print(
            f"owner_password: the change reported {type(ex).__name__}; checking with the new password",
            file=sys.stderr,
        )
    try:
        ok = verify(session_factory, acc, password)
    except Exception:  # noqa: BLE001
        ok = False
    if not ok:
        print(
            "owner_password: the new password does not sign in: the image may still hold its one-off one",
            file=sys.stderr,
        )
        return 1
    print(f"owner_password: {', '.join(acc['names'])} now use the owner's password")
    return 0


def _load(path: str) -> Dict[str, Any]:
    import json  # noqa: PLC0415

    with open(path, encoding="utf-8") as fh:
        return json.load(fh)


if __name__ == "__main__":
    sys.exit(main())
