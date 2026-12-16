#!/usr/bin/python3
"""Controls for live delivery, blocked chats, replay and grid repair."""
import json
import pathlib
import runpy
import tempfile
import unittest
from unittest.mock import Mock, patch

ROOT = pathlib.Path(__file__).resolve().parents[1]
mod = runpy.run_path(str(ROOT/"usr/libexec/mios/mios-workspace-dispatch"))
env = mod["dispatch"].__globals__


class Dispatch(unittest.TestCase):
    def test_real_journal_permissions(self):
        with tempfile.TemporaryDirectory() as t:
            path = pathlib.Path(t)/"journal"
            with patch.dict(env, JOURNAL=path):
                mod["record"]({"status":"queued"})
                self.assertEqual(path.stat().st_mode & 0o777, 0o600)
                self.assertEqual(json.loads(path.read_text()), {"status":"queued"})

    def test_receipt_direction_and_replay(self):
        a = {"from":"head", "to":"worker", "status":"queued", "message_id":"n"}
        get = mod["pending"]
        self.assertEqual(get([a],"worker",{"head"}), [a])
        self.assertFalse(get([a],"head",{"worker"}))
        self.assertFalse(get([a],"worker",{"other"}))
        self.assertFalse(get([dict(a, status="received")],"worker",{"head"}))

    def test_no_health_to_workers(self):
        self.assertNotIn("health detail",mod["prompt"](False, 1, "health detail"))
        self.assertIn("health detail",mod["prompt"](True, 1, "health detail"))

    def test_busy_or_user_input(self):
        ask = "› Ask Codex to do anything"
        self.assertTrue(mod["idle"](ask))
        for text in ("esc to interrupt", "enter to submit", "Conversation interrupted"):
            self.assertFalse(mod["idle"](text+" "+ask))
        self.assertFalse(mod["idle"]("› a draft"))

    def test_geometry_and_zoom(self):
        self.assertTrue(mod["distorted"]([(14,8),(69,9)]))
        self.assertFalse(mod["distorted"]([(41,8),(42,9)]))
        call = Mock()
        ui = dict(window="@10", pane="%12")
        workers = {"a":("%19",),"b":("%20",)}
        rows = "%19|14|8|%12\n%20|69|9|%12"
        state = "274x62|274x62|0|auto|desktop"
        with patch.dict(env, API={"_workspace_call":call, "_WORKSPACE_OBSERVER_COMMAND":"watch"},
                        LAYOUT={}, tm=Mock(side_effect=[state.replace("|0|","|1|"), state, rows, state, rows])):
            mod["retile"](ui,workers)
            call.assert_not_called()
            mod["retile"](ui,workers)
            mod["retile"](ui,workers)
            call.assert_called_once_with("resize",ui,observer_command="watch")

    def test_notify_once_and_only_owned(self):
        state = {"agents":{"h":{"kind":"codex"}}, "messages":[
            dict(message_id="m",status="queued",to="w",**{"from":"h"})]}
        group = [("h", {"w":("%1","codex",5,"/wt","task")}, ("%0","codex",4,"/head","head"))]
        queue = Mock(return_value=Mock(returncode=0))
        seen, last = set(), {"health:h":9999999999}
        exe = Mock(name="executable")
        exe.name="codex"
        exe.stat.return_value.st_uid=0
        with patch.dict(env, recipients=Mock(return_value=group), chat=Mock(return_value="uuid"),
                        tm=lambda cmd,*a:"0" if cmd=="display-message" else "› Ask Codex to do anything",
                        read=Mock(return_value=state), record=Mock()), \
                patch.object(pathlib.Path,"resolve",return_value=exe), \
                patch.object(env["subprocess"],"run",queue):
            mod["dispatch"](state,seen,last)
            last.pop("w")
            mod["dispatch"](state,seen,last)
            queue.assert_called_once()
            self.assertNotIn("--resume",queue.call_args.args[0])
            self.assertEqual(queue.call_args.kwargs["cwd"],"/wt")


if __name__ == "__main__":
    unittest.main()
