#!/usr/bin/env python3
# AI-hint: MiOS AI has one entry point ([ports].agent_pipe) and one address: fails when another port, container or tailnet name answers for it, or when a launcher, the Portal, the configurator, a client's settings or a doc shows a second address.
# AI-related: usr/share/mios/mios.toml, usr/share/mios/configurator/mios.html, usr/share/mios/ai/v1, build-mios.ps1, usr/share/mios/windows/mios-tailscale-serve.ps1, usr/lib/mios/agent-pipe/mios_pipe/auth.py
"""MiOS AI has one entry point. The inference lanes, by type, are behind it."""

import copy
import os
import re
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DATA = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))
PIPE_SOCKET = "mios-agent-pipe.socket"
# What starts a program or opens a port. A client names no port here: it reads MIOS_AI_ENDPOINT.
STARTS = re.compile(r"Exec|PublishPort|PodmanArgs|Listen")
WINDOWS = ("build-mios.ps1", "usr/share/mios/windows/mios-tailscale-serve.ps1")
# Where programs and people are told which address MiOS AI has.
CLIENTS = (".env.mios", "etc/profile.d/50-mios.sh", "automation/build-mios.sh", "etc/skel/.config/aichat/config.yaml",
           "etc/mios/kb.conf.toml", "etc/mios/ai/config.json", "usr/share/mios/api/chat.example.json",
           "usr/share/mios/api/chat.local.example.json", "usr/share/mios/quickshell/PortalData.qml",
           "installation/mios-install.ps1", "installation/mios-install.sh")
# The docs that tell a program's owner where MiOS AI is. They may name other AI servers, never another port of MiOS.
DOCS = ("usr/share/doc/mios/reference/api.md", "usr/share/doc/mios/guides/install.md",
        "usr/share/mios/cookbooks/local-rag-day0.md")


def ports_in(text, data):
    """The [ports] keys a text names, by MIOS_PORTS_<KEY> or by number."""
    known = {k: v for k, v in data["ports"].items() if isinstance(v, int) and k != "stack_id"}
    named = {m.lower() for m in re.findall(r"MIOS_PORTS?_([A-Z0-9_]+)", text)}
    numbers = {int(n) for n in re.findall(r"(?<![\d.])\d{4,5}(?![\d.])", text)}
    return {k for k in known if k in named or known[k] in numbers}


def walk(node, path=()):
    for key, value in node.items():
        if isinstance(value, dict):
            yield from walk(value, (*path, key))
        else:
            yield (*path, key), value if isinstance(value, list) else [value]


def pipe_ports(data):
    """The ports agent-pipe itself listens on: its own, and the one `tailscale serve` forwards to."""
    return ports_in(" ".join(data["units"][PIPE_SOCKET]["Socket"]["ListenStream"]), data)


def ai_apis(data):
    """Every [ports] key mios.toml addresses as an OpenAI-style API."""
    return {m.lower() for _path, values in walk(data) for v in values if isinstance(v, str)
            for m in re.findall(r"https?://[^/\s]+:\$\{MIOS_PORTS_([A-Z0-9_]+)(?::-\d+)?\}/v1", v)}


def second_doors(data):
    """Whatever else answers for agent-pipe."""
    pipe, out = pipe_ports(data), []
    for path, values in walk({k: data[k] for k in ("units", "containers", "pods") if isinstance(data.get(k), dict)}):
        if STARTS.match(path[-1]) and not path[1].startswith("mios-agent-pipe."):
            if pipe & ports_in(" ".join(map(str, values)), data):
                out.append(f"{'.'.join(path)} leads to agent-pipe")
    for address in data["units"][PIPE_SOCKET]["Socket"]["ListenStream"]:
        if not address.startswith(("/", "${MIOS_NETWORK_LOOPBACK")):
            out.append(f"agent-pipe listens beyond this machine: {address}")
    if pipe - {"agent_pipe"} & set(data["firewall"]["open_ports"]):
        out.append("the firewall opens agent-pipe's internal listener")
    lanes = set(data["ports"]["categories"]["inference"]["members"])
    firewall = data["firewall"]
    for port in sorted((ai_apis(data) - lanes - {"agent_pipe"}) & {*firewall["open_ports"], *firewall["windows"]["expose"]}):
        out.append(f"the firewall opens {port}, which is behind MiOS AI")
    routes = data["tailscale"]["serve"]["routes"]
    for name, route in routes.items():
        if route["upstream"] in ai_apis(data) - lanes:
            out.append(f"tailnet route {name} publishes {route['upstream']}, which is behind MiOS AI")
    to_pipe = [n for n, r in routes.items() if r["upstream"] in pipe]
    if len(to_pipe) != 1 or not routes[to_pipe[0]].get("require_auth"):
        out.append(f"agent-pipe is published once, with a login, not by {to_pipe}")
    if data["tailscale"]["services"]["ai"]["routes"][0] not in to_pipe:
        out.append("the tailnet name ai is not MiOS AI")
    return out


