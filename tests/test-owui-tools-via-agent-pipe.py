#!/usr/bin/env python3
# AI-hint: Hermetic proof that Open WebUI's MiOS tools reach the desktop only through agent-pipe /v1/dispatch for the signed-in person: no launcher socket, no mount, every call a catalogue verb, the app's name passed as the model gave it.
# AI-related: usr/share/mios/owui/tools/mios_verbs.py, usr/share/mios/openwebui/tools/mios_computer_use.py, usr/share/containers/systemd/mios-open-webui.container, usr/share/mios/mios.toml [containers.mios-open-webui] [verbs.open_app], usr/libexec/mios/mios-owui-install-tools, usr/lib/mios/agent-pipe/mios_dispatch.py
"""WHEN Open WebUI's model calls a MiOS tool THE SYSTEM SHALL send it to agent-pipe /v1/dispatch on the host,
named for Open WebUI's signed-in person, and never open a unix socket in the container.

Runs unprivileged against a private fake agent-pipe on loopback; nothing live is reached."""
from __future__ import annotations

import asyncio
import importlib.machinery
import importlib.util
import inspect
import json
import os
import socket
import threading
import tomllib
import typing
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
TOOLS = {"mios_verbs": "usr/share/mios/owui/tools/mios_verbs.py",
         "mios_computer_use": "usr/share/mios/openwebui/tools/mios_computer_use.py"}
PERSON = {"id": "owui-user-7", "name": "Ada Example", "email": "ada@example.test", "role": "user"}
CHAT = {"chat_id": "5b0c1f9e-chat"}


def load(rel, name):
    loader = importlib.machinery.SourceFileLoader(name, str(ROOT / rel))
    module = importlib.util.module_from_spec(importlib.util.spec_from_loader(name, loader))
    loader.exec_module(module)
    return module


def ssot():
    return tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))


class FakeAgentPipe:
    """Answers every POST like agent-pipe /v1/dispatch and records it."""

    def __init__(self, reply=None):
        self.requests, fake = [], self
        reply = reply or (lambda body: {"success": True, "tool": body.get("tool"), "output": "{}", "stderr": ""})

        class Handler(BaseHTTPRequestHandler):
            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers.get("Content-Length", "0"))) or b"{}")
                fake.requests.append({"path": self.path, "headers": {k.lower(): v for k, v in self.headers.items()},
                                      "body": body})
                raw = json.dumps(reply(body)).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)

            def log_message(self, *_):
                pass

        self.server = HTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def close(self):
        self.server.shutdown()
        self.server.server_close()


def sample(name, annotation):
    """A plain value for a tool parameter: what the model could send."""
    if name in ("url",):
        return "https://example.test/page"
    if name in ("path", "in_path", "out_path"):
        return "/tmp/mios-tool-test.docx"
    args = typing.get_args(annotation)
    literal = next((a for a in args if typing.get_origin(a) is typing.Literal), None)
    if typing.get_origin(annotation) is typing.Literal or literal is not None:
        return typing.get_args(literal or annotation)[-1]
    text = str(annotation)
    if "int" in text:
        return 1
    if "dict" in text:
        return {}
    if "list" in text:
        return ["arg"]
    return "sample"


class NoUnixSockets:
    """Refuses every connect to a unix socket path, so any use of a launcher socket fails the test.
    (asyncio's own socketpair connects nothing, so it is unaffected.)"""

    def __init__(self):
        self.unix = []

    def __enter__(self):
        fence, real = self, socket.socket.connect

        def connect(sock, address):
            if isinstance(address, (str, bytes)):
                fence.unix.append(address)
                raise PermissionError(f"the Open WebUI container connected to the unix socket {address!r}")
            return real(sock, address)
        self.patch = mock.patch.object(socket.socket, "connect", connect)
        self.patch.start()
        return self

    def __exit__(self, *exc):
        self.patch.stop()


