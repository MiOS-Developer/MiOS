#!/usr/bin/env python3
# AI-hint: Two-sided verification test suite for MiOS Multimodal Wayland Computer-Use Agent (CUA) Loop.
# AI-doc: usr/share/doc/mios/manual/ch15-computer-use-and-desktop-control.md
# AI-related: usr/libexec/mios/mios-computer-use, usr/libexec/mios/ui/libei_input.py, tools/lib/miosd.sh
"""Two-sided test suite for Milestone 3 (Multimodal Wayland Computer-Use Agent CUA Loop).

Validates:
1. High-speed Wayland screencopy directed to RAM tmpfs (/run/user/1000/mios-vision/) with < 2ms capture and sub-50ms perception SLA.
2. 0-1000 coordinate normalizer math mapping logical normalized coordinates to physical display pixels across multi-monitor canvases (hyprctl monitors -j).
3. Native Wayland virtual pointer and keyboard event injection (wlr-virtual-* protocols) without root privileges.
4. Local vision-language grounding on heavy inference lane (:8520 vLLM) with GPU Arbiter sleep-mode fallback (:8760 -> :8500).
5. OpenAI-compatible tool verbs (screen_observe, mouse_action, keyboard_action) exposed through mios-mcp-server.
6. Two-sided controls: positive controls prove genuine execution, planted negative controls prove strict error rejection.
"""
from __future__ import annotations

import importlib.util
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import unittest
import urllib.error
import urllib.request
from pathlib import Path
from unittest.mock import Mock, patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "usr" / "libexec" / "mios"))
sys.path.insert(0, str(ROOT / "usr" / "libexec" / "mios" / "ui"))


def load_module(rel_path: str, mod_name: str):
    file_path = ROOT / rel_path
    import importlib.machinery
    loader = importlib.machinery.SourceFileLoader(mod_name, str(file_path))
    spec = importlib.util.spec_from_loader(mod_name, loader)
    if spec is None or spec.loader is None:
        raise ImportError(f"Could not load module {mod_name} from {file_path}")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


LIBEI = load_module("usr/libexec/mios/ui/libei_input.py", "libei_input_cua")
CU = load_module("usr/libexec/mios/mios-computer-use", "mios_computer_use_cua")


class DesktopServer:
    """mios-computer-use-server on a free loopback port. Stub mios-computer-use and mios-launch programs note their
    arguments and answer what the test wrote: say(name, value), for "window-list" one answer before the launch and one after."""

    STUB = r"""#!/bin/sh
printf '%s\0' "$@" >> "$DESK/calls"; printf '\n' >> "$DESK/calls"
case $1 in
  screenshot) printf fixture > "$2" ;;
  window-list) if [ -e "$DESK/launches" ]; then cat "$DESK/after"; else cat "$DESK/before"; fi ;;
  *) cat "$DESK/other" ;;
esac
"""
    LAUNCH = r"""#!/bin/sh
printf '%s\0' "$MIOS_EXECUTION_SESSION" "$@" >> "$DESK/launches"; printf '\n' >> "$DESK/launches"
cat "$DESK/receipt"; exit "$(cat "$DESK/exit")"
"""

    def __init__(self, test, *command):
        folder = tempfile.TemporaryDirectory(prefix="mios-desk-")
        test.addCleanup(folder.cleanup)
        self.dir = Path(folder.name)
        for name, body in (("mios-computer-use", self.STUB), ("mios-launch", self.LAUNCH)):
            (self.dir / name).write_text(body)
            (self.dir / name).chmod(0o755)
        self.say("other", {"provenance_taint": False})
        with socket.create_server(("127.0.0.1", 0)) as free:
            self.port = free.getsockname()[1]
        env = {name: value for name, value in os.environ.items() if not name.startswith("MIOS_CU_")}
        env.update(DESK=str(self.dir), PATH=f"{self.dir}:{env['PATH']}", MIOS_CU_SERVER_PORT=str(self.port),
                   MIOS_VENDOR_TOML=str(ROOT / "usr/share/mios/mios.toml"))
        for tier in ("HOST_TOML", "USER_TOML", "VENDOR_TOML_D", "HOST_TOML_D", "USER_TOML_D"):
            env[f"MIOS_{tier}"] = str(self.dir / "none")
        log = open(self.dir / "server.log", "w+")
        test.addCleanup(log.close)
        self.process = subprocess.Popen(command or [str(ROOT / "tools/lib/miosd.sh"), "mios-computer-use-server"],
                                        env=env, stdout=log, stderr=log, cwd=self.dir)
        test.addCleanup(self.process.wait)
        test.addCleanup(self.process.kill)
        for _ in range(600):
            if self.process.poll() is not None:
                break
            try:
                if self.ask("/health")[1]["prog"] == "mios-computer-use-server":
                    return
            except OSError:
                time.sleep(0.05)
        said = (self.dir / "server.log").read_text().strip()
        if self.process.poll() == 127:
            test.skipTest(said)
        test.fail(f"the desktop server did not start: {said}")

    def say(self, name, value):
        (self.dir / name).write_text(json.dumps(value))

    def rows(self, name):
        """The noted calls of a stub, one argument list each."""
        path = self.dir / name
        return [row.split("\0") for row in path.read_text().split("\0\n")[:-1]] if path.exists() else []

    def ask(self, path, body=None):
        """The HTTP status and the JSON answer."""
        request = urllib.request.Request(f"http://127.0.0.1:{self.port}{path}",
                                         None if body is None else json.dumps(body).encode())
        try:
            with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(request, timeout=30) as reply:
                return reply.status, json.load(reply)
        except urllib.error.HTTPError as error:
            with error:
                return error.code, json.load(error)

    def tool(self, name, **arguments):
        """What an MCP tool call says."""
        status, reply = self.ask("/mcp", {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                                          "params": {"name": name, "arguments": arguments}})
        assert status == 200, reply
        return json.loads(reply["result"]["content"][0]["text"])


