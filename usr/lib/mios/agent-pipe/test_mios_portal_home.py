# AI-hint: Sibling unit test for the portal_home python module: [portal.home] validation against the vendor SSOT, the browser-facing SSOT whitelist (no credential, probe list, identity file or password), this machine's volumes, interfaces, containers and accounts, the chat pane's question from the Portal page, the shell page (phone viewport, </script>-safe boot data, [colors] projection), tailnet/systemctl/session-snapshot parsing, app probe targets, catalogue roles, one host's desktop targets with a stubbed miosd and mios-rdp, and the auth gate on every new route.
# AI-related: /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_home.py, /usr/lib/mios/agent-pipe/test_mios_portal_home.py, /usr/share/mios/mios.toml [portal.home], /tests/fixtures/portal-home/desktops.json
# AI-functions: TestPortalHome

import asyncio
import json
import os
import pwd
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

    def test_open_in_ide_links_come_from_the_ssot_with_app_schemes_only(self):
        merged = _vendor()
        ide = portal_home.ssot_facts(merged, portal_home.home_config(merged))["ide_open"]
        self.assertEqual(ide["path"], "/mios.code-workspace", "[ide].open on the host: the IDE mounts the host's / at its workspace")
        self.assertTrue(ide["platforms"]["windows"] and ide["platforms"]["ios"])
        with open(os.path.join(_TREE, "tests", "fixtures", "portal-home", "facts.json"), encoding="utf-8") as f:
            self.assertEqual(json.load(f)["ssot"]["ide_open"], ide, "the Portal suite's fixture is the vendor projection")
        table = merged["portal"]["home"]["ide_open"]
        table["links"] = table["links"] + [{"id": "bad", "label": "Bad", "template": "javascript://x/{authority}"},
                                           {"id": "web", "label": "Web", "template": "https://example.invalid/{authority}"},
                                           {"id": "keyed", "label": "Keyed", "template": "app://run?key={key}&cmd={command}"}]
        table["platforms"]["linux"] = ["bad", "web", "keyed", "nope", "vscode"]
        ide = portal_home.ide_open(merged)
        for dropped in ("bad", "web", "keyed"):
            self.assertNotIn(dropped, [link["id"] for link in ide["links"]], "app schemes only, and no placeholder for a secret")
        self.assertEqual([link["id"] for link in ide["links"] if link["copy"]], ["blink"], "the phone client's link copies its command")
        self.assertEqual(ide["platforms"]["linux"], ["vscode"], "a platform names only links that are left")
        merged["ide"]["open"] = "/elsewhere/x.code-workspace"
        self.assertEqual(portal_home.ide_open(merged)["path"], "", "no path outside the host's mount")
        del merged["portal"]["home"]["ide_open"]
        self.assertEqual(portal_home.ide_open(merged), {"links": [], "path": "", "targets": [],
                                                        "platforms": {p: [] for p in ("windows", "macos", "linux", "ios", "android", "other")}})

    def test_open_in_ide_targets_the_machine_and_the_ide_container(self):
        """Both targets from the SSOT: the machine (its sshd, the workspace on the host) and the IDE container (its
        own ssh on [ports].ide_ssh, [ide].open as the container has it), the latter only while [ide.ssh].enabled."""
        merged = _vendor()
        targets = portal_home.ide_open(merged)["targets"]
        self.assertEqual(targets, [
            {"id": "host", "label": "This machine", "port": 0, "path": "/mios.code-workspace"},
            {"id": "container", "label": "IDE container", "port": merged["ports"]["ide_ssh"],
             "path": "/workspaces/MiOS/mios.code-workspace"}])
        self.assertIn("ide_ssh", merged["ports"]["categories"]["devtools"]["members"])
        route = merged["tailscale"]["serve"]["routes"]["ide_ssh"]
        self.assertEqual((route["enabled"], route["proto"], route["upstream"]), (True, "tcp", "ide_ssh"),
                         "the tailnet reaches the loopback listener through serve, the LAN does not")
        merged["ide"]["ssh"]["enabled"] = False
        self.assertEqual([t["id"] for t in portal_home.ide_open(merged)["targets"]], ["host"], "no container ssh, no container link")
        merged["ide"]["ssh"]["enabled"] = True
        merged["portal"]["home"]["ide_open"]["targets"][1]["ssh_port"] = "no_such_port"
        self.assertEqual([t["id"] for t in portal_home.ide_open(merged)["targets"]], ["host"], "a port that is no [ports] key: dropped")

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
        self.assertEqual(got["radius"], min(merged["desktop"]["hyprland"]["config"]["decoration"]["rounding"], shell["top_height_px"] // 2 + shell["inset_px"]))
        self.assertEqual(portal_home.glass_tokens({}), {})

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

    def test_this_bare_metal_node_is_a_blade_or_a_node_by_its_blade_markers_never_both(self):
        cat = {"roles": [{"id": "blade", "tailscale_tag": "tag:mios-blade", "virtualization": ["none"], "blade_markers": True},
                         {"id": "device", "virtualization": ["none"], "blade_markers": False},
                         {"id": "node", "default": True}]}
        me = {"tags": ["tag:mios-blade"], "os": "linux", "self": True}
        self.assertEqual(portal_home.catalogue_roles(cat, me, "none", True), ["blade"], "the B550: tagged, with markers")
        self.assertEqual(portal_home.catalogue_roles(cat, {**me, "tags": []}, "none", True), ["blade"])
        self.assertEqual(portal_home.catalogue_roles(cat, {**me, "tags": []}, "none", False), ["device"])
        self.assertEqual(portal_home.catalogue_roles(cat, {**me, "tags": []}, "none"), ["node"], "unknown markers match neither")
        with tempfile.TemporaryDirectory() as root:
            self.assertFalse(portal_home.blade_markers(root))
            os.makedirs(os.path.join(root, "etc", "mios", "blade.d"))
            self.assertFalse(portal_home.blade_markers(root))
            open(os.path.join(root, "etc", "mios", "blade.d", "controller"), "w").close()
            self.assertTrue(portal_home.blade_markers(root))

    def test_desktop_targets_for_a_windows_host_with_stubbed_tools(self):
        with open(os.path.join(_TREE, "tests", "fixtures", "portal-home", "desktops.json"), encoding="utf-8") as fh:
            fix = json.load(fh)
        catalogue = {"title": "Remote sessions", "roles": [{"id": "windows", "tailscale_os": ["windows"]}, {"id": "node", "default": True}],
                     "transports": fix["catalogue"]["transports"], "entries": fix["catalogue"]["entries"]}
        by = {(t["entry"], t["transport"]): t for t in fix["windows"]["targets"]}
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
                            "peers": [{"name": "x570", "dns_name": "x570.tail1234.ts.net", "os": "windows", "tags": [], "online": True,
                                       "address": "100.64.0.102"}]}}}
        merged = {"terminal": {"sessions": {"program": "/usr/bin/miosd"}}}
        out = _run(portal_home.desktop_facts(facts, "X570", merged, 3.0, run=run))
        self.assertEqual(out["object"], portal_home.DESKTOPS_OBJECT)
        self.assertEqual(sorted((t["entry"], t["transport"]) for t in out["targets"]), sorted(by))
        # A stream's launch_help reaches the page in its note, after the entry's own note.
        sun = next(t for t in out["targets"] if (t["entry"], t["transport"]) == ("windows", "sunshine"))
        self.assertEqual(sun["note"], by[("windows", "sunshine")]["note"] + " " + by[("windows", "sunshine")]["help"])
        resolve = [c for c in calls if c[1:3] == ["remote-session", "resolve"]]
        self.assertTrue(all(c[c.index("--role") + 1] == "windows" for c in resolve), "the host's roles are named to the resolver")
        self.assertEqual(out["windows"]["console_user"], "user")
        self.assertTrue(all(o.get("rdp_file") for o in out["windows"]["options"] if o["transport"] == "rdp"))
        self.assertIsNone(_run(portal_home.desktop_facts(facts, "nope", merged, 3.0, run=run)))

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
        import mios_settings
        with tempfile.TemporaryDirectory() as tmp:
            user, vendor = os.path.join(tmp, "user.toml"), os.path.join(_TREE, "usr/share/mios/mios.toml")
            with open(user, "w", encoding="utf-8") as fh:
                fh.write('[identity]\nhostname = "neu"\nfullname = "MiOS Operator"\ndefault_password = "fixture-secret"\n[brand_new]\nx = 1\n')
            env = {"MIOS_VENDOR_TOML": vendor, "MIOS_VENDOR_TOML_D": tmp + "/none", "MIOS_HOST_TOML": tmp + "/none.toml", "MIOS_HOST_TOML_D": tmp + "/none",
                   "MIOS_USER_TOML": user, "MIOS_USER_TOML_D": tmp + "/none"}
            with mock.patch.dict(os.environ, env), mock.patch.object(mios_settings, "operator_toggles_view", return_value={}):
                mios_toml.clear_cache()
                got = mios_settings.about()
                # A save of the whole configuration writes the change, and not what came from elsewhere.
                mios_toml.load_merged()["locale"]["timezone"] = "From/Elsewhere"
                with mock.patch.object(mios_settings, "fresh"):
                    text = mios_settings.in_use()[0].replace('hostname = "neu"', 'hostname = "later"')
                    mios_settings.save({"toml": text}, lambda _what: True)
                with open(user, "rb") as fh:
                    saved = tomllib.load(fh)
            mios_toml.clear_cache()
        own = {".".join(o["path"]): o["below"] for o in got["own"]}
        self.assertEqual(own, {"identity.hostname": '"mios"', "identity.default_password": '"<redacted>"', "brand_new.x": None})
        self.assertNotIn("fixture-secret", json.dumps(got))
        self.assertRegex(got["shipped"], r'(?m)^default_password\s*= "<redacted>"')
        self.assertIn("\n# ", got["shipped"], "the explanations are the file's comments")
        self.assertEqual(saved, {"identity": {"hostname": "later", "fullname": "MiOS Operator", "default_password": "fixture-secret"}, "brand_new": {"x": 1}})


