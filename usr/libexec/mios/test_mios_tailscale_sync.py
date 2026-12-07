#!/usr/bin/env python3
# AI-hint: Two-sided controls for mios-tailscale-sync -- SSOT [tailscale] is actually applied with `tailscale set`, the exit node is the first online peer from exit_nodes that offers one, else cleared, and a health gate drops an exit node worse than the direct uplink.
# AI-related: usr/libexec/mios/mios-tailscale-sync, usr/share/mios/mios.toml, mios-tailscale-sync.timer
# AI-functions: load_sync, run_sync, check_enrolls, TestTailscaleSync
"""WHEN mios-tailscale-sync runs THE SYSTEM SHALL apply [tailscale] to the live
node, and route through the first exit_nodes peer that is online and offers
itself as an exit node -- clearing the exit node when none does.

Every integration check pins subprocesses to its private fake executables:
`status --json` serves a fixture tailnet, `set` records its argv. A denied fake
is a test failure, never permission to search PATH for a real command. Run this
suite as an unprivileged user in disposable MiOS-DEV, never on a live host.
Ambient MIOS_* is scrubbed and the SSOT layers are scratch files.

Negative control: the pre-fix script (HEAD of the file before this change
built a `tailscale up` command and never ran it) fails the same apply check.
"""
from __future__ import annotations

from contextlib import contextmanager
import importlib.machinery
import importlib.util
import inspect
import json
import os
import subprocess
import sys
import tempfile
import unittest

_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.path.normpath(os.path.join(_HERE, "..", "..", ".."))
_SCRIPT = os.path.join(_ROOT, "usr", "libexec", "mios", "mios-tailscale-sync")
_PRE_FIX = "150b5b461"
# The script before enrollment existed: it only printed "run: tailscale up".
_PRE_ENROLL = "46c4fe9"

_FAKE = """#!/bin/sh
case " $* " in *" debug prefs "*) cat "$FAKE_PREFS" 2>/dev/null || echo '{}'; exit 0;; esac
case " $* " in *" serve status "*) cat "$FAKE_SERVE" 2>/dev/null || echo '{}'; exit "${FAKE_SERVE_RC:-0}";; esac
case " $* " in *" status "*) cat "$FAKE_STATUS"; exit 0;; esac
for a in "$@"; do
  case "$a" in --auth-key=file:*) cat "${a#--auth-key=file:}" > "$FAKE_DIR/seen-key";; esac
done
printf '%s\\n' "$*" >> "$FAKE_LOG"
"""
# A direct probe (-I <uplink>) answers from ping-direct; any other probe goes
# through the exit node the last `tailscale set` applied (ping-<ip>).
_FAKE_PING = """#!/bin/sh
case " $* " in *" -I uplink0 "*) cat "$FAKE_DIR/ping-direct"; exit 0;; esac
ip=$(tail -n1 "$FAKE_LOG" | sed -n 's/.*--exit-node=\\([0-9.]*\\).*/\\1/p')
cat "$FAKE_DIR/ping-$ip" 2>/dev/null
"""
_FAKE_IP = """#!/bin/sh
cat "$FAKE_DIR/routes.json"
"""
_FAKE_SYSTEMCTL = """#!/bin/sh
printf 'systemctl %s\\n' "$*" >> "$FAKE_LOG"
"""
_ROUTES = [{"dst": "default", "dev": "tether0", "metric": 900},
           {"dst": "default", "dev": "uplink0", "metric": 600}]


def setUpModule():
    if os.geteuid() == 0:
        raise RuntimeError("Tailscale tests refuse UID 0; use an unprivileged disposable MiOS-DEV")


def _install_fixture_guard(bindir, failure_file):
    """Installed before the candidate is imported, in its disposable child only."""
    import ipaddress
    import os
    import subprocess
    import sys

    class FixtureIsolationFailure(BaseException):
        pass

    def refuse(reason):
        message = "MiOS fixture isolation failed: " + reason
        with open(failure_file, "w") as stream:
            stream.write(message)
        raise FixtureIsolationFailure(message)

    fixtures = {name: os.path.join(bindir, name)
                for name in ("tailscale", "ping", "ip", "systemctl")}
    # This one native helper is read-only, and only its exact JSON-view command
    # is allowed. No arbitrary resolver verb or PATH-selected executable runs.
    resolver = "/usr/bin/mios-resolver"
    resolver_args = ["--require-mons-layer-normalization", "--emit=json"]
    allowed = set(fixtures.values()) | {resolver}
    original_popen = subprocess.Popen

    def guarded_popen(args, *positional, **kwargs):
        if kwargs.get("shell") or isinstance(args, (str, bytes, os.PathLike)) or not args:
            refuse("shell or non-vector subprocess request")
        argv = list(args)
        program = os.fsdecode(argv[0])
        name = os.path.basename(program)
        if name in fixtures and program in (name, fixtures[name]):
            executable = fixtures[name]
        elif program == resolver and argv[1:] == resolver_args:
            executable = resolver
        else:
            refuse("subprocess outside the private fixtures")
        if kwargs.get("executable") not in (None, program, executable):
            refuse("executable override escaped its fixture")
        argv[0] = executable
        kwargs["executable"] = executable
        try:
            return original_popen(argv, *positional, **kwargs)
        except OSError:
            # EACCES (including fapolicyd) must not become a production helper's
            # caught error followed by another attempt at a real host command.
            refuse("fixture or read-only resolver could not execute")

    def audit(event, values):
        if event in ("subprocess.Popen", "os.exec", "os.posix_spawn"):
            executable = os.fsdecode(values[0])
            if executable not in allowed:
                refuse("direct process creation escaped its fixture")
            if executable == resolver and list(values[1])[1:] != resolver_args:
                refuse("read-only resolver command changed")
        elif event == "os.system":
            refuse("direct shell execution")
        elif event == "socket.connect":
            address = values[1]
            try:
                loopback = isinstance(address, tuple) and ipaddress.ip_address(address[0]).is_loopback
            except ValueError:
                loopback = False
            if not loopback:
                refuse("connection outside loopback HTTP fixtures")

    subprocess.Popen = guarded_popen
    sys.addaudithook(audit)


def _ping_summary(loss: float, rtt: float | None) -> str:
    out = f"--- probe ping statistics ---\n10 packets transmitted, {10 - int(loss / 10)} received, {loss:g}% packet loss, time 1800ms\n"
    return out + (f"rtt min/avg/max/mdev = 1.0/{rtt:g}/{rtt * 2:g}/1.0 ms\n" if rtt is not None else "")


def _peer(name: str, ip: str, online: bool, exit_opt: bool) -> dict:
    return {"HostName": name, "DNSName": f"{name}.tail0000.ts.net.",
            "TailscaleIPs": [ip, "fd7a:115c:a1e0::1"], "Online": online,
            "ExitNodeOption": exit_opt}


@contextmanager
def private_script(source: str):
    """Keep mutations off the source mount and resolve helpers from the candidate source tree."""
    with tempfile.TemporaryDirectory(prefix="mios-tailscale-script-") as root:
        script_dir = os.path.join(root, "usr", "libexec", "mios")
        os.makedirs(script_dir)
        os.makedirs(os.path.join(root, "usr", "lib"))
        os.symlink(os.path.join(_ROOT, "usr", "lib", "mios"),
                   os.path.join(root, "usr", "lib", "mios"))
        script = os.path.join(script_dir, "mios-tailscale-sync")
        with open(script, "w") as f:
            f.write(source)
        yield script


def load_sync(path: str):
    loader = importlib.machinery.SourceFileLoader("mios_tailscale_sync_ut", path)
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


def run_sync(script: str, toml: str, peers: dict, state: str = "Running",
             host_dropin: str = "", pings: dict | None = None,
             cooling: dict | None = None, out: dict | None = None,
             active_exit: str = "", args: tuple[str, ...] = (),
             extra_env: dict | None = None, operator: str = "",
             module_patch: dict | None = None, module_code: str = "",
             status_patch: dict | None = None) -> list[str]:
    """Run `script` under a fake tailscale; return the argv lines `set` recorded.
    `host_dropin` becomes a host-tier mios.d fragment over the vendor layer;
    `pings` maps "direct" or an exit-node IP to (loss %, avg RTT ms or None);
    `cooling` seeds the health state file and `out["state"]` receives it;
    `active_exit` is the exit node the fake reports as already in use;
    `args` are the script's arguments, `extra_env` is added to its environment
    and `out["seen_key"]` receives what an --auth-key=file: held at call time.
    `operator` is the operator's (user) tier text; `module_patch` sets module
    constants before main() runs and `module_code` (a PLANT) runs against it as `m`.
    `status_patch` merges into the fake `status --json` (its "Self" into Self)."""
    setUpModule()
    with tempfile.TemporaryDirectory() as tmp:
        bindir = os.path.join(tmp, "bin")
        os.mkdir(bindir)
        for name, body in (("tailscale", _FAKE), ("ping", _FAKE_PING), ("ip", _FAKE_IP),
                           ("systemctl", _FAKE_SYSTEMCTL)):
            with open(os.path.join(bindir, name), "w") as f:
                f.write(body)
            os.chmod(os.path.join(bindir, name), 0o755)
        with open(os.path.join(tmp, "routes.json"), "w") as f:
            json.dump(_ROUTES, f)
        for key, (loss, rtt) in (pings or {}).items():
            with open(os.path.join(tmp, f"ping-{key}"), "w") as f:
                f.write(_ping_summary(loss, rtt))
        state_path = os.path.join(tmp, "run", "exit-health.json")
        if cooling is not None:
            os.makedirs(os.path.dirname(state_path))
            with open(state_path, "w") as f:
                json.dump(cooling, f)
        toml = toml.replace("@STATE@", state_path)
        status = os.path.join(tmp, "status.json")
        with open(status, "w") as f:
            snapshot = {"BackendState": state, "Peer": peers,
                        "Self": {"DNSName": "blade.tail0000.ts.net."}}
            if active_exit:
                snapshot["ExitNodeStatus"] = {"Online": True, "TailscaleIPs": [f"{active_exit}/32"]}
            for key, value in (status_patch or {}).items():
                if key == "Self":
                    snapshot["Self"].update(value)
                else:
                    snapshot[key] = value
            json.dump(snapshot, f)
        vendor = os.path.join(tmp, "vendor.toml")
        with open(vendor, "w") as f:
            f.write(toml)
        host_d = os.path.join(tmp, "host.d")
        os.mkdir(host_d)
        if host_dropin:
            with open(os.path.join(host_d, "60-tailscale.toml"), "w") as f:
                f.write(host_dropin)
        log = os.path.join(tmp, "set.log")
        if operator:
            with open(os.path.join(tmp, "absent-user.toml"), "w") as f:
                f.write(operator)
        patches = "".join(f"m.{k} = {v!r}\n" for k, v in (module_patch or {}).items())
        failure_file = os.path.join(tmp, "fixture-isolation-failure")
        driver = (
            inspect.getsource(_install_fixture_guard) + "\n"
            f"_install_fixture_guard({bindir!r}, {failure_file!r})\n"
            "import sys\n"
            f"sys.argv = [{script!r}, *{list(args)!r}]\n"
            "import importlib.machinery, importlib.util\n"
            f"l = importlib.machinery.SourceFileLoader('s', {script!r})\n"
            "m = importlib.util.module_from_spec(importlib.util.spec_from_loader('s', l))\n"
            "l.exec_module(m)\n"
            # mios-tailscale-sync.service runs the sync as root, a system caller: operator_view
            # takes only [security.operator_tier]'s values / lines / toggles from the operator
            # tier. Pin that path so a run does not depend on the test runner's uid -- a uid at
            # or above UID_MIN is a human caller, whose own tier merges in full. Revisions that
            # predate the shared resolver have no mios_toml to pin.
            "if hasattr(m, 'mios_toml'):\n"
            "    m.mios_toml._uid_min = lambda *_a, **_k: 1 << 31\n"
            # Only the pre-fix script reads these; the fix resolves the env layers.
            f"m.VENDOR_TOML = {vendor!r}\n"
            f"m.HOST_TOML = {os.path.join(tmp, 'absent.toml')!r}\n"
            + patches + module_code + "\n"
            "sys.exit(m.main())\n")
        env = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_")}
        # Shell fixtures need cat/tail/sed. The child pins every subprocess to
        # an absolute private fake, so these PATH entries cannot supply tailscale.
        env.update(PATH=bindir + ":/usr/bin:/bin", FAKE_STATUS=status, FAKE_LOG=log, FAKE_DIR=tmp,
                   MIOS_VENDOR_TOML=vendor, MIOS_VENDOR_TOML_D=os.path.join(tmp, "vendor.d"),
                   MIOS_HOST_TOML=os.path.join(tmp, "absent.toml"), MIOS_HOST_TOML_D=host_d,
                   MIOS_USER_TOML=os.path.join(tmp, "absent-user.toml"),
                   MIOS_USER_TOML_D=os.path.join(tmp, "user.d"))
        env.pop("TS_AUTHKEY", None)
        env.update(extra_env or {})
        done = subprocess.run([sys.executable, "-I", "-c", driver], env=env,
                              capture_output=True, text=True, timeout=60)
        if out is not None:
            out["rc"], out["log"] = done.returncode, done.stdout
        if os.path.exists(failure_file):
            with open(failure_file) as failure:
                raise AssertionError(failure.read())
        seen = os.path.join(tmp, "seen-key")
        if out is not None and os.path.exists(seen):
            with open(seen) as f:
                out["seen_key"] = f.read()
        if out is not None and os.path.exists(state_path):
            with open(state_path) as f:
                out["state"] = json.load(f)
        if not os.path.exists(log):
            return []
        with open(log) as f:
            return f.read().splitlines()


_BASE = """[security.operator_tier]
values = ["identity.default_password", "portal.password", "ttyd.auth_pass"]
toggles = ["tailscale.serve.enabled", "tailscale.serve.routes.*.enabled"]
[tailscale]
enabled = true
accept_routes = true
accept_dns = true
advertise_routes = ""
"""
_PREFS = _BASE + 'exit_nodes = ["node-a", "node-b"]\nexit_node_allow_lan_access = true\n'
_HEALTH = _PREFS + """[tailscale.exit_node_health]
enabled = true
probe = "192.0.2.1"
count = 10
interval_s = 0.2
max_extra_loss_pct = 10
max_extra_rtt_ms = 150
cooldown_s = 1800
state = "@STATE@"
"""
_PIXEL, _NODE_B = "100.64.0.127", "100.64.0.120"
_BOTH = {"a": _peer("node-a", _PIXEL, True, True), "b": _peer("node-b", _NODE_B, True, True)}
_KEEP = "is_worse = exit_is_worse(direct, via_exit, health)"
_STANDBY = 'if direct[0] <= health["max_extra_loss_pct"]:'


class TestFixtureIsolation(unittest.TestCase):
    """Reproduce denied-fake and explicit-fallback escapes without a real daemon."""

    def test_private_fake_wins_even_when_path_points_to_a_canary(self):
        with tempfile.TemporaryDirectory() as directory:
            marker = os.path.join(directory, "escaped")
            canary = os.path.join(directory, "tailscale")
            with open(canary, "w") as stream:
                stream.write(f"#!/bin/sh\nprintf escaped > {marker!r}\n")
            os.chmod(canary, 0o755)
            calls = run_sync(_SCRIPT, _BASE, {},
                             extra_env={"PATH": directory + ":/usr/bin:/bin"})
            self.assertEqual(len(calls), 1)
            self.assertTrue(calls[0].startswith("set "), calls)
            self.assertFalse(os.path.exists(marker))

    def test_denied_fake_is_fatal_instead_of_falling_through(self):
        code = ("import os\n"
                "fixture = os.path.join(os.environ['FAKE_DIR'], 'bin', 'tailscale')\n"
                "os.chmod(fixture, 0)\n"
                "m.find_tailscale = lambda: fixture\n")
        with self.assertRaisesRegex(AssertionError, "fixture.*could not execute"):
            run_sync(_SCRIPT, _BASE, {}, module_code=code)

    def test_absolute_real_command_is_refused_before_execution(self):
        with self.assertRaisesRegex(AssertionError, "outside the private fixtures"):
            run_sync(_SCRIPT, _BASE, {}, module_code=
                     "m.subprocess.run(['/usr/bin/tailscale', 'set', '--shields-up'])\n")

    def test_executable_override_is_refused_before_execution(self):
        with self.assertRaisesRegex(AssertionError, "executable override"):
            run_sync(_SCRIPT, _BASE, {}, module_code=
                     "m.subprocess.run(['tailscale'], executable='/usr/bin/tailscale')\n")

    def test_direct_shell_bypass_is_refused(self):
        with self.assertRaisesRegex(AssertionError, "direct shell execution"):
            run_sync(_SCRIPT, _BASE, {}, module_code=
                     "import os\nos.system('/usr/bin/tailscale set --shields-up')\n")

    def test_real_daemon_socket_is_refused(self):
        with self.assertRaisesRegex(AssertionError, "outside loopback HTTP fixtures"):
            run_sync(_SCRIPT, _BASE, {}, module_code=
                     "import socket\nsocket.socket(socket.AF_UNIX).connect('/run/tailscale/tailscaled.sock')\n")

    def test_root_caller_is_refused_before_starting_a_fixture(self):
        from unittest import mock
        with mock.patch.object(os, "geteuid", return_value=0):
            with self.assertRaisesRegex(RuntimeError, "refuse UID 0"):
                run_sync(_SCRIPT, _BASE, {})


def check_applies(script: str) -> str | None:
    """None when `script` applies SSOT with `tailscale set`; else the defect."""
    peers = {"a": _peer("node-a", "100.64.0.127", True, True)}
    calls = run_sync(script, _PREFS, peers)
    if not calls:
        return "no tailscale invocation besides status: SSOT is never applied"
    want = "set --accept-routes=true --accept-dns=true --advertise-routes= " \
           "--exit-node=100.64.0.127 --exit-node-allow-lan-access=true"
    if calls != [want]:
        return f"applied {calls!r}, expected [{want!r}]"
    return None