class TestHyprUinputReadback(unittest.TestCase):
    outputs = [{"x": 0, "y": 0, "width": 3840, "height": 2160,
                "scale": 2.5, "transform": 0}]

    def setUp(self):
        self.dev = object.__new__(CU._InputUinput)
        self.dev._ui = Mock()
        self.dev._btn = Mock()
        self.env = patch.dict(os.environ, {"HYPRLAND_INSTANCE_SIGNATURE": "owned",
                                          "XDG_RUNTIME_DIR": "/run/user/123"})
        self.env.start()
        self.addCleanup(self.env.stop)
        self.identity = patch.object(CU._HyprPointer, "_identity", return_value=(1, 2))
        self.identity.start()
        self.addCleanup(self.identity.stop)

    def replies(self, *responses):
        return patch.object(CU.subprocess, "run", side_effect=[
            Mock(stdout=item, returncode=0) for item in responses])

    def test_already_at_requested_coordinates_does_not_move(self):
        with self.replies(json.dumps(self.outputs), "320, 240") as run:
            self.assertEqual(self.dev.dispatch("mouse-move", ["320", "240"]), "already_positioned")
        self.assertEqual(run.call_count, 2)
        self.dev._ui.write.assert_not_called()
        self.dev._btn.assert_not_called()

    def test_scaled_ps5_moves_using_exact_logical_coordinates_without_abs(self):
        with self.replies(json.dumps(self.outputs), "30, 40", "ok", "1535, 863") as run:
            self.assertEqual(self.dev.dispatch("click", ["1535", "863"]), "position_observed")
        self.assertEqual(run.call_args_list[2].args[0], [
            "/usr/bin/hyprctl", "--instance", "owned", "eval",
            "hl.dispatch(hl.dsp.cursor.move({x = 1535, y = 863}))"])
        self.dev._ui.write.assert_not_called()
        self.dev._btn.assert_called_once_with("left")

    def test_outside_logical_bound_and_malformed_values_are_rejected(self):
        with self.replies(json.dumps(self.outputs)) as run:
            with self.assertRaisesRegex(ValueError, "outside"):
                self.dev.dispatch("click", ["1536", "400"])
            with self.assertRaisesRegex(ValueError, "Invalid pointer position"):
                self.dev.dispatch("click", ["1+1", "400"])
        self.assertEqual(run.call_count, 1)
        self.dev._btn.assert_not_called()

    def test_rotated_negative_origin_and_monitor_gaps(self):
        rotated = dict(self.outputs[0], x=-864, y=60, transform=1)
        self.assertTrue(CU._hypr_output_contains([rotated], (-864, 60)))
        self.assertTrue(CU._hypr_output_contains([rotated], (-1, 1595)))
        self.assertFalse(CU._hypr_output_contains([rotated], (-1, 1596)))
        moved = dict(self.outputs[0], x=20)
        self.assertFalse(CU._hypr_output_contains([rotated, moved], (10, 100)))

    def test_mismatch_does_not_click_or_replay_movement(self):
        with (self.replies(json.dumps(self.outputs), "30, 40", "ok", "100, 100") as run,
              patch.object(CU.time, "monotonic", side_effect=[0, 1])):
            with self.assertRaisesRegex(ValueError, "not observed"):
                self.dev.dispatch("double-click", ["320", "240"])
        self.assertEqual(sum("eval" in c.args[0] for c in run.call_args_list), 1)
        self.dev._ui.write.assert_not_called()
        self.dev._btn.assert_not_called()

    def test_unavailable_readback_does_not_move_or_click(self):
        with self.replies(json.dumps(self.outputs), "invalid") as run:
            with self.assertRaisesRegex(ValueError, "unavailable"):
                self.dev.dispatch("click", ["320", "240"])
        self.assertEqual(run.call_count, 2)
        self.dev._btn.assert_not_called()

    def test_session_switch_refuses_actions_before_any_ipc(self):
        with (patch.object(CU._HyprPointer, "_identity", side_effect=[(1, 2), (3, 4)]),
              patch.object(CU.subprocess, "run") as run):
            with self.assertRaisesRegex(ValueError, "session changed"):
                self.dev.dispatch("click", ["320", "240"])
        run.assert_not_called()
        self.dev._btn.assert_not_called()

    def test_native_move_does_not_even_create_uinput_device(self):
        with (self.replies(json.dumps(self.outputs), "30, 40", "ok", "320, 240"),
              patch.object(CU, "_input_backend", return_value="uinput"),
              patch.object(CU, "_InputUinput") as uinput,
              patch("builtins.print") as output):
            self.assertEqual(CU._do_input("mouse-move", ["320", "240"]), 0)
        uinput.assert_not_called()
        receipt = json.loads(output.call_args.args[0])
        self.assertEqual(receipt["backend"], "hyprland")
        self.assertEqual(receipt["pointer_position"], "position_observed")