class TestPortalHomePerson(unittest.TestCase):
    """Owner 04:40 and 15:40: the screen of the machine is the owner's alone; the browser stream (the owner's Guacamole
    login) too; what still waits for a changed password and how to install the Portal reach the page."""

    def _desktops(self):
        return {"object": "mios.portal.home.desktops", "host": "mios-b550", "state": "ok", "windows": None, "targets": [
            {"entry": "mios", "transport": "rdp", "app": "rdp://x"},
            {"entry": "mios", "transport": "guacamole-browser", "browser": "https://b/portal/proxy/8220/guacamole/#/client/x"},
            {"entry": "mios-live", "transport": "vnc", "app": "vnc://b:8360"},
            {"entry": "gnome", "transport": "rdp", "app": "rdp://g", "service": "rdp-gnome.t.ts.net:8340"}]}

    def test_the_owner_sees_everything_and_others_a_desktop_of_their_own(self):
        d = self._desktops()
        self.assertEqual(portal_home.for_person(d, True, ["mios-live"]), d)
        other = portal_home.for_person(d, False, ["mios-live"])
        self.assertEqual([(t["entry"], t["transport"]) for t in other["targets"]], [("mios", "rdp"), ("gnome", "rdp")])
        self.assertEqual(other["targets"][1]["service"], "rdp-gnome.t.ts.net:8340")
        self.assertEqual(len(d["targets"]), 4, "the shared cache is not changed")
        none = portal_home.for_person({**d, "targets": d["targets"][1:3]}, False, ["mios-live"])
        self.assertEqual(none["state"], "unavailable")

    def test_the_service_name_of_a_target_reaches_the_page(self):
        self.assertIn("service", portal_home._TARGET_KEYS)

    def test_what_waits_for_a_changed_password(self):
        with tempfile.TemporaryDirectory(dir=os.environ.get("TMPDIR")) as d:
            path = os.path.join(d, "s.json")
            merged = {"paths": {"run_credential_status": path}}
            self.assertEqual(portal_home.credential_status(merged), {}, "no file: nothing waits")
            with open(path, "w") as fh:
                json.dump({"pending": {"code_server": {"since": 1733400000, "why": "connected"}, "../x": {"since": 1}}}, fh)
            self.assertEqual(portal_home.credential_status(merged), {"code_server": {"since": 1733400000, "why": "connected"}})
            with open(path, "w") as fh:
                fh.write("not json")
            self.assertEqual(portal_home.credential_status(merged), {})
        self.assertTrue(_vendor()["paths"]["run_credential_status"].startswith("/run/"))

    def test_install_steps_per_platform_come_from_the_ssot(self):
        got = portal_home.app_install(_vendor())["steps"]
        self.assertTrue({"iPhone and iPad", "Android", "Windows", "macOS", "Linux"} <= {x["platform"] for x in got})
        self.assertTrue(all(x["steps"] for x in got))
        self.assertEqual(portal_home.app_install({})["steps"], [])


if __name__ == "__main__":
    unittest.main()