def second_addresses(data, root=ROOT, read=lambda p: p.read_text(encoding="utf-8-sig")):
    """Every place that shows people another address for MiOS AI."""
    out, pipe, apis = [], pipe_ports(data), ai_apis(data)
    hidden = (apis | pipe) - {"agent_pipe"}
    for name, launcher in data["desktop"]["launchers"].items():
        if launcher.get("port_key") in hidden:
            out.append(f"launcher {name}")
    menu = data["desktop"]["start_menu"]
    out += [f"Start menu {n}" for n in menu["publish"] if menu.get(f"{n}_port_key", n) in hidden]
    for script in WINDOWS:
        links = re.findall(r"Key='(\w+)';\s+Name=|Get-PortFromSsot 'MIOS_PORTS_\w+' '(\w+)'", read(root / script))
        # The Portal's own listener is served there, and shown as the Portal.
        out += [f"{script}: {a or b}" for a, b in links if (a or b) in hidden - {"portal_tailnet"}]
    home = data["portal"]["home"]
    apps = {n: r["upstream"] for n, r in data["tailscale"]["serve"]["routes"].items()}
    out += [f"Portal app {n}" for n, port in apps.items()
            if port in apis | pipe and not {n, port} & set(home["hide_apps"])]
    lanes = set(data["ports"]["categories"]["inference"]["members"])
    out += [f"Portal AI model {k}" for k in home["lanes"] if k not in lanes | {"agent_pipe"}]
    here = f"localhost:{data['ports']['agent_pipe']}"
    # What the Settings page puts in front of a person. Deeper down it lists every value of the settings file.
    values = {".".join(path): v[0] for path, v in walk(data) if len(v) == 1}
    settings = data["settings_page"]
    first = [k for c in settings["cards"] for k in c["keys"] if values.get(k) == data["ai"]["endpoint"]]
    if set(first) - {"ai.endpoint"}:
        out.append(f"settings cards for the address: {first}")
    manifests = [p for p in sorted((root / "usr/share/mios/ai/v1").glob("*.json")) if p.name != "metadata.json"]
    for path in [*manifests, *(root / c for c in CLIENTS)]:
        text = read(path)
        if path.name == "PortalData.qml":
            # A copied default also drifts when an operator moves the listener.
            if re.search(r"""(?:127\.0\.0\.1:|localhost:)\d+|["']\d{1,5}["']|\|\|\s*\d+\b""", text):
                out.append(f"{path.relative_to(root)}: literal Portal port")
        wrong = {a for a in re.findall(r"(?:localhost|127\.0\.0\.1):(\d{4,5})/v1", text) if f"localhost:{a}" != here}
        wrong |= {k for k in re.findall(r"MIOS_PORTS_([A-Z0-9_]+)(?::-\d+)?\}/v1", text) if k != "AGENT_PIPE"}
        out += [f"{path.relative_to(root)}: {w}" for w in sorted(wrong)]
    for doc in DOCS:
        keys = re.findall(r":(?:<\[ports\]\.|\$\{MIOS_PORTS_)(\w+)[^\s/]*/v1", read(root / doc))
        out += [f"{doc}: {k}" for k in keys if k.lower() != "agent_pipe"]
    return out