class TestInvocationSessions(unittest.TestCase):
    def setUp(self):
        self.primary={"execution_target":{"id":"/private/operator/socket","platform":"linux","session_id":"operator","backend":"hyprland"},"runtime":"/private/operator","available":True,"scope":"operator"}
        self.nested={"execution_target":{"id":"/private/nested/socket","platform":"linux","session_id":"nested","backend":"hyprland"},"runtime":"/private/nested","available":True,"scope":"nested"}
        self.remote={"id":"registered-guest","platform":"windows","session_id":"guest-session","backend":"win32"}
        self.endpoint={"registration_id":"os_control.nodes.console","endpoint":"http://fixture.invalid"}
        self.inventory={"ok":True,"sessions":[self.primary,self.nested],"registered_endpoints":[self.endpoint]}
        self.stack=__import__("contextlib").ExitStack();self.addCleanup(self.stack.close)
        self.stack.enter_context(patch.object(CU,"_toml_layered",return_value={"desktop":{"launch":{"overall_timeout_ms":3000}}}))
        self.stack.enter_context(patch.object(CU,"_executor_endpoint",return_value=""))
        self.stack.enter_context(patch.dict(CU.os.environ,{"MIOS_EXECUTION_SESSION":"","HYPRLAND_INSTANCE_SIGNATURE":"operator"}))
    def test_unbound_wsl_input_does_not_cross_into_windows(self):
        for discovery in (Mock(return_value=self.inventory),
                          Mock(side_effect=RuntimeError("discovery failed"))):
            with (patch.dict(CU.os.environ, {"HYPRLAND_INSTANCE_SIGNATURE": ""}),
                  patch.object(CU, "_is_wsl", return_value=True),
                  patch.object(CU, "_invocation_inventory", discovery),
                  patch.object(CU, "_delegate_pc_control") as windows,
                  patch.object(CU, "_do_input") as linux,
                  patch.object(sys, "argv", ["mios-computer-use", "type", "fixture"])):
                with self.assertRaises(SystemExit):
                    CU.main()
                windows.assert_not_called()
                linux.assert_not_called()

    def test_explicit_local_wsl_input_never_dispatches_elsewhere(self):
        for endpoint in ("", "http://fixture.invalid"):
            with (self.subTest(endpoint=endpoint),
                  patch.dict(CU.os.environ, {"HYPRLAND_INSTANCE_SIGNATURE": ""}),
                  patch.object(CU, "_is_wsl", return_value=True),
                  patch.object(CU, "_have_wayland", return_value=False),
                  patch.object(CU, "_executor_endpoint", return_value=endpoint),
                  patch.object(CU, "_endpoint_up", return_value=True),
                  patch.object(CU, "_route_remote") as remote,
                  patch.object(CU, "_delegate_pc_control") as windows,
                  patch.object(sys, "argv", ["mios-computer-use", "type", "fixture", "--local-session"])):
                with self.assertRaises(SystemExit):
                    CU.main()
                remote.assert_not_called()
                windows.assert_not_called()

    def test_wsl_input_can_use_windows_when_no_linux_desktop_is_available(self):
        empty = dict(self.inventory, sessions=[])
        with (patch.dict(CU.os.environ, {"HYPRLAND_INSTANCE_SIGNATURE": ""}),
              patch.object(CU, "_is_wsl", return_value=True),
              patch.object(CU, "_invocation_inventory", return_value=empty),
              patch.object(CU, "_delegate_pc_control", return_value=7) as windows,
              patch.object(CU, "_do_input") as linux,
              patch.object(sys, "argv", ["mios-computer-use", "type", "fixture"])):
            self.assertEqual(CU.main(), 7)
            windows.assert_called_once_with("type", ["fixture"], False)
            linux.assert_not_called()

    def test_bound_local_wsl_input_does_not_retry_a_negative_verdict(self):
        with (patch.dict(CU.os.environ, {"MIOS_EXECUTION_SESSION": "operator"}),
              patch.object(CU, "_is_wsl", return_value=True),
              patch.object(CU, "_have_wayland", return_value=True),
              patch.object(CU, "_executor_endpoint", return_value="http://fixture.invalid"),
              patch.object(CU, "_delegate_pc_control") as windows,
              patch.object(CU, "_route_remote") as remote,
              patch.object(CU, "_do_input", return_value=9) as linux,
              patch.object(sys, "argv", ["mios-computer-use", "type", "fixture"])):
            self.assertEqual(CU.main(), 9)
            linux.assert_called_once_with("type", ["fixture"])
            remote.assert_not_called()
            windows.assert_not_called()

    def capture(self,call):
        import io,contextlib
        output=io.StringIO()
        with contextlib.redirect_stdout(output): result=call()
        self.assertEqual(result,0)
        return json.loads(output.getvalue())
    def test_native_discovery_is_refreshed_for_each_invocation(self):
        from types import SimpleNamespace
        with patch.object(CU.shutil,"which",return_value="/verified/mios-gen"),patch.object(CU.subprocess,"run",side_effect=[
                SimpleNamespace(returncode=0,stdout=json.dumps(self.inventory)),
                SimpleNamespace(returncode=0,stdout=json.dumps(dict(self.inventory,sessions=[])))]) as run:
            self.assertEqual(len(CU._invocation_inventory()["sessions"]),2)
            self.assertEqual(CU._invocation_inventory()["sessions"],[])
        self.assertEqual(run.call_count,2)
    def test_canonical_window_list_exposes_fresh_nested_inventory_and_exact_default(self):
        with patch.object(CU,"_invocation_inventory",return_value=self.inventory),patch.object(CU,"_session_windows",side_effect=lambda row:[{"id":row["scope"],"title":"Recorder"}]):
            data=self.capture(lambda:CU._invocation_window_list(True))
        self.assertEqual(data["execution_target"],self.primary["execution_target"])
        self.assertEqual(len(data["session_inventory"]["sessions"]),2)
        self.assertEqual(data["session_inventory"]["sessions"][1]["execution_target"],self.nested["execution_target"])
    def test_explicit_nested_read_does_not_substitute_the_operator(self):
        with patch.dict(CU.os.environ,{"MIOS_EXECUTION_SESSION":"nested"}),patch.object(CU,"_invocation_inventory",return_value=self.inventory),patch.object(CU,"_session_windows",return_value=[]):
            data=self.capture(lambda:CU._invocation_window_list(True))
        self.assertEqual(data["execution_target"],self.nested["execution_target"])
    def test_unknown_or_offline_requested_session_never_launches_elsewhere(self):
        with patch.dict(CU.os.environ,{"MIOS_EXECUTION_SESSION":"missing"}),patch.object(CU,"_invocation_inventory",return_value=dict(self.inventory,registered_endpoints=[])),patch.object(CU,"_registered_request") as request:
            with self.assertRaisesRegex(RuntimeError,"unavailable"):CU._requested_session_launch("Recorder",[])
        request.assert_not_called()
    def test_registered_launch_requires_ready_windows_then_same_dispatch_identity(self):
        windows={"ok":True,"execution_target":self.remote,"windows":[],"capabilities":{"launch":True,"target_precondition":True}}
        launched={"launched":True,"execution_target":self.remote}
        with patch.dict(CU.os.environ,{"MIOS_EXECUTION_SESSION":self.endpoint["registration_id"]}),patch.object(CU,"_invocation_inventory",return_value=self.inventory),patch.object(CU,"_registered_request",side_effect=[windows,launched]) as request:
            data=self.capture(lambda:CU._requested_session_launch("Recorder",[]))
        self.assertEqual(data["execution_target"],self.remote)
        self.assertEqual([call.args[1] for call in request.call_args_list],["/windows","/launch"])
    def test_changed_remote_identity_is_not_confirmed_or_retried(self):
        other=dict(self.remote,session_id="replacement")
        with patch.dict(CU.os.environ,{"MIOS_EXECUTION_SESSION":self.endpoint["registration_id"]}),patch.object(CU,"_invocation_inventory",return_value=self.inventory),patch.object(CU,"_registered_request",side_effect=[{"execution_target":self.remote,"windows":[],"capabilities":{"launch":True,"target_precondition":True}},{"launched":True,"execution_target":other}]) as request:
            with self.assertRaisesRegex(RuntimeError,"selected execution session"):CU._requested_session_launch("Recorder",[])
        self.assertEqual(request.call_count,2)
    def test_receipt_only_and_string_success_are_rejected(self):
        for response in ({"received":True,"execution_target":self.remote},{"launched":"true","execution_target":self.remote}):
            with self.subTest(response=response),patch.dict(CU.os.environ,{"MIOS_EXECUTION_SESSION":self.endpoint["registration_id"]}),patch.object(CU,"_invocation_inventory",return_value=self.inventory),patch.object(CU,"_registered_request",side_effect=[{"execution_target":self.remote,"windows":[],"capabilities":{"launch":True,"target_precondition":True}},response]):
                with self.assertRaises(RuntimeError):CU._requested_session_launch("Recorder",[])
    def test_configured_unavailable_executor_never_falls_back_to_local(self):
        with patch.object(CU,"_executor_endpoint",return_value=self.endpoint["endpoint"]),patch.object(CU,"_invocation_inventory",return_value=self.inventory),patch.object(CU,"_session_windows",return_value=[]),patch.object(CU,"_registered_request",side_effect=OSError("offline")):
            with self.assertRaisesRegex(RuntimeError,"unavailable"):CU._invocation_window_list(True)

    def test_legacy_executor_without_target_precondition_is_read_only(self):
        with patch.dict(CU.os.environ,{"MIOS_EXECUTION_SESSION":self.endpoint["registration_id"]}),patch.object(CU,"_invocation_inventory",return_value=self.inventory),patch.object(CU,"_registered_request",return_value={"execution_target":self.remote,"windows":[]}) as request:
            with self.assertRaisesRegex(RuntimeError,"session-bound"):CU._requested_session_launch("Recorder",[])
        self.assertEqual(request.call_count,1)

    def test_registered_dispatch_receipt_stays_explicitly_unconfirmed(self):
        windows={"execution_target":self.remote,"windows":[],"capabilities":{"launch":True,"target_precondition":True}}
        dispatched={"dispatched":True,"confirmed":False,"execution_target":self.remote}
        with patch.dict(CU.os.environ,{"MIOS_EXECUTION_SESSION":self.endpoint["registration_id"]}),patch.object(CU,"_invocation_inventory",return_value=self.inventory),patch.object(CU,"_registered_request",side_effect=[windows,dispatched]):
            data=self.capture(lambda:CU._requested_session_launch("Recorder",[]))
        self.assertIs(data["dispatched"],True)
        self.assertIs(data["confirmed"],False)


    def test_malformed_discovery_is_not_a_ready_session(self):
        from types import SimpleNamespace
        with patch.object(CU.shutil,"which",return_value="/verified/mios-gen"),patch.object(CU.subprocess,"run",return_value=SimpleNamespace(returncode=0,stdout='{"sessions":[]}')):
            with self.assertRaisesRegex(RuntimeError,"invalid inventory"):CU._invocation_inventory()