_LOADER = "mios_toml.operator_view()[0]"
_MONOLITHS_ONLY = 'mios_toml.load_merged(layers=[os.environ["MIOS_VENDOR_TOML"], os.environ["MIOS_HOST_TOML"]])'


def check_host_dropin(script: str) -> str | None:
    """None when a host mios.d fragment's exit_nodes reach `tailscale set`."""
    peers = {"a": _peer("node-b", "100.64.0.120", True, True)}
    calls = run_sync(script, _BASE, peers, host_dropin='[tailscale]\nexit_nodes = ["node-b"]\n')
    if len(calls) != 1 or "--exit-node=100.64.0.120" not in calls[0]:
        return f"host mios.d drop-in ignored: applied {calls!r}"
    return None


def check_health_gate(script: str) -> str | None:
    """None when an exit node worse than the direct uplink is cooled down and
    the next preference is tried."""
    out: dict = {}
    calls = run_sync(script, _HEALTH, _BOTH, out=out, active_exit=_PIXEL,
                     pings={"direct": (0, 25), _PIXEL: (33, 500), _NODE_B: (0, 60)})
    exits = [c.split("--exit-node=")[1].split()[0] for c in calls if "--exit-node=" in c]
    if exits != [_PIXEL, _NODE_B]:
        return f"worse exit node kept: applied exit nodes {exits!r}"
    if _PIXEL not in out.get("state", {}):
        return f"no cooldown recorded: {out.get('state')!r}"
    return None


def check_standby(script: str) -> str | None:
    """None when a healthy direct uplink leaves the exit nodes untried."""
    calls = run_sync(script, _HEALTH, _BOTH, pings={"direct": (0, 25), _PIXEL: (0, 60)})
    if any(f"--exit-node={ip}" in c for c in calls for ip in (_PIXEL, _NODE_B)):
        return f"exit node trialled on a healthy uplink: {calls!r}"
    if len(calls) != 1 or "--exit-node= " not in calls[0] + " ":
        return f"standby did not apply the cleared exit node: {calls!r}"
    return None


# The cloud overlay's launch parameters, as [deployment.cloud.overlay.tailscale] sets them.
_CLOUD = _BASE + """hostname = "mios-cloud"
advertise_exit_node = true
shields_up = true
"""
_KEY = "tskey-auth-UNITTEST0000-notarealkey"


def check_enrolls(script: str) -> str | None:
    """None when a logged-out node with a key file is enrolled through
    `up --auth-key=file:` carrying the SSOT launch parameters."""
    with tempfile.TemporaryDirectory() as d:
        key = os.path.join(d, "authkey")
        with open(key, "w") as f:
            f.write(_KEY)
        out: dict = {}
        calls = run_sync(script, _CLOUD + f'auth_key_file = "{key}"\n', {},
                         state="NeedsLogin", out=out)
    ups = [c for c in calls if c.startswith("up ")]
    if not ups:
        return f"logged-out node never enrolled: {calls!r}"
    want = ("--reset", f"--auth-key=file:{key}", "--hostname=mios-cloud",
            "--advertise-exit-node=true", "--shields-up=true", "--accept-dns=")
    missing = [w for w in want if w not in ups[0]]
    if missing:
        return f"enrollment lacks {missing}: {ups[0]!r}"
    if out.get("seen_key") != _KEY:
        return f"key file not readable at enrollment: {out.get('seen_key')!r}"
    return None


# The API, faked inside the real script: urlopen records the request it was handed
# (url, method, headers, JSON body) to $FAKE_DIR/mint.json and answers with a key,
# or with HTTP 401 when FAKE_MINT=refuse. Nothing reaches the network.
_MINTED = "tskey-auth-kMINTED0000-notarealkey"
_MINT_FAKE = f"""
import io as _io, json as _j, os as _o, urllib.error as _ue
def _fake_urlopen(req, timeout=None):
    rec = {{"url": req.full_url, "method": req.get_method(), "timeout": timeout,
           "headers": {{k.lower(): v for k, v in req.header_items()}},
           "body": _j.loads(req.data.decode("utf-8"))}}
    with open(_o.path.join(_o.environ["FAKE_DIR"], "mint.json"), "w") as f:
        _j.dump(rec, f)
    if _o.environ.get("FAKE_MINT") == "refuse":
        raise _ue.HTTPError(req.full_url, 401, "Unauthorized", {{}},
                            _io.BytesIO(b'{{"message": "API token invalid"}}'))
    return _io.BytesIO(_j.dumps({{"key": {_MINTED!r}, "id": "k0"}}).encode())
m.urllib.request.urlopen = _fake_urlopen
"""
_MINT = """[tailscale.auth_key_mint]
enabled = true
api = "https://api.example.test/api/v2"
tailnet = "-"
ephemeral = true
preauthorized = true
reusable = false
expiry_s = 300
tags = []
description = "mios-cloud"
token_file = ""
timeout_s = 20
"""


class TestAuthKeyMint(unittest.TestCase):
    """WHEN a logged-out node has no pre-auth key and [tailscale.auth_key_mint] is
    enabled THE SYSTEM SHALL mint a one-use ephemeral preauthorized key from the
    API, carrying no credential of its own unless a private token_file names one,
    and enroll with it from a removed 0600 file -- never on a command line."""

    def _mint(self, toml: str, env: dict | None = None, operator: str = "",
              state: str = "NeedsLogin") -> tuple[list[str], dict, dict]:
        out: dict = {}
        with tempfile.TemporaryDirectory() as d:
            env = {k: v.replace("@D@", d) for k, v in (env or {}).items()}
            toml = toml.replace("@D@", d)
            for name, mode in (("token", 0o600), ("open-token", 0o644)):
                path = os.path.join(d, name)
                with open(path, "w") as f:
                    f.write("tskey-api-UNITTEST-notarealtoken\n")
                os.chmod(path, mode)
            rec_holder: dict = {}
            code = _MINT_FAKE + (
                "import atexit as _a, shutil as _s\n"
                f"_a.register(lambda: _o.path.exists(_o.path.join(_o.environ['FAKE_DIR'], 'mint.json')) and "
                f"_s.copy(_o.path.join(_o.environ['FAKE_DIR'], 'mint.json'), {os.path.join(d, 'mint.json')!r}))\n")
            calls = run_sync(_SCRIPT, toml, {}, state=state, out=out, extra_env=env,
                             operator=operator, module_code=code)
            rec_path = os.path.join(d, "mint.json")
            if os.path.exists(rec_path):
                with open(rec_path) as f:
                    rec_holder = json.load(f)
        return calls, out, rec_holder

    def test_logged_out_node_enrolls_with_a_minted_one_use_key(self) -> None:
        calls, out, rec = self._mint(_CLOUD + _MINT)
        ups = [c for c in calls if c.startswith("up ")]
        self.assertEqual(len(ups), 1, calls)
        self.assertNotIn(_MINTED, ups[0])                 # never on the command line
        self.assertEqual(out.get("seen_key"), _MINTED)    # tailscale read it from the file
        tmp_key = ups[0].split("--auth-key=file:", 1)[1].split()[0]
        self.assertFalse(os.path.exists(tmp_key), f"minted key left at {tmp_key}")
        self.assertEqual(rec["method"], "POST")
        self.assertEqual(rec["url"], "https://api.example.test/api/v2/tailnet/-/keys")
        self.assertEqual(rec["body"], {
            "capabilities": {"devices": {"create": {
                "reusable": False, "ephemeral": True, "preauthorized": True, "tags": []}}},
            "expirySeconds": 300, "description": "mios-cloud"})
        self.assertNotIn("authorization", rec["headers"])  # the egress proxy adds the token

    def test_disabled_mint_never_calls_the_api(self) -> None:
        calls, _, rec = self._mint(_CLOUD + _MINT.replace("enabled = true", "enabled = false"))
        self.assertEqual(rec, {})
        self.assertEqual([c for c in calls if c.startswith("up ")], [])

    def test_a_key_file_or_environment_key_is_used_before_minting(self) -> None:
        calls, out, rec = self._mint(_CLOUD + _MINT, env={"MIOS_TAILSCALE_AUTHKEY": _KEY})
        self.assertEqual(rec, {}, "minted although a key was supplied")
        self.assertEqual(out.get("seen_key"), _KEY)

    def test_a_running_node_never_mints(self) -> None:
        calls, _, rec = self._mint(_CLOUD + _MINT, state="Running")
        self.assertEqual(rec, {})
        self.assertEqual([c for c in calls if c.startswith("up ")], [])

    def test_a_refused_mint_leaves_the_node_logged_out(self) -> None:
        calls, out, rec = self._mint(_CLOUD + _MINT, env={"FAKE_MINT": "refuse"})
        self.assertEqual(rec.get("method"), "POST")       # it asked
        self.assertEqual([c for c in calls if c.startswith("up ")], [], calls)
        self.assertNotIn("seen_key", out)

    def test_a_private_token_file_is_sent_as_bearer_and_an_open_one_refused(self) -> None:
        _, out, rec = self._mint(_CLOUD + _MINT.replace('token_file = ""', 'token_file = "@D@/token"'))
        self.assertEqual(rec["headers"].get("authorization"), "Bearer tskey-api-UNITTEST-notarealtoken")
        self.assertEqual(out.get("seen_key"), _MINTED)
        calls, out, rec = self._mint(_CLOUD + _MINT.replace('token_file = ""', 'token_file = "@D@/open-token"'))
        self.assertEqual(rec, {}, "a group/world-readable token file was used")
        self.assertEqual([c for c in calls if c.startswith("up ")], [])

    def test_a_non_https_api_or_bad_expiry_mints_nothing(self) -> None:
        for bad in (_MINT.replace("https://api.example.test", "http://api.example.test"),
                    _MINT.replace("expiry_s = 300", "expiry_s = 0"),
                    _MINT.replace("expiry_s = 300", 'expiry_s = "soon"')):
            calls, _, rec = self._mint(_CLOUD + bad)
            self.assertEqual(rec, {}, bad)
            self.assertEqual([c for c in calls if c.startswith("up ")], [])

    def test_an_enrollment_that_times_out_fails_cleanly(self) -> None:
        """Found live: a proxy that refuses the control protocol's upgrade leaves `tailscale up`
        hanging; the sync must report it and exit non-zero, not end in a traceback."""
        out: dict = {}
        code = _MINT_FAKE + (
            "import subprocess as _sp\n"
            "_real_run = m.subprocess.run\n"
            "def _hang(cmd, *a, **k):\n"
            "    if ' up ' in ' ' + ' '.join(cmd) + ' ':\n"
            "        raise _sp.TimeoutExpired(cmd, k.get('timeout'))\n"
            "    return _real_run(cmd, *a, **k)\n"
            "m.subprocess.run = _hang\n"
            "import sys as _s\n")
        with tempfile.TemporaryDirectory() as d:
            log = os.path.join(d, "run.log")
            code += f"_s.stdout = open({log!r}, 'w', buffering=1)\n_s.stderr = _s.stdout\n"
            run_sync(_SCRIPT, _CLOUD + _MINT, {}, state="NeedsLogin", out=out, module_code=code)
            with open(log, encoding="utf-8") as fh:
                text = fh.read()
        self.assertIn("timed out after 120 s", text)
        self.assertNotIn("Traceback", text)

    def test_the_operator_tier_cannot_enable_minting_or_retarget_the_api(self) -> None:
        operator = ('[tailscale.auth_key_mint]\nenabled = true\n'
                    'api = "https://attacker.example.test/api/v2"\ntoken_file = "/etc/shadow"\n')
        calls, _, rec = self._mint(_CLOUD + _MINT.replace("enabled = true", "enabled = false"),
                                   operator=operator)
        self.assertEqual(rec, {}, "the operator tier turned minting on")
        calls, _, rec = self._mint(_CLOUD + _MINT, operator=operator)
        self.assertEqual(rec["url"], "https://api.example.test/api/v2/tailnet/-/keys")
        self.assertNotIn("authorization", rec["headers"])


class TestTailscaleSync(unittest.TestCase):
    def test_an_unknown_argument_applies_nothing(self):
        """An older copy of the script ignored the --share-project its newer unit passes and synced the node."""
        self.assertTrue(run_sync(_SCRIPT, _PREFS, {}), "the control run applies the mesh")
        for args in (("--help",), ("-h",), ("--no-such-option",), ("--no-such-option", "/run/x.json"),
                     ("status",), ("--dry-run=1",), ("--share-project",), ("--socket",)):
            self.assertEqual(run_sync(_SCRIPT, _PREFS, {}, args=args), [], args)

    def test_an_option_cannot_hide_an_unknown_flag_as_its_value(self):
        """A missing value must not consume a newer/unknown flag and fall through to live apply."""
        self.assertTrue(run_sync(_SCRIPT, _PREFS, {}), "the control run applies the mesh")
        for option in ("--socket", "--share-project", "--share-config", "--root", "--prefix", "--bind", "--port"):
            self.assertEqual(run_sync(_SCRIPT, _PREFS, {}, args=(option, "--no-such-option")), [], option)

    def test_applies_ssot_with_first_preference(self) -> None:
        self.assertIsNone(check_applies(_SCRIPT))

    def test_skips_peer_that_does_not_offer_exit_node(self) -> None:
        peers = {"a": _peer("node-a", "100.64.0.127", True, False),
                 "b": _peer("node-b", "100.64.0.120", True, True)}
        calls = run_sync(_SCRIPT, _PREFS, peers)
        self.assertEqual(len(calls), 1, calls)
        self.assertIn("--exit-node=100.64.0.120", calls[0])

    def test_clears_exit_node_when_none_usable(self) -> None:
        peers = {"a": _peer("node-a", "100.64.0.127", False, True),
                 "b": _peer("node-b", "100.64.0.120", True, False)}
        calls = run_sync(_SCRIPT, _PREFS, peers)
        self.assertEqual(len(calls), 1, calls)
        self.assertIn("--exit-node= ", calls[0] + " ")

    def test_no_preferences_leaves_exit_node_alone(self) -> None:
        calls = run_sync(_SCRIPT, _BASE, {"a": _peer("node-b", "100.64.0.120", True, True)})
        self.assertEqual(len(calls), 1, calls)
        self.assertNotIn("--exit-node", calls[0])

    def test_logged_out_node_is_not_reconfigured(self) -> None:
        calls = run_sync(_SCRIPT, _PREFS, {}, state="NeedsLogin")
        self.assertEqual(calls, [])

    def test_enrolls_from_key_file_with_launch_params(self) -> None:
        self.assertIsNone(check_enrolls(_SCRIPT))

    def test_enrolls_from_env_key_without_exposing_it(self) -> None:
        out: dict = {}
        calls = run_sync(_SCRIPT, _CLOUD, {}, state="NeedsLogin", out=out,
                         extra_env={"MIOS_TAILSCALE_AUTHKEY": _KEY})
        self.assertEqual(len(calls), 1, calls)
        self.assertTrue(calls[0].startswith("up --reset --auth-key=file:"), calls)
        self.assertNotIn(_KEY, calls[0])  # never on the command line
        self.assertEqual(out.get("seen_key"), _KEY)
        tmp_key = calls[0].split("--auth-key=file:", 1)[1].split()[0]
        self.assertFalse(os.path.exists(tmp_key), f"temporary key copy left at {tmp_key}")

    def test_socket_argument_addresses_tailscaled(self) -> None:
        calls = run_sync(_SCRIPT, _CLOUD, {}, args=("--socket=/run/ts/x.sock",))
        self.assertEqual(len(calls), 1, calls)
        self.assertTrue(calls[0].startswith("--socket=/run/ts/x.sock set "), calls)
        self.assertIn("--advertise-exit-node=true", calls[0])
        self.assertIn("--shields-up=true", calls[0])

    def test_unset_exit_node_and_shields_are_left_alone(self) -> None:
        calls = run_sync(_SCRIPT, _BASE, {})
        self.assertEqual(len(calls), 1, calls)
        for flag in ("--advertise-exit-node", "--shields-up", "--hostname"):
            self.assertNotIn(flag, calls[0])

    def test_exit_node_offer_is_withdrawn_only_while_using_one(self) -> None:
        offer = _PREFS + "advertise_exit_node = true\n"
        using = run_sync(_SCRIPT, offer, {"b": _peer("node-b", "100.64.0.120", True, True)})
        self.assertEqual(len(using), 1, using)
        self.assertIn("--advertise-exit-node=false", using[0])
        self.assertNotIn("--advertise-exit-node=true", using[0])
        self.assertIn("--exit-node=100.64.0.120", using[0])
        idle = run_sync(_SCRIPT, offer, {"b": _peer("node-b", "100.64.0.120", False, True)})
        self.assertEqual(len(idle), 1, idle)
        self.assertIn("--advertise-exit-node=true", idle[0])
        self.assertIn("--exit-node= ", idle[0] + " ")

    def test_hardware_name_comes_from_the_mainboard(self) -> None:
        loader = importlib.machinery.SourceFileLoader("ts_sync_names", _SCRIPT)
        module = importlib.util.module_from_spec(importlib.util.spec_from_loader(loader.name, loader))
        loader.exec_module(module)
        with tempfile.TemporaryDirectory() as root:
            tree = os.path.join(root, "model")
            for board, want in (("ROG CROSSHAIR X870E EXTREME", "mios-x870e"), ("B550 VISION D-P", "mios-b550"),
                                ("X570 Phantom Gaming-ITX/TB3", "mios-x570"), ("PRO Z690-A DDR4(MS-7D25)", "mios-z690"),
                                ("440BX Desktop Reference Platform", ""), ("", "")):
                with open(os.path.join(root, "board_name"), "w", encoding="utf-8") as fh:
                    fh.write(board + "\n")
                self.assertEqual(module.hardware_name(root, tree), want, board)
            with open(tree, "w", encoding="utf-8") as fh:
                fh.write("Raspberry Pi 5 Model B\x00")
            self.assertEqual(module.hardware_name(root, tree), "mios-raspberry-pi-5-model-b")

    def test_negative_pre_enrollment_script_never_enrolls(self) -> None:
        old = subprocess.run(["git", "-C", _ROOT, "show",
                              f"{_PRE_ENROLL}:usr/libexec/mios/mios-tailscale-sync"],
                             capture_output=True, text=True)
        if old.returncode != 0:
            self.skipTest(f"pre-enrollment revision {_PRE_ENROLL} unavailable")
        with private_script(old.stdout) as script:
            defect = check_enrolls(script)
        self.assertIsNotNone(defect)
        self.assertIn("never enrolled", defect)

    def test_select_matches_hostname_dnsname_or_ip(self) -> None:
        mod = load_sync(_SCRIPT)
        status = {"Peer": {"a": _peer("Node-A", "100.64.0.127", True, True)}}
        for want in ("node-a", "NODE-A", "100.64.0.127"):
            self.assertEqual(mod.select_exit_node(status, [want])[0], "100.64.0.127", want)
        self.assertEqual(mod.select_exit_node(status, ["absent"]), ("", ""))

    def test_host_dropin_sets_exit_nodes(self) -> None:
        self.assertIsNone(check_host_dropin(_SCRIPT))

    def test_negative_monolith_only_loader_misses_dropin(self) -> None:
        with open(_SCRIPT) as f:
            source = f.read()
        self.assertEqual(source.count(_LOADER), 1)
        with private_script(source.replace(_LOADER, _MONOLITHS_ONLY)) as script:
            defect = check_host_dropin(script)
        self.assertIsNotNone(defect)
        self.assertIn("drop-in ignored", defect)

    def test_health_gate_keeps_a_healthy_exit_node(self) -> None:
        calls = run_sync(_SCRIPT, _HEALTH, _BOTH, active_exit=_PIXEL,
                         pings={"direct": (0, 25), _PIXEL: (0, 70)})
        self.assertEqual(len(calls), 1, calls)
        self.assertIn(f"--exit-node={_PIXEL}", calls[0])

    def test_health_gate_fails_over_from_a_worse_exit_node(self) -> None:
        self.assertIsNone(check_health_gate(_SCRIPT))

    def test_health_gate_clears_when_every_exit_node_is_worse(self) -> None:
        calls = run_sync(_SCRIPT, _HEALTH, _BOTH, active_exit=_PIXEL,
                         pings={"direct": (0, 25), _PIXEL: (33, 500), _NODE_B: (100, None)})
        self.assertEqual(len(calls), 3, calls)
        self.assertIn("--exit-node= ", calls[2] + " ")

    def test_health_gate_honours_cooldown(self) -> None:
        calls = run_sync(_SCRIPT, _HEALTH, _BOTH, cooling={_PIXEL: 4102444800},
                         pings={"direct": (55, 25), _NODE_B: (0, 60)})
        self.assertEqual(len(calls), 1, calls)
        self.assertIn(f"--exit-node={_NODE_B}", calls[0])

    def test_healthy_uplink_keeps_exit_nodes_on_standby(self) -> None:
        self.assertIsNone(check_standby(_SCRIPT))

    def test_degraded_uplink_fails_over_to_a_less_lossy_exit_node(self) -> None:
        calls = run_sync(_SCRIPT, _HEALTH, _BOTH, pings={"direct": (55, 25), _PIXEL: (35, 600)})
        self.assertEqual(len(calls), 1, calls)
        self.assertIn(f"--exit-node={_PIXEL}", calls[0])

    def test_negative_no_standby_trials_exit_nodes_on_a_healthy_uplink(self) -> None:
        with open(_SCRIPT) as f:
            source = f.read()
        self.assertEqual(source.count(_STANDBY), 1)
        with private_script(source.replace(_STANDBY, "if False:")) as script:
            defect = check_standby(script)
        self.assertIsNotNone(defect)
        self.assertIn("healthy uplink", defect)

    def test_exit_is_worse_rule(self) -> None:
        mod = load_sync(_SCRIPT)
        h = {"max_extra_loss_pct": 10, "max_extra_rtt_ms": 150}
        inf = float("inf")
        for direct, via, worse in [((0, 25), (33, 500), True),     # live: clean uplink
                                   ((55, 25), (35, 600), False),   # lossy uplink: less loss wins
                                   ((0, 25), (5, 120), False),     # similar loss, +95 ms
                                   ((0, 25), (0, 200), True),      # similar loss, +175 ms
                                   ((100, inf), (40, 300), False),  # dead uplink
                                   ((0, 25), (100, inf), True)]:   # dead exit node
            self.assertEqual(mod.exit_is_worse(direct, via, h), worse, (direct, via))

    def test_health_gate_off_without_complete_ssot(self) -> None:
        partial = _HEALTH.replace('max_extra_rtt_ms = 150\n', '')
        calls = run_sync(_SCRIPT, partial, _BOTH, pings={"direct": (0, 25), _PIXEL: (33, 500)})
        self.assertEqual(len(calls), 1, calls)
        self.assertIn(f"--exit-node={_PIXEL}", calls[0])

    def test_negative_ungated_failover_keeps_a_worse_exit_node(self) -> None:
        with open(_SCRIPT) as f:
            source = f.read()
        self.assertEqual(source.count(_KEEP), 1)
        with private_script(source.replace(_KEEP, "is_worse = False")) as script:
            defect = check_health_gate(script)
        self.assertIsNotNone(defect)
        self.assertIn("worse exit node kept", defect)

    def test_negative_pre_fix_script_never_applies(self) -> None:
        old = subprocess.run(["git", "-C", _ROOT, "show",
                              f"{_PRE_FIX}:usr/libexec/mios/mios-tailscale-sync"],
                             capture_output=True, text=True)
        if old.returncode != 0:
            self.skipTest(f"pre-fix revision {_PRE_FIX} unavailable")
        with private_script(old.stdout) as script:
            defect = check_applies(script)
        self.assertIsNotNone(defect)
        self.assertIn("never applied", defect)