class TheContainerNeedsNoSocket(unittest.TestCase):
    def test_every_tool_method_goes_to_agent_pipe_as_a_catalogue_verb_for_the_person(self):
        verbs = ssot()["verbs"]
        absent = str(ROOT / "no-such-dir/launcher.sock")
        for label, rel in TOOLS.items():
            module = load(rel, f"{label}_via_pipe")
            tools = module.Tools()
            if hasattr(tools.valves, "WRITE_ACTIONS_ENABLED"):
                tools.valves.WRITE_ACTIONS_ENABLED = True
            methods = [n for n, f in inspect.getmembers(type(tools), inspect.iscoroutinefunction) if not n.startswith("_")]
            self.assertGreater(len(methods), 5, label)
            hints = {n: typing.get_type_hints(getattr(type(tools), n), vars(module)) for n in methods}
            pipe = FakeAgentPipe()
            try:
                with mock.patch.dict(os.environ, {"MIOS_AGENT_PIPE_URL": pipe.url, "MIOS_LAUNCHER_SOCK": absent}), \
                        NoUnixSockets() as fence:
                    for name in methods:
                        fn = getattr(tools, name)
                        params = inspect.signature(fn).parameters
                        kwargs = {p: sample(p, hints[name].get(p, str)) for p, spec in params.items()
                                  if not p.startswith("__") and spec.default is inspect.Parameter.empty}
                        before = len(pipe.requests)
                        answer = json.loads(asyncio.run(fn(**kwargs, __user__=PERSON, __metadata__=CHAT)))
                        self.assertIsInstance(answer, (dict, list), (label, name))
                        self.assertGreater(len(pipe.requests), before, f"{label}.{name} did not reach agent-pipe")
                self.assertEqual(fence.unix, [], f"{label} opened a unix socket")
            finally:
                pipe.close()
            for sent in pipe.requests:
                body, headers = sent["body"], sent["headers"]
                self.assertEqual(sent["path"], "/v1/dispatch")
                self.assertIn(body["tool"], verbs, f"{label}: {body['tool']} is no [verbs.*] entry")
                declared = set((verbs[body["tool"]].get("params") or {}))
                self.assertLessEqual(set(body["args"]), declared, f"{label}: {body['tool']} sent undeclared arguments")
                self.assertEqual(body["conversation"], "openwebui:5b0c1f9e-chat")
                self.assertEqual(headers["x-openwebui-user-id"], "owui-user-7")
                self.assertEqual(headers["x-openwebui-user-email"], "ada@example.test")
                self.assertEqual(headers["x-openwebui-chat-id"], "5b0c1f9e-chat")

    def test_the_tools_hold_no_socket_and_the_quadlet_mounts_none(self):
        for label, rel in TOOLS.items():
            source = (ROOT / rel).read_text(encoding="utf-8")
            for word in ("launcher.sock", "AF_UNIX", "MIOS_LAUNCHER_SOCK", "_broker_send"):
                self.assertNotIn(word, source, f"{label} still talks to the launcher socket")
        quadlet = (ROOT / "usr/share/containers/systemd/mios-open-webui.container").read_text(encoding="utf-8")
        self.assertNotIn("mios-launcher", quadlet)
        container = ssot()["containers"]["mios-open-webui"]["Container"]
        self.assertFalse([v for v in container["Volume"] if "mios-launcher" in v], container["Volume"])
        self.assertIn("host.containers.internal:${MIOS_PORTS_AGENT_PIPE", " ".join(container["Environment"]),
                      "the tools reach agent-pipe where Open WebUI's chat does")

    def test_nobody_signed_in_sends_nothing(self):
        module = load(TOOLS["mios_verbs"], "mios_verbs_nobody")
        pipe = FakeAgentPipe()
        try:
            with mock.patch.dict(os.environ, {"MIOS_AGENT_PIPE_URL": pipe.url}):
                answer = json.loads(asyncio.run(module.Tools().open_app("spotify", __metadata__=CHAT)))
        finally:
            pipe.close()
        self.assertEqual(pipe.requests, [])
        self.assertFalse(answer["success"])
        self.assertIn("did not say who is signed in", answer["stderr"])


class TheAppNameIsTheModels(unittest.TestCase):
    """"open spotify here" became open_app(name="spotify here"): the model needs a place for "here" and a name
    description that says the name is only the name. MiOS passes what it gets; it guesses at no words."""

    def test_open_app_offers_session_and_says_what_the_name_is(self):
        installer = load("usr/libexec/mios/mios-owui-install-tools", "owui_installer_open_app")
        specs, _ = installer.derive_specs(config=ssot(), source=(ROOT / TOOLS["mios_verbs"]).read_text(encoding="utf-8"))
        spec = next(s for s in specs if s["name"] == "open_app")
        props = spec["parameters"]["properties"]
        self.assertLessEqual({"name", "position", "monitor", "session"}, set(props))
        self.assertEqual(spec["parameters"]["required"], ["name"])
        for other in ("position", "monitor", "session"):
            self.assertIn(other, props["name"]["description"], "the name's description sends place words elsewhere")
        self.assertIn("operator's own desktop", props["session"]["description"])

    def test_the_name_goes_through_as_given_and_a_miss_says_so(self):
        module = load(TOOLS["mios_verbs"], "mios_verbs_name")
        receipt = {"target": "spotify here", "dispatched": False, "confirmed": False, "status": "not_dispatched"}
        pipe = FakeAgentPipe(lambda body: {"success": False, "exit_code": 3, "output": json.dumps(receipt),
                                           "stderr": "mios-launch: no installed app is named 'spotify here'"})
        try:
            with mock.patch.dict(os.environ, {"MIOS_AGENT_PIPE_URL": pipe.url}):
                answer = json.loads(asyncio.run(module.Tools().open_app("spotify here", __user__=PERSON)))
        finally:
            pipe.close()
        self.assertEqual(pipe.requests[0]["body"]["args"]["name"], "spotify here", "no word is cut off or added")
        self.assertFalse(answer["success"])
        self.assertIn("no installed app is named 'spotify here'", answer["stderr"])


if __name__ == "__main__":
    unittest.main()
