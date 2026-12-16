#!/usr/bin/env python3
# AI-hint: MiOS-Xbox join step for images that bake no password. The owner types their real password once at a MiOS host; it goes to the ADMIN account only, over the WinRM command's stdin (never in script text, arguments or output). The non-admin desktop account that AutoLogon signs in gets its own random password made on the guest itself, kept only as Winlogon's LSA secret (no DefaultPassword registry value), so the unattended credential is device-local and never the owner's. Success needs both: the admin signs in with the new password, and the guest proves AutoLogon's LSA secret signs the desktop account in. A run that stopped halfway is repaired by running it again.
# AI-related: usr/libexec/mios/win/xbox/owner_password_canary.py, usr/libexec/mios/win/xbox/render_spec.py (ONE_OFF_REF), usr/libexec/mios/win/xbox/probe.py (WinRM settings, credentials), usr/share/mios/mios.toml [windows.xbox.users], [windows.xbox.probe], [accounts].owner_password_min_length, tests/test-mios-xbox-owner-password.py
# AI-functions: accounts_to_set, guest_script, verify_script, run_ps_input, connect, set_password, verify, ask, main
"""Gives a MiOS-Xbox guest the owner's own admin password (the join step of an image that bakes none).

  owner_password.py --spec build-<ts>/xbox-spec.json [--address IP | --endpoint URL]

The image's accounts carry random passwords made by its build (render_spec ONE_OFF_REF); only that build's spec knows
them. This signs in as the admin with the one-off password (or, on a run after one that stopped halfway, with the
owner's), then on the guest:
  1. gives the desktop account (non-admin, the one AutoLogon signs in) a new random password made there, stores it as
     Winlogon's LSA secret, removes any DefaultPassword registry value, and checks the secret signs the account in;
  2. gives the admin account the owner's password, read from the command's stdin.
Then it signs in as the admin with the owner's password and asks the guest to prove AutoLogon's secret again. The
owner's password is never in the script, its arguments or anything printed; the desktop one never leaves the guest."""

from __future__ import annotations

import argparse
import base64
import getpass
import os
import re
import sys
from typing import Any, Callable, Dict, List, Optional, Sequence

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
sys.path.insert(0, os.path.join(HERE, "..", "..", "..", "..", "lib", "mios"))
import probe as P  # noqa: E402
import spec_items as S  # noqa: E402

DEFAULT_MIN_LENGTH = 8
STEPS = ("desktop", "admin")
_NAME = re.compile(r"[A-Za-z0-9._ -]{1,20}")

# Winlogon reads AutoLogon's password from this LSA secret when the registry holds no DefaultPassword.
_LSA = r"""
if (-not ('MiosLsa' -as [type])) {
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class MiosLsa {
    [StructLayout(LayoutKind.Sequential)] struct U { public ushort Length; public ushort MaximumLength; public IntPtr Buffer; }
    [StructLayout(LayoutKind.Sequential)] struct A { public int Length; public IntPtr Root; public IntPtr Name; public int Attributes; public IntPtr Sd; public IntPtr Qos; }
    [DllImport("advapi32.dll")] static extern uint LsaOpenPolicy(IntPtr system, ref A attributes, int access, out IntPtr handle);
    [DllImport("advapi32.dll")] static extern uint LsaStorePrivateData(IntPtr handle, ref U key, IntPtr data);
    [DllImport("advapi32.dll")] static extern uint LsaRetrievePrivateData(IntPtr handle, ref U key, out IntPtr data);
    [DllImport("advapi32.dll")] static extern uint LsaClose(IntPtr handle);
    [DllImport("advapi32.dll")] static extern uint LsaFreeMemory(IntPtr buffer);
    [DllImport("advapi32.dll")] static extern int LsaNtStatusToWinError(uint status);
    static U Text(string s) { U u = new U(); u.Buffer = Marshal.StringToHGlobalUni(s); u.Length = (ushort)(s.Length * 2); u.MaximumLength = (ushort)(u.Length + 2); return u; }
    static IntPtr Open() {
        A a = new A(); a.Length = Marshal.SizeOf(typeof(A)); IntPtr h;
        uint st = LsaOpenPolicy(IntPtr.Zero, ref a, 0x000F0FFF, out h);
        if (st != 0) throw new System.ComponentModel.Win32Exception(LsaNtStatusToWinError(st));
        return h;
    }
    public static void Store(string key, string value) {
        IntPtr h = Open(); U k = Text(key); U v = Text(value); IntPtr pv = Marshal.AllocHGlobal(Marshal.SizeOf(typeof(U)));
        try {
            Marshal.StructureToPtr(v, pv, false);
            uint st = LsaStorePrivateData(h, ref k, pv);
            if (st != 0) throw new System.ComponentModel.Win32Exception(LsaNtStatusToWinError(st));
        } finally { Marshal.FreeHGlobal(pv); Marshal.FreeHGlobal(k.Buffer); Marshal.FreeHGlobal(v.Buffer); LsaClose(h); }
    }
    public static string Read(string key) {
        IntPtr h = Open(); U k = Text(key); IntPtr p = IntPtr.Zero;
        try {
            if (LsaRetrievePrivateData(h, ref k, out p) != 0 || p == IntPtr.Zero) return null;
            U v = (U)Marshal.PtrToStructure(p, typeof(U));
            return Marshal.PtrToStringUni(v.Buffer, v.Length / 2);
        } finally { if (p != IntPtr.Zero) LsaFreeMemory(p); Marshal.FreeHGlobal(k.Buffer); LsaClose(h); }
    }
}
'@
}
Add-Type -AssemblyName System.DirectoryServices.AccountManagement
function Test-MiosSignIn([string]$name, [string]$secret) {
    $ctx = New-Object System.DirectoryServices.AccountManagement.PrincipalContext('Machine')
    try { return $ctx.ValidateCredentials($name, $secret) } finally { $ctx.Dispose() }
}
"""