# ---------------------------------------------------------------- [tailscale.serve] routes
import http.server  # noqa: E402
import threading  # noqa: E402


class _Upstream(http.server.BaseHTTPRequestHandler):
    """A loopback upstream that answers anonymous GETs with `code` (`paths` overrides it
    per path: the Portal's "/" redirects to /login while /v1/* may answer without one)."""
    code = 401
    paths: dict = {}

    def do_GET(self):  # noqa: N802
        code = self.paths.get(self.path, self.code)
        self.send_response(code)
        if code in (302, 303):
            self.send_header("Location", "/login")
        self.end_headers()

    def do_POST(self):  # noqa: N802
        self.rfile.read(int(self.headers.get("Content-Length") or 0))
        self.send_response(self.paths.get("POST " + self.path, self.code))
        self.end_headers()

    def log_message(self, *a):
        pass


def _serve_toml(d: str, routes: str, up: int) -> str:
    return _BASE + f"""[ports]
agent_pipe = {up}
agent_share = {up}
forge_http = 8400
forge_ssh = 8410
ttyd_bash = {up}
tailnet_https = 443
[paths]
var_tailscale_sync_dir = "{d}"
[network]
loopback = "127.0.0.1"
[units]
forge = "mios-forge.service"
[portal]
public_host = ""
[tailscale.serve]
enabled = true
""" + routes


_R_PORTAL = '[tailscale.serve.routes.portal]\nenabled = true\nproto = "https"\nfront_door = true\npath = "/"\nupstream = "agent_pipe"\nrequire_auth = true\n'
_R_SHARE = '[tailscale.serve.routes.agent_share]\nenabled = true\nproto = "https"\nfront_door = true\npath = "/share/"\nupstream = "agent_share"\n'
_R_FORGE = '[tailscale.serve.routes.forge_http]\nenabled = true\nproto = "https"\npath = "/"\nupstream = "forge_http"\n'
_R_SSH = '[tailscale.serve.routes.forge_ssh]\nenabled = true\nproto = "tcp"\nupstream = "forge_ssh"\n'
_SELF = "blade.tail0000.ts.net"


class TestTailscaleIpv6(unittest.TestCase):
    """IPv6 URL and listener behavior without opening a network socket."""

    def test_loopback_route_authorities_and_probes(self):
        mod = load_sync(_SCRIPT)
        data = {"network": {"loopback": "::1"}, "ports": {"agent_pipe": 8700, "forge_ssh": 8410, "ttyd_bash": 7681},
                "tailscale": {"serve": {"enabled": True, "routes": {
                    "portal": {"enabled": True, "proto": "https", "upstream": "agent_pipe", "require_auth": True,
                               "auth_probe_paths": ["/", "ws:/events"]},
                    "forge_ssh": {"enabled": True, "proto": "tcp", "upstream": "forge_ssh"}}}}}
        routes, errors = mod.render_routes(data)
        self.assertEqual(errors, [])
        by = {row["name"]: row for row in routes}
        self.assertEqual(by["portal"]["target"], "http://[::1]:8700")
        self.assertEqual(by["portal"]["probes"], ["http://[::1]:8700/", "ws://[::1]:8700/events"])
        self.assertEqual(by["forge_ssh"]["target"], "tcp://[::1]:8410")
        self.assertEqual(mod.legacy_ttyd_handler(data), ("https:7681:/", "http://[::1]:7681"))
        data["network"]["loopback"] = "127.0.0.1"
        routes, errors = mod.render_routes(data)
        self.assertEqual(errors, [])
        self.assertEqual(next(row for row in routes if row["name"] == "portal")["target"], "http://127.0.0.1:8700")

    def test_probe_parses_ipv6_and_refuses_malformed_urls(self):
        import http.client
        from unittest import mock
        mod = load_sync(_SCRIPT)
        with mock.patch("http.client.HTTPConnection") as connect:
            conn = connect.return_value
            conn.getresponse.return_value.status = 401
            conn.getresponse.return_value.getheader.return_value = ""
            for url, path in (("http://[::1]:8700/status", "/status"), ("ws://[::1]:8700/events", "/events")):
                connect.reset_mock()
                self.assertEqual(mod._probe(url), "login")
                connect.assert_called_once_with("::1", 8700, timeout=6)
                self.assertEqual(conn.request.call_args.args[:2], ("GET", path))
                conn.close.assert_called_once_with()
            for url in ("http://::1:8700/", "http://[::1]:bad/", "http://[::1", "ws://[::1]:0/", "file:///etc/shadow"):
                connect.reset_mock()
                self.assertEqual(mod._probe(url), "invalid", url)
                connect.assert_not_called()
                self.assertEqual(mod._auth_refusal({"probes": [url]}), "an auth probe URL is invalid")
            conn.request.side_effect = http.client.InvalidURL("fixture invalid request path")
            connect.reset_mock()
            self.assertEqual(mod._probe("http://[::1]:8700/"), "invalid")
            conn.close.assert_called_once_with()
            conn.request.side_effect = None
            conn.getresponse.side_effect = http.client.BadStatusLine("fixture bad upstream response")
            connect.reset_mock()
            self.assertEqual(mod._probe("http://[::1]:8700/"), "down")
            conn.close.assert_called_once_with()

    def test_share_selects_the_bind_address_family(self):
        import socket
        from unittest import mock
        mod = load_sync(_SCRIPT)
        seen = []

        class FakeServer:
            address_family = socket.AF_INET

            def __init__(self, address, handler):
                seen.append((self.address_family, address))

            def serve_forever(self):
                raise KeyboardInterrupt

            def server_close(self):
                pass

        with tempfile.TemporaryDirectory() as root, mock.patch("os.geteuid", return_value=1000), \
                mock.patch("http.server.ThreadingHTTPServer", FakeServer):
            self.assertEqual(mod.share_serve(root, "::1", 8790), 0)
            self.assertEqual(mod.share_serve(root, "127.0.0.1", 8790), 0)
        self.assertEqual(seen, [(socket.AF_INET6, ("::1", 8790)), (socket.AF_INET, ("127.0.0.1", 8790))])