class OneEntryPoint(unittest.TestCase):
    def test_nothing_else_answers_for_mios_ai(self):
        self.assertEqual(second_doors(DATA), [])

    def test_people_see_one_address(self):
        self.assertEqual(second_addresses(DATA), [])

    def test_portal_rejects_a_copied_port_even_when_it_matches_the_vendor(self):
        def plant(path):
            text = path.read_text(encoding="utf-8-sig")
            if path.name == "PortalData.qml":
                text += f'\nproperty string fallback: "{DATA["ports"]["agent_pipe"]}"'
            return text

        self.assertIn("usr/share/mios/quickshell/PortalData.qml: literal Portal port",
                      second_addresses(DATA, read=plant))

    def test_the_entry_point_is_agent_pipe_with_the_lanes_behind_it(self):
        self.assertEqual(DATA["ai"]["endpoint"], "http://localhost:${MIOS_PORTS_AGENT_PIPE}/v1")
        for lane in ("llm_light", "cpu_node", "llm_heavy"):
            self.assertIn(lane, DATA["ports"]["categories"]["inference"]["members"])
            self.assertIn(lane, ai_apis(DATA))

    def test_a_second_door_is_found(self):
        def plant(change):
            data = copy.deepcopy(DATA)
            change(data)
            return second_doors(data)
        socat = "/usr/bin/socat TCP-LISTEN:8999,fork TCP:127.0.0.1:${MIOS_PORTS_AGENT_PIPE:-8700}"
        proxy = "/usr/lib/systemd/systemd-socket-proxyd 127.0.0.1:8730"
        route = {"upstream": "hermes", "require_auth": True}
        for name, change in {
            "a forwarder": lambda d: d["units"].update({"x.service": {"Service": {"ExecStart": socat}}}),
            "a proxy to the sign-in listener": lambda d: d["units"].update({"x.service": {"Service": {"ExecStart": proxy}}}),
            "a container port": lambda d: d["containers"].update({"x": {"Container": {"PublishPort": ["8999:8700"]}}}),
            "a wider listener": lambda d: d["units"][PIPE_SOCKET]["Socket"]["ListenStream"].append("0.0.0.0:8700"),
            "an opened internal listener": lambda d: d["firewall"]["open_ports"].append("portal_tailnet"),
            "an agent opened to other machines": lambda d: d["firewall"]["windows"]["expose"].append("hermes"),
            "an agent on the tailnet": lambda d: d["tailscale"]["serve"]["routes"].update(x=route),
            "a lane as the shared name": lambda d: d["tailscale"]["services"]["ai"]["routes"].reverse(),
        }.items():
            with self.subTest(name):
                self.assertEqual(len(plant(change)), 1)

    def test_a_second_address_is_found(self):
        def plant(change=lambda d: None, file="", text=""):
            data = copy.deepcopy(DATA)
            change(data)
            return second_addresses(data, read=lambda p: p.read_text(encoding="utf-8-sig") + (
                text if file and str(p).endswith(file) else ""))
        lane = {"port_key": "llm_light"}
        for name, args in {
            "a launcher": {"change": lambda d: d["desktop"]["launchers"].update(x=lane)},
            "a Start menu entry": {"change": lambda d: d["desktop"]["start_menu"]["publish"].append("hermes")},
            "a Portal tile": {"change": lambda d: d["portal"]["home"]["hide_apps"].remove("llm_heavy")},
            "a Windows shortcut": {"file": WINDOWS[0], "text": "@{ Key='llm_light';  Name='x' }"},
            "a Windows tailnet address": {"file": WINDOWS[1], "text": "Get-PortFromSsot 'MIOS_PORTS_HERMES' 'hermes' 1"},
            "a settings card": {"change": lambda d: d["settings_page"]["cards"][0]["keys"].append("agent_pipe.endpoint")},
            "an AI manifest": {"file": "v1/surface.json", "text": "http://localhost:8640/v1"},
            "a client's settings": {"file": "aichat/config.yaml", "text": "http://localhost:8730/v1"},
            "a doc": {"file": "reference/api.md", "text": "http://localhost:<[ports].hermes>/v1"},
        }.items():
            with self.subTest(name):
                self.assertEqual(len(plant(**args)), 1)


if __name__ == "__main__":
    os.chdir(ROOT)
    unittest.main(verbosity=1)
