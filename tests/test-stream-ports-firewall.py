#!/usr/bin/env python3
# AI-hint: Asserts the streaming port and firewall projections: [ports.categories.stream] is Sunshine's own offset table plus Valve's pinned Steam Remote Play ports, every stream port is either opened by a [streaming.hosts.*] surface or declared local-only (the Sunshine web UI never reaches the tailnet), the committed firewalld services are exactly those ports, the allowance unit runs on every host after role-apply, none of the ports joins the public firewalld or Windows exposure lists, and the Sunshine Quadlet binds the SSOT base port.
# AI-related: usr/share/mios/mios.toml, usr/lib/firewalld/services/mios-sunshine.xml, usr/lib/firewalld/services/mios-steam-remote-play.xml, usr/lib/systemd/system/mios-stream-firewall.service, usr/share/containers/systemd/users/mios-sunshine.container, tools/native/mios-gen/src/stream_hosts.rs
# AI-doc: usr/share/doc/mios/manual/tests.md
import sys
import tomllib
import unittest
import xml.etree.ElementTree as ET
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SERVICES = ROOT / "usr/lib/firewalld/services"
# Sunshine's fixed offsets from its base `port` (docs.lizardbyte.dev, network section).
SUNSHINE_OFFSETS = {
    "sunshine_https": -5, "sunshine": 0, "sunshine_web": 1, "sunshine_video": 9,
    "sunshine_control": 10, "sunshine_audio": 11, "sunshine_rtsp": 21,
}
STEAM = {"steam_stream_udp": 27031, "steam_remote_play": 27036, "steam_stream_tcp": 27037}


def ssot() -> dict:
    with open(ROOT / "usr/share/mios/mios.toml", "rb") as f:
        return tomllib.load(f)


def lookup(data: dict, dotted: str):
    for key in dotted.split("."):
        data = data[key]
    return data


def expand(ports: dict, entries: list, proto: str) -> set:
    out = set()
    for entry in entries:
        lo, _, hi = entry.partition("..")
        a, b = ports[lo], ports[hi or lo]
        out.add((proto, str(a) if a == b else "%d-%d" % (a, b)))
    return out


def keys_of(entries: list) -> set:
    return {k for e in entries for k in e.split("..")}


class StreamPorts(unittest.TestCase):
    def setUp(self):
        self.d = ssot()
        self.ports = self.d["ports"]
        self.cat = self.ports["categories"]["stream"]
        self.hosts = self.d["streaming"]["hosts"]

    def test_the_sunshine_band_is_sunshines_offset_table(self):
        base = self.ports["sunshine"]
        for key, off in SUNSHINE_OFFSETS.items():
            self.assertEqual(self.ports[key], base + off, key)
            self.assertEqual(self.cat["members"].index(key), self.ports[key] - self.cat["base"], key)
        self.assertEqual(self.cat["stride"], 1)
        # port + 13 is Sunshine's unused microphone stream: an empty slot, never opened.
        self.assertEqual(self.cat["members"][base + 13 - self.cat["base"]], "")
        named = {m for m in self.cat["members"] if m}
        self.assertEqual(named, set(SUNSHINE_OFFSETS))

    def test_steam_ports_are_valves_and_pinned(self):
        self.assertEqual(self.cat["pinned"], STEAM)
        for key, port in STEAM.items():
            self.assertEqual(self.ports[key], port, key)

    def test_every_stream_port_is_opened_or_local_only(self):
        declared = set(SUNSHINE_OFFSETS) | set(STEAM)
        covered = set()
        for spec in self.hosts.values():
            opened = keys_of(spec.get("tcp", [])) | keys_of(spec.get("udp", []))
            local = set(spec.get("local_only", []))
            self.assertFalse(opened & local, "a local-only port is opened as well")
            covered |= opened | local
        self.assertEqual(covered, declared)

    def test_the_sunshine_web_ui_never_reaches_the_tailnet(self):
        sun = self.hosts["mios-sunshine"]
        self.assertEqual(sun["local_only"], ["sunshine_web"])
        self.assertNotIn("sunshine_web", keys_of(sun["tcp"]) | keys_of(sun["udp"]))

    def test_steam_opens_only_where_steam_ships(self):
        steam = self.hosts["mios-steam-remote-play"]
        self.assertEqual(steam["when"], "packages.steam.enable")
        self.assertIsInstance(lookup(self.d, steam["when"]), bool)
        self.assertEqual(expand(self.ports, steam["tcp"], "tcp") | expand(self.ports, steam["udp"], "udp"),
                         {("tcp", "27036-27037"), ("udp", "27031-27036")})

    def test_the_tailnet_is_named_once(self):
        s = self.d["streaming"]
        self.assertEqual(lookup(self.d, s["tailnet_interface"]), "tailscale0")
        cidrs = lookup(self.d, s["tailnet_cidrs"])
        self.assertIn("100.64.0.0/10", cidrs)
        self.assertTrue(all("/" in c for c in cidrs))

    def test_no_stream_port_joins_a_public_or_windows_exposure_list(self):
        declared = set(SUNSHINE_OFFSETS) | set(STEAM)
        self.assertFalse(declared & set(self.d["firewall"]["open_ports"]))
        self.assertFalse(declared & set(self.d["firewall"]["windows"]["expose"]))