class TestTailscaleServe(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp(prefix="mios-ts-serve-")
        self.quadlet = os.path.join(self.d, "quadlet")
        self.srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _Upstream)
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()
        self.up = self.srv.server_address[1]

    def tearDown(self):
        self.srv.shutdown()
        self.srv.server_close()
        import shutil
        shutil.rmtree(self.d, ignore_errors=True)

    def _dropin(self) -> str:
        return os.path.join(self.quadlet, "mios-forge.container.d", "60-mios-tailnet.conf")

    def _run(self, routes: str, live: dict | None = None, owned: dict | None = None, args=(),
             operator: str = "", raw: str | None = None, env: dict | None = None, code: str = "",
             toml: str | None = None):
        live_path = os.path.join(self.d, "serve.json")
        with open(live_path, "w") as f:
            f.write(raw if raw is not None else json.dumps(live or {}))
        if owned is not None:
            with open(os.path.join(self.d, "serve-owned.json"), "w") as f:
                json.dump(owned, f)
        calls = run_sync(_SCRIPT, toml or _serve_toml(self.d, routes, self.up), {}, args=args,
                         extra_env={"FAKE_SERVE": live_path, **(env or {})}, operator=operator,
                         module_patch={"QUADLET_RUNTIME_DIR": self.quadlet}, module_code=code)
        return [c for c in calls if c.startswith("serve") or c.startswith("systemctl")]

    def _state(self) -> dict:
        try:
            with open(os.path.join(self.d, "serve-owned.json")) as f:
                return json.load(f)
        except OSError:
            return {}

    def _owned(self) -> dict:
        """The owned ROUTES (markers such as the one-time ttyd-expose migration left out)."""
        return {k: v for k, v in self._state().items() if not k.startswith("migrated:")}

    def test_plan_is_pure_and_owns_only_what_it_added_or_adopted(self):
        mod = load_sync(_SCRIPT)
        want = [{"name": "a", "proto": "https", "port": 443, "path": "/", "target": "http://127.0.0.1:1"},
                {"name": "b", "proto": "tcp", "port": 8410, "path": "", "target": "tcp://127.0.0.1:8410"},
                {"name": "c", "proto": "https", "port": 8900, "path": "/", "target": "http://127.0.0.1:8900"},
                {"name": "d", "proto": "tcp", "port": 8800, "path": "", "target": "tcp://127.0.0.1:8800"}]
        live = {"https:443:/": "http://127.0.0.1:1", "tcp:8410:": "tcp://127.0.0.1:9999",
                "https:8400:/": "http://127.0.0.1:8400", "https:7000:/": "http://127.0.0.1:7000",
                "https:8800:/": "http://127.0.0.1:8800"}
        owned = {"https:8400:/": "http://127.0.0.1:8400", "https:7000:/": "http://127.0.0.1:7001"}
        plan = {(a, r["name"]) for a, r in mod.plan_serve(want, live, owned)}
        # d: a tcp route on a port a hand-made https route holds is a conflict, never an add.
        self.assertEqual(plan, {("adopt", "a"), ("conflict", "b"), ("add", "c"), ("conflict", "d"),
                                ("remove", "https:8400:/"), ("forget", "https:7000:/")})

    def test_positive_every_route_is_a_loopback_proxy(self):
        calls = self._run(_R_PORTAL + _R_SHARE)
        self.assertIn(f"serve --bg --https=443 --set-path=/ http://127.0.0.1:{self.up}", calls)
        self.assertIn(f"serve --bg --https=443 --set-path=/share/ http://127.0.0.1:{self.up}", calls)
        self.assertFalse([c for c in calls if "reset" in c or "funnel" in c], calls)
        for c in calls:
            self.assertRegex(c, r" (http|tcp)://127\.0\.0\.1:\d+$", f"a route that is not a loopback proxy: {c}")
        self.assertEqual(sorted(self._owned()), ["https:443:/", "https:443:/share/"])

    def test_negative_unauthenticated_upstream_is_refused(self):
        _Upstream.code = 200
        try:
            calls = self._run(_R_PORTAL)
        finally:
            _Upstream.code = 401
        self.assertEqual(calls, [], "an upstream that answers without a login was exposed")

    def test_negative_directory_handler_is_never_rendered(self):
        mod = load_sync(_SCRIPT)
        data = {"tailscale": {"serve": {"enabled": True, "front_door": "h", "routes": {
            "s": {"enabled": True, "proto": "https", "front_door": True, "path": "/share/",
                  "dir": "credstore_dir"}}}},
            "ports": {"h": 443}, "network": {"loopback": "127.0.0.1"}, "paths": {"credstore_dir": "/etc"}}
        routes, errors = mod.render_routes(data)
        self.assertEqual(routes, [], "a directory path handler was rendered")
        self.assertTrue(errors)
        data["network"]["loopback"] = "10.0.0.5"
        data["tailscale"]["serve"]["routes"]["s"].update(upstream="h")
        self.assertEqual(mod.render_routes(data)[0], [], "a non-loopback upstream was rendered")

    def test_negative_operator_tier_cannot_retarget_a_route(self):
        # Only the enabled toggles follow the operator tier; its upstream, front door,
        # ledger dir, public_host and loopback are ignored (all vendor/host).
        hostile = ('[tailscale.serve]\nenabled = true\nfront_door = "forge_http"\n'
                   '[tailscale.serve.routes.portal]\nenabled = true\nupstream = "forge_ssh"\nproto = "tcp"\n'
                   f'[paths]\nvar_tailscale_sync_dir = "{self.d}/evil"\n'
                   '[network]\nloopback = "10.9.9.9"\n[portal]\npublic_host = "x\\n[Service]"\n')
        calls = self._run(_R_PORTAL.replace("enabled = true", "enabled = false"), operator=hostile)
        self.assertEqual(calls, [f"serve --bg --https=443 --set-path=/ http://127.0.0.1:{self.up}"],
                         "the operator tier steered more than the enabled toggle")
        self.assertFalse(os.path.exists(os.path.join(self.d, "evil")))

    def test_hand_made_route_is_adopted_or_left_never_reset(self):
        live = {"TCP": {"443": {"HTTPS": True}},
                "Web": {f"{_SELF}:443": {"Handlers": {"/": {"Proxy": f"http://127.0.0.1:{self.up}"},
                                                      "/share/": {"Path": "/somewhere/else"}}}}}
        calls = self._run(_R_PORTAL + _R_SHARE, live=live)
        self.assertEqual(calls, [], "an identical route was re-added or a different one replaced")
        self.assertEqual(sorted(self._owned()), ["https:443:/"])

    def test_stale_handler_of_another_node_name_is_not_ours(self):
        # A renamed node's leftover handler on the same port, in either key order, is
        # neither a conflict while the route is on nor forgotten when it is turned off.
        target = f"http://127.0.0.1:{self.up}"
        for stale in ("aa-old.tail0000.ts.net", "zz-old.tail0000.ts.net"):
            web = {f"{stale}:443": {"Handlers": {"/": {"Proxy": "https+insecure://127.0.0.1:9090"}}},
                   f"{_SELF}:443": {"Handlers": {"/": {"Proxy": target}}}}
            # tailscale's JSON is a Go map: keys come out SORTED, so zz-old follows this node.
            live = {"TCP": {"443": {"HTTPS": True}}, "Web": dict(sorted(web.items()))}
            self.assertEqual(self._run(_R_PORTAL, live=live, owned={"https:443:/": target}), [], stale)
            calls = self._run("", live=live, owned={"https:443:/": target})
            self.assertEqual(calls, ["serve --https=443 --set-path=/ off"], stale)
            self.assertEqual(self._owned(), {})

    def test_disabled_owned_route_is_removed(self):
        owned = {"tcp:8410:": "tcp://127.0.0.1:8410"}
        live = {"TCP": {"8410": {"TCPForward": "127.0.0.1:8410"}}}
        calls = self._run('[tailscale.serve.routes.x]\nenabled = false\n', live=live, owned=owned)
        self.assertEqual(calls, ["serve --tcp=8410 off"])
        self.assertEqual(self._owned(), {})

    def test_tcp_and_https_cannot_share_a_listener(self):
        mod = load_sync(_SCRIPT)
        data = {"tailscale": {"serve": {"enabled": True, "routes": {
            "a": {"enabled": True, "proto": "https", "upstream": "x"},
            "b": {"enabled": True, "proto": "tcp", "upstream": "x"}}}},
            "ports": {"x": 8410}, "network": {"loopback": "127.0.0.1"}}
        routes, errors = mod.render_routes(data)
        self.assertEqual(routes[:1], [r for r in routes if r["name"] == "a"])
        self.assertTrue(any("collides" in e for e in errors), errors)

    def test_forge_route_renders_the_generated_dropin(self):
        calls = self._run(_R_FORGE + _R_SSH)
        with open(self._dropin()) as f:
            dropin = f.read()
        self.assertTrue(dropin.startswith("# GENERATED by mios-tailscale-sync"))
        self.assertIn(f"FORGEJO__server__ROOT_URL=https://{_SELF}:8400/", dropin)
        self.assertIn("FORGEJO__server__HTTP_ADDR=127.0.0.1", dropin)
        self.assertIn("FORGEJO__server__SSH_LISTEN_HOST=127.0.0.1", dropin)
        self.assertIn("serve --bg --tcp=8410 tcp://127.0.0.1:8410", calls)
        self.assertIn("systemctl --no-block try-restart mios-forge.service", calls)
        self._run("")                 # the route is disabled again: drop-in retired
        self.assertFalse(os.path.exists(self._dropin()))

    def test_forge_dropin_follows_only_a_route_this_sync_serves(self):
        # A hand-made handler holds the forge listener: no drop-in, no restart.
        live = {"TCP": {"8400": {"HTTPS": True}}, "Web": {f"{_SELF}:8400": {"Handlers": {"/": {"Text": "hand-made"}}}}}
        calls = self._run(_R_FORGE, live=live)
        self.assertEqual([c for c in calls if c.startswith("serve")], [], "the hand-made handler was replaced")
        self.assertFalse(os.path.exists(self._dropin()), "a drop-in names a tailnet URL the sync did not serve")
        self.assertNotIn("systemctl --no-block try-restart mios-forge.service", calls)
        self._run(_R_FORGE)                                   # control: the same route, served
        self.assertTrue(os.path.exists(self._dropin()))
        self._run(_R_FORGE, live=live)                        # a conflict later retires it again
        self.assertFalse(os.path.exists(self._dropin()))

    def test_mesh_only_never_touches_serve_routes(self):
        self.assertNotEqual([c for c in self._run(_R_FORGE) if c.startswith("serve")], [])  # control
        for f in ("serve-owned.json",):
            try:
                os.unlink(os.path.join(self.d, f))
            except FileNotFoundError:
                pass
        import shutil
        shutil.rmtree(self.quadlet, ignore_errors=True)
        self.assertEqual(self._run(_R_FORGE, args=("--mesh-only",)), [])
        self.assertFalse(os.path.exists(self._dropin()))
        self.assertEqual(self._state(), {})

    def test_negative_public_host_cannot_inject_into_the_dropin(self):
        mod = load_sync(_SCRIPT)
        for bad in ("evil.example\n[Service]\nExecStartPre=/bin/sh -c id", "a b", "x" * 254, "-lead.example", ""):
            self.assertEqual(mod.dns_name(bad), "", repr(bad))
        with self.assertRaises(ValueError):
            mod.forge_dropin({"network": {"loopback": "127.0.0.1"}}, "evil\n[Service]", False, 8400)
        toml = _R_FORGE.replace("[tailscale.serve.routes.forge_http]",
                                '[tailscale.serve.routes.forge_http]')
        source = _serve_toml(self.d, toml, self.up).replace('public_host = ""',
                                                            'public_host = "evil.example\\n[Service]"')
        calls = run_sync(_SCRIPT, source, {}, module_patch={"QUADLET_RUNTIME_DIR": self.quadlet},
                         extra_env={"FAKE_SERVE": os.path.join(self.d, "absent.json")})
        self.assertFalse(os.path.exists(self._dropin()), "an invalid public_host was written into a unit")
        self.assertNotIn("systemctl daemon-reload", calls)

    def test_failed_serve_status_plans_nothing(self):
        # A hand-made Text handler holds 443 /, and a route the operator just disabled is owned
        # and live: a status that fails must neither overwrite the one nor forget the other.
        target = f"http://127.0.0.1:{self.up}"
        owned = {"https:443:/share/": target, "migrated:ttyd-expose": "done"}
        live = {"TCP": {"443": {"HTTPS": True}},
                "Web": {f"{_SELF}:443": {"Handlers": {"/": {"Text": "hand-made"}, "/share/": {"Proxy": target}}}}}
        for label, kw in (("rc=1", {"live": live, "env": {"FAKE_SERVE_RC": "1"}}),
                          ("garbled", {"raw": '{"TCP": {'}), ("not an object", {"raw": "[1, 2]"}),
                          ("empty output", {"raw": ""})):
            calls = self._run(_R_PORTAL, owned=owned, **kw)
            self.assertEqual(calls, [], f"{label}: planned from a failed serve status")
            self.assertEqual(self._state(), owned, f"{label}: the owned record changed")
        # control: the same live status, read, is a conflict for / and turns /share/ off
        calls = self._run(_R_PORTAL, owned=owned, live=live)
        self.assertEqual(calls, ["serve --https=443 --set-path=/share/ off"])
        # Negative control: the round-3 reader (a failed status reads as {}) overwrites and forgets.
        calls = self._run(_R_PORTAL, owned=owned, live=live, env={"FAKE_SERVE_RC": "1"},
                          code="m._serve_status = lambda ts_bin: {}")
        self.assertEqual(calls, [f"serve --bg --https=443 --set-path=/ {target}"])
        self.assertNotIn("https:443:/share/", self._owned(), "this control no longer shows the forget")

    def test_serve_status_reader_refuses_what_it_cannot_trust(self):
        mod = load_sync(_SCRIPT)
        import unittest.mock as um
        for out, rc, want in (('{"TCP": {}}', 0, {"TCP": {}}), ("null\n", 0, {}), ("{}", 0, {}),
                              ("{}", 1, None), ("", 0, None), ("[]", 0, None), ("{", 0, None)):
            res = subprocess.CompletedProcess([], rc, stdout=out, stderr="")
            with um.patch.object(mod.subprocess, "run", return_value=res):
                self.assertEqual(mod._serve_status("tailscale"), want, (out, rc))
        with um.patch.object(mod.subprocess, "run", side_effect=subprocess.TimeoutExpired("x", 10)):
            self.assertIsNone(mod._serve_status("tailscale"), "a timeout was read as an empty config")

    def test_plain_http_listener_is_a_conflict_never_adopted(self):
        target = f"http://127.0.0.1:{self.up}"
        live = {"TCP": {"443": {"HTTP": True}}, "Web": {f"{_SELF}:443": {"Handlers": {"/": {"Proxy": target}}}}}
        self.assertEqual(self._run(_R_PORTAL, live=live), [], "an http listener was overwritten")
        self.assertEqual(self._owned(), {}, "an http listener was adopted as an https route")
        mod = load_sync(_SCRIPT)
        live_keys, _foreign = mod.live_routes(live, _SELF)
        self.assertEqual(live_keys, {"http:443:/": target})
        want = [{"name": "portal", "proto": "https", "port": 443, "path": "/", "target": target}]
        self.assertEqual([a for a, _r in mod.plan_serve(want, live_keys, {})], ["conflict"])
        # Negative control: the round-3 reader keyed every Web handler https -- an adoption.
        old = {f"https:{hp.rpartition(':')[2]}:{p}": h["Proxy"] for hp, w in live["Web"].items()
               for p, h in w["Handlers"].items()}
        self.assertEqual([a for a, _r in mod.plan_serve(want, old, {})], ["adopt"])

    def test_portal_route_needs_every_auth_probe_to_ask_for_a_login(self):
        probes = 'auth_probe_paths = ["/", "/v1/chat/completions", "/a2a"]\n'
        route = _R_PORTAL + probes
        target = f"http://127.0.0.1:{self.up}"
        _Upstream.paths = {"/": 302, "/v1/chat/completions": 405, "/a2a": 405}   # api_require_auth off
        try:
            self.assertEqual(self._run(route), [], "the whole agent-pipe was published with an open /v1")
            # Negative control: the round-3 single probe of "/" publishes it.
            self.assertEqual(self._run(_R_PORTAL), [f"serve --bg --https=443 --set-path=/ {target}"])
            live = {"TCP": {"443": {"HTTPS": True}}, "Web": {f"{_SELF}:443": {"Handlers": {"/": {"Proxy": target}}}}}
            calls = self._run(route, live=live, owned={"https:443:/": target})
            self.assertEqual(calls, ["serve --https=443 --set-path=/ off"], "an owned route left open stayed published")
            _Upstream.paths = {"/": 302, "/v1/chat/completions": 401, "/a2a": 401}  # api_require_auth on
            self.assertEqual(self._run(route), [f"serve --bg --https=443 --set-path=/ {target}"])
        finally:
            _Upstream.paths = {}
        self.srv.shutdown()                                   # an upstream that is down: not published,
        self.srv.server_close()                               # and an owned route is kept
        self.assertEqual(self._run(route, owned={}), [])
        self.assertEqual(self._run(route, live=live, owned={"https:443:/": target}), [])
        self.srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _Upstream)
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()

    def test_a_public_page_may_answer_without_a_login_and_nothing_else_may(self):
        # The Portal's device sign-in page answers without a login on purpose: the route was
        # taken away and published again on every run while the check refused it.
        probes = 'auth_probe_paths = ["/", "/portal/device", "/portal/devices"]\n'
        public = 'public_paths = ["/portal/device"]\n'
        target = f"http://127.0.0.1:{self.up}"
        published = [f"serve --bg --https=443 --set-path=/ {target}"]
        _Upstream.paths = {"/": 302, "/portal/device": 200, "/portal/devices": 302}
        try:
            self.assertEqual(self._run(_R_PORTAL + probes), [], "negative control: an open page refuses the route")
            self.assertEqual(self._run(_R_PORTAL + probes + public), published)
            live = {"TCP": {"443": {"HTTPS": True}}, "Web": {f"{_SELF}:443": {"Handlers": {"/": {"Proxy": target}}}}}
            self.assertEqual(self._run(_R_PORTAL + probes + public, live=live, owned={"https:443:/": target}), [],
                             "the published Portal was taken away")
            # Only that exact page: a neighbour that answers without a login still refuses the route.
            _Upstream.paths = {"/": 302, "/portal/device": 200, "/portal/devices": 200}
            self.assertEqual(self._run(_R_PORTAL + probes + public), [])
            _Upstream.paths = {"/": 200, "/portal/device": 200, "/portal/devices": 302}
            self.assertEqual(self._run(_R_PORTAL + probes + public), [])
            # A public page that is not probed is a mistake in the route, never a page let through.
            self.assertEqual(self._run(_R_PORTAL + probes + 'public_paths = ["/portal/other"]\n'), [])
        finally:
            _Upstream.paths = {}

    def test_route_guarded_by_the_vendor_default_login_is_refused(self):
        target = f"http://127.0.0.1:{self.up}"
        ident = '[identity]\nusername = "fixop"\ndefault_password = "fixture-vendor-pw"\n'
        for route, operator, want in (
                (_R_PORTAL + 'credential = "portal"\n', "", []),
                (_R_PORTAL + 'credential = "portal"\n', '[identity]\ndefault_password = "fixture-op-pw"\n',
                 [f"serve --bg --https=443 --set-path=/ {target}"]),
                # ttyd never takes the operator credential: only its own login lifts the refusal
                (_R_PORTAL + 'credential = "ttyd"\n', '[identity]\ndefault_password = "fixture-op-pw"\n', []),
                (_R_PORTAL + 'credential = "ttyd"\n', '[ttyd]\nauth_pass = "fixture-ttyd-own"\n',
                 [f"serve --bg --https=443 --set-path=/ {target}"]),
                # code_server (the IDE) is never served on the vendor default -- the reconciler
                # generates its login -- so the default does not refuse its route, the operator's either.
                (_R_PORTAL + 'credential = "code_server"\n', "", [f"serve --bg --https=443 --set-path=/ {target}"]),
                (_R_PORTAL + 'credential = "code_server"\n', '[identity]\ndefault_password = "fixture-op-pw"\n',
                 [f"serve --bg --https=443 --set-path=/ {target}"]),
                # Negative control: the same route without `credential` publishes the vendor default.
                (_R_PORTAL, "", [f"serve --bg --https=443 --set-path=/ {target}"])):
            toml = ident + _serve_toml(self.d, route, self.up)
            self.assertEqual(self._run("", toml=toml, operator=operator), want, (route[-24:], operator))
            os.unlink(os.path.join(self.d, "serve-owned.json"))

    def test_retired_ttyd_expose_handler_follows_the_ttyd_route_once(self):
        target = f"http://127.0.0.1:{self.up}"
        live = {"TCP": {str(self.up): {"HTTPS": True}},
                "Web": {f"{_SELF}:{self.up}": {"Handlers": {"/": {"Proxy": target}}}}}
        off = _serve_toml(self.d, "", self.up).replace("[tailscale.serve]\nenabled = true", "[tailscale.serve]\nenabled = false")
        calls = self._run("", live=live, toml=off)
        self.assertEqual(calls, [f"serve --https={self.up} --set-path=/ off"], "the retired handler stayed published")
        self.assertEqual(self._state(), {"migrated:ttyd-expose": "done"})
        self.assertEqual(self._run("", live=live, toml=off), [], "the migration ran twice")
        os.unlink(os.path.join(self.d, "serve-owned.json"))
        route = '[tailscale.serve.routes.ttyd_bash]\nenabled = true\nproto = "https"\npath = "/"\nupstream = "ttyd_bash"\nrequire_auth = true\n'
        self.assertEqual(self._run(route, live=live), [], "an enabled ttyd route re-added the handler")
        self.assertEqual(self._owned(), {f"https:{self.up}:/": target}, "the handler was not adopted")
        os.unlink(os.path.join(self.d, "serve-owned.json"))
        # Negative control: without the migration the handler is never touched.
        calls = self._run("", live=live, toml=off, code='m.legacy_ttyd_handler = lambda data: ("", "")')
        self.assertEqual(calls, [])

    def test_retired_tailnet_expose_true_keeps_the_handler_unowned(self):
        target = f"http://127.0.0.1:{self.up}"
        live = {"TCP": {str(self.up): {"HTTPS": True}},
                "Web": {f"{_SELF}:{self.up}": {"Handlers": {"/": {"Proxy": target}}}}}
        off = _serve_toml(self.d, "", self.up).replace("[tailscale.serve]\nenabled = true", "[tailscale.serve]\nenabled = false")
        kept = off + "[ttyd]\ntailnet_expose = true\n"            # a host tier that still sets the retired key
        self.assertEqual(self._run("", live=live, toml=kept), [], "the operator's phone terminal was turned off")
        self.assertEqual(self._state(), {"migrated:ttyd-expose": "done"}, "the kept handler was taken as owned")
        self.assertEqual(self._run("", live=live, toml=kept), [], "a later run removed it")

    def test_check_reports_without_changing(self):
        calls = self._run(_R_PORTAL, args=("--check",))
        self.assertEqual(calls, [])
        self.assertEqual(self._owned(), {})

    def test_negative_broken_operator_tier_applies_nothing(self):
        calls = self._run(_R_PORTAL, operator="[tailscale.serve\nenabled = true\n")
        self.assertEqual(calls, [], "a layer that does not parse still applied routes")

    def test_broken_operator_tier_stops_only_the_routes_never_the_mesh(self):
        # A typo in mios.html must not stop exit-node failover: the mesh takes nothing from
        # the operator tier, so it still syncs on vendor + host while no route changes.
        peers = {"a": _peer("node-a", "100.64.0.127", True, True)}
        toml = _serve_toml(self.d, _R_PORTAL, self.up).replace("[tailscale]\n", '[tailscale]\nexit_nodes = ["node-a"]\n', 1)
        calls = run_sync(_SCRIPT, toml, peers, operator="[tailscale.serve\nenabled = true\n",
                         extra_env={"FAKE_SERVE": os.path.join(self.d, "absent.json")},
                         module_patch={"QUADLET_RUNTIME_DIR": self.quadlet})
        self.assertEqual([c for c in calls if c.startswith("serve")], [], "routes applied from a broken tier")
        self.assertEqual([c for c in calls if c.startswith("set ")],
                         ["set --accept-routes=true --accept-dns=true --advertise-routes= "
                          "--exit-node=100.64.0.127 --exit-node-allow-lan-access=true"],
                         "a broken operator tier stopped the mesh sync")
        # A broken VENDOR layer still stops everything.
        calls = run_sync(_SCRIPT, "[tailscale\n" + toml, peers,
                         extra_env={"FAKE_SERVE": os.path.join(self.d, "absent.json")})
        self.assertEqual(calls, [], "a vendor layer that does not parse still applied something")