def accounts_to_set(doc: Dict[str, Any]) -> Dict[str, Any]:
    """{"desktop": name, "admin": name} from the full build spec. Refuses the guest projection, a spec rendered now,
    an admin whose password is an SSOT value (not this step's to change), and a spec without a separate admin: the
    owner's password goes to the admin only, never to the account AutoLogon signs in."""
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
    if not desk.get("autologon"):
        raise S.SpecError(
            "users.desktop: AutoLogon is off, so nothing needs an unattended password: nothing to set"
        )
    if not adm.get("name"):
        raise S.SpecError(
            "users.admin: no separate admin account: the owner's password never goes to the AutoLogon account"
        )
    if not adm.get("one_off"):
        raise S.SpecError(
            "users.admin: this image's password comes from the SSOT, not a one-off: nothing to set"
        )
    if str(adm["name"]).lower() == str(desk["name"]).lower():
        raise S.SpecError("users.admin and users.desktop are the same account")
    for n in (desk["name"], adm["name"]):
        if not _NAME.fullmatch(str(n)):
            raise S.SpecError(f"account name {n!r} is not a plain Windows account name")
    return {"desktop": desk["name"], "admin": adm["name"]}


def _ps(text: str) -> str:
    return "'" + str(text).replace("'", "''") + "'"


def guest_script(acc: Dict[str, Any], steps: Sequence[str] = STEPS) -> str:
    """The PowerShell the guest runs. It holds no secret: the desktop password is made on the guest, and the
    owner's password is the first line of stdin. Each step is safe to run again (a new desktop password each time)."""
    for s in steps:
        if s not in STEPS:
            raise ValueError(f"unknown step {s!r}")
    desk, adm = _ps(acc["desktop"]), _ps(acc["admin"])
    lines = [
        "$ErrorActionPreference = 'Stop'",
        _LSA,
        "$wl = 'HKLM:\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Winlogon'",
        "$v = Get-ItemProperty -LiteralPath $wl",
        f"if ([string]$v.AutoAdminLogon -ne '1' -or ([string]$v.DefaultUserName).Split('\\')[-1] -ine {desk}) {{",
        "    throw 'Winlogon does not sign the desktop account in automatically: nothing was changed'",
        "}",
        f"if ((Get-LocalGroupMember -Group (Get-LocalGroup -SID 'S-1-5-32-544')).Name | Where-Object {{ $_.Split('\\')[-1] -ieq {desk} }}) {{",
        "    throw 'the desktop account is an administrator: nothing was changed'",
        "}",
    ]
    if "desktop" in steps:
        lines += [
            "# mios-step desktop",
            "$b = New-Object byte[] 24",
            "$rng = [Security.Cryptography.RandomNumberGenerator]::Create(); $rng.GetBytes($b); $rng.Dispose()",
            "$dpw = [Convert]::ToBase64String($b) + '-Aa1'",
            "[Array]::Clear($b, 0, $b.Length)",
            f"Set-LocalUser -Name {desk} -Password (ConvertTo-SecureString -String $dpw -AsPlainText -Force)",
            "'desktop:set'",
            "[MiosLsa]::Store('DefaultPassword', $dpw)",
            "if ($null -ne $v.PSObject.Properties['DefaultPassword']) { Remove-ItemProperty -LiteralPath $wl -Name DefaultPassword }",
            "'autologon:lsa'",
            f"if (-not (Test-MiosSignIn {desk} $dpw)) {{ throw 'the new AutoLogon secret does not sign the desktop account in' }}",
            "$dpw = $null",
            "'desktop:valid'",
        ]
    if "admin" in steps:
        lines += [
            "# mios-step admin",
            "$line = [Console]::In.ReadLine()",
            "if ([string]::IsNullOrEmpty($line)) { throw 'no password on stdin: the admin account was not changed' }",
            "$sec = ConvertTo-SecureString -String $line -AsPlainText -Force",
            "$line = $null",
            f"Set-LocalUser -Name {adm} -Password $sec",
            "'admin:set'",
        ]
    lines.append("'done'")
    return "\n".join(lines)