class FirewalldProjection(unittest.TestCase):
    def setUp(self):
        self.d = ssot()

    def test_each_surface_has_its_rendered_service(self):
        hosts = self.d["streaming"]["hosts"]
        rendered = {p.stem for p in SERVICES.glob("*.xml")
                    if "GENERATED by `mios-gen stream-firewall`" in p.read_text()}
        self.assertEqual(rendered, set(hosts))
        for name, spec in hosts.items():
            text = (SERVICES / f"{name}.xml").read_text()
            tree = ET.fromstring(text.encode())
            got = {(p.get("protocol"), p.get("port")) for p in tree.iter("port")}
            want = expand(self.d["ports"], spec.get("tcp", []), "tcp") | \
                expand(self.d["ports"], spec.get("udp", []), "udp")
            self.assertEqual(got, want, name)
            self.assertEqual(tree.findtext("short"), spec["short"])
            for key in keys_of(spec.get("tcp", [])) | keys_of(spec.get("udp", [])) | set(spec.get("local_only", [])):
                self.assertIn("MIOS_PORTS_%s" % key.upper(), text, key)
            for key in spec.get("local_only", []):
                self.assertNotIn('port="%d"' % self.d["ports"][key], text, key)

    def test_the_allowance_runs_on_every_host_after_role_apply(self):
        decl = self.d["units"]["mios-stream-firewall.service"]
        self.assertEqual(decl["Service"]["ExecStart"], "/usr/bin/mios-gen stream-firewall --root / --apply")
        self.assertEqual(decl["Service"]["Type"], "oneshot")
        self.assertIn("mios-role.service", decl["Unit"]["After"].split())
        self.assertIn("firewalld.service", decl["Unit"]["After"].split())
        # Never capability-gated: a host that lost the capability must close what is open.
        self.assertNotIn("mios-stream-firewall", self.d["blade"]["requires"])
        unit = (ROOT / "usr/lib/systemd/system/mios-stream-firewall.service").read_text()
        self.assertIn("\nExecStart=/usr/bin/mios-gen stream-firewall --root / --apply\n", unit)
        preset = (ROOT / "usr/lib/systemd/system-preset/90-mios.preset").read_text()
        self.assertIn("\nenable mios-stream-firewall.service\n", preset)

    def test_the_render_is_a_sync_step(self):
        steps = self.d["generation"]["sync"]["steps"]
        calls = [c.get("args", []) for s in steps for c in s.get("calls", [])]
        self.assertIn(["stream-firewall", "--root", "{root}"], calls)


class SunshineQuadlet(unittest.TestCase):
    def test_sunshine_binds_the_ssot_ports(self):
        d = ssot()
        c = d["containers"]["mios-sunshine"]["Container"]
        self.assertIn("port=${MIOS_PORTS_SUNSHINE}", c["Exec"].split())
        self.assertIn("https://localhost:${MIOS_PORTS_SUNSHINE_WEB}/", c["HealthCmd"])
        for literal in ("47989", "47990"):
            self.assertNotIn(literal, c["Exec"] + c["HealthCmd"])
        # The tracked Quadlet keeps both [ports] references ([generator].placeholders); stage 34
        # (automation/34-render-quadlets.sh) bakes them into the image.
        self.assertTrue({"MIOS_PORTS_SUNSHINE", "MIOS_PORTS_SUNSHINE_WEB"} <= set(d["generator"]["placeholders"]))
        quadlet = (ROOT / "usr/share/containers/systemd/users/mios-sunshine.container").read_text()
        self.assertIn("\nExec=capture=portal port=${MIOS_PORTS_SUNSHINE}\n", quadlet)
        self.assertIn("https://localhost:${MIOS_PORTS_SUNSHINE_WEB}/api/configLocale", quadlet)
        for literal in ("%d" % d["ports"]["sunshine"], "%d" % d["ports"]["sunshine_web"]):
            self.assertNotIn(literal, quadlet)


if __name__ == "__main__":
    sys.exit(0 if unittest.main(exit=False, verbosity=2).result.wasSuccessful() else 1)
