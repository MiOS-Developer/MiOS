# AI-hint: Unit tests for the reference private-output guard against a fake output: refusals for changed sockets, another UID, non-private layouts, ambiguous status and live clients, and rollback only to a verified idle target.
# AI-related: tools/patches/portal/private_output_apply.py, tools/patches/portal/phone_mode.py
# AI-doc: tools/patches/portal/README.md
from contextlib import contextmanager
from pathlib import Path
import json
import subprocess
import unittest
from unittest.mock import patch

from phone_mode import phone_mode
from private_output_apply import OUTPUT, PrivateOutput, Refused, apply_phone_mode


class FakeOutput(PrivateOutput):
    def __init__(self):
        self.commands = []
        self.clients = []
        self.outputs = [{"name": OUTPUT, "captured": True}]
        self.monitors = [dict(name=OUTPUT, id=0, width=1280, height=720,
                              refreshRate=60, x=0, y=0, scale=1, transform=0,
                              disabled=False, mirrorOf="none")]
        self.when_eval = "normal"
        self.fenced = False
        self.identity = (("runtime", "instance", "wayvnc"),)
        self.vnc = Path("/run/user/1000/mios-vnc/control.sock")

    @contextmanager
    def fence(self):
        assert not self.fenced
        self.fenced = True
        try:
            yield
        finally:
            self.fenced = False

    def _identity(self):
        assert self.fenced
        return self.identity

    def _call(self, argv):
        assert self.fenced
        self.commands.append(argv)
        tag = argv[-1]
        if tag == "client-list":
            return json.dumps(self.clients)
        if tag == "output-list":
            return json.dumps(self.outputs)
        if tag == "all":
            return json.dumps(self.monitors)
        if argv[1] == "eval":
            import re
            mode = re.search(r'mode = "(\d+)x(\d+)@([0-9.]+)"', tag)
            assert mode
            m = self.monitors[0]
            m["width"], m["height"], m["refreshRate"] = int(mode[1]), int(mode[2]), float(mode[3])
            behavior, self.when_eval = self.when_eval, "normal"
            if behavior == "apply-timeout":
                raise Refused("timed out after applying")
            if behavior == "client-arrived":
                self.clients = [{"id": 1}]
                raise Refused("timed out with newly occupied seat")
            if behavior == "socket-replaced":
                self.identity = (("different runtime",),)
                raise Refused("timed out while socket replaced")
            if behavior == "mode-changed":
                m["width"] = 1600
                raise Refused("another mode was configured")
            return "ok"
        raise AssertionError(argv)

    @property
    def writes(self):
        return [a for a in self.commands if a[1] == "eval"]


VIEW = (430, 932, 3)


class ApplyTest(unittest.TestCase):
    def setUp(self):
        self.d = FakeOutput()

    def apply(self):
        return apply_phone_mode(VIEW, self.d, admission_fence=self.d.fence())

    def test_applies_and_confirms_narrow_target(self):
        out = self.apply()
        self.assertEqual(out.status, "applied")
        self.assertEqual(out.desired, phone_mode(*VIEW))
        self.assertEqual(out.previous, (1280, 720, 60))
        self.assertEqual(len(self.d.writes), 1)
        self.assertIn('output = "HEADLESS-MIOS"', self.d.writes[0][-1])
        self.assertEqual(self.apply().status, "unchanged")
        self.assertEqual(len(self.d.writes), 1)

    def test_no_fence_or_invalid_viewport_never_calls_control(self):
        with self.assertRaises(Refused):
            apply_phone_mode(VIEW, self.d, admission_fence=None)
        with self.assertRaises(ValueError):
            apply_phone_mode((0, 420, 1), self.d, admission_fence=self.d.fence())
        self.assertEqual(self.d.commands, [])

    def test_occupied_ambiguous_or_null_clients(self):
        for clients in ([{"id": 1}], {"result": []}, None):
            with self.subTest(clients=clients):
                self.d.clients = clients
                with self.assertRaises(Refused):
                    self.apply()
                self.assertEqual(self.d.writes, [])

    def test_refuses_detached_physical_shared_and_multiple_outputs(self):
        for outputs in ([], [{"name": "DP-1", "captured": True}],
                        [{"name": OUTPUT, "captured": False}],
                        [{"name": OUTPUT, "captured": True}, {"name": "DP-1"}]):
            self.d.outputs = outputs
            with self.assertRaises(Refused):
                self.apply()
        self.assertEqual(self.d.writes, [])

    def test_refuses_multi_monitor_mirror_and_malformed_status(self):
        original = self.d.monitors[0]
        for monitors in ([original, {"name": "DP-1"}],
                         [{**original, "mirrorOf": "DP-1"}],
                         [{**original, "refreshRate": "unknown"}],
                         [{**original, "name": "DP-1"}]):
            self.d.monitors = monitors
            with self.assertRaises(Refused):
                self.apply()
        self.assertEqual(self.d.writes, [])

    def test_timeout_after_mutation_rolls_back_on_same_empty_seat(self):
        self.d.when_eval = "apply-timeout"
        self.assertEqual(self.apply().status, "rolled-back")
        self.assertEqual(len(self.d.writes), 2)
        self.assertIn('mode = "1280x720@60.000"', self.d.writes[1][-1])

    def test_no_rollback_over_another_client_target_or_mode(self):
        for behavior in ("client-arrived", "socket-replaced", "mode-changed"):
            with self.subTest(behavior=behavior):
                self.d = FakeOutput()
                self.d.when_eval = behavior
                self.assertEqual(self.apply().status, "unverified")
                self.assertEqual(len(self.d.writes), 1)

    def test_command_has_timeout_and_failure_does_not_echo_payload(self):
        device = object.__new__(PrivateOutput)
        device.env = {}
        argv = ["/usr/bin/hyprctl", "-j", "monitors", "all"]
        with patch("private_output_apply.subprocess.run",
                   side_effect=subprocess.TimeoutExpired(argv, 1.5)) as run:
            with self.assertRaisesRegex(Refused, "failed or timed out"):
                device._call(argv)
        self.assertEqual(run.call_args.kwargs["timeout"], 1.5)
        self.assertEqual(run.call_args.args, (argv,))


if __name__ == "__main__":
    unittest.main()