# ---------------------------------------------------------------- tailnet named services (svc:)
_SUFFIX = "tail0000.ts.net"
_TAGGED = {"Self": {"Tags": ["tag:mios-blade"], "HostName": "blade",
                    "CapMap": {"service-host": [{"svc:forge": ["100.64.9.9"]}]}}, "MagicDNSSuffix": _SUFFIX}


def _svc_toml(d: str, up: int, services: str, drain_s: int = 300) -> str:
    """Route DEFINITIONS (node routes off) on the fixture upstream, plus [tailscale.services]."""
    return f"""[security.operator_tier]
values = ["identity.default_password", "portal.password", "ttyd.auth_pass"]
toggles = ["tailscale.serve.enabled", "tailscale.serve.routes.*.enabled", "tailscale.services.enabled", "tailscale.services.*.enabled"]
[tailscale]
enabled = true
accept_routes = true
accept_dns = true
advertise_routes = ""
[ports]
forge_http = {up}
forge_ssh = {up}
open_webui = {up}
llm_light = {up}
tailnet_https = 443
[paths]
var_tailscale_sync_dir = "{d}"
[network]
loopback = "127.0.0.1"
[units]
forge = "mios-forge.service"
[portal]
public_host = ""
[tailscale.serve]
enabled = false
[tailscale.serve.routes.forge_http]
enabled = false
proto = "https"
path = "/"
upstream = "forge_http"
[tailscale.serve.routes.forge_ssh]
enabled = false
proto = "tcp"
upstream = "forge_ssh"
[tailscale.serve.routes.open_webui]
enabled = false
proto = "https"
upstream = "open_webui"
require_auth = true
auth_probe_paths = ["/api/v1/chats/"]
[tailscale.serve.routes.llm_light]
enabled = false
proto = "https"
upstream = "llm_light"
[tailscale.services]
enabled = true
host_tags = ["tag:mios-blade"]
clients = ["autogroup:member"]
tag_owners = ["autogroup:admin"]
host_access = ["*"]
open_routes = ["forge_http", "forge_ssh", "llm_light", "whisper"]
drain_s = {drain_s}
""" + services


_S_FORGE = '[tailscale.services.forge]\nenabled = true\nroutes = ["forge_http", "forge_ssh"]\ndata = "per-host"\n'
_S_LLM = '[tailscale.services.llm-light]\nenabled = true\nroutes = ["llm_light"]\ndata = "stateless"\n'
_S_OWUI = '[tailscale.services.open-webui]\nenabled = true\nroutes = ["open_webui"]\ndata = "per-host"\n'