class TestVisualProvenance(unittest.TestCase):
    def test_untrusted_observations_and_clean_action_receipts(self):
        desk = DesktopServer(self)
        result = desk.tool("cu.screenshot")
        self.assertTrue(result["provenance_taint"])
        self.assertEqual(result["bytes"], 7)
        self.assertTrue(desk.ask("/screenshot")[1]["provenance_taint"])
        desk.say("before", {"provenance_taint": False})
        for tool in ("cu.ground", "cu.atspi_query", "cu.window_list"):
            self.assertTrue(desk.tool(tool)["provenance_taint"], tool)
        self.assertIs(desk.tool("cu.click")["provenance_taint"], False)
        message = {"parts": [{"text": json.dumps({"op": "ground"})}]}
        task = desk.ask("/a2a", {"id": 1, "method": "message/send", "params": {"message": message}})[1]["result"]
        self.assertTrue(json.loads(task["artifacts"][0]["parts"][0]["text"])["provenance_taint"])

    def test_dispatch_classifies_screen_reads(self):
        import tomllib
        cfg = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
        fw = load_module("usr/lib/mios/agent-pipe/mios_pipe/access/firewall.py", "visual_fw")
        fw.configure(taint_verbs=set(cfg["security"]["taint_verbs"]),
                     provenance_taint_enable=cfg["security"]["provenance_taint"])
        for name in ("cu_screenshot", "cu_ground", "cu_atspi_query", "cu_window_list",
                     "cu_verify", "pc_screenshot", "cu_act"):
            self.assertIn(name, cfg["verbs"])
            self.assertTrue(fw._classify_verb_taint(name, {})[0], name)
        self.assertFalse(fw._classify_verb_taint("cu_click", {})[0])


