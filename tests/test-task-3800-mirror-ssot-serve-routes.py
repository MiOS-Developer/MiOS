#!/usr/bin/env python3
# AI-hint: Two-sided control for task 3800: mios-tailscale-serve.ps1 applies [tailscale.serve.routes.*] as proxies (the plan mios-tailscale-sync renders), owns only what it added, and never runs `serve reset`.
# AI-related: usr/share/mios/windows/mios-tailscale-serve.ps1, usr/libexec/mios/mios-tailscale-sync, usr/share/mios/mios.toml
"""WHEN the Windows tailnet serve script runs THE SYSTEM SHALL apply every enabled
[tailscale.serve.routes.*] as a loopback proxy exactly as mios-tailscale-sync plans it,
remove only routes it added, and never run `tailscale serve reset`.

Run: python3 tests/test-task-3800-mirror-ssot-serve-routes.py
The script runs under pwsh against a scratch mios.toml, a scratch ledger and a logging
`tailscale.exe` stub first on PATH; no real tailscaled is contacted.
"""
import importlib.machinery, importlib.util, json, os, re, shutil, stat, subprocess, sys, tempfile, unittest

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
PS1 = os.path.join(ROOT, "usr/share/mios/windows/mios-tailscale-serve.ps1")
SYNC = os.path.join(ROOT, "usr/libexec/mios/mios-tailscale-sync")
PWSH = shutil.which("pwsh")

TOML = """
[network]
loopback = "127.0.0.1"
[ports]
tailnet_https = 443
portal_tailnet = 8730
agent_share = 8790
forge_ssh = 8422
mcp_gateway = 8710
cockpit = 8110
code_server = 8900
[tailscale.serve]
enabled = true
[tailscale.serve.routes.portal]
enabled = true
proto = "https"
front_door = true
path = "/"
upstream = "portal_tailnet"
[tailscale.serve.routes.agent_share]
enabled = true
proto = "https"
front_door = true
path = "/share/"
upstream = "agent_share"
[tailscale.serve.routes.mcp_gateway]
enabled = true
proto = "https"
path = "/mcp/"
upstream = "mcp_gateway"
target_path = "/mcp"
[tailscale.serve.routes.forge_ssh]
enabled = true
proto = "tcp"
upstream = "forge_ssh"
[tailscale.serve.routes.cockpit]
enabled = true
proto = "https"
upstream = "cockpit"
tls = true
[tailscale.serve.routes.code_server]
enabled = false
proto = "https"
upstream = "code_server"
"""

STUB = """#!/bin/sh
echo "$*" >> "$STUB_LOG"
case " $* " in
 *" serve status --json "*) cat "$STUB_LIVE" 2>/dev/null || echo '{}';;
 *" status "*) echo 'Tailscale is up';;
esac
exit 0
"""


def code_only(text):
    """The script's code: block and line comments removed."""
    text = re.sub(r"<#.*?#>", "", text, flags=re.S)
    return "\n".join(l for l in text.splitlines() if not l.lstrip().startswith("#"))


def reset_calls(text):
    return re.findall(r"serve['\",\s]+reset\b", code_only(text))


def plan_lines(log):
    return [l.split("serve ", 1)[1] for l in log.splitlines() if " serve --bg" in " " + l or l.startswith("serve --bg")]


class Env:
    def __init__(self, toml=TOML, live=None):
        self.d = tempfile.mkdtemp(prefix="mios-t3800-")
        self.toml = os.path.join(self.d, "mios.toml")
        self.state = os.path.join(self.d, "owned.json")
        self.log = os.path.join(self.d, "ts.log")
        self.live = os.path.join(self.d, "live.json")
        open(self.toml, "w").write(toml)
        open(self.live, "w").write(json.dumps(live or {}))
        bindir = os.path.join(self.d, "bin"); os.mkdir(bindir)
        for name in ("tailscale.exe", "tailscale"):
            p = os.path.join(bindir, name); open(p, "w").write(STUB); os.chmod(p, 0o755)
        w = os.path.join(bindir, "wsl.exe"); open(w, "w").write("#!/bin/sh\nexit 1\n"); os.chmod(w, 0o755)
        self.bin = bindir

    def run(self, *flags, script=PS1):
        env = dict(os.environ, PATH=self.bin + os.pathsep + os.environ["PATH"], STUB_LOG=self.log,
                   STUB_LIVE=self.live, HOME=self.d, USERPROFILE=self.d)
        for k in [k for k in env if k.startswith("MIOS_")]: del env[k]
        r = subprocess.run([PWSH, "-NoProfile", "-File", script, "-SsotToml", self.toml, "-StateFile", self.state, *flags],
                           env=env, capture_output=True, text=True, timeout=120)
        return r, (open(self.log).read() if os.path.exists(self.log) else "")

    def owned(self):
        # the host-dependent legacy node-port entries ("tls:*") are not part of the route plan
        o = json.load(open(self.state)) if os.path.exists(self.state) else {}
        return {k: v for k, v in o.items() if not k.startswith("tls:")}

    def cleanup(self): shutil.rmtree(self.d, ignore_errors=True)