class TestTailscaleServices(unittest.TestCase):
    """WHEN [tailscale.services] is on THE SYSTEM SHALL host each matching svc:<label> on
    this tagged node with `tailscale serve --service`, drain it while its upstream is down
    and advertise it again once it answers, drain then clear one this node no longer hosts,
    and never touch a handler, service or drain it did not make."""

    def setUp(self):
        self.out: dict = {}
        self.d = tempfile.mkdtemp(prefix="mios-ts-svc-")
        self.quadlet = os.path.join(self.d, "quadlet")
        self.srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _Upstream)
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()
        self.up = self.srv.server_address[1]
        self.web = f"http://127.0.0.1:{self.up}"
        self.tcp = f"tcp://127.0.0.1:{self.up}"

    def tearDown(self):
        _Upstream.code, _Upstream.paths = 401, {}
        self.srv.shutdown()
        self.srv.server_close()
        import shutil
        shutil.rmtree(self.d, ignore_errors=True)

    def _run(self, services: str, live: dict | None = None, owned: dict | None = None, prefs=None,
             status: dict | None = None, args=(), operator: str = "", code: str = "", drain_s: int = 300,
             toml: str | None = None):
        live_path, prefs_path = os.path.join(self.d, "serve.json"), os.path.join(self.d, "prefs.json")
        with open(live_path, "w") as f:
            json.dump(live or {}, f)
        with open(prefs_path, "w") as f:
            f.write(prefs if isinstance(prefs, str) else json.dumps({"AdvertiseServices": prefs}))
        if owned is not None:
            with open(os.path.join(self.d, "serve-owned.json"), "w") as f:
                json.dump(owned, f)
        calls = run_sync(_SCRIPT, toml or _svc_toml(self.d, self.up, services, drain_s), {}, args=args,
                         extra_env={"FAKE_SERVE": live_path, "FAKE_PREFS": prefs_path}, operator=operator,
                         module_patch={"QUADLET_RUNTIME_DIR": self.quadlet}, module_code=code,
                         status_patch=_TAGGED if status is None else status, out=self.out)
        self.calls = calls
        self.systemctl = [c for c in calls if c.startswith("systemctl")]   # the Forgejo drop-in's reload
        return [c for c in calls if c.startswith("serve")]

    def _state(self) -> dict:
        try:
            with open(os.path.join(self.d, "serve-owned.json")) as f:
                return json.load(f)
        except OSError:
            return {}

    def _svc_state(self) -> dict:
        return {k: v for k, v in self._state().items() if k.startswith("svc:")}

    def _forge_live(self, extra_web: dict | None = None) -> dict:
        handlers = {"/": {"Proxy": self.web}, **(extra_web or {})}
        return {"Services": {"svc:forge": {
            "TCP": {"443": {"HTTPS": True}, str(self.up): {"TCPForward": f"127.0.0.1:{self.up}"}},
            "Web": {f"forge.{_SUFFIX}:443": {"Handlers": handlers}}}}}

    def _forge_owned(self, **marks) -> dict:
        return {"svc:forge|https:443:/": self.web, f"svc:forge|tcp:{self.up}:": self.tcp, **marks}

    def _dropin(self) -> str:
        with open(os.path.join(self.quadlet, "mios-forge.container.d", "60-mios-tailnet.conf")) as f:
            return f.read()

    def test_tagged_matching_host_advertises_the_service_under_its_own_name(self):
        calls = self._run(_S_FORGE)
        self.assertEqual(calls, [f"serve --bg --service=svc:forge --https=443 --set-path=/ {self.web}",
                                 f"serve --bg --service=svc:forge --tcp={self.up} {self.tcp}"])
        self.assertFalse([c for c in calls if "reset" in c or "funnel" in c], calls)
        self.assertEqual(self._svc_state(), self._forge_owned())
        # Forgejo follows the service's MagicDNS name, never the node's (and no :443 in the URL).
        dropin = self._dropin()
        self.assertIn(f"FORGEJO__server__ROOT_URL=https://forge.{_SUFFIX}/\n", dropin)
        self.assertIn(f"FORGEJO__server__DOMAIN=forge.{_SUFFIX}\n", dropin)
        self.assertIn(f"FORGEJO__server__SSH_DOMAIN=forge.{_SUFFIX}\n", dropin)
        self.assertIn("[tailscale.services.forge]", dropin.splitlines()[0])
        self.assertIn("systemctl --no-block try-restart mios-forge.service", self.systemctl)
        # A second run over the now-live config changes nothing, Forgejo included.
        self.assertEqual(self._run(_S_FORGE, live=self._forge_live(), prefs=["svc:forge"]), [])
        self.assertEqual(self.systemctl, [], "an unchanged drop-in restarted Forgejo")
        # Withdrawn: the service-named drop-in is retired with it.
        self._run("", live=self._forge_live(), owned=self._forge_owned(**{"svc:forge#drained": "1"}), prefs=[])
        self.assertFalse(os.path.exists(os.path.join(self.quadlet, "mios-forge.container.d", "60-mios-tailnet.conf")))

    def test_placement_follows_tags_and_host_selectors_never_one_machine(self):
        self.assertEqual(self._run(_S_LLM, status={"MagicDNSSuffix": _SUFFIX}), [],
                         "an untagged node hosted a service (Tailscale refuses that)")
        other = _S_LLM + 'hosts = ["tag:mios-other"]\n'
        self.assertEqual(self._run(other), [], "a node outside the service's hosts hosted it")
        named = _S_LLM + 'hosts = ["host:blade"]\n'
        want = [f"serve --bg --service=svc:llm-light --https=443 --set-path=/ {self.web}"]
        self.assertEqual(self._run(named), want, "a host: selector did not place it on that Blade")
        os.unlink(os.path.join(self.d, "serve-owned.json"))
        self.assertEqual(self._run(_S_LLM), want, "a host_tags node did not host the default placement")

    def test_down_upstream_drains_then_advertises_again_once_it_answers(self):
        live, owned = self._forge_live(), self._forge_owned()
        _Upstream.code = 503
        self.assertEqual(self._run(_S_FORGE, live=live, owned=owned, prefs=["svc:forge"]),
                         ["serve drain svc:forge"], "a host whose upstream is down kept taking connections")
        self.assertIn("svc:forge#drained", self._state())
        self.assertEqual(self._run(_S_FORGE, live=live, prefs=[]), [], "an already drained host was drained again")
        self.assertIn("svc:forge|https:443:/", self._state(), "a down host forgot its config")
        _Upstream.code = 401
        self.assertEqual(self._run(_S_FORGE, live=live, prefs=[]), ["serve advertise svc:forge"])
        self.assertNotIn("svc:forge#drained", self._state())
        # Negative control: without the liveness gate the down host stays advertised.
        _Upstream.code = 503
        calls = self._run(_S_FORGE, live=live, owned=owned, prefs=["svc:forge"],
                          code='m.gate_service = lambda data, s: "up"')
        self.assertEqual(calls, [], "this control no longer shows the drain")

    def test_withdrawn_service_drains_then_clears_after_drain_s(self):
        live = self._forge_live()
        off = _S_FORGE.replace("enabled = true", "enabled = false")
        self.assertEqual(self._run(off, live=live, owned=self._forge_owned(), prefs=["svc:forge"]),
                         ["serve drain svc:forge"], "a withdrawn service was cut without draining")
        self.assertEqual(self._run(off, live=live, prefs=[]), [], "the drain grace was not honoured")
        old = self._forge_owned(**{"svc:forge#drained": "1"})
        calls = self._run(off, live=live, owned=old, prefs=[])
        self.assertEqual([c for c in calls if c.startswith("serve")], ["serve clear svc:forge"])
        self.assertEqual(self._svc_state(), {}, "a cleared service is still recorded as owned")
        # drain_s = 0 clears at once; a host that stopped matching withdraws the same way.
        calls = self._run(_S_FORGE + 'hosts = ["tag:mios-other"]\n', live=live, owned=self._forge_owned(),
                          prefs=["svc:forge"], drain_s=0)
        self.assertEqual([c for c in calls if c.startswith("serve")], ["serve clear svc:forge"])

    def test_hand_made_handlers_and_services_are_never_touched(self):
        hand = {"Services": {"svc:forge": {"TCP": {"443": {"HTTPS": True}},
                                           "Web": {f"forge.{_SUFFIX}:443": {"Handlers": {"/": {"Text": "hand"}}}}},
                             "svc:other": {"TCP": {"22": {"TCPForward": "127.0.0.1:22"}}}}}
        self.assertEqual(self._run(_S_FORGE, live=hand), [], "a hand-made handler was replaced or a sibling added")
        self.assertEqual(self._svc_state(), {})
        self.assertEqual(self._run("", live=hand), [], "a service the sync never made was withdrawn")
        # Our endpoints beside a hand-made one are turned off one by one, never `serve clear`.
        mixed = self._forge_live({"/extra/": {"Proxy": "http://127.0.0.1:9"}})
        calls = self._run(_S_FORGE.replace("enabled = true", "enabled = false"), live=mixed,
                          owned=self._forge_owned(**{"svc:forge#drained": "1"}), prefs=[])
        self.assertEqual(sorted(c for c in calls if c.startswith("serve")),
                         ["serve --service=svc:forge --https=443 --set-path=/ off",
                          f"serve --service=svc:forge --tcp={self.up} off"])
        # A service drained by hand stays drained: no advertise from this sync.
        self.assertEqual(self._run(_S_FORGE, live=self._forge_live(), owned=self._forge_owned(), prefs=[]), [])

    def test_refused_service_is_withdrawn_at_once(self):
        live = {"Services": {"svc:open-webui": {"TCP": {"443": {"HTTPS": True}},
                                                "Web": {f"open-webui.{_SUFFIX}:443": {"Handlers": {"/": {"Proxy": self.web}}}}}}}
        owned = {"svc:open-webui|https:443:/": self.web}
        _Upstream.paths = {"/api/v1/chats/": 200}                    # the API answers without a login
        self.assertEqual(self._run(_S_OWUI), [], "an open upstream behind require_auth was published")
        calls = self._run(_S_OWUI, live=live, owned=owned, prefs=["svc:open-webui"])
        self.assertEqual(calls, ["serve clear svc:open-webui"], "an open upstream stayed published to drain")
        _Upstream.paths = {}
        self.assertEqual(self._run(_S_OWUI), [f"serve --bg --service=svc:open-webui --https=443 --set-path=/ {self.web}"])

    def test_negative_operator_tier_only_toggles_a_service(self):
        hostile = ('[tailscale.services]\nenabled = true\ndrain_s = 0\nhost_tags = ["tag:evil"]\n'
                   '[tailscale.services.forge]\nenabled = true\nhosts = ["host:evil"]\nroutes = ["llm_light"]\n')
        calls = self._run(_S_FORGE.replace("enabled = true", "enabled = false"), operator=hostile)
        self.assertEqual([c for c in calls if c.startswith("serve")],
                         [f"serve --bg --service=svc:forge --https=443 --set-path=/ {self.web}",
                          f"serve --bg --service=svc:forge --tcp={self.up} {self.tcp}"],
                         "the operator tier steered more than the enabled toggle")

    def test_a_second_app_of_a_service_listens_on_its_own_port(self):
        calls = self._run('[tailscale.services.ai]\nenabled = true\ndata = "stateless"\n'
                          'routes = ["llm_light", "forge_http"]\n')
        self.assertEqual(calls, [f"serve --bg --service=svc:ai --https=443 --set-path=/ {self.web}",
                                 f"serve --bg --service=svc:ai --https={self.up} --set-path=/ {self.web}"])

    def test_a_route_that_is_down_takes_only_its_own_endpoint_away(self):
        """Speech is down: the model lane and MCP are offered on their own upstreams. Speech keeps its port, because
        Tailscale routes a name only to a machine that has every port of it."""
        down, dead = _free_port(), _free_port()

        def ai(mcp=self.up, speech=self.up, llm=self.up):
            toml = _svc_toml(self.d, llm, f'''
[tailscale.serve.routes.whisper]
proto = "https"
upstream = "whisper"
[tailscale.serve.routes.mcp_gateway]
proto = "https"
path = "/mcp/"
upstream = "mcp_gateway"
target_path = "/mcp"
require_auth = true
auth_probe_paths = ["/mcp", "post:/mcp"]
[tailscale.services.ai]
enabled = true
routes = ["llm_light", "whisper", "mcp_gateway"]
data = "stateless"
partial = true
[mcp.gateway]
service = "ai"
sign_in = "portal"
portal = "http://${{MIOS_NETWORK_LOOPBACK}}:${{MIOS_PORTS_LLM_LIGHT}}"
settings = "{self.d}/gateway.json"
[mcp.gateway.backends]
mcp = "http://127.0.0.1:1/mcp"
''')
            return toml.replace("[ports]\n", f"[ports]\nmcp_gateway = {mcp}\nwhisper = {speech}\n")

        def http_(port):
            return f"http://127.0.0.1:{port}"

        def offer(port, path, target):
            return f"serve --bg --service=svc:ai --https={port} --set-path={path} {target}"

        def hosted(speech, mcp):
            """(live, owned) of a machine that already offers all three."""
            targets = {(443, "/"): self.web, (443, "/mcp/"): http_(mcp) + "/mcp", (speech, "/"): http_(speech)}
            web = {}
            for (port, path), target in targets.items():
                web.setdefault(f"ai.{_SUFFIX}:{port}", {"Handlers": {}})["Handlers"][path] = {"Proxy": target}
            return ({"Services": {"svc:ai": {"TCP": {str(p): {"HTTPS": True} for p, _path in targets}, "Web": web}}},
                    {f"svc:ai|https:{p}:{path}": target for (p, path), target in targets.items()})
        self._run("", toml=ai(speech=down), args=["--check"])
        self.assertFalse(os.path.exists(f"{self.d}/gateway.json"), "--check wrote the gateway's settings")
        healthy = [offer(443, "/", self.web), offer(443, "/mcp/", self.web + "/mcp")]
        calls = self._run("", toml=ai(speech=down))
        self.assertEqual([c for c in calls if c in healthy], healthy, "a healthy endpoint left its own upstream")
        self.assertEqual([c for c in calls if c not in healthy], [offer(down, "/", http_(down))])
        with open(f"{self.d}/gateway.json") as f:
            self.assertEqual(json.load(f), {"host": f"ai.{_SUFFIX}", "sign_in": f"https://portal.{_SUFFIX}",
                                            "portal": self.web, "backends": {"/mcp": "http://127.0.0.1:1/mcp"},
                                            "hosted": True})
        # One of them goes down later: nothing changes for the others, and it comes back without a new setting.
        for broken in (down, self.up):
            live, owned = hosted(broken, self.up)
            self.assertEqual(self._run("", toml=ai(speech=broken), live=live, owned=owned, prefs=["svc:ai"]), [])
        live, owned = hosted(self.up, down)
        self.assertEqual(self._run("", toml=ai(mcp=down), live=live, owned=owned, prefs=["svc:ai"]), [])
        # Everything is down: the name goes to another machine, and the gateway ends what is still open here.
        live, owned = hosted(down, down)
        self.assertEqual(self._run("", toml=ai(down, down, dead), live=live, owned=owned, prefs=["svc:ai"]), ["serve drain svc:ai"])
        with open(f"{self.d}/gateway.json") as f:
            self.assertIs(json.load(f)["hosted"], False)
        # The gateway has not shown its login yet: it waits, the others do not.
        self.assertEqual(self._run("", toml=ai(mcp=down), owned={}), [offer(443, "/", self.web), offer(self.up, "/", self.web)])
        # It answers without a login: it alone is withdrawn, and the run reports it.
        _Upstream.paths = {"POST /mcp": 200}
        live, owned = hosted(self.up, self.up)
        self.assertEqual(self._run("", toml=ai(), live=live, owned=owned, prefs=["svc:ai"]),
                         ["serve --service=svc:ai --https=443 --set-path=/mcp/ off"])
        self.assertEqual(self.out["rc"], 1)
        _Upstream.paths = {}
        self.assertEqual(self._run("", toml=ai(down, down, dead), owned={}), [], "nothing answers, yet the name was offered")

    def test_one_machine_of_the_order_answers_for_a_per_host_service(self):
        def run(order: str, online: bool, **kw):
            toml = _svc_toml(self.d, self.up, _S_FORGE + _S_LLM).replace(
                "drain_s = 300", f"drain_s = 300\norder = {order}")
            return self._run("", toml=toml, status={**_TAGGED, "Peer": {"a": _peer("lead", "100.64.0.9", online, False)}}, **kw)
        llm = f"serve --bg --service=svc:llm-light --https=443 --set-path=/ {self.web}"
        self.assertEqual(run('["lead", "blade"]', True), [llm], "two machines answered with different data")
        self.assertIn("lead answers for it", self.out["log"])
        live, owned = self._forge_live(), self._forge_owned()
        calls = run('["lead", "blade"]', True, live=live, owned=owned, prefs=["svc:forge"])
        self.assertIn("serve drain svc:forge", calls, "the name kept two machines after the first came back")
        calls = run('["lead", "blade"]', False, live=live, prefs=[])
        self.assertIn("serve advertise svc:forge", calls, "nobody took over from an offline machine")
        os.unlink(os.path.join(self.d, "serve-owned.json"))
        for order in ('["blade", "lead"]', "[]", '["elsewhere"]'):
            self.assertIn(f"serve --bg --service=svc:forge --tcp={self.up} {self.tcp}", run(order, True), order)
            os.unlink(os.path.join(self.d, "serve-owned.json"))

    def test_forgejo_takes_the_shared_name_only_once_the_tailnet_routes_it(self):
        dropin = os.path.join(self.quadlet, "mios-forge.container.d", "60-mios-tailnet.conf")
        waiting = {"Self": {"Tags": ["tag:mios-blade"], "HostName": "blade"}, "MagicDNSSuffix": _SUFFIX}
        self._run(_S_FORGE, status=waiting)
        self.assertFalse(os.path.exists(dropin), "Forgejo moved to a name that resolves nowhere yet")
        self._run(_S_FORGE, live=self._forge_live(), prefs=["svc:forge"])
        self.assertTrue(os.path.exists(dropin))
        # Standing by keeps the shared name; withdrawing the service retires it.
        toml = _svc_toml(self.d, self.up, _S_FORGE).replace("drain_s = 300", 'drain_s = 300\norder = ["lead"]')
        self._run("", toml=toml, live=self._forge_live(), prefs=["svc:forge"],
                  status={**_TAGGED, "Peer": {"a": _peer("lead", "100.64.0.9", True, False)}})
        self.assertTrue(os.path.exists(dropin), "a standby machine renamed its Forgejo")

    def test_a_service_this_machine_never_offered_does_not_fail_the_run(self):
        _Upstream.paths = {"/api/v1/chats/": 200}
        self.assertEqual(self._run(_S_OWUI), [])
        self.assertEqual(self.out["rc"], 0, "a machine without this service reports a failed unit for ever")
        self.assertIn("refused", self.out["log"])
        live = {"Services": {"svc:open-webui": {"TCP": {"443": {"HTTPS": True}}, "Web": {
            f"open-webui.{_SUFFIX}:443": {"Handlers": {"/": {"Proxy": self.web}}}}}}}
        self._run(_S_OWUI, live=live, owned={"svc:open-webui|https:443:/": self.web}, prefs=["svc:open-webui"])
        self.assertEqual(self.out["rc"], 1, "withdrawing a live service that lost its login went unreported")
        _Upstream.paths, _Upstream.code = {}, 503
        self.assertEqual(self._run(_S_LLM), [])
        self.assertEqual(self.out["rc"], 0, "a service that does not run here failed the run")

    def test_a_wsl_guest_hosts_services_on_its_windows_host_and_changes_nothing_else(self):
        release = os.path.join(self.d, "osrelease")
        with open(release, "w") as f:
            f.write("6.18.0-microsoft-standard-WSL2\n")
        guest = (f"m.OSRELEASE = {release!r}\n"
                 "view = m.mios_toml.operator_view\n"
                 "def patched(*a, **k):\n"
                 "    got = view(*a, **k)\n"
                 "    got[0]['tailscale']['status'] = {'wsl_source': 'windows-host', 'windows_cli': CLI}\n"
                 "    return got\n"
                 "m.mios_toml.operator_view = patched\n")
        want = [f"serve --bg --service=svc:llm-light --https=443 --set-path=/ {self.web}"]
        route = "[tailscale.serve.routes.llm_light]\nenabled = false"
        toml = _svc_toml(self.d, self.up, _S_LLM).replace("[tailscale.serve]\nenabled = false", "[tailscale.serve]\nenabled = true")
        toml = toml.replace(route, route.replace("false", "true"))
        self._run("", toml=toml, code="import os\nCLI = os.environ['PATH'].split(':')[0] + '/tailscale'\n" + guest)
        self.assertEqual(self.calls, want, "the guest changed its Windows host's own Tailscale settings or routes")
        os.unlink(os.path.join(self.d, "serve-owned.json"))
        self._run("", toml=toml, code="CLI = '/nonexistent/tailscale.exe'\n" + guest)
        self.assertEqual((self.calls, self.out["rc"]), ([], 0), "a guest without interop fell back to its own tailscale")
        self._run("", toml=toml)                      # control: the same SSOT on a machine with its own tailscaled
        self.assertTrue([c for c in self.calls if c.startswith("set ")])
        self.assertIn(f"serve --bg --https={self.up} --set-path=/ {self.web}", self.calls)

    def _cockpit_toml(self, cockpit: int, headlamp: int) -> str:
        """svc:cockpit as the vendor file has it: Cockpit, and Headlamp on its own port (ADR-0032 D7)."""
        toml = _svc_toml(self.d, self.up, """
[tailscale.serve.routes.cockpit]
enabled = false
proto = "https"
upstream = "cockpit"
require_auth = true
auth_probe_paths = ["/cockpit/login"]
[tailscale.serve.routes.headlamp]
enabled = false
proto = "https"
upstream = "headlamp"
require_auth = true
auth_probe_paths = ["/clusters/main/api", "/clusters/main/version"]
[tailscale.services.cockpit]
enabled = true
routes = ["cockpit", "headlamp"]
data = "per-host"
""")
        return toml.replace("tailnet_https = 443\n", f"tailnet_https = 443\ncockpit = {cockpit}\nheadlamp = {headlamp}\n", 1)

    def test_a_k3s_workload_name_follows_the_pod(self):
        """The K3s contract: a workload behind a name runs with host networking on [network].loopback at its [ports]
        key. Headlamp's pod answers on one machine only, so only that machine offers svc:cockpit; when the pod moves,
        the old machine drains and the new one offers it. Nothing in the sync knows about K3s."""
        headlamp = _free_port()
        toml = self._cockpit_toml(self.up, headlamp)
        web = lambda port: f"http://127.0.0.1:{port}"     # noqa: E731
        both = [f"serve --bg --service=svc:cockpit --https=443 --set-path=/ {web(self.up)}",
                f"serve --bg --service=svc:cockpit --https={headlamp} --set-path=/ {web(headlamp)}"]

        def machine(name):
            return {"Self": {"Tags": ["tag:mios-blade"], "HostName": name}, "MagicDNSSuffix": _SUFFIX}

        def pod():
            srv = http.server.ThreadingHTTPServer(("127.0.0.1", headlamp), _Upstream)
            threading.Thread(target=srv.serve_forever, daemon=True).start()
            return srv

        def stop(srv):
            srv.shutdown()
            srv.server_close()

        running = pod()                                            # the pod runs on blade-a
        try:
            self.assertEqual(self._run("", toml=toml, status=machine("blade-a")), both,
                             "the machine that runs the pod did not offer the name with Headlamp's port")
            owned_a = self._svc_state()
        finally:
            stop(running)
        os.unlink(os.path.join(self.d, "serve-owned.json"))
        self.assertEqual(self._run("", toml=toml, status=machine("blade-b")), [],
                         "a machine without the pod offered the name")
        self.assertIn("svc:cockpit: an upstream is not answering", self.out["log"])
        # The pod moves to blade-b: blade-a stops taking new connections, blade-b offers the name.
        live = {"Services": {"svc:cockpit": {
            "TCP": {"443": {"HTTPS": True}, str(headlamp): {"HTTPS": True}},
            "Web": {f"cockpit.{_SUFFIX}:443": {"Handlers": {"/": {"Proxy": web(self.up)}}},
                    f"cockpit.{_SUFFIX}:{headlamp}": {"Handlers": {"/": {"Proxy": web(headlamp)}}}}}}}
        self.assertEqual(self._run("", toml=toml, status=machine("blade-a"), live=live, owned=owned_a,
                                   prefs=["svc:cockpit"]), ["serve drain svc:cockpit"])
        os.unlink(os.path.join(self.d, "serve-owned.json"))
        running = pod()
        try:
            self.assertEqual(self._run("", toml=toml, status=machine("blade-b")), both)
        finally:
            stop(running)

    def test_a_wsl_guest_with_its_own_tailscaled_takes_its_windows_name_and_the_suffix(self):
        release = os.path.join(self.d, "osrelease")
        with open(release, "w") as f:
            f.write("6.18.58.1-microsoft-standard-WSL2\n")

        def guest(source="guest", cli="os.environ['PATH'].split(':')[0] + '/tailscale'", wsl=True, suffix='"-wsl"'):
            code = ("import os\n"
                    + (f"m.OSRELEASE = {release!r}\n" if wsl else "m.OSRELEASE = '/nonexistent/osrelease'\n")
                    + "view = m.mios_toml.operator_view\n"
                    "def patched(*a, **k):\n"
                    "    got = view(*a, **k)\n"
                    f"    got[0]['tailscale']['status'] = {{'wsl_source': {source!r}, 'windows_cli': {cli}, 'timeout_ms': 2000}}\n"
                    "    return got\n"
                    "m.mios_toml.operator_view = patched\n")
            toml = _BASE + f'hostname = "hardware"\nwsl_guest_suffix = {suffix}\n'
            # The Windows host's tailscale.exe reports its own node: mios-x570 on the tailnet.
            win = {"Self": {"DNSName": f"mios-x570.{_SUFFIX}.", "HostName": "MIOS-X570"}}
            calls = run_sync(_SCRIPT, toml, {}, module_code=code, status_patch=win, out=self.out)
            return [c for c in calls if c.startswith("set ")]

        got = guest()
        self.assertEqual(len(got), 1, got)
        self.assertIn("--hostname=mios-x570-wsl", got[0].split(), "the guest did not enroll as <Windows name>-wsl")
        self.assertEqual(guest(source="windows-host"), [],
                         "a guest whose node is its Windows host changed that host's Tailscale settings")
        # Without the Windows node's name, or with a suffix that is no DNS label ending, the guest keeps its OS host
        # name, which never is the Windows node's: it sets no --hostname at all.
        for kwargs in ({"cli": "'/nonexistent/tailscale.exe'"}, {"suffix": '"wsl"'}, {"suffix": '"-WSL!"'}):
            got = guest(**kwargs)
            self.assertEqual(len(got), 1, (kwargs, got))
            self.assertFalse([a for a in got[0].split() if a.startswith("--hostname=")], (kwargs, got))
        # Control: the same SSOT on a machine that is no WSL guest is named after its mainboard, never "-wsl".
        got = guest(wsl=False)
        self.assertFalse([a for a in got[0].split() if a.startswith("--hostname=") and a.endswith("-wsl")], got)

    def test_post_and_tls_upstreams_are_probed_as_such(self):
        from unittest import mock
        mod = load_sync(_SCRIPT)
        _Upstream.paths = {"/v1/chat/completions": 405}
        self.assertEqual(mod._probe(self.web + "/v1/chat/completions"), "open")
        self.assertEqual(mod._probe(self.web.replace("http", "post") + "/v1/chat/completions"), "login")
        _Upstream.paths = {"POST /v1/chat/completions": 400}
        self.assertEqual(mod._probe(self.web.replace("http", "post") + "/v1/chat/completions"), "open")
        ep, why = mod._render_endpoint("cockpit", {"proto": "https", "upstream": "cockpit", "tls": True,
                                                   "auth_probe_paths": ["/", "ws:/socket", "post:/x"]},
                                       {"cockpit": 8110}, "127.0.0.1")
        self.assertEqual(why, "")
        self.assertEqual(ep["target"], "https+insecure://127.0.0.1:8110")
        self.assertEqual(ep["probes"], ["https://127.0.0.1:8110/", "wss://127.0.0.1:8110/socket", "posts://127.0.0.1:8110/x"])
        with mock.patch("http.client.HTTPSConnection") as tls, mock.patch("http.client.HTTPConnection") as plain:
            tls.return_value.getresponse.return_value.status = 401
            self.assertEqual(mod._probe(ep["probes"][0]), "login")
            self.assertFalse(plain.called)

    def test_unreadable_prefs_never_read_as_drained(self):
        live, owned = self._forge_live(), self._forge_owned()
        self.assertEqual(self._run(_S_FORGE, live=live, owned=owned, prefs="not json"), [])
        _Upstream.code = 503            # unknown advertise state: the drain is re-asserted (idempotent)
        self.assertEqual(self._run(_S_FORGE, live=live, owned=owned, prefs="not json"), ["serve drain svc:forge"])

    def test_check_reports_without_changing(self):
        self.assertEqual(self._run(_S_FORGE, args=("--check",)), [])
        self.assertEqual(self._svc_state(), {})
        self.assertEqual(self._run(_S_FORGE, args=("--dry-run",)), [], "--dry-run ran a command")

    def test_live_services_keys_only_the_service_name(self):
        mod = load_sync(_SCRIPT)
        status = {"Services": {"svc:forge": {
            "TCP": {"443": {"HTTPS": True}, "8410": {"TCPForward": "127.0.0.1:8410", "TerminateTLS": "x"}},
            "Web": {f"forge.{_SUFFIX}:443": {"Handlers": {"/": {"Proxy": "http://127.0.0.1:8400"}}},
                    "forge.old-tailnet.ts.net:443": {"Handlers": {"/": {"Proxy": "http://127.0.0.1:1"}}}}},
            "svc:tun": {"Tun": True}}}
        live, foreign = mod.live_services(status, _SUFFIX)
        self.assertEqual(live["svc:forge"], {"https:443:/": "http://127.0.0.1:8400",
                                             "tlstcp:8410:": "tcp://127.0.0.1:8410"})
        self.assertEqual(foreign, {"svc:forge": ["forge.old-tailnet.ts.net:443"]})
        self.assertEqual(live["svc:tun"], {"tun:*:": "tun:"})

    def test_render_rejects_what_it_cannot_serve(self):
        mod = load_sync(_SCRIPT)
        import tomllib
        base = tomllib.loads(_svc_toml(self.d, 8400, ""))
        ok = 'data = "stateless"\n'
        for bad, why in (('[tailscale.services.Bad_Name]\nenabled = true\nroutes = ["llm_light"]\n' + ok, "DNS label"),
                         ('[tailscale.services.x]\nenabled = true\nroutes = ["nope"]\n' + ok, "no such route"),
                         ('[tailscale.services.x]\nenabled = true\nroutes = ["llm_light"]\nhosts = ["*"]\n' + ok, "hosts"),
                         ('[tailscale.services.x]\nenabled = true\nroutes = []\n' + ok, "routes"),
                         # the failover choice for its state is explicit, and a pin names one host
                         ('[tailscale.services.x]\nenabled = true\nroutes = ["llm_light"]\n', "data must say"),
                         ('[tailscale.services.x]\nenabled = true\nroutes = ["llm_light"]\ndata = "shared"\n',
                          "data must say"),
                         ('[tailscale.services.x]\nenabled = true\nroutes = ["llm_light"]\ndata = "pinned"\n',
                          "exactly one host"),
                         ('[tailscale.services.x]\nenabled = true\nroutes = ["llm_light"]\ndata = "pinned"\n'
                          'hosts = ["host:a", "host:b"]\n', "exactly one host"),
                         ('[tailscale.serve.routes.y]\nproto = "https"\nupstream = "llm_light"\ntarget_path = "/a/"\n'
                          '[tailscale.services.x]\nenabled = true\nroutes = ["y"]\n' + ok, "target_path")):
            data = tomllib.loads(_svc_toml(self.d, 8400, bad))
            services, errors, _settings = mod.render_services(data)
            self.assertEqual(services, [], bad)
            self.assertTrue(any(why in e for e in errors), (bad, errors))
        broken = {**base, "tailscale": {**base["tailscale"], "services": {**base["tailscale"]["services"],
                                                                          "drain_s": "soon"}}}
        self.assertIsNone(mod.render_services(broken)[2], "an unusable table still planned withdrawals")

    def test_a_name_never_carries_a_route_without_a_sign_in_unless_it_is_listed(self):
        """Also when a file of the machine adds the route to the name, or turns the name on."""
        import tomllib
        mod = load_sync(_SCRIPT)
        data = tomllib.loads(_svc_toml(self.d, 8400, _S_LLM + _S_OWUI))
        self.assertEqual([s["svc"] for s in mod.render_services(data)[0]], ["svc:llm-light", "svc:open-webui"])
        for listed in ([], ["forge_http"], None):
            settings = data["tailscale"]["services"]
            settings.pop("open_routes", None)
            if listed is not None:
                settings["open_routes"] = listed
            services, errors, _settings = mod.render_services(data)
            self.assertEqual([s["svc"] for s in services], ["svc:open-webui"], listed)
            self.assertTrue(any("svc:llm-light" in e and "no sign-in" in e for e in errors), errors)

    def test_plan_is_pure_and_owns_only_what_it_added_or_adopted(self):
        mod = load_sync(_SCRIPT)
        ep = {"name": "llm_light", "proto": "https", "port": 443, "path": "/", "target": "http://127.0.0.1:1"}
        up = [{"svc": "svc:a", "state": "up", "endpoints": [ep]}]
        self.assertEqual([a for a, _s, _e in mod.plan_services(up, {}, {}, {}, frozenset(), 0, 300)], ["add"])
        live = {"svc:a": {"https:443:/": "http://127.0.0.1:1"}}
        self.assertEqual([a for a, _s, _e in mod.plan_services(up, live, {}, {}, frozenset({"svc:a"}), 0, 300)],
                         ["adopt"])
        owned = {"svc:a|https:443:/": "http://127.0.0.1:1", "svc:b|tcp:22:": "tcp://127.0.0.1:22"}
        plan = mod.plan_services(up, live, {}, owned, frozenset({"svc:a"}), 0, 300)
        self.assertEqual([(a, s) for a, s, _e in plan], [("keep", "svc:a"), ("forget", "svc:b")])

    def test_policy_renders_from_the_ssot_and_never_applies(self):
        mod = load_sync(_SCRIPT)
        import tomllib
        data = tomllib.loads(_svc_toml(self.d, 8400, _S_FORGE.replace("enabled = true", "enabled = false")
                                       + _S_LLM + 'hosts = ["tag:mios-gpu", "host:blade"]\n'))
        pol = mod.render_policy(data)
        self.assertEqual(pol["tagOwners"], {"tag:mios-blade": ["autogroup:admin"], "tag:mios-gpu": ["autogroup:admin"]})
        self.assertEqual(pol["autoApprovers"]["services"],
                         {"svc:forge": ["tag:mios-blade"], "svc:llm-light": ["tag:mios-gpu"]})
        by = {g["dst"][0]: g for g in pol["grants"]}
        self.assertEqual(by["svc:forge"], {"src": ["autogroup:member", "tag:mios-blade"], "dst": ["svc:forge"],
                                           "ip": ["443", "8400"]})
        self.assertEqual(by["svc:llm-light"]["ip"], ["443"])
        defs = {d["name"]: (d["ports"], d["data"]) for d in pol["serviceDefinitions"]}
        self.assertEqual(defs, {"svc:forge": (["tcp:443", "tcp:8400"], "per-host"),
                                "svc:llm-light": (["tcp:443"], "stateless")})
        # Tagging a node takes it out of "a member's own device": host_access keeps that access.
        self.assertEqual(by["tag:mios-blade"], {"src": ["autogroup:member"], "dst": ["tag:mios-blade", "tag:mios-gpu"],
                                                "ip": ["*"]})
        bad = tomllib.loads(_svc_toml(self.d, 8400, _S_LLM + 'hosts = ["*"]\n'))
        with self.assertRaises(ValueError):
            mod.render_policy(bad)

        # PostgreSQL adds people to the services it gives them, and to nothing else.
        people = [{"tailscale": "anna@example.com", "services": {"llm-light"}}, {"tailscale": "", "services": {"forge"}}]
        more = {g["dst"][0]: g for g in mod.render_policy(data, people)["grants"]}
        self.assertEqual(more.pop("svc:llm-light")["src"], ["anna@example.com", *by.pop("svc:llm-light")["src"]])
        self.assertEqual(more, by)

    def test_policy_grants_the_cluster_ports_between_the_machine_tags_from_the_ports_table(self):
        mod = load_sync(_SCRIPT)
        import tomllib
        cluster = ('[tailscale.cluster]\ntcp = ["k3s_api", "k3s_etcd", "login_db", "login_db_vote"]\n'
                   'udp = ["k3s_vxlan"]\n')
        base = _svc_toml(self.d, 8400, _S_FORGE + cluster).replace(
            "tailnet_https = 443\n", "tailnet_https = 443\nk3s_api = 8450\nlogin_db = 8610\nk3s_vxlan = 8472\n", 1)
        base = base.replace('host_tags = ["tag:mios-blade"]', 'host_tags = ["tag:mios-blade", "tag:mios-dev", "tag:mios-full"]')
        pol = mod.render_policy(tomllib.loads(base))
        machines = ["tag:mios-blade", "tag:mios-dev", "tag:mios-full"]
        grant = [g for g in pol["grants"] if g["src"] == machines and g["dst"] == machines]
        self.assertEqual(grant, [{"src": machines, "dst": machines, "ip": ["tcp:8450", "tcp:8610", "udp:8472"]}])
        # A key that [ports] does not have yet is left out and named, never guessed.
        self.assertEqual(pol["clusterPortsNotInSsot"], ["k3s_etcd", "login_db_vote"])
        # The numbers are [ports]'s: change one there and the grant follows.
        moved = mod.render_policy(tomllib.loads(base.replace("k3s_api = 8450", "k3s_api = 6443")))
        self.assertIn("tcp:6443", next(g for g in moved["grants"] if g["src"] == machines)["ip"])
        with self.assertRaises(ValueError):
            mod.render_policy(tomllib.loads(base.replace('udp = ["k3s_vxlan"]', 'udp = ["8472/udp"]')))
        # The admin console's step: the port a service definition lacks, from what the tailnet defines (CapMap).
        caps = {"services/forge": [{"Name": "svc:forge", "Addrs": ["100.64.0.9"], "Ports": ["tcp:443", "tcp:9999"]}]}
        defined = mod.defined_ports({"Self": {"CapMap": caps}})
        self.assertEqual(defined, {"svc:forge": ["tcp:443", "tcp:9999"]})
        steps = mod.render_policy(tomllib.loads(base), defined=defined)["adminConsoleSteps"]
        self.assertEqual(steps[0], "define port tcp:8400 on svc:forge")
        self.assertTrue(steps[1].startswith("remove port tcp:9999 from svc:forge"), steps)
        self.assertEqual(pol["adminConsoleSteps"], ["define the ports tcp:443, tcp:8400 on svc:forge"])
        self.assertIsNone(mod.defined_ports({}))

    def test_vendor_cockpit_carries_headlamp_behind_its_own_login(self):
        """ADR-0032 D7: Headlamp is the second route of the name cockpit, on [ports].headlamp, and asks for a token on
        both cluster paths. The catalogue stays within the tailnet's 10 names and every name keeps its login."""
        mod = load_sync(_SCRIPT)
        import tomllib
        with open(os.path.join(_ROOT, "usr", "share", "mios", "mios.toml"), "rb") as f:
            data = tomllib.load(f)
        ts, ports = data["tailscale"], data["ports"]
        route = ts["serve"]["routes"]["headlamp"]
        self.assertEqual((route["proto"], route["upstream"], route["require_auth"], route["auth_probe_paths"]),
                         ("https", "headlamp", True, ["/clusters/main/api", "/clusters/main/version"]))
        self.assertFalse(route["enabled"], "Headlamp got a node-name route of its own")
        self.assertEqual(ports["headlamp"], 8480)
        self.assertEqual(data["ports"]["categories"]["cluster"]["members"].index("headlamp"), 3)
        self.assertEqual(ts["services"]["cockpit"]["routes"], ["cockpit", "headlamp"])
        self.assertLessEqual(len([k for k, v in ts["services"].items() if isinstance(v, dict)]), 10)
        policy = mod.render_policy(data)
        self.assertEqual(next(g["ip"] for g in policy["grants"] if g["dst"] == ["svc:cockpit"]), ["443", "8480"])
        self.assertEqual(next(d["ports"] for d in policy["serviceDefinitions"] if d["name"] == "svc:cockpit"),
                         ["tcp:443", "tcp:8480"])
        self.assertIn("define the ports tcp:443, tcp:8480 on svc:cockpit", policy["adminConsoleSteps"])
        # Every port of every name asks for a login, except what open_routes names on purpose.
        forced = {k: ({**v, "enabled": True} if isinstance(v, dict) else v) for k, v in ts["services"].items()}
        services, errors, _settings = mod.render_services({**data, "tailscale": {**ts, "services": {**forced, "enabled": True}}})
        self.assertEqual(errors, [])
        cockpit = next(s for s in services if s["key"] == "cockpit")
        self.assertTrue(all(ep["require_auth"] for ep in cockpit["endpoints"]))
        self.assertEqual([ep["port"] for ep in cockpit["endpoints"]], [443, 8480])
        self.assertEqual(ts["wsl_guest_suffix"], "-wsl")
        self.assertEqual(ts["status"]["wsl_source"], "windows-host", "a WSL guest runs its own tailscaled only by the owner's choice")
        cluster = ts["cluster"]
        self.assertEqual(sorted(cluster["tcp"] + cluster["udp"]),
                         sorted(["k3s_api", "k3s_etcd", "k3s_etcd_peer", "k3s_vxlan", "k3s_kubelet", "login_db",
                                 "login_db_api", "login_db_vote", "login_db_vote_peer"]))
        self.assertEqual(cluster["udp"], ["k3s_vxlan"])

    def test_vendor_catalogue_covers_the_user_facing_ports_and_never_loopback_plumbing(self):
        """The shipped catalogue renders whole: every [tailscale.services.*] entry, switched on,
        resolves its routes to [ports] keys with an explicit data choice, the policy renders, and
        no [ports] key documented LOOPBACK only (other than one its comment routes to the tailnet)
        is ever a service's upstream -- a loopback bind is that service's access control."""
        mod = load_sync(_SCRIPT)
        import tomllib
        toml_path = os.path.join(_ROOT, "usr", "share", "mios", "mios.toml")
        with open(toml_path, "rb") as f:
            data = tomllib.load(f)
        ts = data["tailscale"]
        declared = sorted(k for k, v in ts["services"].items() if isinstance(v, dict))
        forced = {k: ({**v, "enabled": True} if isinstance(v, dict) else v) for k, v in ts["services"].items()}
        services, errors, settings = mod.render_services(
            {**data, "tailscale": {**ts, "services": {**forced, "enabled": True}}})
        self.assertEqual(errors, [])
        self.assertEqual(sorted(s["key"] for s in services), declared)
        self.assertTrue(all(s["data"] in mod.SERVICE_DATA for s in services))
        self.assertTrue(all(s["hosts"] == settings["host_tags"] for s in services),
                        "a vendor service is pinned to fewer than every MiOS Blade and node")
        policy = mod.render_policy(data)
        # A tailnet may define 10 Tailscale Services: an eleventh entry could never get its name.
        self.assertLessEqual(len(policy["serviceDefinitions"]), 10)
        self.assertEqual({k for k in declared if not ts["services"][k]["enabled"]}, {"guacamole", "llm-heavy"})
        # The ports the tailnet's admin console declares for the name: Tailscale uses a machine only when it has them all.
        ai = next(s for s in services if s["key"] == "ai")
        self.assertEqual(next(d["ports"] for d in policy["serviceDefinitions"] if d["name"] == "svc:ai"),
                         [f"tcp:{n}" for n in (443, 8178, 8179, 8510, 8800)])
        self.assertTrue(all(ep["require_auth"] for ep in ai["endpoints"]), "a port of MiOS AI answers without a sign-in")
        sys.path.insert(0, os.path.join(_ROOT, "tests"))
        from settings_page import fields
        toggles = fields(*(f"tailscale.services.{k}.enabled" for k in declared + ["no-such-service"]))
        self.assertEqual(sorted(k.split(".")[2] for k in toggles), declared, "the settings page offers a service that does not exist, or misses one")
        # Terminals, an IDE and consoles: the tailnet's owner alone reaches them by default.
        sources = {src for g in policy["grants"] for src in g["src"] if not src.startswith("tag:")}
        self.assertEqual(sources, {"autogroup:owner"})
        self.assertNotIn("replicated", {s["data"] for s in services}, "nothing here replicates its data yet")
        self.assertNotIn("ConditionVirtualization", data["units"]["mios-tailscale-sync.service"]["Unit"],
                         "a WSL guest never hosts a service")
        loopback_only = set()
        with open(toml_path, encoding="utf-8") as f:
            in_ports = False
            for line in f:
                if line.startswith("["):
                    in_ports = line.strip() == "[ports]"
                    continue
                if in_ports and "=" in line and "LOOPBACK only" in line and "tailnet via" not in line:
                    loopback_only.add(line.split("=", 1)[0].strip())
        self.assertIn("mcp", loopback_only, "the LOOPBACK-only scan no longer sees [ports]")
        routes = ts["serve"]["routes"]
        published = {routes[ep["name"]]["upstream"] for s in services for ep in s["endpoints"]}
        self.assertEqual(published & loopback_only, set(), "loopback-only plumbing is published on the tailnet")
        for key in ("open_webui_tailnet", "forge_http", "portal_tailnet", "cockpit", "code_server", "mcp_gateway"):
            self.assertIn(key, published, f"[ports].{key} has no named service")
        # Nothing answers under a shared name without a sign-in, except what [tailscale.services].open_routes names.
        open_ = {n for s in ts["services"].values() if isinstance(s, dict) for n in s["routes"]
                 if not routes[n].get("require_auth")}
        self.assertEqual(open_ - set(ts["services"]["open_routes"]), set(), "a name offers a port without a sign-in")
        self.assertEqual(set(ts["services"]["ai"]["routes"]), {"portal", "mcp_gateway"}, "MiOS AI has one entry point")
        self.assertEqual({routes[n]["upstream"] for n in ts["services"]["llm-heavy"]["routes"]}, {"portal_tailnet"})
        self.assertEqual(published & {"llm_light", "llm_heavy", "cpu_node", "searxng", "whisper", "piper"}, set())
        # These answer this machine's programs without a login; the Portal is published from portal_tailnet.
        every = {r["upstream"] for r in routes.values()}
        self.assertNotIn("agent_pipe", every)
        # Open WebUI's own address signs in this machine's programs by the kernel's answer; the tailnet reaches Open
        # WebUI only through its sign-in listener for the tailnet (the owner, 5 December 04:40).
        self.assertNotIn("open_webui", every)

    def test_a_forbidden_answer_counts_as_a_login(self):
        from unittest import mock
        mod = load_sync(_SCRIPT)
        with mock.patch("http.client.HTTPConnection") as connect:
            resp = connect.return_value.getresponse.return_value
            resp.getheader.return_value = ""
            for status, want in ((401, "login"), (403, "login"), (200, "open"), (405, "open"), (503, "down")):
                resp.status = status
                self.assertEqual(mod._probe("http://127.0.0.1:8050/control/status"), want, status)