class TestRegisteredLaunchSessionGuard(unittest.TestCase):
    def setUp(self):
        self.target = {"id": "local-fixture", "platform": "linux", "session_id": "session-one", "backend": "hyprland"}
        self.desk = DesktopServer(self)
        before = {"local": True, "execution_target": self.target, "windows": []}
        self.desk.say("before", before)
        self.desk.say("after", dict(before, windows=[{"id": "recorder", "title": "Recorder", "mapped": True}]))
        self.launcher_says({"dispatched": True, "execution_target": self.target})

    def launcher_says(self, receipt, code=0):
        self.desk.say("receipt", receipt)
        self.desk.say("exit", code)

    def launch(self, name, target):
        return self.desk.ask("/launch", {"app": name, "execution_target": target})[1]

    def launches(self):
        """The session and the arguments of every launch."""
        return self.desk.rows("launches")

    def test_changed_target_is_refused_before_launch_side_effect(self):
        result = self.launch("Recorder", dict(self.target, session_id="new-login"))
        self.assertIs(result["launched"], False)
        self.assertEqual(self.launches(), [])

    def test_exact_target_precondition_and_real_window_prove_launch(self):
        result = self.launch("Recorder", self.target)
        self.assertIs(result["launched"], True)
        self.assertEqual(result["execution_target"], self.target)
        self.assertEqual(self.launches(), [[self.target["id"], "Recorder"]])

    def test_dispatch_alone_is_never_claimed_as_a_window(self):
        shutil.copy(self.desk.dir / "before", self.desk.dir / "after")
        result = self.launch("Recorder", self.target)
        self.assertIs(result["dispatched"], True)
        self.assertIs(result["confirmed"], False)
        self.assertNotIn("launched", result)

    def test_unknown_changed_dispatch_receipt_is_not_retried(self):
        self.launcher_says({"dispatched": True, "execution_target": dict(self.target, session_id="changed")})
        self.assertIs(self.launch("Recorder", self.target)["launched"], False)
        self.assertEqual(len(self.launches()), 1)

    def test_launch_name_is_literal_argv_and_not_a_shell_command(self):
        shutil.copy(self.desk.dir / "before", self.desk.dir / "after")
        touched = self.desk.dir / "must-not-execute"
        name = f"Recorder; touch {touched}"
        self.assertIs(self.launch(name, self.target)["dispatched"], True)
        self.assertEqual(self.launches(), [[self.target["id"], name]])
        self.assertFalse(touched.exists())

    def test_an_app_that_already_runs_counts_as_launched(self):
        self.launcher_says({"success": True, "target": "Recorder", "already_running": True, "execution_target": self.target})
        result = self.launch("Recorder", self.target)
        self.assertTrue(result.get("launched") and result.get("confirmed"), result)

    def test_a_receipt_that_contradicts_itself_is_no_launch(self):
        self.launcher_says({"dispatched": True, "fired": False, "launched": True, "execution_target": self.target}, code=69)
        self.assertIs(self.launch("Recorder", self.target)["launched"], False)
        self.assertEqual(len(self.launches()), 1)


class TestWindowDestinationProvenance(unittest.TestCase):
    def capture(self, call):
        import contextlib,io
        output=io.StringIO()
        with contextlib.redirect_stdout(output):
            result=call()
        self.assertEqual(result,0)
        return json.loads(output.getvalue())

    def test_native_hyprland_windows_preserve_local_class_mapping_and_pid(self):
        from types import SimpleNamespace
        windows=[{"address":"0xfixture","pid":123,"title":"Recorder","class":"org.example.Recorder","mapped":True,"at":[4,8],"size":[320,240]}]
        with patch.object(CU.shutil,"which",side_effect=lambda name:name if name=="hyprctl" else None),patch.object(CU.subprocess,"run",return_value=SimpleNamespace(returncode=0,stdout=json.dumps(windows))):
            result=self.capture(lambda:CU._list_windows(True))
        self.assertIs(result["local"],True)
        self.assertEqual(result["windows"][0]["class"],"org.example.Recorder")
        self.assertEqual(result["windows"][0]["pid"],123)
        self.assertIs(result["windows"][0]["mapped"],True)
        self.assertNotIn("execution_target",result,"native origin must not invent an unvalidated session ID")

    def test_native_successful_empty_is_distinct_from_query_failure(self):
        from types import SimpleNamespace
        with patch.object(CU.shutil,"which",side_effect=lambda name:name if name=="hyprctl" else None),patch.object(CU.subprocess,"run",return_value=SimpleNamespace(returncode=0,stdout="[]")):
            result=self.capture(lambda:CU._list_windows(True))
        self.assertEqual(result,{"windows":[],"local":True})
        with patch.object(CU.shutil,"which",side_effect=lambda name:name if name=="hyprctl" else None),patch.object(CU.subprocess,"run",return_value=SimpleNamespace(returncode=1,stdout="[]")),patch.object(CU,"_atspi_frames",return_value=None):
            with self.assertRaises(SystemExit):CU._list_windows(True)

    def test_forwarded_windows_remain_remote_and_preserve_declared_destination(self):
        target={"id":"registered-guest","platform":"windows","session_id":"guest-session","backend":"enrolled","extra":"not-propagated"}
        response={"windows":[{"id":"remote-1","title":"Recorder"}],"local":True,"execution_target":target}
        with patch.object(CU,"_http_get",return_value=response):
            result=self.capture(lambda:CU._route_remote("http://fixture.invalid","window-list",[],True))
        self.assertIs(result["local"],False)
        self.assertEqual(result["execution_target"],{k:target[k] for k in ("id","platform","session_id","backend")})

    def test_forwarded_empty_without_target_cannot_borrow_local_context(self):
        with patch.object(CU,"_http_get",return_value={"windows":[],"local":True}):
            result=self.capture(lambda:CU._route_remote("http://fixture.invalid","window-list",[],True))
        self.assertEqual(result,{"windows":[],"local":False})

    def test_remote_error_or_invalid_window_shape_is_not_a_successful_empty(self):
        for response in ({"ok":False,"windows":[]},{"success":False,"windows":[]},{"error":"unavailable"},{"windows":{}}):
            with self.subTest(response=response),patch.object(CU,"_http_get",return_value=response):
                with self.assertRaises(SystemExit):CU._route_remote("http://fixture.invalid","window-list",[],True)

    def test_malformed_target_and_truthy_local_strings_are_not_attestations(self):
        result=self.capture(lambda:CU._emit_windows([],True,local="true",execution_target={"id":"partial"}))
        self.assertEqual(result,{"windows":[],"local":False})


