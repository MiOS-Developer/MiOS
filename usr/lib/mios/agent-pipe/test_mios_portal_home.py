# AI-hint: Sibling unit test for the portal_home python module: GET /portal/home/stats (counts only; CORS with credentials for an https page of this tailnet's MagicDNS suffix or the public host and never another origin; 401 without a session; the preflight; the auth gate takes a mesh page's session for that read alone), [portal.home] validation against the vendor SSOT, the browser-facing SSOT whitelist (no credential, probe list, identity file or password), this machine's volumes, interfaces, containers and accounts, the chat pane's question from the Portal page, the shell page (phone viewport, </script>-safe boot data, [colors] projection), tailnet/systemctl/session-snapshot parsing, app probe targets, catalogue roles, one host's desktop targets with a stubbed miosd and mios-rdp, and the auth gate on every new route. Also portal_glass: the Python glass equals styles.ts glassCss (run in node), style_tokens overlay validation, GET /portal/glass.css without a sign-in, and the sign-in, terminal and desktop pages on the shared glass.
# AI-related: /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_home.py, /usr/lib/mios/agent-pipe/test_mios_portal_home.py, /usr/share/mios/mios.toml [portal.home], /tests/fixtures/portal-home/desktops.json
# AI-functions: TestPortalHome, TestStaleVendorStyle, TestPortalMeshStats

import asyncio
import base64
import copy
import json
import math
import os
import pwd
import re
from pathlib import Path
import sys
import tempfile
import tomllib
import unittest
from unittest import mock

_HERE = os.path.dirname(os.path.abspath(__file__))
_LIB = os.path.normpath(os.path.join(_HERE, ".."))
_TREE = os.path.normpath(os.path.join(_HERE, "..", "..", "..", ".."))
for _p in (_HERE, _LIB):
    if _p not in sys.path:
        sys.path.insert(0, _p)

import mios_toml  # noqa: E402
from mios_pipe.routing import portal_home  # noqa: E402

_ME = pwd.getpwuid(os.getuid()).pw_name


# What every Portal page without the home bundle runs so the glass' frost is in device pixels.
_DEVICE_PX = 'document.documentElement.style.setProperty("--mh-device-px",1/(window.devicePixelRatio||1)+"px");'


def _vendor():
    return mios_toml.vendor_tree(_TREE)


class _Url:
    def __init__(self, path):
        self.path = path


class _Req:
    """A Request stand-in: no cookie, no bearer -- an anonymous tailnet client."""
    def __init__(self, path="/", headers=None):
        self.cookies = {}
        self.headers = headers or {}
        self.url = _Url(path)


def _run(coro):
    return asyncio.run(coro)