def verify_script(acc: Dict[str, Any]) -> str:
    """Proves what AutoLogon will use, on the guest: Winlogon signs the desktop account in, no DefaultPassword value is
    in the registry, and the LSA secret signs that account in. It prints only 'autologon:ok' or what is wrong."""
    desk = _ps(acc["desktop"])
    return "\n".join(
        [
            "$ErrorActionPreference = 'Stop'",
            _LSA,
            "$v = Get-ItemProperty -LiteralPath 'HKLM:\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Winlogon'",
            f"if ([string]$v.AutoAdminLogon -ne '1' -or ([string]$v.DefaultUserName).Split('\\')[-1] -ine {desk}) {{ 'autologon:off'; exit 0 }}",
            "if ($null -ne $v.PSObject.Properties['DefaultPassword']) { 'autologon:registry-password'; exit 0 }",
            "$s = [MiosLsa]::Read('DefaultPassword')",
            f"$ok = ($null -ne $s) -and (Test-MiosSignIn {desk} $s)",
            "$s = $null",
            "if ($ok) { 'autologon:ok' } else { 'autologon:secret-does-not-sign-in' }",
        ]
    )


class _Result:
    def __init__(self, status_code: int, std_out: bytes, std_err: bytes):
        self.status_code, self.std_out, self.std_err = status_code, std_out, std_err


def run_ps_input(session: Any, script: str, data: str) -> Any:
    """Runs a PowerShell script with `data` as its stdin (one line). The script travels as -EncodedCommand; the data
    only as the WinRM Send stream, so it is in no command line and no script-block log."""
    if hasattr(session, "run_ps_input"):  # a test double or a session that does it itself
        return session.run_ps_input(script, data)
    proto = session.protocol
    encoded = base64.b64encode(script.encode("utf_16_le")).decode("ascii")
    shell = proto.open_shell()
    try:
        cmd = proto.run_command(
            shell, "powershell.exe", ["-NoProfile", "-NonInteractive", "-EncodedCommand", encoded]
        )
        try:
            proto.send_command_input(shell, cmd, (data + "\r\n").encode("utf-8"), end=True)
            out, err, rc = proto.get_command_output(shell, cmd)
        finally:
            proto.cleanup_command(shell, cmd)
    finally:
        proto.close_shell(shell)
    return _Result(rc, out, err)


def _signs_in(session_factory: Callable[[str, str], Any], user: str, password: str) -> Any:
    try:
        s = session_factory(user, password)
        return s if s.run_ps("whoami").status_code == 0 else None
    except Exception:  # noqa: BLE001 -- a refused sign-in is an answer, not an error
        return None


def connect(
    session_factory: Callable[[str, str], Any], acc: Dict[str, Any], one_off: str, password: str
) -> tuple:
    """(session, how): the admin with the build's one-off password; after a run that stopped once the admin's
    password had changed, with the owner's. (None, "") when neither signs in."""
    s = _signs_in(session_factory, acc["admin"], one_off)
    if s is not None:
        return s, "one-off"
    s = _signs_in(session_factory, acc["admin"], password)
    if s is not None:
        return s, "owner"
    return None, ""


def set_password(
    session: Any, acc: Dict[str, Any], password: str, steps: Sequence[str] = STEPS
) -> List[str]:
    """Runs guest_script with the owner's password on stdin; returns its output lines. A transport error after the
    admin's own password changed can come from the session re-authenticating with the old one, so the caller always
    verifies with the new password."""
    r = run_ps_input(session, guest_script(acc, steps), password if "admin" in steps else "")
    out = (r.std_out or b"").decode("utf-8", "replace").split()
    if r.status_code != 0:
        raise RuntimeError("the guest refused the change (exit %s)" % r.status_code)
    return out