class TestWaylandCuaPositiveControls(unittest.TestCase):
    """Positive controls verifying genuine Wayland CUA functionality."""

    def test_screen_observe_captures_frame_in_tmpfs_sub_50ms(self):
        """Positive Control: valid screen_observe captures frame in tmpfs with sub-50ms latency."""
        with tempfile.TemporaryDirectory(prefix="mios-tmpfs-") as tmp_dir:
            res = CU.screen_observe(
                display_id=0,
                fmt="ppm",
                strict_tmpfs=True,
                tmpfs_dir=tmp_dir,
            )
            self.assertEqual(res["status"], "ok")
            self.assertTrue(os.path.isfile(res["image_path"]))
            self.assertEqual(res["format"], "ppm")
            self.assertGreater(res["width"], 0)
            self.assertGreater(res["height"], 0)
            # Verify perception latency is strictly sub-50ms SLA
            self.assertLess(res["latency_ms"], 50.0)

            # Verify PPM binary contents start with valid magic header
            with open(res["image_path"], "rb") as f:
                header = f.readline()
                self.assertEqual(header.strip(), b"P6")

    def test_coordinate_normalizer_maps_center_to_physical_pixels(self):
        """Positive Control: normalizer maps logical (500, 500) to display center (960, 540)."""
        px, py = LIBEI.normalize_0_1000_coordinates(500, 500)
        self.assertEqual(px, 960)
        self.assertEqual(py, 540)

    def test_coordinate_normalizer_multi_monitor_canvas(self):
        """Positive Control: normalizer accounts for monitor offsets and fractional scaling."""
        mock_monitors = [
            {
                "id": 0,
                "name": "DP-1",
                "width": 1920,
                "height": 1080,
                "x": 0,
                "y": 0,
                "scale": 1.0,
                "focused": False,
            },
            {
                "id": 1,
                "name": "HDMI-1",
                "width": 2560,
                "height": 1440,
                "x": 1920,
                "y": 0,
                "scale": 1.25,
                "focused": True,
            },
        ]
        # On monitor 1: logical width = 2560 / 1.25 = 2048, logical height = 1440 / 1.25 = 1152
        # Center (500, 500) -> x = 1920 + 0.5 * 2048 = 2944, y = 0 + 0.5 * 1152 = 576
        px, py = LIBEI.normalize_0_1000_coordinates(
            500, 500, display_id=1, monitors=mock_monitors
        )
        self.assertEqual(px, 2944)
        self.assertEqual(py, 576)

        # Monitor 0 corner (0, 0) and (1000, 1000)
        p0_min = LIBEI.normalize_0_1000_coordinates(
            0, 0, display_id=0, monitors=mock_monitors
        )
        p0_max = LIBEI.normalize_0_1000_coordinates(
            1000, 1000, display_id=0, monitors=mock_monitors
        )
        self.assertEqual(p0_min, (0, 0))
        self.assertEqual(p0_max, (1920, 1080))

    def test_virtual_pointer_dispatches_click(self):
        """Positive Control: virtual pointer dispatches click at normalized coordinates."""
        res = CU.mouse_action(action="click", x=500, y=500, button="left")
        self.assertEqual(res["status"], "ok")
        self.assertEqual(res["action"], "click")
        self.assertEqual(res["normalized_x"], 500.0)
        self.assertEqual(res["normalized_y"], 500.0)
        self.assertEqual(res["physical_x"], 960)
        self.assertEqual(res["physical_y"], 540)
        self.assertEqual(res["button"], "left")
        self.assertEqual(res["protocol"], "wlr-virtual-pointer-unstable-v1")

    def test_virtual_keyboard_dispatches_type_and_combo(self):
        """Positive Control: virtual keyboard dispatches text typing and modifier shortcuts."""
        res_type = CU.keyboard_action(action="type", text="uname -r")
        self.assertEqual(res_type["status"], "ok")
        self.assertEqual(res_type["action"], "type")
        self.assertEqual(res_type["text"], "uname -r")
        self.assertEqual(res_type["protocol"], "wlr-virtual-keyboard-v1")

        res_combo = CU.keyboard_action(action="combo", combo="Ctrl+Shift+T")
        self.assertEqual(res_combo["status"], "ok")
        self.assertEqual(res_combo["action"], "combo")
        self.assertEqual(res_combo["combo"], "Ctrl+Shift+T")

    def test_heavy_lane_vision_grounding_resolution(self):
        """Positive Control: grounding targets heavy lane (:8520 vLLM) when arbiter is AI_EXCLUSIVE."""
        with patch.dict(os.environ, {"MIOS_ARBITER_STATE": "AI_EXCLUSIVE"}):
            lane_info = CU.resolve_grounding_lane()
            self.assertIn("8520", lane_info["endpoint"])
            self.assertIn("Qwen2.5-VL", lane_info["model"])
            self.assertIn("heavy", lane_info["lane"])
            self.assertFalse(lane_info["arbiter"]["sleep_mode"])

    def test_gpu_arbiter_sleep_mode_fallback_to_light_lane(self):
        """Positive Control: grounding falls back to light lane (:8500) when arbiter is in sleep mode."""
        for sleep_state in ("VM_ATTACHED", "DRAINING_SLEEP", "SLEEP"):
            with patch.dict(os.environ, {"MIOS_ARBITER_STATE": sleep_state}):
                lane_info = CU.resolve_grounding_lane()
                self.assertIn("8500", lane_info["endpoint"])
                self.assertIn("light", lane_info["lane"])
                self.assertTrue(lane_info["arbiter"]["sleep_mode"])
                self.assertEqual(lane_info["arbiter"]["state"], sleep_state)

    def test_openai_tool_definitions_schema(self):
        """Positive Control: OpenAI tool schemas match function-calling specifications."""
        tools = CU.get_openai_tool_definitions()
        self.assertEqual(len(tools), 3)
        tool_names = {t["function"]["name"] for t in tools}
        self.assertEqual(
            tool_names, {"screen_observe", "mouse_action", "keyboard_action"}
        )

        for t in tools:
            self.assertEqual(t["type"], "function")
            fn = t["function"]
            self.assertIn("description", fn)
            self.assertIn("parameters", fn)
            self.assertTrue(fn.get("strict"))
            self.assertEqual(fn["parameters"]["type"], "object")


