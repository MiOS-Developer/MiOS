# AI-hint: Shared layered SSOT endpoint and fail-closed HTTP verdict contract for Windows OS-control clients.
# AI-related: mios-pc-control, mios-oscontrol-health, mios-windows, mios-win-scan, mios_toml
"""Transport success is not evidence that a desktop action succeeded."""

import base64
import ipaddress
import json
import math
import os
import re
import subprocess
import sys
import urllib.parse
import urllib.request

import mios_toml


def executor_transport():
    transport = mios_toml.load_merged().get("os_control", {}).get("executor_transport", "http")
    if transport not in ("http", "windows-interop"):
        raise ValueError("OS-control executor transport must be http or windows-interop")
    return transport


def executor_endpoint():
    """Use the layered endpoint or derived service port; never substitute a router."""
    cfg = mios_toml.load_merged()
    endpoint = os.environ.get("MIOS_OSCONTROL_EXECUTOR") or cfg.get(
        "os_control", {}).get("executor_endpoint", "")
    if not endpoint:
        port = cfg.get("ports", {}).get("oscontrol")
        if type(port) is not int or not 0 < port < 65536:
            raise ValueError("SSOT ports.oscontrol must be a valid TCP port")
        endpoint = f"http://127.0.0.1:{port}"
    if not isinstance(endpoint, str):
        raise ValueError("OS-control executor endpoint must be a URL")
    endpoint = endpoint.strip().rstrip("/")
    if any(ord(char) < 33 or char in '"\\' for char in endpoint):
        raise ValueError("OS-control endpoint contains invalid URL characters")
    parsed = urllib.parse.urlsplit(endpoint)
    if (parsed.scheme not in ("http", "https") or not parsed.hostname
            or parsed.username is not None or parsed.password is not None
            or parsed.query or parsed.fragment):
        raise ValueError("OS-control endpoint must be an HTTP URL without credentials, query or fragment")
    # Accessing port rejects malformed/out-of-range explicit URL ports.
    if parsed.port == 0:
        raise ValueError("OS-control endpoint port must be a valid TCP port")
    return endpoint


def require_verdict(response, required=None):
    """Require literal positive booleans and reject contradictory success fields."""
    if not isinstance(response, dict):
        raise ValueError("executor response must be a JSON object")
    verdicts = ("ok", "verified", "launched", "success")
    present = [key for key in verdicts if key in response]
    if not present:
        raise ValueError("executor response has no success verdict")
    if required is not None and response.get(required) is not True:
        raise ValueError(f"executor did not confirm {required}")
    for key in present:
        if response[key] is not True:
            raise ValueError(f"executor verdict {key} is not literal true")
    if "fired" in response and response["fired"] is not True:
        raise ValueError("executor fired verdict contradicts success")
    if response.get("error"):
        raise ValueError("executor returned an error with a success verdict")
    nested = response.get("verdict")
    if nested is not None:
        if not isinstance(nested, dict):
            raise ValueError("executor nested verdict must be a JSON object")
        for key in verdicts:
            if key in nested and nested[key] is not True:
                raise ValueError(f"executor nested verdict {key} contradicts success")
    return response


# The program is constant; URLs, methods and action payloads enter only as JSON
# on stdin. No caller data is evaluated as PowerShell or placed on its argv.
_WINDOWS_HTTP_SCRIPT = r"""
$ErrorActionPreference = 'Stop'
[Console]::InputEncoding = New-Object System.Text.UTF8Encoding($false)
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false)
try {
    $inputRequest = [Console]::In.ReadToEnd() | ConvertFrom-Json
    $uri = [Uri]$inputRequest.url
    if (-not $uri.IsAbsoluteUri -or -not $uri.IsLoopback -or
        $uri.Scheme -notin @('http', 'https') -or $uri.UserInfo -or $uri.Fragment) {
        throw 'Invalid loopback executor URL'
    }
    $request = [System.Net.HttpWebRequest]::Create($uri)
    $request.AllowAutoRedirect = $false
    $request.Proxy = $null
    $request.Method = [string]$inputRequest.method
    $request.Timeout = [int]$inputRequest.timeout_ms
    $request.ReadWriteTimeout = [int]$inputRequest.timeout_ms
    if ($null -ne $inputRequest.body) {
        $bytes = [System.Text.Encoding]::UTF8.GetBytes([string]$inputRequest.body)
        $request.ContentType = 'application/json'
        $request.ContentLength = $bytes.Length
        $stream = $request.GetRequestStream()
        try { $stream.Write($bytes, 0, $bytes.Length) }
        finally { $stream.Dispose() }
    }
    try { $response = $request.GetResponse() }
    catch [System.Net.WebException] {
        if ($null -eq $_.Exception.Response) { throw }
        $response = $_.Exception.Response
    }
    try {
        $reader = New-Object System.IO.StreamReader($response.GetResponseStream(), [System.Text.Encoding]::UTF8)
        try { $body = $reader.ReadToEnd() }
        finally { $reader.Dispose() }
        [Console]::Out.Write((@{status = [int]$response.StatusCode; body = $body} | ConvertTo-Json -Compress))
    }
    finally { $response.Dispose() }
}
catch {
    [Console]::Error.Write('OS-control Windows interop transport failed')
    exit 1
}
"""
_WINDOWS_HTTP_COMMAND = base64.b64encode(_WINDOWS_HTTP_SCRIPT.encode("utf-16le")).decode("ascii")