class TestPortalHome(unittest.TestCase):
    def test_vendor_portal_home_validates(self):
        home = portal_home.home_config(_vendor())
        self.assertIsNotNone(home)
        self.assertEqual([n["id"] for n in home["nav"]], ["home", "chat", "overview", "services", "storage", "network", "logs", "accounts", "updates",
                                                          "terminals", "files", "desktops", "apps", "models", "settings"])
        listed = [s for n in home["nav"] for s in n["services"]]
        self.assertEqual(len(listed), len(set(listed)), "a service lives on one page")
        ports = _vendor()["ports"]
        self.assertEqual([s for s in listed + home["pins"] if type(ports.get(s)) is not int], [], "pages and pins name [ports] keys")
        ssot = portal_home.ssot_facts(_vendor(), home)
        self.assertEqual(set(portal_home.app_probe_targets(ssot, ssot["urls"])) - set(listed), set(), "every web app has a page")
        self.assertLess(home["cache_s"], home["refresh_s"])
        self.assertIn("portal", home["hide_apps"])
        self.assertEqual(home["app_paths"]["guacamole_web"], "/guacamole/")

    def test_a_missing_or_mistyped_key_falls_back_to_the_plain_list(self):
        for key, value in (("enabled", False), ("refresh_s", "15"), ("probe_timeout_s", 0), ("nav", []), ("hosts_show_offline", 1)):
            merged = _vendor()
            merged["portal"]["home"][key] = value
            self.assertIsNone(portal_home.home_config(merged), key)
        merged = _vendor()
        del merged["portal"]["home"]["lanes"]
        self.assertIsNone(portal_home.home_config(merged))

    def test_a_unit_of_a_persons_own_systemd_is_not_asked_of_the_systems(self):
        merged = _vendor()
        unit = merged["units"]["code_server"]
        self.assertIn(unit, [f"{u}.service" for u in merged["quadlets"]["scope"]["user"]])
        home = portal_home.home_config(merged)
        self.assertNotIn("shared_links", home, "no list: every service with a shared address opens there")
        ssot = portal_home.ssot_facts(merged, home)
        self.assertNotIn(unit, ssot["units"].values())
        self.assertIn("code_server", portal_home.app_probe_targets(ssot, ssot["urls"]), "its page is still asked")
        merged["quadlets"]["scope"]["user"] = []
        self.assertIn(unit, portal_home.ssot_facts(merged, home)["units"].values())

    def test_the_browser_never_sees_a_credential_probe_list_or_identity_file(self):
        merged = _vendor()
        merged.setdefault("terminal", {}).setdefault("sessions", {})["peers"] = [
            {"node": "x570", "label": "X570", "backend": "windows-interop", "identity_file": "/home/mios/.ssh/id_mesh",
             "known_hosts_file": "/etc/ssh/known", "address": "100.64.0.102"}]
        merged["identity"]["default_password"] = "fixture-secret-never-sent"
        ssot = portal_home.ssot_facts(merged, portal_home.home_config(merged))
        blob = json.dumps(ssot)
        for needle in ("fixture-secret-never-sent", "auth_probe_paths", "credential", "identity_file", "known_hosts", "id_mesh"):
            self.assertNotIn(needle, blob, needle)
        self.assertEqual(ssot["peers"], [{"node": "x570", "label": "X570", "backend": "windows-interop", "address": "100.64.0.102"}])
        vendor_route = merged["tailscale"]["serve"]["routes"]["portal"]
        self.assertEqual(ssot["serve"]["routes"]["portal"],
                         {"enabled": vendor_route["enabled"], "proto": "https", "path": "/", "front_door": True,
                          "upstream": vendor_route["upstream"], "require_auth": True})
        self.assertEqual(ssot["ports"]["tailnet_https"], 443)
        self.assertIn("members", ssot["port_categories"]["webui"])
        self.assertNotIn("user_session", [k for k, v in ssot["units"].items() if "${" not in v])
        self.assertEqual(ssot["cluster"]["workloads"]["open-webui"]["tailscale_service"], "open-webui")
        self.assertEqual(ssot["cluster"]["workloads"]["portal"]["port_key"], "portal_tailnet")
        self.assertIn("cockpit", ssot["cluster"]["per_blade"])
        self.assertEqual(ssot["services"]["items"]["open-webui"]["routes"], ["open_webui"])
        self.assertTrue(ssot["serve"]["routes"]["open_webui"]["require_auth"])

    def test_browser_ssh_uses_the_native_port_not_the_mesh_session_policy(self):
        merged = _vendor()
        merged["ports"]["ssh"] = 8100
        merged["ports"]["ssh_wsl"] = 22
        merged["terminal"]["sessions"].update(ssh_port=2222, ssh_user="fixture-mesh-user",
                                               mesh_identity_file="fixture-mesh-key")
        public = portal_home.ssot_facts(merged, portal_home.home_config(merged))
        self.assertEqual(public["ports"]["ssh"], 8100)
        self.assertNotIn(2222, public["ports"].values())
        blob = json.dumps(public)
        self.assertNotIn("fixture-mesh-user", blob)
        self.assertNotIn("fixture-mesh-key", blob)

    def test_shell_page_carries_the_phone_viewport_theme_and_safe_boot_data(self):
        home = portal_home.home_config(_vendor())
        boot = portal_home.boot_payload(home, "mios", "mios-1")
        boot["title"] = "MiOS</script><script>alert(1)</script>"
        page = portal_home.shell_html("<style>:root{--bg:#282262}</style>", "#282262", boot)
        self.assertIn('name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover"', page)
        self.assertIn("<style>:root{--bg:#282262}</style>", page)
        self.assertIn('<meta name="theme-color" content="#282262">', page)
        self.assertIn('<script src="/portal/home.js" defer></script>', page)
        self.assertEqual(page.count("</script>"), 2, "boot data can never close its script element")
        data = page.split('id="mh-boot">', 1)[1].split("</script>", 1)[0]
        self.assertEqual(json.loads(data)["nav"][0], {"id": "home", "label": "Home", "group": "", "services": ["searxng"], "cockpit": ""})
        self.assertNotIn('theme-color', portal_home.shell_html("", "red;x", boot), "only a hex [colors].bg reaches the meta")

    def test_tailnet_units_and_session_snapshot_parsing(self):
        tn = portal_home.parse_tailnet(json.dumps({
            "MagicDNSSuffix": "tail1234.ts.net",
            "Self": {"HostName": "mios-1", "DNSName": "mios-1.tail1234.ts.net.", "OS": "linux", "Tags": ["tag:mios-blade"],
                     "Online": True, "TailscaleIPs": ["fd7a::1", "100.64.0.1"]},
            "Peer": {"k1": {"HostName": "b550", "DNSName": "b550.tail1234.ts.net.", "OS": "linux", "Tags": None, "Online": False,
                            "TailscaleIPs": ["100.64.0.3"]},
                     "k2": {"HostName": "bad name;rm", "OS": "linux"}}}))
        self.assertEqual(tn["self"], {"name": "mios-1", "dns_name": "mios-1.tail1234.ts.net", "os": "linux",
                                      "tags": ["tag:mios-blade"], "online": True, "address": "100.64.0.1"})
        self.assertEqual([p["name"] for p in tn["peers"]], ["b550"])
        self.assertIsNone(portal_home.parse_tailnet("not json"))
        units = portal_home.parse_units("Id=a.service\nLoadState=loaded\nActiveState=active\nSubState=running\nUnitFileState=enabled\n\n"
                                        "Id=b.service\nLoadState=not-found\nActiveState=inactive\nSubState=dead\nUnitFileState=\n")
        self.assertEqual(units["a.service"]["active"], "active")
        self.assertEqual(units["b.service"]["load"], "not-found")
        self.assertEqual(units["a.service"]["unmet"], [])
        with tempfile.NamedTemporaryFile("w", suffix=".service") as fh:
            fh.write("[Unit]\nConditionPathExists=/srv/x\nEnvironment=SECRET=1\n[Service]\n")
            fh.flush()
            block = f"Id=c.service\nActiveState=inactive\nConditionResult=no\nConditionTimestampMonotonic={{}}\nFragmentPath={fh.name}\n"
            self.assertEqual(portal_home.parse_units(block.format(9))["c.service"]["unmet"], ["PathExists=/srv/x"])
            self.assertEqual(portal_home.parse_units(block.format(0))["c.service"]["unmet"], [], "never started: its conditions were never checked")
        raw = json.dumps({"nodes": [{"name": "mios-1", "address": "", "local": True, "online": True, "error": None,
                                     "sessions": [{"name": "tmux-os", "windows": 3, "attached": True, "socket": "/tmp/tmux-1000/mios"}]}],
                          "global": {"systems": [{"selector": "seat0", "label": "MiOS desktop", "ready": True, "remote": False,
                                                  "operator": True, "error": ""}]}, "nested": [], "uid": 1000}).encode()
        snap = portal_home.parse_sessions(raw, 12, 120)
        self.assertEqual(snap["state"], "ok")
        self.assertEqual(snap["nodes"][0]["sessions"], [{"name": "tmux-os", "windows": 3, "attached": True}], "socket paths stay server-side")
        self.assertEqual(portal_home.parse_sessions(raw, 500, 120)["state"], "stale")
        voter = json.dumps({"nodes": [{"name": n, "online": True, "error": "no MiOS session service"} for n in ("voter", "other")]}).encode()
        noted, other = portal_home.parse_sessions(voter, 1, 120, {"voter": "Votes only."})["nodes"]
        self.assertEqual((noted["note"], noted["error"]), ("Votes only.", None))
        self.assertEqual((other["note"], other["error"]), ("", "no MiOS session service"))
        self.assertEqual(portal_home.parse_sessions(b"{", 1, 120)["state"], "corrupt")

    def test_the_session_snapshot_is_bound_to_the_operator_uid(self):
        with tempfile.TemporaryDirectory() as d:
            merged = {"portal": {"status": {"snapshot_dir": d, "stale_after_s": 120}}, "identity": {"username": _ME}}
            self.assertEqual(portal_home.read_sessions(merged, 0)["state"], "absent")
            path = os.path.join(d, f"sessions-{os.getuid()}.json")
            with open(path, "w", encoding="utf-8") as fh:
                json.dump({"nodes": []}, fh)
            os.chmod(path, 0o644)
            import time
            self.assertEqual(portal_home.read_sessions(merged, time.time())["state"], "ok")
            os.chmod(path, 0o664)
            self.assertEqual(portal_home.read_sessions(merged, time.time())["state"], "refused", "a group-writable snapshot is refused")

    def test_volumes_are_one_row_per_device_and_a_network_mount_is_never_measured(self):
        rows = portal_home.parse_volumes(
            "48 1 252:1 / / rw - xfs /dev/mapper/root rw\n50 48 252:1 /var /var/lib rw - xfs /dev/mapper/root rw\n"
            "51 48 0:5 / /proc rw - proc proc rw\n52 48 0:99 / /mnt/a\\040b rw - ceph 100.64.0.1:/ rw,secret=x\nbroken\n")
        self.assertEqual([(r["mount"], r["network"]) for r in rows], [("/", False), ("/mnt/a b", True)])
        self.assertNotIn("secret", json.dumps(rows), "mount options stay on the machine")
        live = portal_home.volumes()
        self.assertTrue(all(r["used_pct"] is None for r in live if r["network"]))

    def test_interfaces_containers_and_accounts_are_whitelisted(self):
        raw = json.dumps([{"ifname": "lo", "link_type": "loopback"}, {"ifname": "veth1", "link_type": "ether"},
                          {"ifname": "eth0", "link_type": "ether", "operstate": "UP", "address": "aa:bb:cc:dd:ee:ff",
                           "addr_info": [{"local": "192.0.2.4", "scope": "global"}, {"local": "fe80::1", "scope": "link"}],
                           "stats64": {"rx": {"bytes": 7}, "tx": {"bytes": 8}}}]).encode()
        rows = portal_home.parse_interfaces(raw)
        self.assertEqual([(r["name"], r["state"], r["addresses"], r["rx"], r["tx"]) for r in rows], [("eth0", "up", ["192.0.2.4"], 7, 8)])
        self.assertNotIn("aa:bb", json.dumps(rows))
        self.assertIsNone(portal_home.parse_interfaces(b""), "no answer is not an empty list")
        info = {"container": "mios-forge", "state": "running", "image": "forgejo", "Env": "TOKEN=x"}
        self.assertEqual(portal_home.containers({"port": {8400: info}, "name": {"mios-forge": info}}),
                         [{"name": "mios-forge", "state": "running", "image": "forgejo", "ports": [8400]}])
        users = [pwd.struct_passwd((n, "hash-never-sent", uid, uid, full, "/x", shell)) for n, uid, full, shell in
                 (("root", 0, "Super User", "/bin/bash"), ("mios", 1001, "", "/bin/bash"), ("user", 1000, "A Person,,,", "/bin/bash"), ("bin", 1, "", "/sbin/nologin"), ("svc", 1002, "", "/usr/sbin/nologin"))]
        rows = portal_home.accounts(users, ["user"])
        self.assertEqual([(a["name"], a["full"], a["admin"], a["role"]) for a in rows],
                         [("mios", "", False, "MiOS system account"), ("user", "A Person", True, "person"), ("root", "Super User", True, "system administrator")])
        self.assertNotIn("hash-never-sent", json.dumps(rows))

    def test_other_portals_are_asked_for_their_sign_in_page_only(self):
        merged = _vendor()
        ssot = portal_home.ssot_facts(merged, portal_home.home_config(merged))
        tn = {"peers": [{"name": n, "dns_name": f"{n}.tail1234.ts.net", "os": o, "tags": [], "online": up, "address": ""}
                        for n, o, up in (("b550", "linux", True), ("ps5", "linux", False), ("x570", "windows", True), ("phone", "iOS", True))]}
        self.assertEqual(portal_home.portal_probe_targets(ssot, tn), {"b550.tail1234.ts.net": "https://b550.tail1234.ts.net/login"})
        self.assertEqual(portal_home.portal_probe_targets(ssot, None), {})

    def test_glass_tokens_follow_the_shell_design_language(self):
        merged = _vendor()
        shell = merged["theme"]["shell"]
        got = portal_home.glass_tokens(merged)
        self.assertEqual(got["inset"], shell["inset_px"])
        decoration = merged["desktop"]["hyprland"]["config"]["decoration"]
        self.assertEqual(got["radius"], decoration["rounding"])
        self.assertEqual(got["page"], merged["theme"]["web"]["page_opacity_pct"])
        self.assertEqual(got["fill"], shell["glass_states"]["focused_pct"])
        self.assertEqual(got["outline"], shell["outline_opacity_pct"])
        decoration["rounding"] = 37
        shell["glass_states"]["focused_pct"] = 19
        merged["theme"]["portal_style"]["radius_px"] = 13
        css = self._css(portal_home.glass_tokens(merged))
        self.assertIn("--mh-rad:37px", css)
        self.assertIn("--mh-fill:19%", css)
        self.assertIn("visibility:hidden;background:var(--mh-raised)", css)
        self.assertNotIn("background:var(--mh-solid)", css)
        del decoration["rounding"]
        self.assertEqual(portal_home.glass_tokens(merged)["radius"], 13)
        self.assertEqual(portal_home.glass_tokens({}), {})

    # ---------------------------------------------------------------- the desktop's glass on the page

    _STYLES = os.path.join(_TREE, "usr", "lib", "mios", "ts", "portal", "styles.ts")
    _SURFACES = (".mh-top", ".mh-side", ".mh-card", ".mh-wrap", ".mh-banner", ".mh-seg", ".mh-frame", ".mh-chip",
                 ".mh-set-nav summary", ".mh-set-links")

    @staticmethod
    def _node_flags():
        import shutil
        import subprocess
        if not shutil.which("node"):
            raise unittest.SkipTest("node is not installed")
        return ["--experimental-strip-types"] if subprocess.run(["node", "--experimental-strip-types", "-e", "0"],
                                                               capture_output=True).returncode == 0 else []

    def _ts(self, call, data, styles=None, imports=""):
        """Call a function of the page's stylesheet module (or a mutant of it) in node: `call` is a JS expression over
        `d`, the JSON `data`."""
        import subprocess
        flags = self._node_flags()
        with tempfile.TemporaryDirectory() as tmp:
            script = os.path.join(tmp, "css.ts")
            with open(script, "w", encoding="utf-8") as fh:
                fh.write(imports + f"import {{ glassCss, homeCss }} from {json.dumps(styles or self._STYLES)};\n"
                         "let raw = ''; process.stdin.on('data', (c) => raw += c);\n"
                         f"process.stdin.on('end', () => {{ const d = JSON.parse(raw); process.stdout.write({call}); }});\n")
            run = subprocess.run(["node", *flags, "--no-warnings", script], input=json.dumps(data), capture_output=True,
                                 text=True, timeout=60)
        self.assertEqual(run.returncode, 0, run.stderr)
        return run.stdout

    def _css(self, glass, styles=None):
        """homeCss(760, glass, the vendor style) from the page's own stylesheet module (or a mutant of it), run in node."""
        from mios_pipe.routing import portal_glass
        return self._ts("homeCss(760, d.glass, d.style)", {"glass": glass, "style": portal_glass.style_tokens(_vendor(), _vendor())}, styles)

    @staticmethod
    def _glass_problems(css, glass):
        """What the page's stylesheet gets wrong about the glass: each term of each theme, and every surface."""
        problems = []
        for theme, root in (("dark", ":root{--mh-g-filter:"), ("light", ":root[data-theme=light]{--mh-g-filter:")):
            look, gain = glass[theme], 1 + glass["edge_pass"]
            block = css.split(root, 1)[1].split("}", 1)[0] if root in css else ""
            frost = f"blur(calc({look['frost']:g} * var(--mh-device-px,1px)))"
            spec = f"--mh-g-spec:linear-gradient({(look['specular_angle'] + 180) % 360:g}deg,"
            pct = lambda a: f"{round(min(1.0, a * gain) * 100, 2):g}%"  # noqa: E731
            lit = f"{pct(look['bevel_strength'] * look['bevel']['alpha'])},transparent)"
            shade = f"color-mix(in srgb,var(--bg) {pct(look['bevel_shadow'])},transparent)"
            rim = f"inset 0 0 {glass['edge_width']:g}px color-mix(in srgb,var(--{look['fresnel']['name']}"
            tint_name = look["tint"]["name"].replace("_", "-")
            tint_colour = "var(--bg)" if tint_name == "bg" else f"var(--{tint_name},var(--bg))"
            tint = f"--mh-g-tint:color-mix(in srgb,{tint_colour} {round(min(1.0, look['tint']['alpha']) * 100, 2):g}%,transparent)"
            turn, quarter = math.radians(look["bevel_angle"]), look["bevel_size"] / 4
            off = lambda v: f"{round(v * quarter * 1000) / 1000 + 0:g}px"  # noqa: E731
            ring = f"--mh-g-edge:inset {off(-math.sin(turn))} {off(math.cos(turn))} {look['bevel_size'] / 2:g}px"
            for what, needle in (("frost", frost), ("saturation", f"saturate({look['saturation']:g})"), ("specular", spec),
                                 ("specular strength", f"{pct(look['specular_strength'])},transparent),transparent {glass['edge_width']:g}px"),
                                 ("bevel ring", ring), ("bevel light", lit), ("bevel shadow", shade), ("fresnel", rim), ("tint", tint)):
                if needle not in block:
                    problems.append(f"{theme} {what}: {needle!r} missing")
        if "blur(18px)" in css:
            problems.append("an invented frost (blur(18px))")
        for rule in ("{box-shadow:var(--mh-g-edge)}", "{-webkit-backdrop-filter:var(--mh-g-filter);backdrop-filter:var(--mh-g-filter)}"):
            m = re.search(r":where\(([^)]*)\)" + re.escape(rule), css)
            missing = set(TestPortalHome._SURFACES) - set(m.group(1).split(",") if m else [])
            if missing:
                problems.append(f"{rule} misses {sorted(missing)}")
        return problems

    def test_glass_tokens_are_the_desktops_hyprglass_preset(self):
        merged = _vendor()
        preset = merged["desktop"]["hyprland"]["hyprglass"]["presets"]["mios"]
        got = portal_home.glass_tokens(merged)
        look = got[merged["theme"]["mode"]]
        self.assertEqual(got["theme"], merged["theme"]["mode"])
        self.assertAlmostEqual(look["frost"], 4 * preset["blur_strength"] * preset["blur_iterations"] ** 0.5, places=4)
        self.assertEqual((got["dark"]["frost"], got["light"]["frost"]), (1.4142, 1.4142))
        for key in ("specular_strength", "specular_angle", "bevel_strength", "bevel_shadow", "bevel_size", "bevel_angle",
                    "fresnel_strength"):
            self.assertEqual(look[key], preset[key], key)
        dark = preset["dark"]
        self.assertEqual(got["dark"]["tint"], {"name": dark["palette_tint"], "alpha": dark["tint_alpha"]})
        self.assertEqual(got["dark"]["bevel"], {"name": dark["palette_bevel"], "alpha": dark["bevel_alpha"]})
        self.assertEqual(got["dark"]["fresnel"], {"name": dark["palette_fresnel"], "alpha": dark["fresnel_alpha"]})
        self.assertEqual(got["dark"]["saturation"], dark["saturation"])
        config = merged["desktop"]["hyprland"]["hyprglass"]["config"]
        self.assertEqual((got["edge_pass"], got["edge_width"]), (config["edge_pass"], config["edge_pass_width"]))
        # No light table in the preset: hyprglass' light defaults, and no tint.
        self.assertEqual((got["light"]["saturation"], got["light"]["tint"]["alpha"]), (0.85, 0.0))

    def test_glass_tokens_resolve_the_inherits_chain(self):
        merged = _vendor()
        presets = merged["desktop"]["hyprland"]["hyprglass"]["presets"]
        for key in ("specular_strength", "fresnel_strength", "blur_iterations"):
            del presets["mios"][key]
        got = portal_home.glass_tokens(merged)["dark"]
        # hyprglass' built-in "glass" (mios inherits it): specular 0.8, fresnel 0.4, two passes
        self.assertEqual((got["specular_strength"], got["fresnel_strength"]), (0.8, 0.4))
        self.assertAlmostEqual(got["frost"], 4 * presets["mios"]["blur_strength"] * 2 ** 0.5, places=4)
        presets["base"] = {"specular_strength": 0.5, "blur_iterations": 4, "light": {"palette_tint": "fg", "tint_alpha": 0.2}}
        presets["mios"]["inherits"] = "base"
        got = portal_home.glass_tokens(merged)
        self.assertEqual(got["dark"]["specular_strength"], 0.5)
        self.assertAlmostEqual(got["dark"]["frost"], 4 * presets["mios"]["blur_strength"] * 2.0, places=4)
        self.assertEqual(got["light"]["tint"], {"name": "fg", "alpha": 0.2})
        # Not inheriting "glass": hyprglass' global defaults (fresnel 0.6)
        self.assertEqual(got["dark"]["fresnel_strength"], 0.6)
        # A preset's theme table wins over the preset itself (hyprglass resolvePreset*, mios-gen hypr3d_glass).
        presets["mios"]["saturation"] = 0.5
        got = portal_home.glass_tokens(merged)
        self.assertEqual((got["dark"]["saturation"], got["light"]["saturation"]),
                         (presets["mios"]["dark"]["saturation"], 0.5))
        merged["theme"]["mode"] = "light"
        self.assertEqual(portal_home.glass_tokens(merged)["theme"], "light")

    def test_the_hyprglass_fallbacks_are_mios_gens(self):
        """The page's copy of hyprglass' fallbacks equals mios-gen's tables (tools/native/mios-gen/src/render.rs)."""
        rust = Path(_TREE, "tools", "native", "mios-gen", "src", "render.rs").read_text(encoding="utf-8")

        def table(name):
            body = re.search(r"const " + name + r": &\[\(&str, f64\)\] = &\[(.*?)\];", rust, re.S).group(1)
            return {k: float(v.replace("_", "")) for k, v in re.findall(r'\("([a-z_]+)",\s*([0-9_.]+)', body)}
        for ours, theirs in ((portal_home._HYPRGLASS_TONED["dark"], "HYPRGLASS_DARK_DEFAULTS"),
                             (portal_home._HYPRGLASS_TONED["light"], "HYPRGLASS_LIGHT_DEFAULTS"),
                             (portal_home._HYPRGLASS_GLOBAL, "HYPRGLASS_GLOBAL_DEFAULTS"),
                             (portal_home._HYPRGLASS_GLASS, "HYPRGLASS_BUILTIN_GLASS")):
            rs = table(theirs)
            self.assertEqual({k: rs[k] for k in ours}, ours, theirs)

    def test_the_frost_is_the_one_formula_of_the_chrome_and_mios_gen(self):
        tmpl = Path(_TREE, "usr", "share", "mios", "theme", "templates", "portal-autoconfig.cfg.tmpl").read_text(encoding="utf-8")
        self.assertIn("4 * @MIOS:desktop.hyprland.hyprglass.presets.mios.blur_strength@ *\n    "
                      "Math.sqrt(@MIOS:desktop.hyprland.hyprglass.presets.mios.blur_iterations@)", tmpl)
        for strength, passes in ((0.25, 2), (1.0, 3), (0.5, 1)):
            self.assertAlmostEqual(portal_home.glass_frost(strength, passes), 4 * strength * passes ** 0.5, places=4)

    def test_positive_every_glass_surface_is_drawn_with_the_ssot_glass(self):
        glass = portal_home.glass_tokens(_vendor())
        css = self._css(glass)
        self.assertEqual(self._glass_problems(css, glass), [])
        self.assertIn("blur(calc(1.4142 * var(--mh-device-px,1px)))", css)
        self.assertIn("--mh-g-edge:inset 0px 2.5px 5px color-mix(in srgb,var(--fg) 24%,transparent),"
                      "inset 0px -2.5px 5px color-mix(in srgb,var(--bg) 24%,transparent),"
                      "inset 0 0 8px color-mix(in srgb,var(--subtle) 36%,transparent)", css)
        self.assertRegex(css, r"--mh-glass:var\(--mh-g-spec\),linear-gradient\(var\(--mh-g-tint\),var\(--mh-g-tint\)\),")
        self.assertRegex(css, r"@media \(max-width:760px\)\{[\s\S]*\}\s*$", "the phone block stays last")
        self.assertNotRegex(css, r"#[0-9a-fA-F]{3,8}\b", "no colour literal")
        bundle = Path(portal_home.BUNDLE).read_text(encoding="utf-8")
        self.assertNotIn("blur(18px)", bundle)
        self.assertIn("--mh-device-px", bundle)

    def test_negative_the_ssot_glass_reaches_the_css(self):
        base = self._css(portal_home.glass_tokens(_vendor()))
        for key, value, needle in (("blur_strength", 0.5, "blur(calc(2.8284 *"), ("blur_iterations", 4, "blur(calc(2 *"),
                                   ("specular_angle", 90.0, "--mh-g-spec:linear-gradient(270deg,"),
                                   ("bevel_angle", 90.0, "--mh-g-edge:inset -2.5px 0px 5px"),
                                   ("specular_strength", 0.1, "var(--fg) 20%,transparent),transparent 8px")):
            merged = _vendor()
            merged["desktop"]["hyprland"]["hyprglass"]["presets"]["mios"][key] = value
            glass = portal_home.glass_tokens(merged)
            css = self._css(glass)
            self.assertNotEqual(css, base, key)
            self.assertIn(needle, css, key)
            self.assertEqual(self._glass_problems(css, glass), [], key)
            # the stale vendor CSS does not pass for the changed SSOT
            self.assertNotEqual(self._glass_problems(base, glass), [], key)
        self.assertNotIn("--mh-g-filter", self._css({"radius": 20, "inset": 6, "fill": 22, "outline": 14}),
                         "no preset, no invented glass")

    def test_negative_a_mutant_with_an_invented_frost_fails(self):
        glass = portal_home.glass_tokens(_vendor())
        src = Path(self._STYLES).read_text(encoding="utf-8")
        real = "--mh-g-filter:blur(calc(${frost} * var(--mh-device-px,1px)))"
        self.assertIn(real, src)
        with tempfile.TemporaryDirectory() as tmp:
            for name in ("facts.ts",):
                Path(tmp, name).write_text(Path(self._STYLES).with_name(name).read_text(encoding="utf-8"), encoding="utf-8")
            for label, mutant in (("blur(18px)", src.replace(real, "--mh-g-filter:blur(18px)")),
                                  ("no bevel ring", src.replace("${surfaces}{box-shadow:var(--mh-g-edge)}", "")),
                                  ("specular from the bottom", src.replace("+ 180) % 360", "+ 0) % 360"))):
                self.assertNotEqual(mutant, src, label)
                path = Path(tmp, "styles.ts")
                path.write_text(mutant, encoding="utf-8")
                self.assertNotEqual(self._glass_problems(self._css(glass, str(path)), glass), [], label)

    # ---------------------------------------------------------------- the shared Portal glass and style (portal_glass)

    def _parity_cases(self):
        from mios_pipe.routing import portal_glass
        vendor = _vendor()
        style = portal_glass.style_tokens(vendor, vendor)
        merged = _vendor()
        merged["theme"]["mode"] = "light"
        preset = merged["desktop"]["hyprland"]["hyprglass"]["presets"]["mios"]
        preset.update(specular_angle=33.3, bevel_angle=91.0, bevel_size=7.0)
        preset.setdefault("light", {}).update(palette_tint="fg", tint_alpha=0.125)
        merged["theme"]["portal_style"].update(gap_px=21.5, font_sans="Inter,sans-serif", sp_px=[1, 3, 5])
        return [(portal_home.glass_tokens(vendor), style), (portal_home.glass_tokens(merged), portal_glass.style_tokens(merged, vendor)),
                ({"radius": 1e9, "inset": -1, "fill": float("nan") if False else 300, "outline": 10}, {}), ({}, style)]

    def test_positive_the_python_glass_is_the_pages_glass(self):
        """portal_glass.glass_css_of is styles.ts glassCss, character for character, for the vendor and a changed SSOT."""
        from mios_pipe.routing import portal_glass
        cases = self._parity_cases()
        ts = json.loads(self._ts("JSON.stringify(d.map(([g, s]) => glassCss(g, s)))", cases))
        for (glass, style), want in zip(cases, ts):
            self.assertEqual(portal_glass.glass_css_of(glass, style), want)
        self.assertIn("--mh-g-filter:blur(calc(1.4142 * var(--mh-device-px,1px)))", ts[0])
        self.assertIn(".mios-glass{background:var(--mh-glass)", ts[0])
        self.assertIn("--mh-gap:21.5px;", ts[1])
        self.assertIn("radial-gradient(ellipse var(--mh-rim-spread) 24px at 77% 8%", ts[1])
        self.assertIn("--mh-rim-spread:66%;", ts[1])

    def test_wallpaper_projects_only_ssot_palette_and_motion(self):
        merged = _vendor()
        merged["theme"]["wallpaper"]["html_path"] = "/fixture/never-exposed"
        params = portal_home.wallpaper_params(merged)
        self.assertEqual(params["a0"], merged["colors"]["ansi_0_black"][1:])
        self.assertEqual(params["speed"], merged["theme"]["wallpaper"]["motion"]["speed"])
        self.assertEqual(params["nativeSim"], merged["theme"]["wallpaper"]["native"]["sim_scale"])
        self.assertEqual(len([k for k in params if k.startswith("a")]), 16)
        self.assertEqual(len([k for k in params if k.startswith("w")]), 16)
        self.assertNotIn("/fixture/never-exposed", json.dumps(params))
        for disabled in ({"living_wallpaper": False}, {"living_wallpaper_mode": "static"}, {"living_wallpaper_mode": "video"}):
            current = copy.deepcopy(merged)
            current["branding"].update(disabled)
            self.assertEqual(portal_home.wallpaper_params(current), {})
        merged["colors"]["ansi_0_black"] = "<script>"
        self.assertEqual(portal_home.wallpaper_params(merged), {})

    def test_wallpaper_is_canonical_credential_gated_sandbox_and_no_store(self):
        from mios_pipe.routing import portal
        request = _Req("/portal/home/wallpaper")
        with mock.patch.object(portal, "_portal_authed", return_value=False):
            self.assertEqual(_run(portal_home.portal_home_wallpaper(request)).status_code, 401)
        with mock.patch.object(portal, "_portal_authed", return_value=True):
            result = _run(portal_home.portal_home_wallpaper(request))
        self.assertEqual(result.status_code, 200)
        self.assertEqual(result.body, Path(portal_home.WALLPAPER).read_bytes())
        self.assertEqual(result.headers["cache-control"], "private, no-store")
        csp = result.headers["content-security-policy"]
        self.assertIn("sandbox allow-scripts", csp)
        self.assertIn("frame-ancestors 'self'", csp)
        self.assertNotIn("allow-same-origin", csp)
        css = self._css(portal_home.glass_tokens(_vendor()))
        self.assertIn("--mios-native-backdrop-contract:1", css)
        self.assertIn(':root[data-mios-native-backdrop="true"] body{background:transparent', css)
        self.assertNotIn('data-mios-native-backdrop="true"] body{background:var(--mh-backdrop)}', css)
        self.assertIn("prefers-reduced-transparency:reduce", css)
        self.assertIn("prefers-reduced-motion:reduce", css)

    def test_wallpaper_bundle_keeps_optional_frame_off_the_main_load_barrier(self):
        js = Path(portal_home.BUNDLE).read_text(encoding="utf-8")
        self.assertIn("!wallpaperIdleReady || embedded || document.hidden", js)
        self.assertIn("!mobileWallpaperBrowser() || root.dataset.miosNativeBackdrop", js)
        self.assertIn('window.addEventListener("load", queue, { once: true })', js)
        self.assertIn('window.requestIdleCallback(start, { timeout: 500 })', js)
        self.assertIn('WALLPAPER_FIRST_DRAW_MS = 4000', js)
        self.assertIn('pending.isConnected && !pending.hasAttribute("data-ready")', js)
        self.assertIn("if (wallpaperFailures.has(src)) return;", js)

    def test_home_chrome_query_and_dashboard_share_one_material_and_corner(self):
        from mios_pipe.routing import portal_glass
        merged = _vendor()
        merged["theme"]["shell"]["corner_power"] = 4.0
        merged["desktop"]["hyprland"]["config"]["decoration"]["rounding"] = 32
        glass = portal_home.glass_tokens(merged)
        css = self._css(glass)
        # The header and cards may use separate geometry rules, but each must
        # paint with all three properties of the same material.
        for name in (".mh-top", ".mh-ask-row", ".mh-card"):
            rules = [body for selectors, body in re.findall(r"([^{}]+)\{([^{}]*)\}", css)
                     if name in selectors.strip().split(",")]
            self.assertTrue(any(all(value in rule for value in (
                "background:var(--mh-glass)", "border:1px solid var(--mh-line)", "border-radius:var(--mh-rad)"
            )) for rule in rules), name)
        self.assertIn("--mh-rad:32px;", css)
        self.assertIn("--mh-corner-k:2;", css)
        curve = re.search(r"@supports \(corner-shape:superellipse\(1\)\)\{:where\(([^)]*)\)", css)
        self.assertIsNotNone(curve)
        self.assertTrue({".mh-top", ".mh-ask-row", ".mh-ask-row .mh-btn", ".mh-card"}.issubset(curve[1].split(",")))
        ask = re.search(r"\.mh-ask-row\{([^}]*)\}", css)[1]
        self.assertIn("padding:var(--mh-inset)", ask)
        for independent in ("--mh-raised", "--mh-pill", "--mh-page-alpha", "--mh-elevation"):
            self.assertNotIn(independent, ask)
        self.assertIn("min-height:max(var(--mh-hero),var(--mh-touch));border-radius:var(--mh-rad-in)", css)
        self.assertIn(".mh-ask-row:focus-within{border-color:var(--c-link)}", css)
        self.assertIn("prefers-reduced-transparency:reduce", css)
        self.assertIn(".mh-drop{position:absolute", css)
        style = portal_glass.style_tokens(merged, merged)
        self.assertEqual(portal_glass.glass_css_of(glass, style), self._ts("glassCss(d[0],d[1])", [glass, style]))

    def test_portal_dock_reuses_home_search_and_menu_then_exposes_return_home(self):
        from mios_pipe.routing import portal_glass
        merged = _vendor()
        merged["theme"]["shell"].update(dock_height_px=58, edge_margin_px=9)
        glass = portal_home.glass_tokens(merged)
        css = portal_glass.glass_css(merged, merged)
        self.assertIn("--mh-dock-height:58px;--mh-edge-margin:9px;", css)
        self.assertEqual(css, self._ts("glassCss(d[0],d[1])", [glass, portal_glass.style_tokens(merged, merged)]))
        render = json.dumps(str(Path(self._STYLES).with_name("render.ts")))
        view = json.dumps(str(Path(self._STYLES).with_name("view.ts")))
        imports = f'import {{ renderShell }} from {render};\nimport {{ stubView }} from {view};\n'
        home, other = json.loads(self._ts(
            'JSON.stringify(["home","apps"].map(page => renderShell(stubView(d), {host:"",page})))',
            {"nav": [{"id": "home", "label": "Home"}, {"id": "apps", "label": "Apps"}], "title": "MiOS", "host": "test", "user": "user"},
            imports=imports))
        for body in (home, other):
            self.assertIn('class="mh-portal-dock mios-glass"', body)
            self.assertEqual(body.count('data-act="nav-toggle"'), 1)
            self.assertIn('aria-controls="mh-side"', body)
        self.assertIn('data-act="dock-find" aria-label="Search"', home)
        self.assertIn('data-act="dock-find" aria-label="Find"', other)
        self.assertIn('data-dock-home aria-label="Home"', other)
        dock = home.split('aria-label="Portal quick actions">', 1)[1].split("</nav>", 1)[0]
        self.assertEqual(dock.count('stroke="currentColor" aria-hidden="true" focusable="false"'), 3)
        self.assertNotIn(">Menu<", dock)
        self.assertRegex(home, r'<a data-dock-home [^>]+ hidden>')
        self.assertNotRegex(other, r'<a data-dock-home [^>]+ hidden>')
        css = self._css(glass)
        self.assertIn('.mh-shell[data-embed="true"] .mh-portal-dock', css)
        self.assertIn(':root[data-mios-native-dock="true"] .mh-portal-dock{display:none}', css)
        self.assertIn('<span data-native-menu></span>', home)
        self.assertEqual(home.count('data-act="nav-toggle"'), 1)

    def test_glass_consumes_desktop_superellipse_and_preserves_round_fallback(self):
        from mios_pipe.routing import portal_glass
        merged = _vendor()
        merged["theme"]["shell"]["corner_power"] = 4.0
        glass = portal_home.glass_tokens(merged)
        style = portal_glass.style_tokens(merged, merged)
        css = portal_glass.glass_css_of(glass, style)
        self.assertEqual(glass["corner_power"], 4.0)
        self.assertIn("--mh-corner-k:2;", css)
        self.assertIn("border-radius:var(--mh-rad)", css)
        self.assertIn("@supports (corner-shape:superellipse(1))", css)
        self.assertIn(".mh-card", css)
        self.assertIn("prefers-reduced-transparency:reduce", css)
        self.assertEqual(css, self._ts("glassCss(d[0], d[1])", [glass, style]))
        merged["theme"]["shell"]["corner_power"] = "bogus"
        self.assertNotIn("corner_power", portal_home.glass_tokens(merged))
        self.assertIn("--mh-corner-k:1;", portal_glass.glass_css(merged, merged))

    def test_negative_the_parity_check_sees_a_drifted_port(self):
        """A port that drifts by one token, one glass term or one rule no longer equals the page's glass."""
        from mios_pipe.routing import portal_glass
        glass, style = self._parity_cases()[0]
        want = self._ts("glassCss(d[0], d[1])", [glass, style])
        self.assertEqual(portal_glass.glass_css_of(glass, style), want)
        self.assertNotEqual(portal_glass.glass_css_of(glass, {**style, "gap_px": 17}), want)
        self.assertNotEqual(portal_glass.glass_css_of({**glass, "edge_pass": 0}, style), want)
        with mock.patch.object(portal_glass, "_UNITS", portal_glass._UNITS[1:]):
            self.assertNotEqual(portal_glass.glass_css_of(glass, style), want, "px tokens dropped")

    def test_style_tokens_take_a_valid_overlay_and_keep_the_vendor_otherwise(self):
        from mios_pipe.routing import portal_glass
        vendor = _vendor()
        base = portal_glass.style_tokens(vendor, vendor)
        self.assertEqual(list(base), list(vendor["theme"]["portal_style"]), "every vendor key, in its order")
        self.assertEqual(base["gap_px"], 16)
        merged = _vendor()
        merged["theme"]["portal_style"].update(gap_px=20, touch_px=48.5, font_sans="Inter,sans-serif", sp_px=[3, 6])
        got = portal_glass.style_tokens(merged, vendor)
        self.assertEqual((got["gap_px"], got["touch_px"], got["font_sans"], got["sp_px"]), (20, 48.5, "Inter,sans-serif", [3, 6]))
        self.assertIn("--mh-gap:20px;", portal_glass.glass_css(merged, vendor))
        self.assertNotIn("--mh-gap:20px;", portal_glass.glass_css(vendor, vendor))
        for key, bad in (("gap_px", -1), ("gap_px", "16px"), ("gap_px", True), ("hover_mix_pct", 140), ("font_sans", "x;}body{display:none"),
                         ("font_sans", 3), ("sp_px", [2, "4px"]), ("sp_px", 4), ("sp_px", []), ("line_height", 99)):
            merged = _vendor()
            merged["theme"]["portal_style"][key] = bad
            self.assertEqual(portal_glass.style_tokens(merged, vendor)[key], base[key], f"{key}={bad!r}")
        merged = _vendor()
        merged["theme"]["portal_style"]["made_up_px"] = 5
        self.assertNotIn("made_up_px", portal_glass.style_tokens(merged, vendor), "a key the vendor does not have is ignored")
        self.assertEqual(portal_glass.style_tokens({}, {}), {})

    def test_the_boot_data_carries_the_style(self):
        from mios_pipe.routing import portal_glass
        merged = _vendor()
        boot = portal_home.boot_payload(portal_home.home_config(merged), "mios", "mios-1", merged)
        self.assertEqual(boot["style"], portal_glass.style_tokens(merged))
        self.assertEqual(boot["style"]["phone_max_px"] if "phone_max_px" in boot["style"] else boot["phone_max_px"], 760)

    def test_glass_css_is_served_without_a_sign_in(self):
        from mios_pipe import auth
        from mios_pipe.routing import portal_glass
        self.assertIn("/portal/glass.css", auth.SIGN_IN_PATHS)
        with mock.patch.object(portal_home, "_merged", _vendor):
            first = _run(portal_glass.portal_glass_css(_Req("/portal/glass.css")))
            body = bytes(first.body).decode()
            self.assertEqual(first.media_type, "text/css")
            self.assertTrue(body.startswith(":root{--bg:#"), body[:40])
            self.assertIn(portal_glass.glass_css(_vendor()), body)
            self.assertNotRegex(body, r"password|secret|token", "nothing but style")
            again = _run(portal_glass.portal_glass_css(_Req("/portal/glass.css", {"if-none-match": first.headers["etag"]})))
            self.assertEqual(again.status_code, 304)

    @staticmethod
    def _literals(css):
        allowed = {"0px", "1px", "50%", "100%", "-50%", "100vw", "100vh", "100dvh", "100lvh"}
        return [m for m in re.findall(r"-?(?<![\w.#-])\d*\.?\d+(?:px|%|rem|em|vh|vw|dvh|lvh|svh|ch|pt)(?![\w-])", css) if m not in allowed]

    def test_positive_the_other_portal_pages_draw_the_shared_glass(self):
        from mios_pipe.routing import portal_app, portal_glass
        from mios_pipe.routing.portal_proxy import render_terminal_html
        merged = _vendor()
        head = portal_glass.glass_head(merged)
        self.assertIn(portal_glass.glass_css(merged), head)
        cfg = portal_app.app_config(merged)
        page = portal_app.desktop_html("/x", cfg, {"bg": "#101010", "fg": "#eeeeee"}, "MiOS desktop", glass=head)
        own = page.split(head, 1)[1].split("<style>", 1)[1].split("</style>", 1)[0]
        self.assertIn(head, page)
        for rule in ("#state{", "#bar a,#bar button{"):
            body = own.split(rule, 1)[1].split("}", 1)[0]
            self.assertIn("backdrop-filter:var(--mh-g-filter)", body, rule)
            self.assertIn("background:var(--mh-raised)", body, rule)
        self.assertIn("--mh-raised:linear-gradient(var(--mh-page-tint),var(--mh-page-tint)),var(--mh-glass)", head)
        self.assertEqual(self._literals(own), [], "the desktop page's own sizes are the SSOT tokens")
        self.assertNotRegex(own, r"blur\(\d|#f55", "no invented frost or colour")
        term = render_terminal_html(8310, "Terminal", {"bg": "#101010"}, head, portal_glass.style_tokens(merged)["terminal_font_px"])
        self.assertIn(head, term)
        self.assertIn("background: var(--c-page,#101010);", term)
        self.assertIn("fontSize: 13, ", term)

    def _login_device_px(self, dpr, drop=False):
        import shutil
        import subprocess
        from mios_pipe.routing.portal_assets import _PORTAL_LOGIN_HTML
        if not shutil.which("node"):
            self.skipTest("node is not installed")
        script = _PORTAL_LOGIN_HTML.split("<script>", 1)[1].split("</script>", 1)[0]
        if drop:
            script = script.replace(_DEVICE_PX, "")
        stub = ("const props = {}; global.navigator = {};"
                "global.document = {documentElement: {style: {setProperty(k, v) { props[k] = v; }}}};"
                f"global.window = {{devicePixelRatio: {dpr}}};")
        return json.loads(subprocess.run(["node", "-"], input=stub + script + ";process.stdout.write(JSON.stringify(props))",
                                         text=True, check=True, capture_output=True).stdout)

    def test_positive_the_sign_in_page_scales_its_frost_to_device_pixels(self):
        """Like the home page and /portal/desktop: the sign-in card's frost matches on an iPhone (DPR 3)."""
        from mios_pipe.routing import portal_glass
        from mios_pipe.routing.portal_assets import _PORTAL_LOGIN_HTML
        self.assertIn(_DEVICE_PX, _PORTAL_LOGIN_HTML)
        self.assertIn("var(--mh-device-px,1px)", portal_glass.glass_head(_vendor()), "the frost it scales")
        self.assertEqual(self._login_device_px(3), {"--mh-device-px": f"{1 / 3}px"})
        self.assertEqual(self._login_device_px(1), {"--mh-device-px": "1px"})

    def test_negative_the_sign_in_page_without_the_line_sets_nothing(self):
        self.assertEqual(self._login_device_px(3, drop=True), {})

    def test_negative_without_the_shared_glass_the_pages_have_none(self):
        from mios_pipe.routing import portal_app
        from mios_pipe.routing.portal_proxy import render_terminal_html
        page = portal_app.desktop_html("/x", portal_app.app_config(_vendor()), {}, "MiOS desktop")
        self.assertNotIn("--mh-g-filter:", page)
        term = render_terminal_html(8310, "Terminal", {"bg": "#101010"}, "", "13px")
        self.assertNotIn("fontSize", term, "a size that is not a number leaves xterm's own")
        self.assertIn("background: #101010;", term)

    def test_positive_the_chat_pane_is_on_the_shared_glass(self):
        from mios_pipe.routing import portal_glass
        from mios_pipe.routing.portal_proxy import render_v1_chat_html
        head = portal_glass.glass_head(_vendor())
        page = render_v1_chat_html("#fff", "#000", "#f00", "m", head)
        self.assertIn(head, page)
        own = page.split(head, 1)[1].split("<style>", 1)[1].split("</style>", 1)[0]
        self.assertEqual(self._literals(own), [], "the chat pane's sizes are the SSOT tokens")
        self.assertIn("background: var(--mh-glass); box-shadow: var(--mh-g-edge);", own.split(".msg {", 1)[1].split("}", 1)[0])
        self.assertNotRegex(own, r"system-ui|\b1[0-9]px", "no font or size of its own")

    def test_negative_the_chat_pane_without_the_glass_and_a_literal_is_seen(self):
        from mios_pipe.routing.portal_proxy import render_v1_chat_html
        page = render_v1_chat_html("#fff", "#000", "#f00", "m")
        self.assertNotIn("--mh-g-filter:", page, "no glass head given, none invented")
        own = page.split("<style>", 1)[1].split("</style>", 1)[0]
        self.assertEqual(self._literals(own.replace("var(--mh-sp-5)", "10px", 1)), ["10px"], "a size brought back is found")

    def test_a_cockpit_page_is_a_plain_path(self):
        merged = _vendor()
        merged["portal"]["home"]["nav"] = [{"id": "a", "label": "A", "cockpit": "/system/logs"}, {"id": "b", "label": "B", "cockpit": "//evil.test/x"}]
        self.assertEqual([n["cockpit"] for n in portal_home.home_config(merged)["nav"]], ["/system/logs", ""])

    def test_the_chat_pane_takes_a_question_from_the_portal_page_only(self):
        """The page's own script in node: a message of another origin or window is ignored; the answer is reported back."""
        import shutil
        import subprocess
        from mios_pipe.routing.portal_proxy import render_v1_chat_html
        if not shutil.which("node"):
            self.skipTest("node is not installed")
        script = render_v1_chat_html("#fff", "#000", "#f00", "m").split("<script>", 1)[1].split("</script>", 1)[0]
        stub = """
const sent = [], back = [], els = {}, children = [];
const el = () => ({ textContent: "", value: "", on: {}, addEventListener(n, f) { this.on[n] = f; }, focus() {}, appendChild(c) { children.push(c); },
  remove() {}, requestSubmit() { this.done = this.on.submit({ preventDefault() {} }); } });
globalThis.document = { getElementById: (id) => (els[id] = els[id] || el()), createElement: el };
globalThis.location = { origin: "https://here" };
globalThis.parent = { postMessage: (data, to) => back.push([data, to]) };
let hear; globalThis.addEventListener = (n, f) => { if (n === "message") hear = f; };
globalThis.fetch = async (url, o) => { sent.push(JSON.parse(o.body).messages.map((m) => m.content));
  return new Response('data: {"choices":[{"delta":{"content":"Oslo."}}]}\\n\\n'); };
"""
        drive = """
(async () => {
  const ask = { mios: "chat", turns: [{ role: "user", content: "hi" }, { role: "system", content: "no" }], ask: "capital?" };
  hear({ origin: "https://other", source: parent, data: ask });
  hear({ origin: "https://here", source: {}, data: ask });
  const refused = sent.length;
  hear({ origin: "https://here", source: parent, data: ask });
  await els["mios-chat-form"].done;
  console.log(JSON.stringify({ refused, sent, back }));
})();
"""
        done = subprocess.run(["node", "-"], input=stub + script + drive, capture_output=True, text=True, timeout=30)
        self.assertEqual(done.returncode, 0, done.stderr[-400:])
        out = json.loads(done.stdout)
        self.assertEqual((out["refused"], out["sent"]), (0, [["hi", "capital?"]]))
        self.assertEqual(out["back"][0][1], "https://here")
        self.assertEqual([t["role"] for t in out["back"][0][0]["turns"]], ["user", "user", "assistant"])

    def test_service_probe_targets_ask_every_web_name_of_the_tailnet(self):
        ssot = {"serve": {"routes": {"web": {"proto": "https"}, "raw": {"proto": "tcp"}}},
                "services": {"enabled": False, "items": {"app": {"enabled": False, "routes": ["raw", "web"]},
                                                         "tcp": {"enabled": True, "routes": ["raw", "gone"]}}}}
        self.assertEqual(portal_home.service_probe_targets(ssot, {"suffix": "tail1.ts.net."}), {"app": "https://app.tail1.ts.net/"},
                         "what another machine serves is asked too, a name without a page never")
        self.assertEqual(portal_home.service_probe_targets(ssot, None), {})

    def test_app_probe_targets_follow_routes_urls_and_hide_apps(self):
        merged = _vendor()
        ssot = portal_home.ssot_facts(merged, portal_home.home_config(merged))
        targets = portal_home.app_probe_targets(ssot, ssot["urls"])
        self.assertEqual(targets["guacamole_web"][2], "/guacamole/")
        self.assertEqual(targets["cockpit"][0], "https")
        for hidden in ("agent_pipe", "llm_light", "chrome_cdp"):
            self.assertNotIn(hidden, targets)

    def test_catalogue_roles_match_tag_backend_os_virtualization_else_the_default(self):
        cat = {"roles": [{"id": "blade", "tailscale_tag": "tag:mios-blade", "tailscale_tags": ["tag:mios-full"], "virtualization": ["none"]},
                         {"id": "dev", "tailscale_tag": "tag:mios-dev", "virtualization": ["wsl"]},
                         {"id": "node", "default": True},
                         {"id": "windows", "peer_backends": ["windows-interop"], "tailscale_os": ["windows"]}]}
        self.assertEqual(portal_home.catalogue_roles(cat, {"tags": ["tag:mios-blade"], "os": "linux"}, ""), ["blade"])
        self.assertEqual(portal_home.catalogue_roles(cat, {"tags": ["tag:mios-full"], "os": "linux"}, ""), ["blade"])
        self.assertEqual(portal_home.catalogue_roles(cat, {"tags": [], "os": "windows"}, ""), ["windows"])
        self.assertEqual(portal_home.catalogue_roles(cat, {"tags": [], "os": "linux", "self": True}, "wsl"), ["dev"])
        self.assertEqual(portal_home.catalogue_roles(cat, {"tags": [], "os": "linux"}, "wsl"), ["node"], "virtualization is this node's only")

    def test_the_sessions_program_is_resolved_before_it_is_checked(self):
        # [terminal.remote_login].worker names [terminal.sessions].program; a program that names a key
        # is resolved from the SSOT first, and only an absolute plain path is ever run.
        merged = {"terminal": {"sessions": {"program": "/usr/bin/miosd"}, "remote_login": {}}}
        program = lambda v: portal_home._program(merged, v)
        self.assertEqual(program("/usr/bin/miosd"), "/usr/bin/miosd")
        self.assertEqual(program("${MIOS_TERMINAL_SESSIONS_PROGRAM}"), "/usr/bin/miosd")
        merged["terminal"]["remote_login"]["worker"] = "miosd"
        for refused in ("${MIOS_TERMINAL_NO_SUCH_PROGRAM}", "${MIOS_TERMINAL_REMOTE_LOGIN_WORKER}",
                        "${MIOS_TERMINAL_SESSIONS_PROGRAM}/../sh", "${MIOS_TERMINAL_SESSIONS_PROGRAM}x",
                        "miosd", "/usr/bin/miosd\n/bin/sh", "", None, 7):
            self.assertEqual(program(refused), "", refused)
        vendor = mios_toml.vendor_tree(_TREE)
        self.assertEqual(portal_home._program(vendor, vendor["terminal"]["sessions"]["program"]), "/usr/bin/miosd")

    def test_desktop_targets_for_a_windows_host_with_stubbed_tools(self):
        with open(os.path.join(_TREE, "tests", "fixtures", "portal-home", "desktops.json"), encoding="utf-8") as fh:
            fix = json.load(fh)
        catalogue = {"title": "Remote sessions", "roles": [{"id": "windows", "tailscale_os": ["windows"]},
                         {"id": "dev", "tailscale_tag": "tag:mios-dev"}, {"id": "node", "default": True}],
                     "transports": fix["catalogue"]["transports"], "entries": fix["catalogue"]["entries"]}
        by = {(t["entry"], t["transport"]): t for t in fix["windows"]["targets"]}
        stale = ("mios", "guacamole-browser")
        cid = base64.b64encode(b"mios@x570\0c\0default").decode()
        by[stale] = {"entry": stale[0], "transport": stale[1],
                     "browser": f"https://mios-1/guacamole/#/client/{cid}"}
        probe = fix["probe"]["windows"]
        calls = []

        async def run(argv, timeout):
            calls.append(argv)
            if argv[1:3] == ["remote-session", "catalogue"]:
                return 0, json.dumps(catalogue).encode()
            if argv[1:3] == ["remote-session", "resolve"]:
                key = (argv[argv.index("--entry") + 1], argv[argv.index("--transport") + 1])
                return (0, json.dumps(by[key]).encode()) if key in by else (1, b"")
            if argv[0] == "systemd-detect-virt":
                return 0, b"none\n"
            if argv[1] == "windows-sessions":
                if "--rdp-file" in argv:
                    return 0, b"full address:s:x570:3389\n"
                return 0, json.dumps({k: v for k, v in probe.items()}).encode()
            return -1, b""

        facts = {"request": {"host": "mios-1.tail1234.ts.net"}, "ssot": {"peers": []},
                 "probes": {"host": {"host": "mios-1"}, "tailnet": {"suffix": "tail1234.ts.net",
                            "self": {"name": "mios-1", "dns_name": "mios-1.tail1234.ts.net", "os": "linux", "tags": [], "address": ""},
                            "peers": [{"name": "x570", "dns_name": "x570.tail1234.ts.net", "os": "windows", "tags": ["tag:mios-dev"], "online": True,
                                       "address": "100.64.0.102"}]}}}
        merged = {"terminal": {"sessions": {"program": "/usr/bin/miosd"}},
                  "guacamole": {"runtime_dir": "mios-guacamole", "data_source": "default"}}
        with tempfile.TemporaryDirectory() as runtime:
            path = Path(runtime) / "mios-guacamole"
            path.mkdir()
            catalog_path = path / "connections.json"
            catalog_path.write_text(json.dumps({"data_source": "default", "data": [{"id": "windows@x570"}],
                                                "unavailable": [{"id": "mios@x570"}]}), encoding="utf-8")
            self.assertEqual(portal_home.guacamole_bindings(merged, runtime), {("windows@x570", "default")})
            load_bindings = portal_home.guacamole_bindings
            with mock.patch.object(portal_home, "guacamole_bindings", side_effect=lambda cfg: load_bindings(cfg, runtime)):
                out = _run(portal_home.desktop_facts(facts, "X570", merged, 3.0, run=run))
                first_calls = calls[:]
                catalog_path.unlink()
                without_catalogue = _run(portal_home.desktop_facts(facts, "X570", merged, 3.0, run=run))
        self.assertEqual(out["object"], portal_home.DESKTOPS_OBJECT)
        self.assertEqual(sorted((t["entry"], t["transport"]) for t in out["targets"]), sorted(by.keys() - {stale}))
        self.assertEqual(sorted((t["entry"], t["transport"]) for t in without_catalogue["targets"]),
                         sorted(k for k in by if k[1] != "guacamole-browser"))
        # A stream's launch_help reaches the page in its note, after the entry's own note.
        sun = next(t for t in out["targets"] if (t["entry"], t["transport"]) == ("windows", "sunshine"))
        self.assertEqual(sun["note"], by[("windows", "sunshine")]["note"] + " " + by[("windows", "sunshine")]["help"])
        resolve = [c for c in first_calls if c[1:3] == ["remote-session", "resolve"]]
        for c in resolve:
            roles = [c[i + 1] for i, arg in enumerate(c) if arg == "--role"]
            self.assertEqual(roles, ["windows"] if c[-1] == "guacamole-browser" else ["windows", "dev"])
        self.assertEqual(out["windows"]["console_user"], "user")
        self.assertTrue(all(o.get("rdp_file") for o in out["windows"]["options"] if o["transport"] == "rdp"))
        self.assertIsNone(_run(portal_home.desktop_facts(facts, "nope", merged, 3.0, run=run)))

    def test_private_remote_desktop_uses_only_its_own_tailnet_portal(self):
        facts = {"probes": {"tailnet": {"suffix": "tail1234.ts.net"}}}
        host = {"name": "mios-b550", "dns_name": "mios-b550.tail1234.ts.net.", "os": "linux", "online": True}
        t = {"entry": "mios", "transport": "guacamole-browser"}
        handoff = portal_home.private_browser_host_portal
        self.assertEqual(handoff(t, host, facts), "https://mios-b550.tail1234.ts.net/#/@mios-b550/desktops")
        for altered in ({"dns_name": "mios-b550.example.net"}, {"dns_name": "different.tail1234.ts.net"},
                        {"self": True}, {"online": False}, {"os": "windows"}):
            self.assertEqual(handoff(t, {**host, **altered}, facts), "")
        self.assertEqual(handoff({**t, "entry": "mios-live"}, host, facts), "")
        self.assertEqual(handoff({**t, "transport": "rdp"}, host, facts), "")

    def test_guacamole_binding_checks_connection_kind_and_exact_datasource(self):
        from urllib.parse import quote
        allowed = {("gnome@x570-dev", "default")}
        for raw, want in ((b"gnome@x570-dev\0c\0default", True),
                          (b"gnome@x570-dev\0c\0postgresql", False),
                          (b"gnome@x570-dev\0g\0default", False),
                          (b"gnome@x570\0c\0default", False),
                          (b"gnome@x570-dev\0c\0default\0extra", False)):
            cid = quote(base64.b64encode(raw).decode(), safe="")
            target = {"transport": "guacamole-browser", "browser": f"https://b550/guacamole/#/client/{cid}"}
            self.assertEqual(portal_home.guacamole_target_available(target, allowed), want)
        self.assertTrue(portal_home.guacamole_target_available({"transport": "rdp"}, set()))

    def test_guacamole_helpers_live_in_their_own_pure_module(self):
        from mios_pipe.routing import portal_guacamole
        for name in ("guacamole_target_roles", "guacamole_client_binding", "guacamole_bindings",
                     "private_browser_host_portal", "guacamole_target_available"):
            self.assertIs(getattr(portal_home, name), getattr(portal_guacamole, name))
        self.assertEqual(portal_guacamole.guacamole_bindings({"guacamole": "not a table"}), set())

    def test_each_hosts_ide_target_reaches_the_page_with_its_tunnel_and_phone_command(self):
        with open(os.path.join(_TREE, "tests", "fixtures", "portal-home", "desktops.json"), encoding="utf-8") as fh:
            fix = json.load(fh)
        catalogue = {"title": "Remote sessions", "roles": [{"id": "blade", "tailscale_tag": "tag:mios-blade"},
                                                           {"id": "node", "default": True}],
                     "transports": fix["catalogue"]["transports"], "entries": fix["catalogue"]["entries"]}
        by = {(t["entry"], t["transport"]): t for t in fix["blade"]["targets"]}

        async def run(argv, timeout):
            if argv[1:3] == ["remote-session", "catalogue"]:
                return 0, json.dumps(catalogue).encode()
            if argv[1:3] == ["remote-session", "resolve"]:
                key = (argv[argv.index("--entry") + 1], argv[argv.index("--transport") + 1])
                return (0, json.dumps(by[key]).encode()) if key in by else (1, b"")
            if argv[0] == "systemd-detect-virt":
                return 0, b"none\n"
            return -1, b""

        facts = {"request": {"host": "mios-1.tail1234.ts.net"}, "ssot": {"peers": []},
                 "probes": {"host": {"host": "mios-1"}, "tailnet": {"suffix": "tail1234.ts.net",
                            "self": {"name": "mios-1", "dns_name": "mios-1.tail1234.ts.net", "os": "linux",
                                     "tags": ["tag:mios-blade"], "address": ""}, "peers": []}}}
        merged = {"terminal": {"sessions": {"program": "/usr/bin/miosd"}}}
        out = _run(portal_home.desktop_facts(facts, "mios-1", merged, 3.0, run=run))
        ide = next(t for t in out["targets"] if t["entry"] == "ide")
        want = by[("ide", "code-server")]
        for key in ("tunnel", "local", "client_label", "client"):
            self.assertEqual(ide[key], want[key], key)
        self.assertIsNone(ide["browser"], "the route is off in the fixture: the tunnel is the way in")
        self.assertNotIn("password", json.dumps(ide).lower())

    def test_nanokvm_ssot_reaches_the_browser_without_its_account_or_config_path(self):
        merged = _vendor()
        ssot = portal_home.ssot_facts(merged, portal_home.home_config(merged))
        kvm, ai = merged["nanokvm"], merged["nanokvm"]["ai_mode"]
        hdmi = kvm["hdmi"]
        self.assertEqual(ssot["nanokvm"], {"title": ai["title"], "port": ai["port"], "embedded": ai["embedded"],
                                           "viewer_port": kvm["viewer"]["port"], "devices": kvm["devices"],
                                           "hdmi": {"capture_modes": hdmi["capture_modes"], "preferred": hdmi["preferred"],
                                                    "video_modes": hdmi["video_modes"],
                                                    "passthrough_vrr": hdmi["passthrough_vrr"]}})
        blob = json.dumps(ssot["nanokvm"])
        for needle in (kvm["ssh_user"], kvm["config_path"], "ssh_user", "config_path", "auth"):
            self.assertNotIn(needle, blob, needle)
        off = {**merged, "nanokvm": {**kvm, "enabled": False}}
        self.assertEqual(portal_home.ssot_facts(off, portal_home.home_config(off))["nanokvm"]["devices"], [])

    @staticmethod
    def _kvm_facts():
        return {"request": {"host": "mios-1.tail1234.ts.net"},
                "ssot": {"peers": [], "nanokvm": {"title": "MiOS AI Mode", "port": 5000, "devices": ["mios-nanokvm-pro", "kvm-away"]}},
                "probes": {"host": {"host": "mios-1"}, "tailnet": {"suffix": "tail1234.ts.net",
                           "self": {"name": "mios-1", "dns_name": "mios-1.tail1234.ts.net", "os": "linux", "tags": [], "address": ""},
                           "peers": [{"name": "mios-nanokvm-pro", "dns_name": "", "os": "linux", "tags": [], "online": True,
                                      "address": "100.64.0.77"},
                                     {"name": "mios-2", "dns_name": "mios-2.tail1234.ts.net", "os": "linux", "tags": [],
                                      "online": True, "address": "100.64.0.2"}]}}}

    def test_a_nanokvm_device_gets_its_ai_mode_and_viewer_pages_and_no_miosd_call(self):
        calls = []

        async def run(argv, timeout):
            calls.append(argv)
            return -1, b""

        facts = self._kvm_facts()
        merged = {"terminal": {"sessions": {"program": "/usr/bin/miosd"}}}
        roles = {h["name"]: h["role"] for h in portal_home.host_index(facts)}
        self.assertEqual(roles, {"mios-1": "node", "mios-nanokvm-pro": "device", "mios-2": "node", "kvm-away": "device"},
                         "a device off the tailnet is still listed, by name")
        out = _run(portal_home.desktop_facts(facts, "mios-nanokvm-pro", merged, 3.0, run=run))
        self.assertEqual(calls, [], "a NanoKVM is no MiOS node: miosd is never asked")
        self.assertEqual(out["state"], "ok")
        self.assertIsNone(out["windows"])
        self.assertEqual([(t["label"], t["web"]) for t in out["targets"]],
                         [("MiOS AI Mode", "https://100.64.0.77:5000/"), ("NanoKVM viewer", "https://100.64.0.77/")])
        self.assertTrue(all("self-signed certificate" in t["note"] for t in out["targets"]))
        self.assertTrue(all(t["browser"] is None and t["app"] is None for t in out["targets"]))
        self.assertEqual([t["id"] for t in out["catalogue"]["transports"]], ["ai-mode", "viewer"])
        away = _run(portal_home.desktop_facts(facts, "kvm-away", merged, 3.0, run=run))
        self.assertEqual([t["web"] for t in away["targets"]], ["https://kvm-away:5000/", "https://kvm-away/"])
        self.assertEqual(calls, [])
        # Its Portal is never probed: it has none.
        ssot = {"serve": {"enabled": False, "routes": {}}, "ports": {"agent_pipe": 8700}, "node_os": ["linux"], "host_tags": [],
                "nanokvm": facts["ssot"]["nanokvm"]}
        self.assertEqual(list(portal_home.portal_probe_targets(ssot, facts["probes"]["tailnet"])), ["mios-2.tail1234.ts.net"])

    def test_a_served_nanokvm_links_its_tailnet_name_and_the_embedded_ai_tab_never_plain_http(self):
        async def run(argv, timeout):
            return -1, b""

        facts = self._kvm_facts()
        facts["ssot"]["nanokvm"] = {**facts["ssot"]["nanokvm"], "embedded": True, "viewer_port": 8443}
        facts["probes"]["tailnet"]["peers"][0]["dns_name"] = "mios-nanokvm-pro.tail1234.ts.net."
        merged = {"terminal": {"sessions": {"program": "/usr/bin/miosd"}}}
        out = _run(portal_home.desktop_facts(facts, "mios-nanokvm-pro", merged, 3.0, run=run))
        url = "https://mios-nanokvm-pro.tail1234.ts.net:8443/"
        self.assertEqual([(t["label"], t["web"]) for t in out["targets"]], [("MiOS AI Mode", url), ("NanoKVM viewer", url)])
        self.assertFalse(any(":5000" in t["web"] or "self-signed" in t["note"] for t in out["targets"]))
        # Not embedded: AI Mode keeps its own port, on the tailnet name.
        facts["ssot"]["nanokvm"]["embedded"] = False
        out = _run(portal_home.desktop_facts(facts, "mios-nanokvm-pro", merged, 3.0, run=run))
        self.assertEqual(out["targets"][0]["web"], "https://mios-nanokvm-pro.tail1234.ts.net:5000/")
        # A served port but no MagicDNS name: the device's own self-signed pages, as before.
        away = _run(portal_home.desktop_facts(facts, "kvm-away", merged, 3.0, run=run))
        self.assertEqual([t["web"] for t in away["targets"]], ["https://kvm-away:5000/", "https://kvm-away/"])

    def test_a_host_that_is_no_nanokvm_device_still_asks_miosd(self):
        calls = []

        async def run(argv, timeout):
            calls.append(argv)
            return -1, b""

        facts = self._kvm_facts()
        merged = {"terminal": {"sessions": {"program": "/usr/bin/miosd"}}}
        out = _run(portal_home.desktop_facts(facts, "mios-2", merged, 3.0, run=run))
        self.assertEqual(calls[0][1:3], ["remote-session", "catalogue"])
        self.assertEqual((out["state"], out["targets"], out["catalogue"]), ("unavailable", [], None))
        self.assertFalse(any("web" in t for t in out["targets"]))
        facts["ssot"]["nanokvm"]["devices"] = []
        calls.clear()
        out = _run(portal_home.desktop_facts(facts, "mios-nanokvm-pro", merged, 3.0, run=run))
        self.assertEqual(calls[0][1:3], ["remote-session", "catalogue"], "unlisted, the same peer is an ordinary host")
        self.assertEqual(out["targets"], [])

    def test_collect_facts_caches_probes_and_stamps_the_request(self):
        portal_home._CACHE.clear()
        seen = []

        async def probes(merged, ssot, timeout):
            seen.append(timeout)
            return {"host": {}, "tailnet": None, "units": {}, "lanes": {}, "apps": {}, "sessions": portal_home._no_sessions("absent", "")}

        merged = _vendor()
        a = _run(portal_home.collect_facts("mios-1.tail1234.ts.net", "https", "mios", [8200], merged=merged, probes=probes))
        b = _run(portal_home.collect_facts("100.64.0.1", "http", "mios", [], merged=merged, probes=probes))
        self.assertEqual(len(seen), 1, "the second request within cache_s reuses the probes")
        self.assertEqual(a["object"], portal_home.FACTS_OBJECT)
        self.assertEqual(b["request"], {"host": "100.64.0.1", "scheme": "http"})
        portal_home._CACHE.clear()

    def test_home_ssh_launch_identity_is_per_signed_in_request(self):
        from mios_pipe.routing import portal
        with mock.patch.object(portal, "PORTAL_USER", "machine-default"), \
             mock.patch.object(portal_home, "collect_facts", new_callable=mock.AsyncMock) as facts:
            for username in ("kabu", "gaboo"):
                req = _Req("/portal/home.json")
                req.scope = {"mios_signed_in": True, "mios_portal_username": username}
                facts.return_value = {"user": username}
                self.assertEqual(json.loads(_run(portal_home.portal_home_facts(req)).body)["user"], username)
                self.assertEqual(facts.await_args.args[2], username)

    def test_every_new_route_asks_an_anonymous_client_to_log_in(self):
        import mios_portal
        mios_portal.PORTAL_REQUIRE_LOGIN = True
        self.assertEqual(_run(portal_home.portal_home_facts(_Req("/portal/home.json"))).status_code, 401)
        self.assertEqual(_run(portal_home.portal_home_js(_Req("/portal/home.js"))).status_code, 401)
        self.assertEqual(_run(portal_home.portal_home_desktops(_Req("/portal/home/desktops"), host="x570")).status_code, 401)
        for page in (portal_home.portal_classic, mios_portal.portal_configurator_redirect, mios_portal.portal_mios_html_redirect,
                     mios_portal.portal_page, mios_portal.portal_configure_page):
            root = _run(page(_Req("/")))
            self.assertEqual((root.status_code, root.headers.get("location")), (303, "/login"))

    def test_root_serves_the_portal_and_old_addresses_lead_to_it(self):
        import mios_portal
        saved, merged = mios_portal.PORTAL_REQUIRE_LOGIN, portal_home._merged
        try:
            mios_portal.PORTAL_REQUIRE_LOGIN = False
            portal_home._merged = _vendor  # this tree's SSOT, not the host's
            home = bytes(_run(mios_portal.portal_page(_Req("/"))).body).decode("utf-8")
            settings = bytes(_run(mios_portal.portal_configure_page(_Req("/configure"))).body).decode("utf-8")
            moved = {p: _run(f(_Req(p))).headers.get("location") for p, f in (("/portal/classic", portal_home.portal_classic), (
                "/portal/configurator", mios_portal.portal_configurator_redirect), ("/mios.html", mios_portal.portal_mios_html_redirect))}
            portal_home._merged = lambda: {**_vendor(), "portal": {}}
            off = bytes(_run(mios_portal.portal_page(_Req("/"))).body).decode("utf-8")
        finally:
            mios_portal.PORTAL_REQUIRE_LOGIN, portal_home._merged = saved, merged
        self.assertEqual(moved, {"/portal/classic": "/", "/portal/configurator": "/configure", "/mios.html": "/configure"})
        for page in (off, home.split("<noscript>")[1].split("</noscript>")[0]):  # no Portal, or no JavaScript: a plain list
            self.assertRegex(page, r'<li><a href="https?://[^"]+">[^<]+</a></li>')
        if os.path.isfile(portal_home.BUNDLE):
            self.assertIn('id="mh-boot"', home)
            self.assertIn('id="mh-boot"', settings)
            self.assertIn('<script src="/portal/home.js" defer></script>', home)

    def test_the_settings_page_learns_what_the_person_changed_and_no_secret(self):
        import mios_toml
        from mios_pipe.kernel import config
        from mios_pipe.routing import portal_settings
        with tempfile.TemporaryDirectory() as tmp:
            user, vendor = os.path.join(tmp, "user.toml"), os.path.join(_TREE, "usr/share/mios/mios.toml")
            with open(vendor, "rb") as fh:
                shipped = tomllib.load(fh)["identity"]
            with open(user, "w", encoding="utf-8") as fh:
                # fullname repeats the shipped value, so it is not the person's own change.
                fh.write(f'[identity]\nhostname = "neu"\nfullname = {json.dumps(shipped["fullname"])}\n'
                         'default_password = "fixture-secret"\n[brand_new]\nx = 1\n')
            env = {"MIOS_VENDOR_TOML": vendor, "MIOS_VENDOR_TOML_D": tmp + "/none", "MIOS_HOST_TOML": tmp + "/none.toml", "MIOS_HOST_TOML_D": tmp + "/none",
                   "MIOS_USER_TOML": user, "MIOS_USER_TOML_D": tmp + "/none"}
            with mock.patch.dict(os.environ, env), mock.patch.object(config, "operator_toggles_view", return_value={}):
                mios_toml.clear_cache()
                got = portal_settings.about()
                # A save of the whole configuration writes the change, and not what came from elsewhere.
                live = mios_toml.load_merged()
                live["locale"]["timezone"] = "From/Elsewhere"
                cfg = json.loads(json.dumps(live))
                cfg["identity"]["hostname"] = "later"
                cfg["identity"].pop("default_password")
                config.write_user_config(cfg, live_config=live)
                with open(user, "rb") as fh:
                    saved = tomllib.load(fh)
            mios_toml.clear_cache()
        own = {".".join(o["path"]): o["below"] for o in got["own"]}
        self.assertEqual(own, {"identity.hostname": json.dumps(shipped["hostname"]),
                               "identity.default_password": '"<redacted>"', "brand_new.x": None})
        self.assertNotIn("fixture-secret", json.dumps(got))
        # A shipped secret is masked; an empty one ("" -- nothing set) has no value to mask.
        want = '"<redacted>"' if shipped["default_password"] else '""'
        self.assertRegex(got["shipped"], r'(?m)^default_password\s*= ' + re.escape(want))
        self.assertNotRegex(got["shipped"], r'(?m)^default_password\s*= "(?!<redacted>")[^"\n]+"')
        self.assertIn("\n# ", got["shipped"], "the explanations are the file's comments")
        self.assertEqual(saved, {"identity": {"hostname": "later"}, "brand_new": {"x": 1}})