@unittest.skipUnless(PWSH, "pwsh not installed")
class ServeRoutes(unittest.TestCase):
    def setUp(self):
        self.e = Env(); self.addCleanup(self.e.cleanup)

    def test_routes_are_applied_as_proxies(self):
        r, log = self.e.run()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        for want in ("serve --bg --https=443 --set-path=/ http://127.0.0.1:8730",
                     "serve --bg --https=443 --set-path=/share/ http://127.0.0.1:8790",
                     "serve --bg --https=8710 --set-path=/mcp/ http://127.0.0.1:8710/mcp",
                     "serve --bg --tcp=8422 tcp://127.0.0.1:8422",
                     "serve --bg --https=8110 --set-path=/ https+insecure://127.0.0.1:8110"):
            self.assertIn(want, log)
        self.assertNotIn("8900", log, "a disabled route is not served")
        self.assertNotIn("reset", log)

    def test_only_added_routes_are_owned_and_removed(self):
        self.e.run()
        self.assertEqual(set(self.e.owned()), {"https:443:/", "https:443:/share/", "https:8710:/mcp/", "tcp:8422:", "https:8110:/"})
        # a hand-made route is live and unowned; -Off must leave it, and remove the owned ones
        open(self.e.live, "w").write(json.dumps({"TCP": {"9999": {"HTTPS": True}}, "Web": {
            "node.ts.net:9999": {"Handlers": {"/": {"Proxy": "http://127.0.0.1:1"}}}}}))
        open(self.e.log, "w").close()
        r, log = self.e.run("-Off")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("serve --https=8710 --set-path=/mcp/ off", log)
        self.assertIn("serve --tcp=8422 off", log)
        self.assertNotIn("9999", log)
        self.assertNotIn("reset", log)
        self.assertEqual(self.e.owned(), {})

    def test_a_route_held_by_something_else_is_a_conflict(self):
        open(self.e.live, "w").write(json.dumps({"TCP": {"8422": {"TCPForward": "10.9.9.9:22"}}}))
        r, log = self.e.run()
        self.assertNotIn("--tcp=8422", log)
        self.assertNotIn("tcp:8422:", self.e.owned())
        self.assertIn("--https=8710", log)

    def test_a_disabled_owned_route_is_turned_off(self):
        self.e.run()
        open(self.e.toml, "w").write(TOML.replace('[tailscale.serve.routes.forge_ssh]\nenabled = true', '[tailscale.serve.routes.forge_ssh]\nenabled = false'))
        open(self.e.log, "w").close()
        _, log = self.e.run()
        self.assertIn("serve --tcp=8422 off", log)
        self.assertNotIn("tcp:8422:", self.e.owned())

    def test_dry_run_changes_nothing(self):
        r, log = self.e.run("-DryRun")
        self.assertNotIn("serve --bg", log)
        self.assertEqual(self.e.owned(), {})
        self.assertIn("WOULD", r.stdout)

    def test_plan_matches_mios_tailscale_sync(self):
        """Both sides render the same (proto, port, path, target) set from one toml."""
        import tomllib
        sys.path.insert(0, os.path.join(ROOT, "usr/lib/mios"))
        loader = importlib.machinery.SourceFileLoader("mios_tailscale_sync_t3800", SYNC)
        spec = importlib.util.spec_from_loader(loader.name, loader); mod = importlib.util.module_from_spec(spec)
        loader.exec_module(mod)
        data = tomllib.loads(TOML)
        routes, errors = mod.render_routes(data)
        self.assertEqual(errors, [])
        py = {(r["proto"], r["port"], r["path"], r["target"]) for r in routes}
        _, log = self.e.run()
        ps = set()
        for l in log.splitlines():
            m = re.match(r"serve --bg --https=(\d+) --set-path=(\S+) (\S+)$", l)
            if m: ps.add(("https", int(m[1]), m[2], m[3]))
            m = re.match(r"serve --bg --tcp=(\d+) (\S+)$", l)
            if m: ps.add(("tcp", int(m[1]), "", m[2]))
        self.assertEqual(ps, py)


class NeverReset(unittest.TestCase):
    def test_script_has_no_serve_reset(self):
        self.assertEqual(reset_calls(open(PS1).read()), [], "the script must never run serve reset")

    def test_detector_names_a_planted_reset(self):
        planted = open(PS1).read() + "\n& $ts serve reset\n"
        self.assertTrue(reset_calls(planted), "serve reset")
        self.assertTrue(reset_calls("& $ts 'serve','reset'"))
        self.assertFalse(reset_calls("# tailscale serve reset is never run"))


if __name__ == "__main__":
    unittest.main(verbosity=2)