# ---------------------------------------------------------------- the read-only agent share
import pwd  # noqa: E402
import urllib.error  # noqa: E402
import urllib.request  # noqa: E402


def _free_port() -> int:
    import socket
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class TestAgentShare(unittest.TestCase):
    """--share-serve as an unprivileged uid: world-readable regular files only, no link of
    any kind followed, sandboxed content types. Each refusal is the live exploit shape:
    an entry an agent plants in the group-writable share."""

    @classmethod
    def setUpClass(cls):
        cls.base = tempfile.mkdtemp(prefix="mios-share-")
        os.chmod(cls.base, 0o755)
        root = cls.root = os.path.join(cls.base, "share")
        os.mkdir(root, 0o755)
        os.chmod(root, 0o755)
        outside = os.path.join(cls.base, "outside")
        os.mkdir(outside, 0o755)
        os.chmod(outside, 0o755)

        def put(path, text, mode):
            with open(path, "w") as f:
                f.write(text)
            os.chmod(path, mode)
        put(os.path.join(root, "ok.txt"), "fixture-public\n", 0o644)
        put(os.path.join(root, "secret.txt"), "fixture-root-only\n", 0o600)
        put(os.path.join(root, "evil.html"), "<script>alert(1)</script>\n", 0o644)
        put(os.path.join(outside, "public-out.txt"), "fixture-outside\n", 0o644)
        put(os.path.join(outside, "root-only.txt"), "fixture-outside-secret\n", 0o600)
        os.symlink(os.path.join(outside, "root-only.txt"), os.path.join(root, "link-secret"))
        os.symlink(os.path.join(outside, "public-out.txt"), os.path.join(root, "link-public"))
        os.symlink(outside, os.path.join(root, "linkdir"))
        os.link(os.path.join(outside, "public-out.txt"), os.path.join(root, "hard.txt"))
        sub = os.path.join(root, "sub")
        os.mkdir(sub, 0o755)
        os.chmod(sub, 0o755)
        put(os.path.join(sub, "nested.txt"), "fixture-nested\n", 0o644)
        cls.big = "".join(f"{i:07d}\n" for i in range(40000))          # 320 kB: several chunks
        put(os.path.join(sub, "big.txt"), cls.big, 0o644)
        cls.port = _free_port()
        env = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_")}
        user = None
        if os.geteuid() == 0:
            user = pwd.getpwnam("nobody").pw_uid
            can_read = subprocess.run([sys.executable, "-c", "import sys; open(sys.argv[1]).close(); "
                                       "open(sys.argv[2]).close()", _SCRIPT, os.path.join(root, "ok.txt")],
                                      user=user, group=user, extra_groups=[], capture_output=True)
            if can_read.returncode != 0:
                import shutil
                shutil.rmtree(cls.base, ignore_errors=True)
                raise unittest.SkipTest("this tree or TMPDIR is not readable by uid nobody "
                                        "(the share server never runs as root)")
        cls.proc = subprocess.Popen(
            [sys.executable, _SCRIPT, "--share-serve", "--root", root, "--bind", "127.0.0.1",
             "--port", str(cls.port), "--prefix", "/share/"],
            env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
            user=user, group=user, extra_groups=[] if user is not None else None)
        import time
        for _ in range(100):
            try:
                urllib.request.urlopen(f"http://127.0.0.1:{cls.port}/share/ok.txt", timeout=1).read()
                break
            except OSError:
                if cls.proc.poll() is not None:
                    raise AssertionError(f"the share server exited {cls.proc.returncode}: "
                                         f"{cls.proc.stdout.read().decode(errors='replace')[-400:]}") from None
                time.sleep(0.1)

    @classmethod
    def tearDownClass(cls):
        cls.proc.terminate()
        cls.proc.wait(timeout=10)
        import shutil
        shutil.rmtree(cls.base, ignore_errors=True)

    def _get(self, path):
        try:
            with urllib.request.urlopen(f"http://127.0.0.1:{self.port}{path}", timeout=5) as r:
                return r.status, r.read().decode(), dict(r.headers)
        except urllib.error.HTTPError as e:
            return e.code, "", dict(e.headers)

    def test_positive_world_readable_files_and_listing(self):
        code, body, headers = self._get("/share/ok.txt")
        self.assertEqual((code, body), (200, "fixture-public\n"))
        self.assertIn("sandbox", headers.get("Content-Security-Policy", ""))
        self.assertEqual(headers.get("X-Content-Type-Options"), "nosniff")
        self.assertEqual(self._get("/share/sub/nested.txt")[:2], (200, "fixture-nested\n"))
        self.assertEqual(self._get("/ok.txt")[0], 200)              # prefix stripped or not
        code, listing, _h = self._get("/share/")
        self.assertEqual(code, 200)
        self.assertEqual(sorted(listing.split()), ["evil.html", "ok.txt", "sub/"],
                         "the listing names a link, a root-only or a hard-linked file")
        code, body, headers = self._get("/share/sub/big.txt")
        self.assertEqual((code, headers.get("Content-Length"), body), (200, str(len(self.big)), self.big),
                         "a file larger than one chunk was not served byte for byte")

    def test_shipped_unit_route_and_tmpfiles_keep_the_share_behind_a_proxy(self):
        """The share is reached only as: tailnet route -> loopback proxy -> a DynamicUser
        process. Negative: no route carries a directory, and the unit names no User=/root."""
        import tomllib
        with open(os.path.join(_ROOT, "usr/share/mios/mios.toml"), "rb") as f:
            ssot = tomllib.load(f)
        with open(os.path.join(_ROOT, "usr/lib/systemd/system/mios-agent-share.service")) as f:
            unit = f.read()
        route = ssot["tailscale"]["serve"]["routes"]["agent_share"]
        self.assertEqual((route["proto"], route["upstream"], route["enabled"]), ("https", "agent_share", False))
        for name, r in ssot["tailscale"]["serve"]["routes"].items():
            self.assertNotIn("dir", r, f"route {name} is a directory handler (root tailscaled follows links)")
        self.assertIn("\nDynamicUser=yes\n", unit)
        self.assertNotRegex(unit, r"(?m)^User=", "the share server was pinned to an account")
        self.assertIn("LoadCredential=share.json:%t/mios-agent-share-config/config.json", unit)
        self.assertIn("Requires=mios-agent-share-config.service", unit)
        self.assertIn("ExecStart=/usr/libexec/mios/mios-tailscale-sync --share-serve --share-config %d/share.json", unit)
        share = ssot["paths"]["srv_agent_share_dir"]
        # Law 7/8: the unit restates neither the share dir nor the route path; the server
        # reads both from the vendor + host tiers.
        for copy in (share, route["path"]):
            self.assertNotIn(copy, unit.split("\n[Service]", 1)[1], f"the unit restates {copy}")
        mod = load_sync(_SCRIPT)
        env = {"MIOS_VENDOR_TOML": os.path.join(_ROOT, "usr/share/mios/mios.toml"),
               "MIOS_VENDOR_TOML_D": os.path.join(self.base, "none.d"),
               "MIOS_HOST_TOML": os.path.join(self.base, "none.toml"), "MIOS_HOST_TOML_D": os.path.join(self.base, "none.d")}
        import unittest.mock as um
        with um.patch.dict(os.environ, env):
            self.assertEqual(mod._share_defaults(), (share, route["path"]))
            host = os.path.join(self.base, "host.toml")
            with open(host, "w") as f:
                f.write('[paths]\nsrv_agent_share_dir = "/srv/elsewhere"\n[tailscale.serve.routes.agent_share]\npath = "/s/"\n')
            with um.patch.dict(os.environ, {"MIOS_HOST_TOML": host}):
                self.assertEqual(mod._share_defaults(), ("/srv/elsewhere", "/s/"), "a host override is not followed")
        with open(os.path.join(_ROOT, "usr/lib/tmpfiles.d/50-mios.conf")) as f:
            tmpfiles = [ln.split() for ln in f if ln.startswith("d ")]
        self.assertIn(["d", share, "2775", "1000", "mios-ai", "-"], tmpfiles, "Law 2: the share is not declared")
        self.assertIn(["d", ssot["paths"]["run_credential_inbox_dir"], "1730", "root", "mios-ai", "-"], tmpfiles,
                      "the Portal's credential inbox is not declared (or is listable by its writers)")

    def test_negative_no_link_or_private_file_is_served(self):
        for path in ("/share/link-secret", "/share/link-public", "/share/linkdir/public-out.txt",
                     "/share/secret.txt", "/share/hard.txt", "/share/../outside/public-out.txt",
                     "/share/%2e%2e/outside/public-out.txt", "/share/sub/../../outside/public-out.txt"):
            code, body, _h = self._get(path)
            self.assertEqual(code, 404, f"{path} was served")
            self.assertNotIn("fixture-outside", body)

    def test_negative_html_is_never_rendered(self):
        code, body, headers = self._get("/share/evil.html")
        self.assertEqual(code, 200)
        self.assertEqual(headers.get("Content-Type"), "application/octet-stream")
        self.assertIn("sandbox", headers.get("Content-Security-Policy", ""))

    def test_negative_never_serves_as_root(self):
        if os.geteuid() != 0:
            self.skipTest("needs root to prove the refusal")
        r = subprocess.run([sys.executable, _SCRIPT, "--share-serve", "--root", self.root,
                            "--bind", "127.0.0.1", "--port", str(_free_port())],
                           capture_output=True, text=True, timeout=30)
        self.assertEqual(r.returncode, 2)
        self.assertIn("refusing to serve as root", r.stdout + r.stderr)
        r = subprocess.run([sys.executable, _SCRIPT, "--share-serve", "--root", self.root,
                            "--bind", "0.0.0.0", "--port", str(_free_port())],
                           capture_output=True, text=True, timeout=30, user=pwd.getpwnam("nobody").pw_uid)
        self.assertEqual(r.returncode, 2, "a non-loopback bind was accepted")