class TestWaylandCuaNegativeControls(unittest.TestCase):
    """Negative controls verifying rejection of corrupted and out-of-bounds inputs."""

    def test_normalizer_rejects_out_of_bounds_coordinates(self):
        """Negative Control: normalizer rejects coordinates outside [0, 1000] range."""
        test_cases = [
            (-100, 1500),
            (1001, 500),
            (500, -1),
            (-50, -50),
            (1500, 2000),
        ]
        for x, y in test_cases:
            with self.assertRaises(ValueError) as ctx:
                LIBEI.normalize_0_1000_coordinates(x, y)
            self.assertIn("Coordinates out of bounds", str(ctx.exception))
            self.assertIn("[0, 1000]", str(ctx.exception))

    def test_mouse_action_rejects_out_of_bounds_coordinates(self):
        """Negative Control: mouse_action rejects out-of-bounds coordinates with descriptive error."""
        with self.assertRaises(ValueError) as ctx:
            CU.mouse_action(action="click", x=-100, y=1500)
        self.assertIn("Coordinates out of bounds", str(ctx.exception))

        with self.assertRaises(ValueError) as ctx:
            CU.mouse_action(action="move", x=1200, y=500)
        self.assertIn("Coordinates out of bounds", str(ctx.exception))

    def test_mouse_action_rejects_missing_coordinate_pair(self):
        """Negative Control: spatial mouse action requires both x and y."""
        with self.assertRaises(ValueError) as ctx:
            CU.mouse_action(action="click", x=500, y=None)
        self.assertIn("Both x and y must be provided", str(ctx.exception))

    def test_screen_observe_rejects_missing_tmpfs_directory(self):
        """Negative Control: screen_observe fails closed when tmpfs directory is missing."""
        missing_dir = "/nonexistent/ram/tmpfs/perception/path"
        with self.assertRaises(RuntimeError) as ctx:
            CU.screen_observe(
                display_id=0,
                strict_tmpfs=True,
                tmpfs_dir=missing_dir,
            )
        self.assertIn("Tmpfs perception directory", str(ctx.exception))
        self.assertIn("does not exist", str(ctx.exception))