def _account_can_execute(account, path):
    """Whether ``account`` may execute ``path`` by its mode bits (WSL drvfs metadata)."""
    import stat
    try:
        st = os.stat(path)
        groups = set(os.getgrouplist(account.pw_name, account.pw_gid))
    except OSError:
        return False
    if account.pw_uid == st.st_uid:
        return bool(st.st_mode & stat.S_IXUSR)
    if st.st_gid in groups:
        return bool(st.st_mode & stat.S_IXGRP)
    return bool(st.st_mode & stat.S_IXOTH)


def windows_interop_prefix(executable):
    """Return the argv prefix that runs a WSL-mounted Windows executable.

    A caller that can execute it runs it directly. Otherwise the layered
    [os_control].windows_interop_user runs it through non-interactive sudo;
    "auto" names the account that owns the executable on the drvfs mount, the
    only account WSL lets execute it under the default drvfs mode. This never
    grants permission: the caller must already be allowed to use
    non-interactive sudo for that account.
    """
    if os.access(executable, os.X_OK):
        return []
    user = mios_toml.load_merged().get("os_control", {}).get("windows_interop_user", "")
    if user == "":
        return []
    if not isinstance(user, str) or not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_.-]*[$]?", user):
        raise ValueError("Windows interop user must be auto or an existing non-root account name")
    try:
        import pwd
        if user == "auto":
            account = pwd.getpwuid(os.stat(executable).st_uid)
        else:
            account = pwd.getpwnam(user)
    except (ImportError, KeyError, OSError):
        raise ValueError("Windows interop user must be auto or an existing non-root account") from None
    if account.pw_uid == 0:
        raise ValueError("Windows interop user must not be root")
    if os.geteuid() == account.pw_uid:
        return []
    if not _account_can_execute(account, executable):
        raise ValueError(
            f"Windows interop user {account.pw_name} cannot execute {executable}; "
            "set [os_control].windows_interop_user to auto or to the account that owns it")
    return ["sudo", "-n", "-u", account.pw_name, "--"]


def _windows_interop_json(url, method, data, timeout):
    if not isinstance(url, str) or any(ord(char) < 33 or char in '\"\\' for char in url):
        raise ValueError("Windows interop requires a valid loopback HTTP URL")
    parsed = urllib.parse.urlsplit(url)
    host = parsed.hostname
    try:
        loopback = host == "localhost" or ipaddress.ip_address(host).is_loopback
    except ValueError:
        loopback = False
    if (parsed.scheme not in ("http", "https") or not loopback
            or parsed.username is not None or parsed.password is not None
            or parsed.fragment or parsed.port == 0):
        raise ValueError("Windows interop requires a loopback HTTP URL without credentials or fragment")
    if (not isinstance(method, str) or not method.isascii() or not method.isalpha()
            or not isinstance(timeout, (int, float)) or isinstance(timeout, bool)
            or not math.isfinite(timeout) or not 0 < timeout <= 2147483):
        raise ValueError("Windows interop requires a valid HTTP method and finite positive timeout")
    request = {"url": url, "method": method, "timeout_ms": math.ceil(timeout * 1000),
               "body": None if data is None else json.dumps(data)}
    executable = os.environ.get("MIOS_WINDOWS_PWSH") or \
        "/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe"
    argv = windows_interop_prefix(executable) + [
        executable, "-NoLogo", "-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden",
        "-EncodedCommand", _WINDOWS_HTTP_COMMAND]
    try:
        result = subprocess.run(
            argv,
            input=json.dumps(request), capture_output=True, text=True, encoding="utf-8",
            timeout=timeout, shell=False, check=False)
    except subprocess.TimeoutExpired:
        raise TimeoutError("Windows interop executor request timed out") from None
    except OSError:
        raise ValueError("Windows interop executor transport is unavailable") from None
    if result.returncode != 0:
        raise ValueError("Windows interop executor request failed")
    try:
        envelope = json.loads(result.stdout)
        if not isinstance(envelope, dict) or type(envelope.get("status")) is not int:
            raise ValueError()
        if not isinstance(envelope.get("body"), str):
            raise ValueError()
    except (ValueError, TypeError):
        # Never echo a remote body or subprocess stderr into an action result.
        raise ValueError("Windows interop executor returned an invalid response") from None
    if not 200 <= envelope["status"] < 300:
        raise ValueError(f"executor HTTP status {envelope['status']}")
    try:
        return json.loads(envelope["body"])
    except ValueError:
        raise ValueError("Windows interop executor returned invalid JSON") from None