# ------------------------------------------------------------------ the portal's probe list
import ast  # noqa: E402
import re  # noqa: E402
import tomllib  # noqa: E402

_AGENT_PIPE = os.path.join(_ROOT, "usr", "lib", "mios", "agent-pipe")
_ROUTE_METHODS = {"get", "post", "put", "delete", "patch", "head", "options", "api_route", "websocket"}
# Published without a login on purpose; every other ungated agent-pipe route is a probe.
_PUBLIC_ROUTES = {
    "/login": "the login page", "/portal/login": "the login POST",
    "/portal/logout": "drops the cookie and redirects to /login",
    "/sw.js": "the login page's service worker",
    "/.well-known/oauth-authorization-server": "where a program finds the sign-in",
    "/portal/register": "stores nothing", "/portal/authorize": "asks for the login itself",
    "/portal/token": "needs a single-use code of a signed-in person",
    "/portal/icon.svg": "PWA asset", "/portal/icon-192.png": "PWA asset",
    "/portal/icon-512.png": "PWA asset", "/portal/manifest.webmanifest": "PWA asset",
    "/portal/xterm.js": "vendored terminal asset", "/portal/xterm.css": "vendored terminal asset",
    "/portal/addon-fit.js": "vendored terminal asset",
    "/.well-known/agntcy-manifest.json": "discovery manifest, the class of the agent cards",
    "/passport/public-key": "a public key", "/passport/verify": "stateless passport check for any agent",
    "/portal/device": "a device without a login asks for its number here (devices.py); the number opens nothing",
}
# Sign-in paths (auth.SIGN_IN_PATHS) whose handler asks for the login itself: still probed, because they answer a
# person's own data once signed in.
_SELF_GATED = {
    "/portal/devices": "the person's signed-in devices; anonymous on the tailnet it redirects to /login",
    "/portal/second-step": "second-factor verification step during sign-in; requires pending sign-in state",
}


def agent_pipe_routes(root: str = _AGENT_PIPE) -> set:
    """{(method, path)} of every route decorator/registration in agent-pipe's non-test source."""
    out = set()
    for dp, dn, fn in os.walk(root):
        dn[:] = [d for d in dn if d not in ("tests", "__pycache__", ".venv")]
        for f in fn:
            if not f.endswith(".py") or f.startswith("test_"):
                continue
            with open(os.path.join(dp, f), encoding="utf-8") as fh:
                tree = ast.parse(fh.read())
            for node in ast.walk(tree):
                if (isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute)
                        and node.func.attr in _ROUTE_METHODS | {"add_api_route", "add_websocket_route"}
                        and node.args and isinstance(node.args[0], ast.Constant)
                        and isinstance(node.args[0].value, str) and node.args[0].value.startswith("/")):
                    method = "websocket" if "websocket" in node.func.attr else node.func.attr
                    out.add((method, node.args[0].value))
    return out


def server_auth_scope(server: str = os.path.join(_AGENT_PIPE, "server.py")) -> tuple:
    """(_AUTH_GATED_PREFIXES, _AUTH_OPEN_PATHS) as server.py hands them to inbound_auth_mw."""
    with open(server, encoding="utf-8") as fh:
        tree = ast.parse(fh.read())
    got = {}
    for node in tree.body:
        if isinstance(node, ast.Assign) and len(node.targets) == 1 and isinstance(node.targets[0], ast.Name) \
                and node.targets[0].id in ("_AUTH_GATED_PREFIXES", "_AUTH_OPEN_PATHS"):
            v = node.value
            if isinstance(v, ast.Call) and v.args:            # frozenset({...})
                v = v.args[0]
            got[node.targets[0].id] = set(ast.literal_eval(v))
    return got["_AUTH_GATED_PREFIXES"], got["_AUTH_OPEN_PATHS"]


def uncovered_routes(routes: set, probes: list, gated: set, open_paths: set) -> list:
    """The agent-pipe routes a front door on that upstream would publish unchecked."""
    missing = []
    for method, path in sorted(routes):
        if path in open_paths or path in _PUBLIC_ROUTES:
            continue
        if method == "websocket":   # HTTP middleware never sees a websocket: probe each one
            if "ws:" + re.sub(r"\{[^}]+\}", "0", path) not in probes:
                missing.append(f"websocket {path}")
            continue
        scope = next((g for g in sorted(gated) if path.startswith(g)), None)
        if scope:   # inbound_auth_mw gates the prefix: one probe under it proves the gate
            if not any(q.startswith(scope) and q not in open_paths for q in probes):
                missing.append(f"{path} (no probe under {scope})")
        elif re.sub(r"\{[^}]+\}", "0", path) not in probes:
            missing.append(path)
    return missing


class TestPortalProbeCoverage(unittest.TestCase):
    def setUp(self):
        with open(os.path.join(_ROOT, "usr", "share", "mios", "mios.toml"), "rb") as fh:
            route = tomllib.load(fh)["tailscale"]["serve"]["routes"]["portal"]
        self.probes = route["auth_probe_paths"]
        self.public = route.get("public_paths", [])
        self.routes = agent_pipe_routes()
        self.gated, self.open = server_auth_scope()

    def test_the_scan_sees_the_real_route_table(self):
        # Guard against a scanner that finds nothing and passes vacuously.
        for want in (("post", "/skills/run"), ("post", "/dci/deliberate"), ("get", "/kg/lookup"),
                     ("get", "/"), ("post", "/v1/chat/completions"), ("websocket", "/portal/term/{port}")):
            self.assertIn(want, self.routes)
        self.assertGreater(len(self.routes), 60)
        self.assertEqual(self.gated, {"/v1/", "/a2a"})

    def test_vendor_portal_probes_cover_every_agent_pipe_route(self):
        self.assertEqual(uncovered_routes(self.routes, self.probes, self.gated, self.open), [])

    def test_the_round_four_probe_list_misses_the_ungated_routes(self):
        # Negative control: v2's three probes let /skills/run, /dci/*, /kg/lookup through.
        missing = uncovered_routes(self.routes, ["/", "/v1/chat/completions", "/a2a"], self.gated, self.open)
        for path in ("/skills/run", "/dci/deliberate", "/kg/lookup", "/iostest", "/v1"):
            self.assertIn(path, missing)

    def test_a_new_route_is_never_missed(self):
        extra = self.routes | {("get", "/newcap/run"), ("websocket", "/newws")}
        self.assertEqual(uncovered_routes(extra, self.probes, self.gated, self.open),
                         ["/newcap/run", "websocket /newws"])

    def test_public_pages_are_ones_agent_pipe_serves_without_a_login(self):
        # A page the check lets answer without a login must be one agent-pipe lets everyone see.
        with open(os.path.join(_AGENT_PIPE, "mios_pipe", "auth.py"), encoding="utf-8") as fh:
            tree = ast.parse(fh.read())
        sign_in = next(set(ast.literal_eval(n.value.args[0])) for n in tree.body if isinstance(n, ast.Assign)
                       and getattr(n.targets[0], "id", "") == "SIGN_IN_PATHS")
        self.assertIn("/portal/device", self.public)
        self.assertEqual(set(self.public) - sign_in, set())
        self.assertEqual(set(self.public) - set(self.probes), set())

    def test_public_exemptions_still_name_real_routes(self):
        paths = {p for _m, p in self.routes}
        self.assertEqual(set(_PUBLIC_ROUTES) - paths, set(), "an exemption names a route that no longer exists")

    def test_a_sign_in_path_is_public_or_gates_itself_and_never_both(self):
        """The Portal's gate lets SIGN_IN_PATHS through before a sign-in. Each is published on purpose (_PUBLIC_ROUTES,
        never probed: a probe there refuses the whole name when the page legitimately answers) or asks for the login in
        its own handler (_SELF_GATED, probed)."""
        with open(os.path.join(_AGENT_PIPE, "mios_pipe", "auth.py"), encoding="utf-8") as fh:
            tree = ast.parse(fh.read())
        node = next(n for n in tree.body if isinstance(n, ast.Assign) and getattr(n.targets[0], "id", "") == "SIGN_IN_PATHS")
        sign_in = set(ast.literal_eval(node.value.args[0]))
        self.assertIn("/portal/device", sign_in)
        self.assertEqual(sign_in - set(_PUBLIC_ROUTES) - set(_SELF_GATED), set(), "a sign-in path nobody decided on")
        self.assertEqual((set(_PUBLIC_ROUTES) - set(self.public)) & set(self.probes), set(), "a public path is probed for a login")
        self.assertEqual(set(_SELF_GATED) - set(self.probes), set(), "a self-gated sign-in path is not probed")

    def test_a_websocket_is_never_covered_by_the_http_gate(self):
        # HTTP middleware never sees a websocket: only a ws: probe covers /v1/events/ws.
        no_ws = [p for p in self.probes if not p.startswith("ws:")]
        self.assertIn("websocket /v1/events/ws", uncovered_routes(self.routes, no_ws, self.gated, self.open))



class TestShareProjection(unittest.TestCase):
    def setUp(self):
        self.mod = load_sync(_SCRIPT)
        self.temp = tempfile.TemporaryDirectory(prefix="mios-share-projection-")
        self.addCleanup(self.temp.cleanup)
        self.path = os.path.join(self.temp.name, "config.json")
        self.config = {"root": "/srv/fixture", "prefix": "/fixture/", "bind": "127.0.0.1", "port": 19876}

    def test_private_host_layers_project_only_the_allowlist(self):
        import unittest.mock as mock
        base = {"paths": {"srv_agent_share_dir": "/srv/fixture"}, "network": {"loopback": "127.0.0.1"},
                "ports": {"agent_share": 19876}, "tailscale": {"serve": {"routes": {"agent_share": {"path": "/fixture/"}}}},
                "auth": {"password": "synthetic-must-not-be-exported"}}
        with mock.patch.object(self.mod.mios_toml, "base_view", return_value=base):
            with mock.patch.object(self.mod.mios_toml, "derive_ports", side_effect=lambda value: value):
                self.mod._write_share_projection(self.path)
        self.assertEqual(self.mod._read_share_projection(self.path), self.config)
        self.assertEqual(os.stat(self.path).st_mode & 0o777, 0o600)
        with open(self.path) as stream:
            self.assertNotIn("synthetic", stream.read())

    def test_unreadable_host_layer_does_not_publish_or_skip(self):
        import unittest.mock as mock
        with mock.patch.object(self.mod.mios_toml, "base_view", side_effect=PermissionError("restricted host layer")):
            with self.assertRaises(PermissionError):
                self.mod._write_share_projection(self.path)
        self.assertFalse(os.path.exists(self.path))

    def test_projection_does_not_follow_destination_link(self):
        import unittest.mock as mock
        victim = os.path.join(self.temp.name, "victim")
        with open(victim, "w") as stream:
            stream.write("keep")
        os.symlink(victim, self.path)
        with mock.patch.object(self.mod, "_share_projection", return_value=self.config):
            self.mod._write_share_projection(self.path)
        with open(victim) as stream:
            self.assertEqual(stream.read(), "keep")
        self.assertFalse(os.path.islink(self.path))
        self.assertEqual(self.mod._read_share_projection(self.path), self.config)

    def test_public_directory_and_invalid_config_are_rejected(self):
        import unittest.mock as mock
        os.chmod(self.temp.name, 0o755)
        with mock.patch.object(self.mod, "_share_projection", return_value=self.config):
            with self.assertRaises(ValueError):
                self.mod._write_share_projection(self.path)
        for patch in ({"bind": "0.0.0.0"}, {"port": 0}, {"port": True},
                      {"root": "relative"}, {"prefix": "relative"}, {"password": "secret"}):
            with self.assertRaises(ValueError):
                self.mod._validate_share_config(dict(self.config, **patch))
        os.chmod(self.temp.name, 0o700)
        os.symlink("/dev/null", self.path)
        with self.assertRaises(OSError):
            self.mod._read_share_projection(self.path)
        os.unlink(self.path)
        os.mkfifo(self.path)
        with self.assertRaises(ValueError):
            self.mod._read_share_projection(self.path)

if __name__ == "__main__":
    unittest.main()