class TestWaylandCuaCliIntegration(unittest.TestCase):
    """End-to-end CLI integration testing positive and negative subcommands."""

    def test_cli_screen_observe_positive(self):
        """CLI Positive Control: screen_observe subcommand writes to tmpfs."""
        with tempfile.TemporaryDirectory(prefix="cli-tmpfs-") as d:
            res = subprocess.run(
                [
                    sys.executable,
                    str(ROOT / "usr" / "libexec" / "mios" / "mios-computer-use"),
                    "screen_observe",
                    "--tmpfs-dir",
                    d,
                ],
                capture_output=True,
                text=True,
            )
            self.assertEqual(res.returncode, 0)
            data = json.loads(res.stdout)
            self.assertEqual(data["status"], "ok")
            self.assertTrue(os.path.exists(data["image_path"]))

    def test_cli_mouse_action_positive(self):
        """CLI Positive Control: mouse_action subcommand maps (500, 500) to center."""
        res = subprocess.run(
            [
                sys.executable,
                str(ROOT / "usr" / "libexec" / "mios" / "mios-computer-use"),
                "mouse_action",
                "click",
                "--x",
                "500",
                "--y",
                "500",
            ],
            capture_output=True,
            text=True,
        )
        self.assertEqual(res.returncode, 0)
        data = json.loads(res.stdout)
        self.assertEqual(data["status"], "ok")
        self.assertEqual(data["physical_x"], 960)
        self.assertEqual(data["physical_y"], 540)

    def test_cli_mouse_action_negative_out_of_bounds(self):
        """CLI Negative Control: mouse_action rejects (-100, 1500) with exit code 1."""
        res = subprocess.run(
            [
                sys.executable,
                str(ROOT / "usr" / "libexec" / "mios" / "mios-computer-use"),
                "mouse_action",
                "click",
                "--x",
                "-100",
                "--y",
                "1500",
            ],
            capture_output=True,
            text=True,
        )
        self.assertEqual(res.returncode, 1)
        # Verify JSON error in stdout or stderr
        err_output = res.stderr or res.stdout
        self.assertIn("Coordinates out of bounds", err_output)
        self.assertIn("[0, 1000]", err_output)

    def test_cli_screen_observe_negative_missing_tmpfs(self):
        """CLI Negative Control: screen_observe rejects missing tmpfs path with exit code 1."""
        res = subprocess.run(
            [
                sys.executable,
                str(ROOT / "usr" / "libexec" / "mios" / "mios-computer-use"),
                "screen_observe",
                "--tmpfs-dir",
                "/definitely/nonexistent/tmpfs/perception/dir",
            ],
            capture_output=True,
            text=True,
        )
        self.assertEqual(res.returncode, 1)
        err_output = res.stderr or res.stdout
        self.assertIn("Tmpfs perception directory", err_output)
        self.assertIn("does not exist", err_output)

    def test_cli_openai_tools_subcommand(self):
        """CLI Positive Control: --openai-tools outputs valid JSON tool schemas."""
        res = subprocess.run(
            [
                sys.executable,
                str(ROOT / "usr" / "libexec" / "mios" / "mios-computer-use"),
                "--openai-tools",
            ],
            capture_output=True,
            text=True,
        )
        self.assertEqual(res.returncode, 0)
        tools = json.loads(res.stdout)
        self.assertEqual(len(tools), 3)

    def test_wslg_screenshot_delegates_to_pc_control_before_wayland(self):
        """On WSL2 where WSLg sets WAYLAND_DISPLAY, screenshot delegates to mios-pc-control."""
        with patch.dict(os.environ, {"WAYLAND_DISPLAY": "wayland-0"}, clear=False), \
             patch.object(CU, "_executor_endpoint", return_value=""), \
             patch.object(CU, "_is_wsl", return_value=True), \
             patch.object(CU, "_delegate_pc_control", return_value=0) as delegate, \
             patch.object(CU, "_capture", side_effect=AssertionError("must not call Wayland _capture on WSLg")), \
             patch.object(sys, "argv", ["mios-computer-use", "screenshot", "/tmp/test.png"]):
            os.environ.pop("HYPRLAND_INSTANCE_SIGNATURE", None)
            rc = CU.main()
        self.assertEqual(rc, 0)
        delegate.assert_called_once_with("screenshot", ["/tmp/test.png"], False)

    def test_wsl_window_list_delegates_when_no_linux_session_and_respects_local_only(self):
        """On WSL2 with no Linux operator sessions, window-list delegates to mios-pc-control unless --local-session."""
        empty_inv = {"sessions": [], "registered_endpoints": [], "unavailable": []}
        with patch.dict(os.environ, {}, clear=False), \
             patch.object(CU, "_invocation_inventory", return_value=empty_inv), \
             patch.object(CU, "_executor_endpoint", return_value=""), \
             patch.object(CU, "_is_wsl", return_value=True), \
             patch.object(CU.shutil, "which", return_value="/usr/local/sbin/mios-pc-control"), \
             patch.object(CU, "_delegate_pc_control", return_value=0) as delegate:
            os.environ.pop("MIOS_EXECUTION_SESSION", None)
            os.environ.pop("HYPRLAND_INSTANCE_SIGNATURE", None)
            self.assertEqual(CU._invocation_window_list(True, local_only=False), 0)
            delegate.assert_called_once_with("window-list", [], True)
            with self.assertRaisesRegex(RuntimeError, "No unique operator desktop session is ready"):
                CU._invocation_window_list(True, local_only=True)

    def test_symlinked_libexec_tools_start_through_their_links(self):
        """The four desktop tools start through a link to usr/libexec/mios; three of those are links to miosd again."""
        program = os.readlink(f"/proc/{DesktopServer(self).process.pid}/exe")
        libexec = ROOT / "usr" / "libexec" / "mios"
        with tempfile.TemporaryDirectory(prefix="mios-symlink-cua-") as tmp:
            bindir, tree = Path(tmp) / "local" / "bin", Path(tmp) / "usr"
            for folder in (bindir, tree / "bin", tree / "libexec/mios"):
                folder.mkdir(parents=True)
            (tree / "bin/miosd").symlink_to(program)
            for name in ("mios-pc-control", "mios-pc-vision", "mios-computer-use-server"):
                (tree / "libexec/mios" / name).symlink_to(os.readlink(libexec / name))
                (bindir / name).symlink_to(tree / "libexec/mios" / name)
            (bindir / "mios-computer-use").symlink_to(libexec / "mios-computer-use")
            env = {k: v for k, v in os.environ.items() if k != "PYTHONPATH"}
            for command, usage in (
                ([sys.executable, str(bindir / "mios-computer-use"), "--openai-tools"], "screen_observe"),
                ([str(bindir / "mios-pc-control"), "--help"], "usage: mios-pc-control"),
                ([str(bindir / "mios-pc-vision"), "--help"], "usage: mios-pc-vision"),
            ):
                res = subprocess.run(command, capture_output=True, text=True, env=env, cwd=tmp)
                self.assertEqual(res.returncode, 0, f"{command} failed: {res.stderr}")
                self.assertIn(usage, res.stdout)
            DesktopServer(self, str(bindir / "mios-computer-use-server"))


if __name__ == "__main__":
    unittest.main()