def _request_json(url, method="GET", data=None, timeout=15):
    if executor_transport() == "windows-interop":
        return _windows_interop_json(url, method, data, timeout)
    payload = None if data is None else json.dumps(data).encode("utf-8")
    headers = {} if payload is None else {"Content-Type": "application/json"}
    req = urllib.request.Request(url, data=payload, method=method, headers=headers)
    with urllib.request.urlopen(req, timeout=timeout) as response:
        if not 200 <= response.status < 300:
            raise ValueError(f"executor HTTP status {response.status}")
        body = json.loads(response.read().decode("utf-8"))
    return body


def request_json(url, method="GET", data=None, timeout=15, required=None):
    return require_verdict(_request_json(url, method, data, timeout), required)


def request_launch(url, data, timeout=45):
    """Preserve dispatch evidence separately from the broker's window verdict.

    Only this launch-specific contract accepts an unconfirmed dispatch. Generic
    reads/actions retain require_verdict, and callers must inspect confirmed.
    An absent or contradictory receipt is unknown, never a confirmed failure.
    """
    body = _request_json(url, "POST", data, timeout)
    if not isinstance(body, dict):
        raise ValueError("executor launch receipt must be an object")
    if type(body.get("fired")) is not bool or type(body.get("launched")) is not bool:
        raise ValueError("executor launch receipt requires literal booleans")
    fired, launched = body["fired"], body["launched"]
    if launched and not fired:
        raise ValueError("executor window verdict contradicts dispatch")
    for key in ("ok", "success", "verified"):
        if key in body and (type(body[key]) is not bool or (launched and not body[key])):
            raise ValueError("executor launch verdict is contradictory")
    nested = body.get("verdict")
    if nested is not None:
        if not isinstance(nested, dict):
            raise ValueError("executor nested launch verdict must be an object")
        if "launched" in nested and (type(nested["launched"]) is not bool
                                    or nested["launched"] != launched):
            raise ValueError("executor nested launch verdict is contradictory")
    if (launched and body.get("error")) or (fired and body.get("fire_error")):
        raise ValueError("executor launch error contradicts its verdict")
    unresolved = body.get("failure_kind") == "unresolved"
    empty = (body.get("target") == "" and body.get("resolution") == "empty"
             and body.get("native_error_code") is None)
    name_miss = (isinstance(body.get("target"), str) and bool(body["target"])
                 and body.get("resolution") == "unresolved_name"
                 and type(body.get("native_error_code")) is int
                 and body["native_error_code"] == 2)
    if unresolved and (fired or launched or not (empty or name_miss)):
        raise ValueError("executor unresolved verdict contradicts dispatch or resolution")
    return dict(body, dispatched=fired, confirmed=launched,
                status="confirmed" if launched else
                       "dispatched_unconfirmed" if fired else
                       "unresolved" if unresolved else "not_dispatched")


def main():
    if len(sys.argv) == 2 and sys.argv[1] == "endpoint":
        print(executor_endpoint())
    elif len(sys.argv) == 2 and sys.argv[1] == "health":
        request_json(executor_endpoint() + "/health", timeout=3, required="ok")
    else:
        raise ValueError("usage: mios_oscontrol_client.py endpoint|health")


if __name__ == "__main__":
    try:
        main()
    except Exception as error:
        # Do not echo remote error bodies, URLs with credentials or request payloads.
        print(f"OS-control contract failed: {type(error).__name__}", file=sys.stderr)
        sys.exit(1)