class TestStaleVendorStyle(unittest.TestCase):
    """A host whose installed mios.toml predates its Portal (no [theme.portal_style], or keys missing) is never unstyled:
    portal_glass fills each missing key from the build-time snapshot bundle.ts writes into home.js, and says so."""

    def _with_vendor(self, live, bundle=None):
        from mios_pipe.routing import portal_glass
        stack = [mock.patch.object(portal_glass, "_VENDOR", []), mock.patch.object(portal_glass, "_HEALTH", []),
                 mock.patch.object(mios_toml, "load_vendor", lambda: live)]
        if bundle is not None:
            stack.append(mock.patch.object(portal_home, "BUNDLE", bundle))
        for p in stack:
            p.start()
            self.addCleanup(p.stop)
        return portal_glass

    def test_the_snapshot_is_the_ssot_table(self):
        from mios_pipe.routing import portal_glass
        table = _vendor()["theme"]["portal_style"]
        snap = portal_glass.vendor_snapshot()
        self.assertEqual(snap, table, "home.js MIOS_VENDOR_STYLE equals mios.toml [theme.portal_style]")
        self.assertEqual(list(snap), list(table), "in its order")
        # Negative: a drifted snapshot reads back as drifted, so the equality above fails on it.
        with open(portal_home.BUNDLE, encoding="utf-8") as fh:
            home = fh.read()
        with tempfile.TemporaryDirectory() as tmp:
            bad = os.path.join(tmp, "home.js")
            with open(bad, "w", encoding="utf-8") as fh:
                fh.write(re.sub(r'"gap_px":\d+', '"gap_px":999', home, count=1))
            self.assertNotEqual(portal_glass.vendor_snapshot(bad), table)
            with open(bad, "w", encoding="utf-8") as fh:
                fh.write(home.replace("const MIOS_VENDOR_STYLE = ", "const OTHER = ", 1))
            self.assertEqual(portal_glass.vendor_snapshot(bad), {}, "no line: no snapshot")
            self.assertEqual(portal_glass.vendor_snapshot(os.path.join(tmp, "absent.js")), {})

    def test_a_missing_table_still_gives_every_token_with_the_vendor_values(self):
        table = _vendor()["theme"]["portal_style"]
        g = self._with_vendor({"theme": {"mode": "dark"}})
        with self.assertLogs("mios-agent-pipe", "WARNING") as logs:
            css = g.glass_css({})
            g.glass_css({})
        self.assertEqual(len([r for r in logs.output if "lacks [theme.portal_style]" in r]), 1, "logged once")
        self.assertIn("gap_px", logs.output[0])
        self.assertIn(g.style_vars(table), css, "every --mh-* var, the vendor values")
        self.assertEqual(g.style_tokens({}), table)
        health = g.style_health()
        self.assertEqual(health["missing"], list(table))
        self.assertTrue(health["file"].endswith("mios.toml"), health)
        # The unfixed behaviour, for contrast: no snapshot and no table is no tokens.
        g2 = self._with_vendor({}, bundle="/nonexistent/home.js")
        self.assertEqual(g2.style_tokens({}), {})

    def test_a_partial_table_is_filled_and_a_host_overlay_still_wins(self):
        table = _vendor()["theme"]["portal_style"]
        keys = list(table)
        live = {k: table[k] for k in keys[: len(keys) // 2]}
        live[keys[0]] = table[keys[0]] + 1 if isinstance(table[keys[0]], (int, float)) else table[keys[0]]
        live["gap_px"] = "broken;}"
        g = self._with_vendor({"theme": {"portal_style": live}})
        got = g.style_tokens({})
        self.assertEqual(list(got), keys)
        self.assertEqual(got[keys[0]], live[keys[0]], "the installed vendor value is kept where it has one")
        self.assertEqual(got[keys[-1]], table[keys[-1]], "a missing key is filled")
        self.assertEqual(got["gap_px"], table["gap_px"], "a value the page cannot take is filled too")
        missing = g.style_health()["missing"]
        self.assertEqual(missing, [k for k in keys if k not in live or k == "gap_px"])
        self.assertNotIn(keys[0], missing)
        over = g.style_tokens({"theme": {"portal_style": {"gap_px": 20, keys[-1]: table[keys[-1]]}}})
        self.assertEqual(over["gap_px"], 20, "a host overlay value still wins")
        self.assertIn("--mh-gap:20px;", g.glass_css({"theme": {"portal_style": {"gap_px": 20}}}))

    def test_a_whole_table_is_quiet_and_the_boot_data_says_so_only_when_stale(self):
        merged = _vendor()
        g = self._with_vendor(_vendor())
        self.assertIsNone(g.style_health())
        boot = portal_home.boot_payload(portal_home.home_config(merged), "mios", "mios-1", merged)
        self.assertNotIn("style_stale", boot)
        g = self._with_vendor({"theme": {}})
        boot = portal_home.boot_payload(portal_home.home_config(merged), "mios", "mios-1", merged)
        self.assertEqual(boot["style_stale"]["missing"], list(merged["theme"]["portal_style"]))
        self.assertEqual(boot["style"], merged["theme"]["portal_style"], "the merged layers still give every token")


class TestPortalMeshStats(unittest.TestCase):
    """GET /portal/home/stats: this machine's quick stats for every Portal of the mesh (CORS with credentials)."""
    SUFFIX = "tail1234.ts.net"

    def setUp(self):
        import mios_portal
        self._login = mios_portal.PORTAL_REQUIRE_LOGIN
        mios_portal.PORTAL_REQUIRE_LOGIN = True
        portal_home._CACHE.clear()
        probes = {"host": {"host": "mios-1", "cpu": 16, "mem_used_pct": 41, "mem_total_gb": 62.7, "cpu_ticks": [5, 10], "uptime_s": 99},
                  "tailnet": {"suffix": self.SUFFIX + ".", "self": None, "peers": []},
                  "volumes": [{"mount": "/", "used_pct": 93}, {"mount": "/srv", "used_pct": 10}],
                  "containers": [{"name": "secret-name", "state": "running"}, {"name": "b", "state": "exited"}],
                  "failed_units": ["mios-searxng.service"],
                  "sessions": {"systems": [{"selector": "a", "ready": True}, {"selector": "b", "ready": False}]}}
        portal_home._CACHE["facts"] = (__import__("time").time(), {"public_host": "portal.example.org"}, probes)

    def tearDown(self):
        import mios_portal
        mios_portal.PORTAL_REQUIRE_LOGIN = self._login
        portal_home._CACHE.clear()

    def _req(self, origin="", signed_in=False, host="mios-1.tail1234.ts.net"):
        req = _Req("/portal/home/stats", {"origin": origin, "host": host} if origin else {"host": host})
        req.scope = {"mios_signed_in": True, "mios_portal_username": "kabu"} if signed_in else {}
        return req

    def test_positive_mesh_origins_of_this_tailnet_and_the_public_host(self):
        for origin in ("https://b550.tail1234.ts.net", "https://b550.tail1234.ts.net:8443", "https://portal.tail1234.ts.net",
                       "https://portal.example.org"):
            self.assertTrue(portal_home.origin_allowed(origin, "mios-1.tail1234.ts.net"), origin)
        portal_home._CACHE.clear()
        self.assertTrue(portal_home.origin_allowed("https://b550.tail9.ts.net", "mios-1.tail9.ts.net:443"),
                        "without a cached tailnet the name this request was served under gives the suffix")

    def test_negative_other_origins_are_refused(self):
        for origin in ("http://b550.tail1234.ts.net", "https://evil.example", "https://tail1234.ts.net", "https://xtail1234.ts.net",
                       "https://b550.tail1234.ts.net.evil.example", "https://u:p@b550.tail1234.ts.net", "https://b550.tail1234.ts.net/x",
                       "https://b550.tail1234.ts.net:99999", "null", "", "https://b550.other.ts.net", "https://sub.portal.example.org"):
            self.assertFalse(portal_home.origin_allowed(origin, "mios-1.tail1234.ts.net"), origin)
        portal_home._CACHE.clear()
        self.assertFalse(portal_home.origin_allowed("https://b550.tail1234.ts.net", "mios-1.tail9.ts.net"))
        self.assertFalse(portal_home.origin_allowed("https://a.b.ts.net", "localhost"), "no suffix is known: nothing but the public host")
        # A served name with too few labels never widens the suffix to ts.net (every tailnet's pages) or to a TLD.
        self.assertFalse(portal_home.origin_allowed("https://evil.other.ts.net", "mios-1.ts.net"))
        self.assertFalse(portal_home.origin_allowed("https://evil.ts.net", "mios-1.ts.net"))
        self.assertFalse(portal_home.origin_allowed("https://evil.attacker.example.com", "mios-1.attacker.example.com"),
                         "only a *.ts.net served name gives a suffix: a forged Host header of another site does not")
        # A one-label suffix (a broken `tailscale status`) admits nothing under it.
        portal_home._CACHE["facts"] = (__import__("time").time(), {"public_host": ""}, {"tailnet": {"suffix": "net."}})
        self.assertFalse(portal_home.origin_allowed("https://evil.net", "localhost"))
        self.assertTrue(portal_home.origin_allowed("https://b550.tail1234.ts.net", "b550.tail1234.ts.net"), "the served name still counts")

    def test_positive_allowed_origin_reads_the_counts_with_credentials(self):
        r = _run(portal_home.portal_home_stats(self._req("https://b550.tail1234.ts.net", signed_in=True)))
        self.assertEqual(r.status_code, 200)
        self.assertEqual((r.headers["access-control-allow-origin"], r.headers["access-control-allow-credentials"]),
                         ("https://b550.tail1234.ts.net", "true"))
        self.assertIn("Origin", r.headers["vary"])
        body = json.loads(r.body)
        self.assertEqual(body["object"], portal_home.STATS_OBJECT)
        self.assertEqual([body[k] for k in ("cpu", "mem_used_pct", "disk_pct", "failed", "containers", "desktops")], [16, 41, 93, 1, [1, 2], 1])
        self.assertNotIn("secret-name", r.body.decode(), "counts only: no container, service or account name")
        self.assertNotIn("mios-searxng", r.body.decode())

    def test_negative_foreign_origin_gets_no_cors_and_anonymous_gets_401(self):
        r = _run(portal_home.portal_home_stats(self._req("https://evil.example", signed_in=True)))
        self.assertNotIn("access-control-allow-origin", r.headers)
        self.assertNotIn("access-control-allow-credentials", r.headers)
        anon = _run(portal_home.portal_home_stats(self._req("https://b550.tail1234.ts.net")))
        self.assertEqual(anon.status_code, 401)
        self.assertTrue(json.loads(anon.body)["signin"])
        self.assertEqual(anon.headers["access-control-allow-origin"], "https://b550.tail1234.ts.net", "the other page can say: sign in there")
        self.assertEqual(_run(portal_home.portal_home_stats(self._req())).status_code, 401)

    def test_preflight_both_sides(self):
        ok = _run(portal_home.portal_home_stats_preflight(self._req("https://b550.tail1234.ts.net")))
        self.assertEqual(ok.status_code, 204)
        self.assertEqual(ok.headers["access-control-allow-methods"], "GET")
        self.assertEqual(ok.headers["access-control-allow-credentials"], "true")
        bad = _run(portal_home.portal_home_stats_preflight(self._req("https://evil.example")))
        self.assertEqual(bad.status_code, 403)
        self.assertNotIn("access-control-allow-origin", bad.headers)

    def _gate(self, path, origin, method="GET", session=None):
        from mios_pipe import auth
        import mios_callers
        served, sent = [], []

        async def app(scope, _receive, send):
            served.append((scope["path"], scope.get("mios_signed_in")))
            await send({"type": "http.response.start", "status": 200, "headers": []})
            await send({"type": "http.response.body", "body": b""})

        async def send(message):
            if message["type"] == "http.response.start":
                sent.append((message["status"], dict(message.get("headers") or [])))

        async def signed_in(_conn):
            return session or {}
        gate = auth.TailnetSignIn(mios_callers.LocalCallers(app, {"/portal/session"}), local_port=8700, tailnet=["100.64.0.0/10"])
        headers = [(b"host", b"mios-1.tail1234.ts.net"), (b"accept", b"*/*"), (b"cookie", b"__Host-x=y")] + ([(b"origin", origin.encode())] if origin else [])
        scope = {"type": "http", "method": method, "path": path, "scheme": "https", "query_string": b"", "headers": headers,
                 "server": ("127.0.0.1", 8443), "client": ("100.64.0.5", 40000)}
        with mock.patch.object(auth, "_signed_in", signed_in), \
             mock.patch.object(auth.TailnetSignIn, "_proof", new=mock.AsyncMock(return_value=(None, None))):
            _run(gate._gate(scope, None, send))
        return served, sent

    def test_positive_gate_takes_the_session_of_a_mesh_page_for_the_stats_alone(self):
        owner = {"uid": 1000, "is_admin": True, "id": "s", "username": "kabu"}
        served, sent = self._gate("/portal/home/stats", "https://b550.tail1234.ts.net", session=owner)
        self.assertEqual(served, [("/portal/home/stats", True)])
        served, sent = self._gate("/portal/home/stats", "https://b550.tail1234.ts.net", method="OPTIONS")
        self.assertEqual(served, [("/portal/home/stats", None)], "the preflight carries no session and reaches the handler")
        served, sent = self._gate("/portal/home/stats", "https://b550.tail1234.ts.net")
        self.assertEqual(served, [])
        self.assertEqual(sent[0][0], 401)
        self.assertEqual(sent[0][1].get(b"access-control-allow-origin"), b"https://b550.tail1234.ts.net")

    def test_negative_gate_refuses_other_pages_and_other_paths(self):
        owner = {"uid": 1000, "is_admin": True, "id": "s", "username": "kabu"}
        for path, origin in (("/portal/home/stats", "https://evil.example"), ("/portal/home.json", "https://b550.tail1234.ts.net"),
                             ("/portal/home/stats", "http://b550.tail1234.ts.net")):
            served, sent = self._gate(path, origin, session=owner)
            self.assertEqual(served, [], (path, origin))
            self.assertEqual(sent[0][0], 401)
            self.assertNotIn(b"access-control-allow-origin", sent[0][1])
        served, _sent = self._gate("/portal/home/stats", "https://b550.tail1234.ts.net", method="POST", session=owner)
        self.assertEqual(served, [], "a mesh page may only read")

    def test_positive_the_style_and_keyboard_modules_open_before_a_sign_in(self):
        """glass.css and osk.js hold no secret: another MiOS surface loads them before its own sign-in."""
        from mios_pipe import auth
        for path in ("/portal/osk.js", "/portal/glass.css"):
            self.assertIn(path, auth.SIGN_IN_PATHS)
            served, _sent = self._gate(path, "")
            self.assertEqual(served, [(path, None)], path)

    def test_negative_the_stats_and_the_desktop_still_need_the_sign_in(self):
        from mios_pipe import auth
        for path in ("/portal/home/stats", "/portal/desktop", "/portal/home.json", "/portal/osk.json", "/portal/osk.js/x"):
            self.assertNotIn(path, auth.SIGN_IN_PATHS)
            served, sent = self._gate(path, "")
            self.assertEqual(served, [], path)
            self.assertIn(sent[0][0], (302, 303, 401), path)

    def test_positive_preflight_age_and_history_come_from_the_ssot(self):
        vendor = _vendor()
        age, keep = vendor["portal"]["home"]["mesh_limits"]
        self.assertEqual(portal_home.mesh_limits(vendor), (age, keep))
        with mock.patch.object(portal_home, "_merged", _vendor):
            ok = _run(portal_home.portal_home_stats_preflight(self._req("https://b550.tail1234.ts.net")))
        self.assertEqual(ok.headers["access-control-max-age"], str(age))
        changed = _vendor()
        changed["portal"]["home"]["mesh_limits"] = [30, 9]
        with mock.patch.object(portal_home, "_merged", lambda: changed):
            ok = _run(portal_home.portal_home_stats_preflight(self._req("https://b550.tail1234.ts.net")))
        self.assertEqual(ok.headers["access-control-max-age"], "30")
        home = portal_home.home_config(changed)
        self.assertEqual(home["history_samples"], 9)
        self.assertEqual(portal_home.ssot_facts(changed, home)["home"]["history_samples"], 9, "the page keeps what the SSOT says")

    def test_negative_a_bad_limit_falls_back_to_the_vendor(self):
        vendor = _vendor()["portal"]["home"]["mesh_limits"]
        for bad in ([600], [600, 1], [-1, 120], [600, "120"], [90000, 120], "600,120", [600.5, 120], [True, 120]):
            merged = _vendor()
            merged["portal"]["home"]["mesh_limits"] = bad
            self.assertEqual(list(portal_home.mesh_limits(merged)), vendor, bad)
        with mock.patch.object(portal_home, "_VENDOR_HOME", [{}]):
            self.assertEqual(portal_home.mesh_limits({}), (0, 2), "no value anywhere: no cached preflight, the shortest line")
        src = Path(portal_home.__file__).read_text()
        self.assertNotIn('"Access-Control-Max-Age": "600"', src, "no literal age")

    def test_portal_home_projects_the_overview_switches(self):
        home = portal_home.home_config(_vendor())
        self.assertEqual((home["mesh_stats"], home["live_desktops"]), (True, True))
        ssot = portal_home.ssot_facts(_vendor(), home)
        self.assertEqual({k: ssot["home"][k] for k in ("mesh_stats", "live_desktops", "probe_timeout_s")},
                         {"mesh_stats": True, "live_desktops": True, "probe_timeout_s": home["probe_timeout_s"]})
        merged = _vendor()
        merged["portal"]["home"]["mesh_stats"] = "yes"
        self.assertFalse(portal_home.home_config(merged)["mesh_stats"], "only a TOML true switches it on")
        style = portal_home.portal_glass.style_tokens(_vendor())
        self.assertEqual((style["warn_at_pct"], style["bad_at_pct"]), (90, 95))


if __name__ == "__main__":
    unittest.main()