def verify(
    session_factory: Callable[[str, str], Any], acc: Dict[str, Any], password: str
) -> List[str]:
    """What is still wrong after the change: [] when the admin signs in with the owner's password AND the guest
    proves AutoLogon's secret signs the desktop account in."""
    s = _signs_in(session_factory, acc["admin"], password)
    if s is None:
        return ["the owner's password does not sign the admin in"]
    try:
        r = s.run_ps(verify_script(acc))
        got = (r.std_out or b"").decode("utf-8", "replace").split()
    except Exception as ex:  # noqa: BLE001
        return [f"AutoLogon could not be checked ({type(ex).__name__})"]
    return (
        []
        if "autologon:ok" in got
        else [f"AutoLogon is not ready ({' '.join(got) or 'no answer'})"]
    )


def ask(min_length: int, prompt: Callable[[str], str] = getpass.getpass) -> str:
    """The owner's password, typed twice at a terminal; "" when not at one (a piped password was written down)."""
    if prompt is getpass.getpass and not (os.isatty(0) and os.isatty(2)):
        return ""
    for _ in range(3):
        first = prompt("The owner's password for this Windows machine's admin account: ")
        if len(first) < min_length:
            print(f"At least {min_length} characters.", file=sys.stderr)
            continue
        if "\r" in first or "\n" in first:
            print("One line only.", file=sys.stderr)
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


def winrm_factory(endpoint: str, settings: Dict[str, Any]) -> Callable[[str, str], Any]:
    import winrm  # type: ignore  # noqa: PLC0415

    st = {k: (int(v) if k.endswith("_s") else v) for k, v in settings.items()}

    def factory(u: str, p: str) -> Any:
        return winrm.Session(
            endpoint,
            auth=(u, p),
            transport=st["transport"],
            operation_timeout_sec=st["operation_timeout_s"],
            read_timeout_sec=st["read_timeout_s"],
        )

    return factory


def load(path: str, address: str = "", endpoint: str = "") -> tuple:
    """(doc, acc, one_off, settings, endpoint) or raises SpecError."""
    doc = _load(path)
    acc = accounts_to_set(doc)
    user, one_off = P._credentials(doc)
    if str(user).lower() != str(acc["admin"]).lower():
        raise S.SpecError("the spec's probe credentials are not the admin account's")
    settings = P.probe_settings(doc)
    endpoint = endpoint or (
        f"http://{address}:{int(settings['winrm_port'])}/wsman" if address else ""
    )
    if not endpoint:
        raise S.SpecError("give --address or --endpoint")
    return doc, acc, one_off, settings, endpoint


def apply(
    session_factory: Callable[[str, str], Any],
    acc: Dict[str, Any],
    one_off: str,
    password: str,
    steps: Sequence[str] = STEPS,
    say: Callable[[str], None] = lambda m: print(m, file=sys.stderr),
) -> List[str]:
    """Connects, changes, verifies. Returns what is still wrong ([] = done). Never prints a password."""
    session, how = connect(session_factory, acc, one_off, password)
    if session is None:
        return ["neither the build's one-off password nor the owner's signs the admin in"]
    if how == "owner":
        say(
            "owner_password: the admin already has the owner's password (an earlier run stopped): repairing the rest"
        )
    try:
        out = set_password(session, acc, password, steps)
        say("owner_password: " + ", ".join(x for x in out if x != "done"))
    except Exception as ex:  # noqa: BLE001 -- never print the secret; the verify below decides
        say(f"owner_password: the change reported {type(ex).__name__}; checking")
    if tuple(steps) != STEPS:
        return []
    return verify(session_factory, acc, password)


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
        doc, acc, one_off, settings, endpoint = load(a.spec, a.address or "", a.endpoint or "")
    except S.SpecError as e:
        print(f"owner_password: {e}", file=sys.stderr)
        return 2
    if session_factory is None:
        try:
            session_factory = winrm_factory(endpoint, settings)
        except ImportError:
            P._reexec_with_winrm(doc, raw)
            print(
                "owner_password: pywinrm is not available ([windows.xbox.probe].python)",
                file=sys.stderr,
            )
            return 2
    password = ask(_min_length(), prompt)
    if not password:
        print("owner_password: no password typed at a terminal: nothing changed", file=sys.stderr)
        return 3
    wrong = apply(session_factory, acc, one_off, password)
    if wrong:
        for w in wrong:
            print(f"owner_password: {w}", file=sys.stderr)
        print("owner_password: run it again to repair; the same password is fine", file=sys.stderr)
        return 1
    print(
        f"owner_password: {acc['admin']} uses the owner's password; {acc['desktop']} signs in by itself "
        "with a password only this machine knows"
    )
    return 0


def _load(path: str) -> Dict[str, Any]:
    import json  # noqa: PLC0415

    with open(path, encoding="utf-8") as fh:
        return json.load(fh)


if __name__ == "__main__":
    sys.exit(main())
