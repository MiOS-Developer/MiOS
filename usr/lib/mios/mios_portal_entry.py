"""Resolve the shared Portal separately from the local operator endpoint."""
import json
import os
import re
import stat
import subprocess
import sys

_SERVICE = r"[a-z0-9](?:[a-z0-9-]*[a-z0-9])?"
_SUFFIX = rf"(?:{_SERVICE}\.)+ts\.net"


def _url(service, suffix):
    if isinstance(service, str) and isinstance(suffix, str) and re.fullmatch(_SERVICE, service):
        suffix = suffix.removesuffix(".")
        if re.fullmatch(_SUFFIX, suffix):
            return f"https://{service}.{suffix}/login"
    return ""


def _projection(path, service):
    try:
        fd = os.open(path, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK)
        with os.fdopen(fd, encoding="utf-8") as source:
            info = os.fstat(source.fileno())
            if info.st_uid != 0 or info.st_mode & 0o022 or not stat.S_ISREG(info.st_mode):
                return ""
            val = json.loads(source.read(65536))["sign_in"]
        match = re.fullmatch(rf"https://({re.escape(service)})\.({_SUFFIX})/?", val)
        return _url(*match.groups()) if match else ""
    except (OSError, KeyError, TypeError, ValueError):
        return ""


def portal_entry(discover=False):
    """Use the host's trusted settings, never browser headers or user-layer URLs."""
    import mios_toml
    try:
        host = mios_toml.load_host()
        gateway = host["mcp"]["gateway"]
        service = gateway["sign_in"]
        direct = _projection(gateway["settings"], service)
        if direct or not discover:
            return direct
        # The Windows client is the Tailscale node for WSL.
        windows_cli = host.get("tailscale", {}).get("status", {}).get("windows_cli")
        choices = ["/usr/bin/tailscale"]
        if os.path.isfile("/proc/sys/kernel/osrelease"):
            with open("/proc/sys/kernel/osrelease", encoding="utf-8") as release:
                if "microsoft" in release.read().lower() and isinstance(windows_cli, str) and windows_cli.startswith("/mnt/c/"):
                    choices.append(windows_cli)
        for cli in choices:
            try:
                result = subprocess.run([cli, "status", "--json"], check=True, capture_output=True, timeout=2)
                state = json.loads(result.stdout)
                if state.get("BackendState") == "Running":
                    current = state.get("CurrentTailnet") or {}
                    found = _url(service, current.get("MagicDNSSuffix") or state.get("MagicDNSSuffix"))
                    if found:
                        return found
            except (OSError, ValueError, subprocess.SubprocessError):
                continue
    except (OSError, KeyError, TypeError, ValueError):
        pass
    return ""


if __name__ == "__main__":
    print(portal_entry(discover="--discover" in sys.argv[1:]))
