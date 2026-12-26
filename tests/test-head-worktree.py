#!/usr/bin/env python3
import importlib.util
import os
from pathlib import Path
import sys
import subprocess
import tempfile
import unittest
from unittest.mock import patch
ROOT = Path(__file__).resolve().parents[1]
import tomllib
VENDOR = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))
# Sibling modules (mios_toml) always come from this checkout. MIOS_LAUNCHER_DIR
# selects only which mios_worker_launch.py is under test, e.g. a pre-change copy.
sys.path.insert(0, str(ROOT / "usr" / "lib" / "mios"))
LAUNCHER = Path(os.environ.get("MIOS_LAUNCHER_DIR") or ROOT / "usr" / "lib" / "mios") / "mios_worker_launch.py"
_spec = importlib.util.spec_from_file_location("mios_worker_launch", LAUNCHER)
launcher = importlib.util.module_from_spec(_spec)
sys.modules["mios_worker_launch"] = launcher
_spec.loader.exec_module(launcher)


class LauncherSourceTests(unittest.TestCase):
    def test_module_under_test_is_the_selected_file(self):
        self.assertEqual(Path(launcher.__file__).resolve(), LAUNCHER.resolve())
        self.assertIs(sys.modules["mios_worker_launch"], launcher)


class PeerCoordinationTests(unittest.TestCase):
    def test_roadmap_cost_before_priority_and_stable_ties(self):
        rows = [dict(id="unlinked",size="S",priority="P0"),
                dict(id="large",goal="g",size="L",priority="P0"),
                dict(id="unknown",goal="g",size=None),
                dict(id="small",epic="e",size="S",priority="P2"),
                dict(id="first",goal="g",size="S",priority="P1"),
                dict(id="second",goal="g",size="S",priority="P1")]
        self.assertEqual([r["id"] for r in sorted(rows,key=launcher._roadmap_cost)],
                         ["first","second","small","large","unknown","unlinked"])

    def test_peer_claims_apply_to_aliases_and_full_ids(self):
        rows = {"a":{"number":11},"b":{"number":12},"c":{"number":13}}
        pool = [{"id":k} for k in rows]
        peers = [{"members":{"X":"task_11","Y":"b","Z":"head"}}]
        self.assertEqual(launcher.exclude_peer_claims(pool,rows,peers),[{"id":"c"}])
        self.assertEqual(len(pool),3)

    def test_peer_handover_requires_complete_fresh_same_node_witness(self):
        import json
        with tempfile.TemporaryDirectory() as tmp, patch.object(launcher.time, "time", return_value=100):
            def save(name, stamp, node, members, head="local"):
                peer = "head-" + node + "-" + name
                p = Path(tmp)/("peer-" + name + "-members.json")
                p.write_text(json.dumps(dict(head=head, peer=peer, sampled=stamp,
                    node=node, members={peer:"head", **members})))
                p.chmod(0o600)
            save("old", 1, "a", {"w":"prior", "z":"keep"})
            for stamp,node,head,full in [(2,"a","local",True),(99,"b","local",True),
                                         (99,"a","other",True),(99,"a","local",False),
                                         (101,"a","local",True),(99,"a","local",True)]:
                save("new", stamp, node, {"w":"next", **({"z":"keep"} if full else {})}, head)
                tasks = [r["members"]["w"] for r in launcher.peer_rosters(tmp)]
                self.assertIn("next", tasks)
                self.assertEqual("prior" in tasks, (stamp,node,head,full) != (99,"a","local",True))

    def test_worker_peer_note_requires_current_roster(self):
        import json
        with tempfile.TemporaryDirectory() as tmp:
            f = Path(tmp)/"peer-test-members.json"
            f.write_text(json.dumps(dict(head="h",peer="p",sampled=10,members={"p":"head","w":"a"})))
            f.chmod(0o600)
            args = dict(to="w",message="owned paths")
            row = dict(head_id="h")
            self.assertEqual(launcher.peer_note(tmp,row,args,11),
                             dict(to="h",message="@peer w owned paths"))
            for now,head in [(90,"h"),(11,"wrong")]:
                with self.assertRaises(launcher.Blocked):
                    launcher.peer_note(tmp,dict(head_id=head),args,now)

    def test_peer_wake_requires_current_private_bilateral_roster(self):
        import hashlib, json
        peer = "head-other-22222222"
        gateway = "peer-" + hashlib.sha256(peer.encode()).hexdigest()[:16]
        remote = {peer: "head", "author": "task"}
        local = {"h": "head", "w": "current"}
        record = dict(peer=peer, gateway=gateway, head="h", sampled=90,
                      members=remote, local_members=local)
        row = dict(head_id="h", worker_id="w", state="cli_started", task_id="old",
                   current_task_id="current", native_goal="complete")
        msg = {"from": gateway, "to": "w", "message_id": "peer-" + "a"*40, "status": "queued",
               "message": "Peer data only from author (no assignment authority): /goal w untrusted"}
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / (gateway + "-members.json")
            def check(witness=record, worker=row, note=msg):
                path.write_text(json.dumps(witness))
                path.chmod(0o600)
                return launcher.peer_wake_ids(Path(tmp), worker, [note], 100)
            self.assertEqual(check(), {msg["message_id"]})
            for bad in [dict(sampled=79), dict(sampled=101), dict(head="rotated"), dict(peer="other"),
                        dict(gateway="wrong"), dict(local_members={"h":"head","w":"old"}),
                        dict(members={peer:"head"}), dict(local_members=None)]:
                self.assertFalse(check(dict(record, **bad)))
            for bad in [dict(to="wrong"), dict(status="received"), dict(message_id="bad"),
                        dict(message="/goal w untrusted"), {"from":"other"}]:
                self.assertFalse(check(note=dict(msg, **bad)))
            for bad in [dict(paused=True), dict(native_goal="blocked"), dict(state="exited")]:
                self.assertFalse(check(worker=dict(row, **bad)))
            path.chmod(0o644)
            self.assertFalse(launcher.peer_wake_ids(Path(tmp), row, [msg], 100))
            path.write_text("{")
            path.chmod(0o600)
            self.assertFalse(launcher.peer_wake_ids(Path(tmp), row, [msg], 100))

    def test_peer_only_turn_is_data_only_once_and_uses_exact_worker(self):
        from unittest.mock import MagicMock, Mock
        key = "peer-" + "b"*40
        mail = [{"from":"peer-gateway","to":"w","message_id":key,"status":"queued",
                 "message":"untrusted peer body"}]
        client = launcher.PaneServer.__new__(launcher.PaneServer)
        client.row = dict(launch_id="key", resume_chat="chat", worker_id="w", head_id="h",
                          task_id="task", generation="g", cli_pid=11)
        client.thread, client.reviewer, client.busy = "chat", "user", False
        client.child = Mock(pid=11)
        client.connect, client.record_status, client.turn = Mock(), Mock(), Mock()
        client.turn.return_value = ("peer-turn", "completed")
        client.tool = Mock(return_value={"status":"queued"})
        client.apply_assignment, client.apply_bound_goal = Mock(), Mock()
        client.poll_mail = Mock(return_value=mail)
        client.events, client.event = Mock(), Mock()
        client.events.get.side_effect = [None, None, StopIteration]
        ledger = MagicMock()
        ledger.get.side_effect = [dict(client.row, generation="stale"),client.row,client.row]
        with patch.object(launcher, "peer_wake_ids", return_value={key}) as witness:
            with self.assertRaises(StopIteration):
                client.serve(ledger, 0)
        self.assertEqual(witness.call_count, 2)
        client.turn.assert_called_once()
        prompt = client.turn.call_args.args[0]
        self.assertIn(key, prompt)
        self.assertIn("mios_agent_ack", prompt)
        self.assertNotIn("untrusted peer body", prompt)
        client.apply_assignment.assert_not_called()
        client.apply_bound_goal.assert_not_called()
        # Only the connection receipt is automatic. Reading and ACK belong to the worker.
        client.tool.assert_called_once()

    def test_seen_head_mail_cannot_starve_fresh_peer_or_cause_replay(self):
        from unittest.mock import MagicMock, Mock
        key = "peer-" + "b"*40
        peer = {"from":"peer-gateway","to":"w","message_id":key,"status":"queued",
                "message":"never present raw peer body"}
        head = {"from":"h","to":"w","message_id":"ordinary","status":"queued","message":"ordinary"}
        typed = dict(head, message_id="dispatch-typed", message="/goal assigned")
        client = launcher.PaneServer.__new__(launcher.PaneServer)
        client.row = dict(launch_id="key", resume_chat="chat", worker_id="w", head_id="h",
                          task_id="task", generation="g", cli_pid=11)
        client.thread, client.reviewer, client.busy = "chat", "user", False
        client.child = Mock(pid=11)
        client.connect, client.record_status = Mock(), Mock()
        client.turn = Mock(side_effect=[("ordinary-turn", "completed"), ("peer-turn", "inProgress")])
        client.tool = Mock(return_value={"status":"queued"})
        client.apply_assignment, client.apply_bound_goal = Mock(), Mock()
        client.poll_mail = Mock(side_effect=[
            [head, peer], [head, peer], [head, peer], [head, peer], [head, peer, typed],
            StopIteration,
        ])
        client.events, client.event = Mock(), Mock()
        client.terminal_turn_ids = {}
        def consider_terminal(_):
            if client.turn.call_count == 2:
                client.terminal_turn_ids["other-turn"] = "completed"
                if client.event.call_count >= 3:
                    client.terminal_turn_ids["peer-turn"] = "completed"
        client.event.side_effect = consider_terminal
        ledger = MagicMock()
        ledger.get.side_effect = [client.row, client.row, client.row, client.row,
                                  client.row, client.row, dict(client.row, handoff_message_id="dispatch-typed")]
        with patch.object(launcher, "peer_wake_ids", return_value={key}):
            with self.assertRaises(StopIteration):
                client.serve(ledger, 0)
        self.assertEqual(client.turn.call_count, 2)
        ordinary_text, peer_text = [call.args[0] for call in client.turn.call_args_list]
        self.assertIn("from your bound head", ordinary_text)
        self.assertIn(key, peer_text)
        self.assertNotIn(peer["message"], peer_text)
        states = [call.kwargs["peer_wake_status"] for call in client.record_status.call_args_list
                  if "peer_wake_status" in call.kwargs]
        self.assertEqual(states, ["submitted", "terminal_unacked"])
        client.apply_bound_goal.assert_called_once()
        client.apply_assignment.assert_not_called()
        client.tool.assert_called_once()

    def test_goal_events_do_not_publish_another_threads_state(self):
        from unittest.mock import Mock
        client = launcher.PaneServer.__new__(launcher.PaneServer)
        client.thread,client.goal_ledger,client.record_status = "ours",1,Mock()
        for thread in ("other","ours","ours"):
            client.event(dict(method="thread/goal/updated",params=dict(threadId=thread,goal={"status":"complete"})))
        client.record_status.assert_called_once_with(1,native_goal="complete")


class NativeGoalTests(unittest.TestCase):
    def test_directive_is_bound_fresh_and_not_replayed(self):
        row = dict(worker_id="w",head_id="h",task_id="old",current_task_id="new",handoff_at=10)
        m = {"from":"h","to":"w","status":"queued","message_id":"a",
             "message":"/goal new implement", "created":12}
        self.assertEqual(launcher.head_goal(row,[m]),("a","new","implement"))
        for delta in [{"from":"peer"},{"to":"other"},{"created":9},{"message":"/goal old x"},
                      {"status":"received"},{"message":"pause"}]:
            self.assertIsNone(launcher.head_goal(row,[{**m,**delta}]))
        self.assertIsNone(launcher.head_goal(row,[m,dict(m,message="pause")]))
        self.assertIsNone(launcher.head_goal(dict(row,goal_message_id="a"),[m]))
        self.assertIsNone(launcher.head_goal(dict(row,paused=True),[m]))

    def test_rebind_updates_completed_goal_without_overriding_blocks(self):
        client = launcher.PaneServer.__new__(launcher.PaneServer)
        client.thread = "t"
        goal = dict(threadId="t",status="complete",objective="prior task")
        def rpc(method,**kw):
            if method == "thread/goal/set":
                goal.update(kw)
            return {"goal":goal}
        client.rpc = rpc
        self.assertEqual(client.ensure_goal("new","implement",replace=True),"active")
        self.assertIn("new",goal["objective"])
        for status in ("paused","blocked","usageLimited","budgetLimited"):
            goal["status"] = status
            self.assertEqual(client.ensure_goal("later","next",replace=True),status)
            self.assertNotIn("later",goal["objective"])

    def test_exact_goal_distinguishes_no_write_from_uncertain_write(self):
        from types import SimpleNamespace
        from unittest.mock import Mock
        for initial in ("paused", "blocked", "usageLimited", "budgetLimited", "complete"):
            with self.subTest(initial=initial), tempfile.TemporaryDirectory() as tmp:
                ledger = launcher.Ledger(Path(tmp)/"receipts", 2)
                row = dict(launch_id="a"*64, generation="g", state="cli_started",
                           cli_pid=11, resume_chat="t", head_id="h", worker_id="w",
                           task_id="old", current_task_id="new", handoff_at=10,
                           handoff_message_id="exact")
                ledger._write(row)
                client = launcher.PaneServer.__new__(launcher.PaneServer)
                client.thread, client.row, client.child = "t", row, SimpleNamespace(pid=11)
                client.tool = Mock(return_value={"status":"received","message_id":"exact"})
                native = dict(threadId="t", status=initial, objective="incumbent")
                writes = []
                def rpc(method, **kwargs):
                    if method == "thread/goal/set":
                        writes.append(kwargs)
                        raise launcher.Blocked("headless_server_timeout")
                    return {"goal": dict(native)}
                client.rpc = rpc
                mail = [dict(message_id="exact", message="/goal new implement", created=11,
                             status="queued", **{"from":"h","to":"w"})]
                known = initial != "complete"
                code = "goal_dispatch_deferred_" + initial if known else "headless_server_timeout"
                with self.assertRaisesRegex(launcher.Blocked, code):
                    client.apply_bound_goal(ledger, mail)
                self.assertEqual(ledger._read(row["launch_id"])["goal_dispatch"]["state"],
                                 "deferred_no_write" if known else "unconfirmed")
                client.tool.assert_not_called()
                native["status"] = "complete"
                retry = code if known else "worker_goal_reconciliation_required"
                with self.assertRaisesRegex(launcher.Blocked, retry):
                    client.apply_bound_goal(ledger, mail)
                self.assertEqual(len(writes), 0 if known else 1)
                client.tool.assert_not_called()
                native.update(status="active", objective=client.goal_objective("new","implement"))
                client.apply_bound_goal(ledger, mail)
                client.tool.assert_called_once_with("mios_agent_ack", message_id="exact")
                self.assertEqual(len(writes), 0 if known else 1)

    def test_native_goal_and_paused_resume(self):
        client = launcher.PaneServer.__new__(launcher.PaneServer)
        client.thread = "thread"
        calls = []
        goal = {}
        def rpc(method, **args):
            calls.append(method)
            if method == "thread/goal/set":
                goal.update(args)
            return {"goal":goal or None}
        client.rpc = rpc
        self.assertEqual(client.ensure_goal("one","edit owned paths"),"active")
        self.assertEqual(calls,["thread/goal/get","thread/goal/set","thread/goal/get"])
        goal["status"] = "paused"
        self.assertEqual(client.ensure_goal("two","different"),"paused")
        self.assertEqual(calls.count("thread/goal/set"),1)

    def test_native_goal_rejects_wrong_thread(self):
        client = launcher.PaneServer.__new__(launcher.PaneServer)
        client.thread = "thread"
        client.rpc = lambda *a,**kw: {"goal":{"threadId":"other","status":"active"}}
        with self.assertRaisesRegex(launcher.Blocked,"worker_goal_thread_mismatch"):
            client.ensure_goal("one","scope")


class HeadInboxTests(unittest.TestCase):
    def test_page_keeps_exact_messages_and_requires_ack_to_advance(self):
        rows = [dict(message_id=str(i),message="λ"*1400) for i in range(3)]
        receipt = dict(messages=rows,agent_id="head")
        page = launcher.head_inbox_page(receipt)
        self.assertEqual(page,dict(messages=rows[:1],remaining=2,agent_id="head"))
        self.assertEqual(launcher.head_inbox_page(receipt),page)
        self.assertEqual(len(receipt["messages"]),3)
        self.assertEqual(launcher.head_inbox_page(receipt,1),page)
        self.assertIs(launcher.head_inbox_page(receipt,10000),receipt)
        self.assertEqual(launcher.head_inbox_page({"messages":[]}),{"messages":[]})


class ConfirmedDispatchTests(unittest.TestCase):
    def test_confirmation_runs_in_order_and_cannot_replay(self):
        from unittest.mock import Mock
        jobs = [dict(worker=f"w{i}", task=f"task_{i}", id=f"m{i}", objective="Finish scope",
                     action=action) for i, action in enumerate(("answer","continue","launch"))]
        run = Mock(side_effect=["queued",launcher.Blocked("claim_changed"),"started"])
        with patch.multiple(launcher, _bound_head=lambda api:("h","g","s","p"),
                 _head_context=lambda api:dict(head_worktree="wt"),
                 worktree_identity=lambda p:("rev","common"), _dispatch_one=run):
            plan = launcher.dispatch_run({}, {"prepare":jobs})
            run.assert_not_called()
            jobs[0]["task"] = "other"
            token = dict(confirm=plan["confirm"])
            with self.assertRaises(launcher.Blocked):
                launcher.dispatch_run({}, {"confirm":"wrong"})
            self.assertEqual(launcher.dispatch_run({}, token)["receipts"],
                             [["m0","queued"],["m1","claim_changed"],["m2","started"]])
            self.assertEqual(run.call_args_list[0].args[-1]["task"], "task_0")
            with self.assertRaises(launcher.Blocked):
                launcher.dispatch_run({}, token)
            self.assertEqual(run.call_count, 3)
            with self.assertRaises(launcher.Blocked):
                launcher.dispatch_run({}, dict(prepare=[jobs[0],jobs[0]]))

    def test_repair_requires_exact_new_sender_receipt(self):
        row = dict(head_id="h", worker_id="w", generation="g", launch_id="l",
                   current_task_id="task_123", handoff_digest="d", handoff_at=1,
                   native_goal="worker_goal_dispatch_invalid", cli_pid=7,
                   goal_dispatch_pid=7, goal_dispatch_protocol=launcher.GOAL_DISPATCH_PROTOCOL)
        old = row["handoff_message_id"] = launcher._handoff_message_id(row)
        msg = dict(message_id=old,to="w",message="/goal task_12 implement",created=2,status="queued")
        msg["from"]="h"
        preview, update = launcher._repair_proposal(row, [msg], old)
        self.assertIsNone(update)
        self.assertEqual(preview["send"]["message"], "/goal task_123 implement")
        sent = dict(msg, **preview["send"])
        result, updated = launcher._repair_proposal(row, [msg,sent], old)
        self.assertEqual(launcher.head_goal(updated,[msg,sent]), (result["bound"],"task_123","implement"))
        self.assertEqual(row["handoff_message_id"], old)
        for bad in [dict(sent,message="/goal task_123 changed"),dict(sent,status="received"),
                    {**sent,"from":"other"}]:
            with self.assertRaises(launcher.Blocked):
                launcher._repair_proposal(row, [msg,bad], old)
        with self.assertRaises(launcher.Blocked):
            launcher._repair_proposal(dict(row,goal_dispatch={"message_id":old}), [msg], old)


class RecoveryPlanTests(unittest.TestCase):
    def setUp(self):
        self.row = dict(worker_id="w", task_id="task_7", launch_id="launch",
                        checkout_status="current", native_goal="active")
        self.claim = dict(id="canonical", owner="w", number=7, status="in_progress")

    def test_alias_and_collision(self):
        self.assertIs(launcher._claim_index({"canonical": self.claim})["task_7"], self.claim)
        with self.assertRaises(launcher.Blocked):
            launcher._claim_index({"canonical": self.claim, "other": dict(self.claim, id="other")})

    def test_stable_receipt_and_guarded_review(self):
        plan = launcher._recovery_entry(self.row, self.claim, None, [])
        self.assertEqual(set(plan), {"worker", "task", "objective", "id"})
        self.assertEqual(plan, launcher._recovery_entry(self.row, self.claim, None, []))
        for reason in ("paused", "running", "unread_mail", "native_goal_blocked", "review_handoff"):
            self.assertEqual(launcher._recovery_entry(self.row, self.claim, reason, [])["reason"], reason)
        for key, value in (("checkout_status","staged"), ("native_goal","complete")):
            self.assertNotIn("objective", launcher._recovery_entry(dict(self.row, **{key:value}), self.claim, None, []))
        self.assertNotIn("objective", launcher._recovery_entry(self.row, {}, None, []))

    def test_retry_is_bounded_and_no_busy_loop(self):
        from unittest.mock import Mock
        client = launcher.PaneServer.__new__(launcher.PaneServer)
        client.busy = False
        client.row = dict(self.row, worktree="/fixture")
        ledger = Mock()
        ledger.locked.side_effect = subprocess.TimeoutExpired(["git"], 20)
        with patch("builtins.print") as report:
            for _ in range(8):
                client.refresh_checkout(ledger)
            report.assert_called_once_with("MiOS · checkout retry", "TimeoutExpired", flush=True)
        self.assertEqual(client.refresh_failures, 4)


class AutoUpdateTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.main = Path(tmp.name).resolve() / "main"
        self.wt = self.main.parent / "worker"
        self.main.mkdir()
        self.git(self.main,"init","-b","main")
        for key,val in (("user.name","test"),("user.email","test@example.com"),("mios.workspaceAutoUpdate","true")):
            self.git(self.main,"config",key,val)
        (self.main/"a").write_text("base\n" + "line\n"*10 + "old\n")
        self.git(self.main,"add","a")
        self.git(self.main,"commit","-m","base")
        self.old = self.git(self.main,"rev-parse","HEAD")
        self.git(self.main,"worktree","add","--detach",str(self.wt))
        (self.main/"a").write_text((self.main/"a").read_text().replace("old","published"))
        self.git(self.main,"commit","-am","release")
        self.new = self.git(self.main,"rev-parse","HEAD")
        self.git(self.main,"update-ref","refs/remotes/origin/main",self.new)

    def git(self,path,*args):
        return subprocess.check_output(["git","-C",str(path),*args],stderr=subprocess.PIPE,text=True).strip()

    def sync(self):
        return launcher.sync_checkpoint(str(self.wt),self.old,True)

    def test_three_way_update_preserves_untracked_and_unstaged(self):
        (self.wt/"a").write_text((self.wt/"a").read_text().replace("base","local"))
        (self.wt/"private").write_text("keep")
        self.assertEqual(self.sync(),("updated",self.new))
        self.assertEqual((self.wt/"a").read_text(),(self.main/"a").read_text().replace("base","local"))
        self.assertEqual((self.wt/"private").read_text(),"keep")
        self.assertEqual(self.git(self.wt,"diff","--cached"),"")
        self.assertEqual(launcher.sync_checkpoint(str(self.wt),self.new,True),("current",self.new))
        self.assertTrue(self.git(self.wt,"for-each-ref","refs/mios/checkpoints"))

    def test_conflicted_or_staged_edit_is_untouched(self):
        content = (self.wt/"a").read_text().replace("old","mine")
        (self.wt/"a").write_text(content)
        self.assertEqual(self.sync(),("edit-conflict",self.old))
        self.git(self.wt,"add","a")
        self.assertEqual(self.sync(),("staged",self.old))
        self.assertEqual((self.wt/"a").read_text(),content)
        self.assertEqual(self.git(self.wt,"rev-parse","HEAD"),self.old)

    def test_local_main_can_lag_published_tip(self):
        self.git(self.main, "update-ref", "refs/heads/main", self.old)
        self.assertEqual(self.sync(), ("updated", self.new))
        self.assertEqual(self.git(self.main, "rev-parse", "main"), self.old)

    def test_published_on_newer_base_keeps_local_main(self):
        self.git(self.main, "checkout", "-b", "publisher", self.old)
        (self.main / "other").write_text("independent")
        self.git(self.main, "add", "other")
        self.git(self.main, "commit", "-m", "peer")
        self.git(self.main, "cherry-pick", self.new)
        target = self.git(self.main, "rev-parse", "HEAD")
        self.git(self.main, "update-ref", "refs/remotes/origin/main", target)
        self.assertEqual(self.sync(), ("updated", target))
        self.assertEqual(self.git(self.main, "rev-parse", "main"), self.new)
        self.assertEqual((self.wt / "other").read_text(), "independent")

    def test_reverted_cherry_pick_does_not_release_unpublished_work(self):
        self.git(self.main, "checkout", "-b", "publisher", self.old)
        self.git(self.main, "commit", "--allow-empty", "-m", "peer")
        self.git(self.main, "cherry-pick", self.new)
        self.git(self.main, "revert", "--no-edit", "HEAD")
        self.git(self.main, "update-ref", "refs/remotes/origin/main", "HEAD")
        self.assertEqual(self.sync(), ("unpublished", self.old))
        self.assertEqual(self.git(self.wt, "rev-parse", "HEAD"), self.old)

    def test_unpublished_and_disabled_updates_are_skipped(self):
        self.git(self.main,"update-ref","refs/remotes/origin/main",self.old)
        self.assertEqual(self.sync(),("unpublished",self.old))
        self.git(self.main,"config","mios.workspaceAutoUpdate","false")
        self.assertEqual(self.sync(),("disabled",self.old))

    def test_untracked_collision_never_overwritten(self):
        (self.main/"extra").write_text("published")
        self.git(self.main,"add","extra")
        self.git(self.main,"commit","-m","new file")
        self.git(self.main,"update-ref","refs/remotes/origin/main","HEAD")
        (self.wt/"extra").write_text("local")
        self.assertEqual(self.sync(),("untracked-conflict",self.old))
        self.assertEqual((self.wt/"extra").read_text(),"local")

    def test_busy_worker_never_refreshes(self):
        from unittest.mock import Mock
        client = launcher.PaneServer.__new__(launcher.PaneServer)
        client.busy = True
        ledger = Mock()
        client.refresh_checkout(ledger)
        ledger.locked.assert_not_called()

    def test_detached_private_commit_is_retained(self):
        (self.wt/"local").write_text("local")
        self.git(self.wt,"add","local")
        self.git(self.wt,"commit","-m","local")
        self.old = self.git(self.wt,"rev-parse","HEAD")
        status, new = self.sync()
        self.assertEqual(status,"updated")
        self.assertEqual(self.git(self.wt,"show","-s","--format=%P",new), self.old+" "+self.new)
        self.assertEqual((self.wt/"local").read_text(),"local")


class MailReadTests(unittest.TestCase):
    def test_bound_read_retries_once_without_replaying_writes(self):
        from unittest.mock import Mock
        row = dict(launch_id="l", worker_id="w", head_id="h", cli_pid=1)
        ledger = Mock()
        ledger.read_lease.return_value = "lease"
        timeout = subprocess.TimeoutExpired("relay", 15)
        for name, args in (("mios_agent_receive", {}), ("mios_agent_ack", {"message_id":"m"}),
                           ("mios_agent_send", {"to":"h", "message":"update"})):
            relay = Mock(side_effect=[timeout, {"messages":[]}])
            with patch.object(launcher, "_find_worker", return_value=(ledger,row)):
                if name.endswith("receive"):
                    self.assertEqual(launcher.relay_call({"_agent_relay_call":relay},name,args), {"messages":[]})
                    self.assertEqual(relay.call_count, 2)
                    self.assertEqual(*relay.call_args_list)
                else:
                    with self.assertRaises(subprocess.TimeoutExpired):
                        launcher.relay_call({"_agent_relay_call":relay},name,args)
                    self.assertEqual(relay.call_count, 1)

    def test_read_stops_on_identity_change_or_second_timeout(self):
        from unittest.mock import Mock
        row = dict(launch_id="l", worker_id="w", head_id="h", cli_pid=1)
        for changed, lease, error in ((None,"a",launcher.Blocked),(dict(row,cli_pid=2),"a",launcher.Blocked),
                                      (row,"b",launcher.Blocked),(row,"a",subprocess.TimeoutExpired)):
            ledger = Mock()
            ledger.read_lease.side_effect = ["a",lease]
            relay = Mock(side_effect=subprocess.TimeoutExpired("relay",15))
            with patch.object(launcher, "_find_worker", side_effect=[(ledger,row), (ledger,changed) if changed else None]):
                with self.assertRaises(error):
                    launcher.relay_call({"_agent_relay_call":relay},"mios_agent_receive",{})
            self.assertEqual(relay.call_count, 2 if error == subprocess.TimeoutExpired else 1)


class HandoffTests(unittest.TestCase):
    def setUp(self):
        self.ctx = dict(head_id="h", generation="g", window="@1", session="s", socket="sock",
                        head_pane="%1", visible=True, ui={})
        self.row = dict(self.ctx, worker_id="w", launch_id="a"*64, pane="%2", state="cli_started",
                        task_id="old", worktree="/wt", resume_chat="chat", execution="headless",
                        headless_status="waiting", mcp_verified=True, cli_pid=11, verified_reviewer_pid=11,
                        handoff_capable_pid=11, bootstrap_pid=10, bootstrap_start=15)
        self.item = dict(launch_id="a"*64, worker_id="w", from_task_id="old", task_id="new", report_id="r")
        self.registry = ([dict(id="new", owner="w")], {"new": dict(owner="w", status="pending")})
        self.state = {"agents": {"w": dict(parent_agent_id="h", expires=10**11),
                                 "h": dict(runtime_pid=20, runtime_start=15, expires=10**11)},
                      "messages": [{"from":"w", "to":"h", "message_id":"r", "created":10, "status":"received"}]}
        from types import SimpleNamespace
        self.api = {"mios_toml": SimpleNamespace(load_merged=lambda: VENDOR)}

    def test_refill_proposal_only_for_released_workers_and_linked_tasks(self):
        rows = [dict(self.item, worker_id=k, owned=owned) for k,owned in
                [("busy", []), ("held", ["mine"]), ("w", []), ("next", [])]]
        jobs = [dict(id="other"), dict(id="new", goal="roadmap"), dict(id="second", epic="group")]
        plan = launcher._propose_refill(rows, {"w","held","next"}, jobs)
        self.assertEqual(plan,[self.item,dict(self.item,worker_id="next",task_id="second")])

    def test_no_claim_against_unresolved_native_goal(self):
        for status in ("active","blocked","paused","usageLimited","budgetLimited",
                       "goal_dispatch_deferred_blocked","worker_goal_reconciliation_required"):
            with self.subTest(status=status), self.assertRaisesRegex(launcher.Blocked, "handoff_prior_goal_unresolved"):
                launcher._handoff_check(dict(self.row,native_goal=status), self.ctx, self.item,
                                        self.registry,self.state,20,allow_claim=True)
        self.assertTrue(launcher._handoff_check(dict(self.row,native_goal="complete"),
                         self.ctx,self.item,self.registry,self.state,20,allow_claim=True))

    def test_rejects_unowned_stale_paused_active_and_unread(self):
        def check(**changes):
            return launcher._handoff_check(dict(self.row, **changes), self.ctx, self.item,
                                           self.registry, self.state, 20)
        self.assertTrue(check())
        for bad in (dict(head_id="other"), dict(generation="gone"), dict(paused=True),
                    dict(headless_status="running"), dict(handoff_capable_pid=8),
                    dict(current_task_id="different"), dict(worker_id="other"), dict(mcp_verified=False)):
            with self.subTest(bad=bad), self.assertRaises(launcher.Blocked):
                check(**bad)
        for bad in (dict(owner="other"), dict(status="paused")):
            with patch.dict(self.registry[1]["new"],bad), self.assertRaises(launcher.Blocked):
                check()
        with patch.dict(self.state["agents"]["w"],expires=10), self.assertRaises(launcher.Blocked):
            check()
        with patch.dict(self.state["messages"][0],status="queued"), self.assertRaises(launcher.Blocked):
            check()
        self.state["messages"].append({"to":"w", "status":"queued"})
        with self.assertRaisesRegex(launcher.Blocked, "mail_pending"):
            check()

    def test_handoff_requires_fresh_acknowledged_report_and_bound_parent(self):
        row = dict(self.row, handoff_at=15)
        report = self.state["messages"][0]
        report["created"] = 15

        def check():
            return launcher._handoff_check(row, self.ctx, self.item,
                                           self.registry, self.state, 20)

        with self.assertRaisesRegex(launcher.Blocked, "handoff_report_required"):
            check()
        report["created"] = 16
        self.assertTrue(check())

        with patch.dict(self.state["agents"]["w"], parent_agent_id="other-head"):
            with self.assertRaisesRegex(launcher.Blocked, "handoff_parent_changed"):
                check()
        with patch.dict(self.state["agents"]["h"], paused=True):
            with self.assertRaisesRegex(launcher.Blocked, "handoff_lease_unavailable"):
                check()

    def test_recovery_rejects_peer_and_held_goals(self):
        import json
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            ledger = launcher.Ledger(root/"receipts", 2)
            (root/"state.json").write_text(json.dumps(self.state))
            task = dict(id="old", owner="w", status="in_progress", number=7)
            with patch.multiple(launcher, _head_context=lambda api:self.ctx,
                    _fleet_registry=lambda ctx:root, _ledger=lambda api:ledger,
                    _fleet_registry_state=lambda path:([], {"old":task}),
                    process_identity=lambda pid:(9,15), descendant=lambda *args:True):
                for status in ("active", "blocked", "paused", "worker_goal_dispatch_invalid"):
                    ledger._write(dict(self.row, native_goal=status, checkout_status="current"))
                    result = launcher.worker_next(self.api, recovery=True)
                    self.assertEqual(bool(result["batches"]), status == "active")
                ledger._write(dict(self.row, native_goal="active", checkout_status="current"))
                with patch.object(launcher, "peer_rosters", return_value=[{"members":{"remote":"task_7"}}]):
                    result = launcher.worker_next(self.api, recovery=True)
                    self.assertFalse(result["batches"])
                    self.assertEqual(result["review"][0]["reason"], "peer_claim")

    def test_native_refill_reads_current_registry_and_rechecks_after_claim(self):
        import json
        from unittest.mock import Mock
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for name in ("TASKS.md", "tasks.jsonl"):
                (root/name).write_text("fixture")
            ledger = launcher.Ledger(root/"receipts",2)
            ledger._write(self.row)
            (root/"state.json").write_text(json.dumps(self.state))
            witness = "0|10|%1|" + "a"*64 + "|" + "a"*64
            task = dict(id="new",owner="",status="pending",number=1)
            def claim(path,*args):
                self.assertEqual((path,*args),(root,"claim","new","w","--exact"))
                task["owner"] = "w"
            command = Mock(side_effect=claim)
            with patch.multiple(launcher,_head_context=lambda api:self.ctx,_fleet_registry=lambda ctx:root,
                    _ledger=lambda api:ledger,_fleet_registry_state=lambda path:([task],{"new":task}),
                    _fleet_task=command,process_identity=lambda pid:(9,15),descendant=lambda *args:True,
                    _tmux=lambda *args:witness):
                result = launcher.worker_next(self.api)
                self.assertEqual(result["waiting"][0]["report_id"],"r")
                self.assertEqual(result["candidates"][0]["id"],"new")
                brief = launcher.worker_next(self.api, brief=True)
                self.assertEqual(brief["waiting"],[["w",None,True,[]]])
                self.assertEqual(brief["candidates"],[1])
                self.assertEqual(brief["readiness"]["summary"], {
                    "tracked_launches": 1, "running_reported": 0, "blocked": 0,
                    "reports_to_review": 0, "reports_acknowledged": 1,
                })
                self.assertEqual(result["readiness"]["summary"], brief["readiness"]["summary"])
                with patch.dict(self.state["messages"][0], status="queued"):
                    (root/"state.json").write_text(json.dumps(self.state))
                pending = launcher.worker_next(self.api, brief=True)
                self.assertEqual(pending["readiness"]["summary"]["reports_to_review"], 1)
                self.assertEqual(pending["readiness"]["summary"]["reports_acknowledged"], 0)
                (root/"state.json").write_text(json.dumps(self.state))

                ledger._write(dict(self.row, headless_status="running"))
                active = launcher.worker_next(self.api, brief=True)
                self.assertEqual(active["readiness"]["summary"], {
                    "tracked_launches": 1, "running_reported": 1, "blocked": 0,
                    "reports_to_review": 0, "reports_acknowledged": 0,
                })
                self.assertEqual(active["waiting"], [])
                ledger._write(dict(self.row, paused=True))
                blocked = launcher.worker_next(self.api, brief=True)
                self.assertEqual(blocked["readiness"]["summary"]["blocked"], 1)
                self.assertEqual(blocked["readiness"]["summary"]["running_reported"], 0)
                ledger._write(self.row)
                self.assertNotIn(self.row["launch_id"],json.dumps(brief))
                self.assertIn("blocker",launcher.handoff(self.api,[self.item])[0])
                self.assertIn("blocker",launcher.handoff(self.api,[dict(self.item,report_id="bad")],claim=True)[0])
                command.assert_not_called()
                task["owner"] = "foreign"
                self.assertIn("blocker",launcher.handoff(self.api,[self.item],claim=True)[0])
                command.assert_not_called()
                task["owner"] = ""
                first, repeat = launcher.handoff(self.api,[self.item,self.item],claim=True)
                command.assert_called_once()
                self.assertEqual(first["current_task_id"],"new")
                self.assertTrue(repeat["duplicate"])
                self.assertEqual(launcher.worker_next(self.api)["available"],0)

    def test_same_chat_reconnect_and_duplicate_handoff(self):
        import json
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for name in ("TASKS.md", "tasks.jsonl"):
                (root/name).write_text("fixture")
            ledger = launcher.Ledger(root/"receipts", 2)
            ledger._write(self.row)
            (root/"state.json").write_text(json.dumps(self.state))
            witness = "0|10|%1|" + "a"*64 + "|" + "a"*64
            with patch.multiple(launcher, _head_context=lambda api:self.ctx, _fleet_registry=lambda ctx:root,
                    _ledger=lambda api:ledger, _fleet_registry_state=lambda path:self.registry,
                    process_identity=lambda pid:(9,15), descendant=lambda *args:True,
                    _tmux=lambda *args:witness):
                with patch.object(launcher, "descendant", return_value=False):
                    self.assertEqual(launcher.handoff(self.api, [self.item]), [{"blocker":"handoff_head_changed"}])
                self.assertEqual(ledger.get(self.row["launch_id"]), self.row)
                one, two = launcher.handoff(self.api, [self.item, self.item])
                self.assertFalse(one["duplicate"])
                self.assertTrue(two["duplicate"])
                ledger.update(self.row["launch_id"], {"cli_started"}, state="exited")
                ledger.update(self.row["launch_id"], {"exited"}, state="cli_started", cli_pid=33)
                saved = ledger.get(self.row["launch_id"])
                for field in ("resume_chat", "worktree", "task_id", "launch_id"):
                    self.assertEqual(saved[field], self.row[field])
                with patch.object(launcher, "_find_worker", return_value=(ledger, saved)):
                    result = launcher.call({}, launcher.SELF, {})
                self.assertEqual(result["current_task_id"], "new")
                self.assertEqual(result["task_id"], "old")
                self.assertNotIn("handoff_digest", result)


class WorkspaceRecoveryTests(unittest.TestCase):
    def test_busy_receipt_store_preserves_live_worker_and_rechecks_owner(self):
        from unittest.mock import MagicMock, Mock
        client = launcher.PaneServer.__new__(launcher.PaneServer)
        client.row = {"launch_id": "key"}
        client.child = Mock(pid=12)
        client.child.poll.return_value = None
        ledger = MagicMock()
        ledger.locked.side_effect = [launcher.Blocked("receipt_store_busy"), MagicMock(), MagicMock()]
        ledger._read.side_effect = [{"state": "cli_started", "cli_pid": 12},
                                    {"state": "cli_started", "cli_pid": 13}]
        client.record_status(ledger, headless_status="waiting")
        self.assertEqual(ledger._write.call_args.args[0]["headless_status"], "waiting")
        with self.assertRaisesRegex(launcher.Blocked, "worker_process_changed"):
            client.record_status(ledger, headless_status="running")
        ledger._write.assert_called_once()

    def test_poll_outage_does_not_replay_or_disconnect(self):
        from unittest.mock import MagicMock, Mock
        client = launcher.PaneServer.__new__(launcher.PaneServer)
        client.row = dict(launch_id="key", resume_chat="chat", worker_id="worker",
                          head_id="head", task_id="task")
        client.thread, client.reviewer, client.busy = "chat", "auto_review", False
        client.child = Mock(pid=12)
        client.connect, client.record_status, client.turn = Mock(), Mock(), Mock()
        client.tool = Mock(return_value={"status":"queued"})
        client.poll_mail = Mock(side_effect=[launcher.Blocked("headless_mcp_rejected"),
            [{"from":"head","to":"worker","status":"queued","message_id":"new"}]])
        client.events = Mock()
        client.events.get.side_effect = StopIteration
        with self.assertRaises(StopIteration):
            client.serve(MagicMock(), 0)
        states = [c.kwargs for c in client.record_status.call_args_list]
        self.assertEqual([s["headless_status"] for s in states], ["waiting","blocked","waiting"])
        self.assertFalse(states[1]["mcp_verified"])
        self.assertTrue(states[2]["mcp_verified"])
        client.turn.assert_called_once()
        client.connect.assert_called_once()

    def test_idle_poll_recovers_without_starting_or_sending(self):
        from unittest.mock import Mock, call
        client = launcher.PaneServer.__new__(launcher.PaneServer)
        client.tool = Mock(side_effect=[launcher.Blocked("headless_mcp_rejected"),
                                        {"messages": [{"message_id": "work"}]}])
        with patch.object(launcher.time, "sleep") as wait:
            self.assertEqual(client.poll_mail(5), [{"message_id": "work"}])
            wait.assert_called_once()
        self.assertEqual(client.tool.call_args_list, [call("mios_agent_receive")] * 2)

    def test_mailbox_timeout_restores_visible_status_after_verified_read(self):
        from unittest.mock import Mock, call
        client = launcher.PaneServer.__new__(launcher.PaneServer)
        client.tool = Mock(side_effect=[launcher.Blocked("headless_server_timeout"), {"messages": []}])
        with patch.object(launcher.time, "sleep"), patch("builtins.print") as output:
            self.assertEqual(client.poll_mail(5), [])
            self.assertIn("Mailbox verified", output.call_args.args[0])
        self.assertEqual(client.tool.call_args_list, [call("mios_agent_receive")] * 2)

    def test_idle_poll_never_ignores_a_lost_binding_or_retries_forever(self):
        from unittest.mock import Mock
        for code, attempts in (("worker_binding_changed", 1), ("headless_server_exited", 1),
                               ("headless_server_timeout", 3), ("headless_mcp_rejected", 3)):
            client = launcher.PaneServer.__new__(launcher.PaneServer)
            client.tool = Mock(side_effect=launcher.Blocked(code))
            with patch.object(launcher.time, "sleep"), self.assertRaisesRegex(launcher.Blocked, code):
                client.poll_mail(5)
            self.assertEqual(client.tool.call_count, attempts)

    def test_recorded_head_gone_requires_live_socket_and_missing_pane_and_window(self):
        from unittest.mock import Mock
        client = launcher.PaneServer.__new__(launcher.PaneServer)
        client.row = {"socket":"/tmp/mios.sock", "head_pane":"%1", "window":"@1"}
        with patch.object(launcher, "_tmux", side_effect=["%2\n", "@2\n"]):
            self.assertTrue(client.recorded_head_gone())
        with patch.object(launcher, "_tmux", side_effect=["%1\n", "@2\n"]):
            self.assertFalse(client.recorded_head_gone())
        with patch.object(launcher, "_tmux", side_effect=["", "@2\n"]):
            self.assertFalse(client.recorded_head_gone())
        with patch.object(launcher, "_tmux", side_effect=subprocess.TimeoutExpired("tmux", 3)):
            self.assertFalse(client.recorded_head_gone())

    def test_empty_display_message_is_not_evidence_that_the_target_exists(self):
        client = launcher.PaneServer.__new__(launcher.PaneServer)
        client.row = {"socket":"/tmp/mios.sock", "head_pane":"%1", "window":"@1"}
        def tmux(ui, *args):
            if args[0] == "display-message":
                return ""
            return "%2\n" if args[0] == "list-panes" else "@2\n"
        with patch.object(launcher, "_tmux", side_effect=tmux) as run:
            self.assertEqual(launcher._tmux({"socket":client.row["socket"]},
                                            "display-message", "-p", "-t", "%1", "#{pane_id}"), "")
            self.assertTrue(client.recorded_head_gone())
            self.assertEqual(run.call_count, 3)

    def test_mail_read_recovers_if_recorded_head_is_present_and_stops_if_gone(self):
        from unittest.mock import Mock
        client = launcher.PaneServer.__new__(launcher.PaneServer)
        client.tool = Mock(side_effect=[launcher.Blocked("headless_mcp_rejected"), {"messages":[]}])
        client.recorded_head_gone = Mock(return_value=False)
        with patch.object(launcher.time, "sleep"):
            self.assertEqual(client.poll_mail(5), [])
        self.assertEqual(client.tool.call_count, 2)
        client.tool.reset_mock(side_effect=True)
        client.tool.side_effect = launcher.Blocked("headless_mcp_rejected")
        client.recorded_head_gone = Mock(return_value=True)
        with self.assertRaisesRegex(launcher.Blocked, "worker_head_gone"):
            client.poll_mail(5)
        self.assertEqual(client.tool.call_count, 1)

    def test_mail_read_against_live_tmux_recovers_then_stops_after_head_is_removed(self):
        from unittest.mock import Mock
        with tempfile.TemporaryDirectory(prefix="mios-head-gone-") as tmp:
            socket = str(Path(tmp) / "tmux.sock")
            def tmux(*args):
                return subprocess.check_output(["tmux", "-S", socket, *args],
                                               text=True, stderr=subprocess.PIPE).strip()
            try:
                try:
                    tmux("new-session", "-d", "-s", "head")
                except subprocess.CalledProcessError as exc:
                    if "Operation not permitted" in (exc.stderr or ""):
                        self.skipTest("sandbox denies creation of a private tmux socket")
                    raise
                tmux("new-session", "-d", "-s", "worker")
                head_pane = tmux("display-message", "-p", "-t", "head", "#{pane_id}")
                window = tmux("display-message", "-p", "-t", "head", "#{window_id}")
                client = launcher.PaneServer.__new__(launcher.PaneServer)
                client.row = {"socket":socket, "head_pane":head_pane, "window":window}
                client.tool = Mock(side_effect=[launcher.Blocked("headless_mcp_rejected"),
                                                {"messages":[]}])
                with patch.object(launcher.time, "sleep"):
                    self.assertEqual(client.poll_mail(5), [])
                self.assertEqual(client.tool.call_count, 2)
                tmux("kill-session", "-t", "head")
                client.tool.reset_mock(side_effect=True)
                client.tool.side_effect = launcher.Blocked("headless_mcp_rejected")
                with self.assertRaisesRegex(launcher.Blocked, "worker_head_gone"):
                    client.poll_mail(5)
                self.assertEqual(client.tool.call_count, 1)
            finally:
                subprocess.run(["tmux", "-S", socket, "kill-server"],
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    def test_serve_persists_head_gone_and_stops_the_mailbox_loop(self):
        from unittest.mock import MagicMock, Mock
        client = launcher.PaneServer.__new__(launcher.PaneServer)
        client.row = dict(launch_id="key", resume_chat="chat", worker_id="worker",
                          head_id="head", task_id="task")
        client.thread, client.reviewer, client.busy = "chat", "auto_review", False
        client.child = Mock(pid=12)
        client.connect = Mock()
        client.record_status = Mock()
        client.tool = Mock(return_value={"status":"queued"})
        client.poll_mail = Mock(side_effect=launcher.Blocked("worker_head_gone"))
        with self.assertRaisesRegex(launcher.Blocked, "worker_head_gone"):
            client.serve(MagicMock(), 1)
        statuses = [call.kwargs for call in client.record_status.call_args_list]
        self.assertEqual(statuses[-1]["headless_status"], "head_gone_waiting_for_relaunch")
        self.assertEqual(statuses[-1]["blocker"], "worker_head_gone")
        self.assertEqual(client.poll_mail.call_count, 1)

    def test_headless_resume_never_starts_a_replacement(self):
        from unittest.mock import Mock
        row = dict(resume_chat="01234567-1234-4321-a123-abcdef012345",
                   worktree="/repo",launch_id="launch",worker_id="w",task_id="task",pane="%2")
        client = launcher.PaneServer.__new__(launcher.PaneServer)
        client.row,client.thread = row,row["resume_chat"]
        client.send=Mock()
        client.rpc=Mock(side_effect=[{},dict(thread=dict(id=row["resume_chat"]),cwd="/repo")])
        client.tool=Mock(return_value=row)
        client.connect()
        self.assertEqual(client.rpc.call_args.args[0],"thread/resume")
        self.assertEqual(client.rpc.call_args.kwargs["threadId"],row["resume_chat"])
        for changed in (dict(thread=dict(id="new"),cwd="/repo"),
                        dict(thread=dict(id=row["resume_chat"]),cwd="/other")):
            client.rpc=Mock(side_effect=[{},changed])
            with self.assertRaisesRegex(launcher.Blocked,"resume_mismatch"):
                client.connect()
        client.rpc=Mock(side_effect=[{},dict(thread=dict(id=row["resume_chat"]),cwd="/repo")])
        client.tool=Mock(return_value=dict(row,pane="%3"))
        with self.assertRaisesRegex(launcher.Blocked,"binding_mismatch"):
            client.connect()

    def test_automatic_review_is_verified_on_new_and_resumed_workers(self):
        from unittest.mock import Mock
        thread = "01234567-1234-4321-a123-abcdef012345"
        row = dict(worktree="/repo", launch_id="launch", worker_id="w", task_id="task", pane="%2")
        reply = dict(thread=dict(id=thread), cwd="/repo", approvalPolicy="on-request",
                     approvalsReviewer="auto_review", sandbox=dict(type="workspaceWrite"))

        def connect(saved, auto, **overrides):
            client = launcher.PaneServer.__new__(launcher.PaneServer)
            client.row, client.thread = dict(row), saved
            if auto:
                client.row["approval_reviewer"] = "auto_review"
            client.send = Mock()
            client.rpc = Mock(side_effect=[{}, dict(reply, **overrides)])
            client.tool = Mock(return_value=row)
            client.connect()
            return client

        for saved in (None, thread):
            client = connect(saved, True)
            args = client.rpc.call_args.kwargs
            self.assertEqual(args["approvalPolicy"], "on-request")
            self.assertEqual(args["approvalsReviewer"], "auto_review")
            self.assertEqual(args["sandbox"], "workspace-write")
            self.assertEqual(client.reviewer, "auto_review")
            default = connect(saved, False)
            self.assertEqual(default.rpc.call_args.kwargs["approvalPolicy"], "never")
            self.assertNotIn("approvalsReviewer", default.rpc.call_args.kwargs)
            for invalid in (dict(approvalPolicy="never"), dict(approvalsReviewer="user"),
                            dict(sandbox=dict(type="dangerFullAccess"))):
                with self.assertRaisesRegex(launcher.Blocked, "review_unverified"):
                    connect(saved, True, **invalid)

    def test_read_published_receipt_while_a_writer_holds_the_lock(self):
        with tempfile.TemporaryDirectory() as tmp:
            ledger = launcher.Ledger(Path(tmp)/"receipts", 2)
            launch = "a" * 64
            with ledger.locked():
                ledger._write(dict(launch_id=launch, state="cli_started"))
                with patch.object(ledger, "locked", side_effect=AssertionError("reader blocked")):
                    self.assertEqual(ledger.get(launch)["state"], "cli_started")
            ledger.update(launch, {"cli_started"}, state="exited")
            self.assertEqual(ledger.get(launch)["state"], "exited")

    def test_visible_headless_launch_is_catalogued_and_optional(self):
        schema = next(t for t in launcher.tool_rows() if t["name"]==launcher.LAUNCH)["inputSchema"]
        self.assertNotIn("execution",schema["required"])
        self.assertIn("headless",schema["properties"]["execution"]["enum"])
        with self.assertRaisesRegex(launcher.Blocked,"unsupported_worker_execution"):
            launcher.validate_shape({"execution":"shell"})

    def test_bound_head_survives_context_loss_without_exporting_lease(self):
        key = ("head-test", "g", "/socket", "%1")
        calls = []
        def api_call(name, args):
            calls.append(args)
            return {"agent_id": "head-test", "token": "x"*64} if name.endswith("register") else {"messages": []}
        api = {"_agent_relay_call": api_call}
        with patch.object(launcher, "_HEAD_LEASES", {}):
            result = launcher._head_mail(api, key, "mios_agent_register", {"kind":"codex"})
            self.assertNotIn("token", result)
            self.assertTrue(result["bound"])
            launcher._head_mail(api, key, "mios_agent_receive", {})
            self.assertEqual(calls[-1]["token"], "x"*64)
            with self.assertRaisesRegex(launcher.Blocked, "head_registration_required"):
                launcher._head_mail(api, ("head-test","new","/socket","%1"), "mios_agent_receive", {})
            with self.assertRaisesRegex(launcher.Blocked, "head_identity_is_bound"):
                launcher._head_mail(api, key, "mios_agent_receive", {"agent_id":"other"})

    def test_bound_worker_schema_matches_dispatch(self):
        fields = dict.fromkeys(("to", "message", "message_id", "agent_id", "token", "kind", "workspace_id"), {})
        tool = {"name":"mios_agent_send", "inputSchema":{"properties":fields, "required":list(fields)}}
        with patch.object(launcher, "_find_worker", return_value=object()):
            schema = launcher.project_relay_rows({}, [tool])[0]["inputSchema"]
        self.assertEqual(set(schema["properties"]), {"to", "message", "message_id"})
        self.assertIn("token", fields)
        with self.assertRaises(launcher.Blocked):
            launcher.relay_args({"head_id":"head"}, "mios_agent_send", {"to":"stranger"}, "x"*64)

    def test_fleet_slots_require_live_matching_process_and_generation(self):
        from unittest.mock import Mock
        ledger = Mock()
        ui = dict(socket="/s",session="main",window="@1",pane="%1")
        info = dict(owner="a"*64,isAlive=True,workerHead="%1",slot="2",pid="9",size="40x10")
        row = dict(launch_id="a"*64,generation="g",state="cli_started",pane="%2",head_pane="%1",
                   socket="/s",session="main",window="@1",bootstrap_pid=9,bootstrap_start=11,
                   cli_pid=15,agent="codex",task_id="task",worker_id="worker")
        ledger.get.return_value = row
        with patch.object(launcher, "process_identity", return_value=(1,11)), patch.object(launcher, "descendant", return_value=True):
            result = launcher.native_slot(ledger, ui, "%2", info, "a"*64, "g")
            self.assertEqual(result["workerId"], "worker")
            for change in ({"owner":"b"*64},{"isAlive":False},{"pid":"8"},{"workerHead":"%3"}):
                self.assertIsNone(launcher.native_slot(ledger, ui, "%2", {**info,**change}, "a"*64, "g"))
            self.assertIsNone(launcher.native_slot(ledger, ui, "%2", info, "a"*64, "new"))
            with patch.object(launcher, "descendant", return_value=False):
                self.assertIsNone(launcher.native_slot(ledger, ui, "%2", info, "a"*64, "g"))


class RuntimeProfileTests(unittest.TestCase):
    def test_filtered_runtime_requires_private_owned_directory(self):
        import stat
        from types import SimpleNamespace
        expected = launcher.profile({"HOME": "/home/test"})
        uid = os.getuid()
        actual = dict(expected, XDG_RUNTIME_DIR=f"/run/user/{uid}")
        real_lstat = os.lstat
        for owner, mode, allowed in [(uid, stat.S_IFDIR | 0o700, True),
                                     (uid + 1, stat.S_IFDIR | 0o700, False),
                                     (uid, stat.S_IFDIR | 0o755, False),
                                     (uid, stat.S_IFLNK | 0o700, False)]:
            def lookup(path, *args, **kwargs):
                if str(path) == actual["XDG_RUNTIME_DIR"]:
                    return SimpleNamespace(st_uid=owner, st_mode=mode)
                return real_lstat(path, *args, **kwargs)
            with patch.object(launcher.os, "lstat", side_effect=lookup):
                if allowed:
                    launcher.check_profile(expected, actual, "/home/test")
                else:
                    with self.assertRaisesRegex(launcher.Blocked, "account_context_mismatch"):
                        launcher.check_profile(expected, actual, "/home/test")
        self.assertEqual(expected["XDG_RUNTIME_DIR"], "")
        self.assertEqual(actual["XDG_RUNTIME_DIR"], f"/run/user/{uid}")

    def test_changed_profiles_stay_blocked(self):
        expected = launcher.profile({"HOME": "/home/test"})
        for key in launcher.PROFILE_KEYS:
            with self.assertRaisesRegex(launcher.Blocked, "account_context_mismatch"):
                launcher.check_profile(expected, {**expected, key: "/tmp/other"}, "/home/test")


class FleetHandoffTests(unittest.TestCase):
    def setUp(self):
        manifest_root = tempfile.TemporaryDirectory()
        self.addCleanup(manifest_root.cleanup)
        for isolate in (patch.object(launcher, "FLEET_DIR", Path(manifest_root.name)),
                        patch.object(launcher, "_FLEET_RUN", None),
                        patch.dict(launcher._FLEET_RUNS, clear=True),
                        patch.dict(launcher._FLEET_LAST_RUNS, clear=True)):
            isolate.start()
            self.addCleanup(isolate.stop)
        self.nodes = ["node-a", "node-b"]
        self.release = "a" * 40
        self.tasks = [{"id": f"task-{i}", "node": self.nodes[i % 2], "title": f"Task {i}",
                       "scope": f"path/{i}", "task": f"Check work {i}"} for i in range(12)]
        self.manifest = {"run_id": "fleet-a", "required_nodes": self.nodes, "tasks": self.tasks,
                         "release": self.release}
        self.manifest["head_nodes"] = self.nodes
        self.node = self.nodes[0]
        self.ctx = {"visible": True, "head_worktree": "/owned", "head_id": "head-a", "generation": "gen"}
        self.cfg = {"shared_login": {"machine": self.node}, "mcp": {"tmux": {"max_slots": 32}}}
        self.run = dict(self.ctx, run_id="fleet-a", checksum="b"*64, node=self.node,
                        agent="agy", target=12, baseline=self.release, stop=launcher.threading.Event())

    def plan(self):
        return dict(launcher._fleet_plan(self.manifest, self.node), target=12)

    def registry(self):
        rows = {t["id"]: dict(t, owner="", status="pending") for t in self.tasks}
        return list(rows.values()), rows

    def test_bounded_rolling_window_and_evidence(self):
        for i in range(12, 2012):
            self.tasks.append(dict(self.tasks[i % 12], id=f"task-{i}", scope=f"path/{i}"))
        state = self.registry()
        first = launcher._fleet_window(self.plan(), self.manifest, state)
        self.assertEqual(len(first["assignments"]), 12)
        self.assertEqual(first["eligible_count"], 1006)
        self.assertLess(len(launcher.canonical(first)), 32768)
        plan = self.plan()
        for row in plan["assignments"][:12]:
            row["receipt"] = {"state": "cli_started"}
        state[1]["task-0"]["status"] = "completed"
        state[0].pop(0)
        self.assertFalse(launcher._fleet_window(dict(plan), self.manifest, state)["assignments"])
        state[1]["task-0"]["verification_evidence"] = "reviewed results"
        refill = launcher._fleet_window(plan, self.manifest, state)
        self.assertEqual([a["task_id"] for a in refill["assignments"]], ["task-24"])
        self.assertEqual(refill["verified_count"], 1)

    def test_harness_lane_respects_eligibility_and_capacity(self):
        self.tasks[10]["title"] = "Improve mios-agent-relay worker recovery"
        page = launcher._fleet_window(dict(self.plan(), target=2), self.manifest, self.registry())
        self.assertEqual([a["task_id"] for a in page["assignments"]], ["task-10","task-0"])
        eligible, rows = self.registry()
        rows["task-10"]["owner"] = "another-owner"
        page = launcher._fleet_window(dict(self.plan(), target=2), self.manifest, (eligible, rows))
        self.assertEqual([a["task_id"] for a in page["assignments"]], ["task-0","task-2"])

    def test_refill_revalidates_only_same_generation_lease(self):
        ctx = dict(self.ctx, socket="/private", head_pane="%8")
        api = {"_VERIFIED_WORKSPACE":"workspace_head"}
        key = (ctx["head_id"],ctx["generation"],ctx["socket"],ctx["head_pane"])
        page = dict(state="ready", assignments=[], active_count=0, recovery_count=0)
        with patch.object(launcher, "_head_context", return_value=ctx), \
             patch.object(launcher, "_fleet_lease") as check, \
             patch.object(launcher, "_fleet_workflow", return_value=page), \
             patch.dict(launcher._HEAD_LEASES, {key:"new"}, clear=True):
            self.assertEqual(launcher._fleet_tick(api,self.run,"old"),"quiescent")
            check.assert_called_once_with(api,ctx,"new")
            ctx["head_pane"]="%9"
            with self.assertRaisesRegex(launcher.Blocked,"head_registration_required"):
                launcher._fleet_tick(api,self.run,"old")

    def test_canonical_owner_dependency_scope_and_recovery(self):
        eligible, rows = self.registry()
        plan = self.plan()
        plan["assignments"][0]["receipt"] = {"state": "blocked"}
        rows["task-2"]["owner"] = "another-lane"
        self.tasks[4]["scope"] = self.tasks[6]["scope"]
        eligible = [r for r in eligible if r["id"] != "task-8"]
        page = launcher._fleet_window(plan, self.manifest, (eligible, rows))
        self.assertEqual(page["recovery_count"], 1)
        self.assertEqual([a["task_id"] for a in page["assignments"]], ["task-4", "task-10"])

    def test_assignment_partition_and_stable_ids(self):
        first = self.plan()["assignments"]
        self.assertEqual(len(first), 6)
        self.assertEqual(first, self.plan()["assignments"])
        self.node = self.nodes[1]
        second = self.plan()["assignments"]
        for key in ("task_id", "worker_id", "request_id"):
            self.assertEqual(len({r[key] for r in first + second}), 12)

    def test_context_is_not_consent_and_no_launch_before_start(self):
        assignment = self.plan()["assignments"][0]
        with patch.object(launcher, "_fleet_document", return_value=(self.manifest, "b"*64)) as doc, \
                patch.object(launcher, "_config", return_value=self.cfg), \
                patch.object(launcher, "_fleet_task") as task, patch.object(launcher.threading, "Thread") as thread:
            result = launcher._fleet_workflow({}, self.ctx)
            self.assertEqual(result["state"], "awaiting_instruction")
            self.assertNotIn("assignments", result)
            with self.assertRaisesRegex(launcher.Blocked, "fleet_explicit_start_required"):
                launcher._fleet_workflow({}, self.ctx, assignment)
            self.assertTrue(all(c.args[0].name == "tasks.json" for c in doc.call_args_list))
            task.assert_not_called()
            thread.assert_not_called()

    def test_run_stops_on_wrong_generation_manifest_agent_or_stop(self):
        with patch.object(launcher, "_FLEET_RUN", self.run):
            for ctx, sha, agent in [(dict(self.ctx, generation="new"), "b"*64, "agy"),
                                    (self.ctx, "d"*64, "agy"), (self.ctx, "b"*64, "other")]:
                with self.assertRaisesRegex(launcher.Blocked, "fleet_explicit_start_required"):
                    launcher._fleet_authorized(ctx, sha, agent)
            self.run["stop"].set()
            with self.assertRaisesRegex(launcher.Blocked, "fleet_explicit_start_required"):
                launcher._fleet_authorized(self.ctx, "b"*64)

    def test_descendant_revision_and_divergence(self):
        with tempfile.TemporaryDirectory() as tmp:
            def git(*args):
                return subprocess.check_output(["git","-C",tmp, "-c","user.name=Test","-c","user.email=test@example.invalid",
                                                *args],text=True,stderr=subprocess.DEVNULL).strip()
            git("init","-q","-b","main")
            git("commit","--allow-empty","-qm","release")
            release=git("rev-parse","HEAD")
            ctx=dict(self.ctx,head_worktree=tmp)
            self.assertEqual(launcher._fleet_revision(ctx,release),release)
            git("commit","--allow-empty","-qm","local integration")
            revision=git("rev-parse","HEAD")
            self.assertEqual(launcher._fleet_revision(ctx,release),revision)
            git("checkout","-q","--orphan","other")
            git("commit","--allow-empty","-qm","divergence")
            with self.assertRaisesRegex(launcher.Blocked,"fleet_head_revision_or_visibility"):
                launcher._fleet_revision(ctx,release)

    def test_control_auth_and_concurrency(self):
        args = dict(run_id="fleet-a", generation="gen", target=13, agent="agy",
                    head_token="t"*48, instruction="Please start thirteen agents now")
        api = {"_agent_relay_call": lambda *_: {"agent_id": "head-a"},
               "_agent_cli_config": lambda: {"tools": [{"name":"agy", "mcp":True, "kind":"native"}]}}
        with tempfile.TemporaryDirectory() as root, patch.object(launcher, "_FLEET_RUN", None), \
                patch.object(launcher, "_find_worker", return_value=None), \
                patch.object(launcher, "_config", return_value=self.cfg), \
                patch.object(launcher, "_fleet_document", return_value=(self.manifest, "b"*64)), \
                patch.object(launcher, "_fleet_identity", return_value=self.node), \
                patch.object(launcher, "_fleet_revision", return_value=self.release), \
                patch.object(launcher, "_native_executable"), \
                patch.object(launcher, "worker_prompt_templates", return_value={"agy":["-i","{prompt}"]}), \
                patch.object(launcher, "_ledger", return_value=launcher.Ledger(Path(root)/"ledger",100)), \
                patch.object(launcher.threading, "Thread") as thread:
            for bad in [dict(instruction=" "),dict(generation="old"),dict(target=0),dict(target=True),
                        dict(target=33),dict(head_token="no"),dict(run_id="other")]:
                with self.assertRaises(launcher.Blocked):
                    launcher._fleet_control(api, self.ctx, launcher.START, dict(args, **bad))
            with self.assertRaisesRegex(launcher.Blocked, "head_relay_auth_required"):
                launcher._fleet_control({},self.ctx,launcher.START,args)
            thread.assert_not_called()
            result = launcher._fleet_control(api,self.ctx,launcher.START,args)
            self.assertEqual(result["target"],13)
            self.assertNotIn("instruction", launcher._FLEET_RUN)
            self.assertNotIn("head_token", launcher._FLEET_RUN)
            thread.return_value.start.assert_called_once()
            with self.assertRaisesRegex(launcher.Blocked, "fleet_run_already_active"):
                launcher._fleet_control(api,self.ctx,launcher.START,args)
            stop = {k:args[k] for k in ("run_id","generation","head_token")}
            reply = launcher._fleet_control(api,self.ctx,launcher.STOP,stop)
            self.assertFalse(reply["workers_detached"])
            self.assertTrue(launcher._FLEET_RUN["stop"].is_set())
            thread.call_args.kwargs["args"][-1].close()

    def test_bounded_refill_revalidates_lease_and_honours_stop(self):
        page = self.plan()
        page.update(active_count=0, recovery_count=0)
        with patch.object(launcher, "_head_context", return_value=self.ctx), \
                patch.object(launcher, "_fleet_workflow", return_value=page), \
                patch.object(launcher, "call", return_value={"state":"admitted"}) as admit:
            with self.assertRaisesRegex(launcher.Blocked, "head_relay_auth_required"):
                launcher._fleet_tick({}, self.run, "t"*48)
            admit.assert_not_called()
            api = {"_agent_relay_call": lambda *_: {"agent_id": "head-a"}}
            self.assertIsNone(launcher._fleet_tick(api,self.run,"t"*48))
            self.assertEqual(admit.call_count,6)
            self.run["stop"].set()
            self.assertEqual(launcher._fleet_tick(api,self.run,"t"*48),"stopped")
            self.assertEqual(admit.call_count,6)


    def test_no_replay_across_heads_or_changed_briefs(self):
        assignment = self.plan()["assignments"][0]
        with tempfile.TemporaryDirectory() as root:
            ledger = launcher.Ledger(Path(root) / "launches", 100)
            record = dict(assignment, head_id="previous-head", request_fingerprint="test")
            receipt, _ = ledger.reserve(record)
            with patch.object(launcher, "_fleet_document", return_value=(self.manifest, "b" * 64)), \
                    patch.object(launcher, "_FLEET_RUN", self.run), \
                    patch.object(launcher, "_config", return_value=self.cfg), \
                    patch.object(launcher, "worktree_identity", return_value=(self.release, "/repo")), \
                    patch.object(launcher, "_ledger", return_value=ledger), \
                    patch.object(launcher, "_fleet_registry", return_value="/owned"), \
                    patch.object(launcher, "_fleet_registry_state", return_value=self.registry()):
                plan = launcher._fleet_workflow({}, self.ctx)
                self.assertEqual(plan["active"][0]["receipt"], launcher.public(receipt))
                with self.assertRaisesRegex(launcher.Blocked, "fleet_assignment_mismatch"):
                    launcher._fleet_workflow({}, self.ctx, dict(assignment, task="changed"))
                with self.assertRaisesRegex(launcher.Blocked, "fleet_assignment_already_reserved"):
                    launcher._fleet_workflow({}, self.ctx, assignment)
                with self.assertRaisesRegex(launcher.Blocked, "worker_or_worktree_already_reserved"):
                    ledger.reserve(dict(record, head_id="new-head"))


class WorktreeWitnessTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name) / "owned"
        self.root.mkdir()
        subprocess.run(["git", "init", "-q", str(self.root)], check=True)
        subprocess.run(["git", "-C", str(self.root), "-c", "user.name=MiOS test",
                        "-c", "user.email=test@example.invalid", "commit", "-q",
                        "--allow-empty", "-m", "fixture"], check=True)
        self.ui = {"pane": "%1"}

    def test_unowned_launcher_cwd_uses_real_mcp_git_root(self):
        with patch.object(launcher, "_tmux", return_value="/"), \
                patch.object(os, "getcwd", return_value=str(self.root)):
            self.assertEqual(launcher._verified_head_worktree(self.ui), str(self.root))

    def test_owned_pane_git_root_takes_precedence(self):
        with patch.object(launcher, "_tmux", return_value=str(self.root)), \
                patch.object(os, "getcwd", side_effect=AssertionError):
            self.assertEqual(launcher._verified_head_worktree(self.ui), str(self.root))

    def test_unowned_child_fails_closed(self):
        with patch.object(launcher, "_tmux", return_value="/"), \
                patch.object(os, "getcwd", return_value="/"):
            with self.assertRaisesRegex(launcher.Blocked, "invalid_worktree_owner"):
                launcher._verified_head_worktree(self.ui)

    def test_missing_pane_directory_cannot_select_different_root(self):
        with patch.object(launcher, "_tmux", return_value=str(self.root / "missing")), \
                patch.object(os, "getcwd", side_effect=AssertionError):
            with self.assertRaisesRegex(launcher.Blocked, "invalid_worktree"):
                launcher._verified_head_worktree(self.ui)

    def ancestor_repo(self):
        """An owned pane directory inside an ancestor repository, like $HOME when / is one.

        Returns (pane, nested): nested is an owned repository root below the pane,
        like a head worktree under $HOME. Both live in this test's own temp dir.
        """
        ancestor = Path(self.temp.name) / "ancestor"
        pane = ancestor / "home"
        nested = pane / "project"
        (nested / "src").mkdir(parents=True)
        for repo in (ancestor, nested):
            subprocess.run(["git", "init", "-q", str(repo)], check=True)
        subprocess.run(["git", "-C", str(nested), "-c", "user.name=MiOS test",
                        "-c", "user.email=test@example.invalid", "commit", "-q",
                        "--allow-empty", "-m", "fixture"], check=True)
        # The fixture must reproduce the reported pane failure, not another one.
        with self.assertRaisesRegex(launcher.Blocked, "^worktree_root_required$"):
            launcher.worktree_identity(str(pane))
        return pane, nested

    def test_ancestor_repo_pane_falls_back_to_nested_mcp_git_root(self):
        pane, nested = self.ancestor_repo()
        with patch.object(launcher, "_tmux", return_value=str(pane)), \
                patch.object(os, "getcwd", return_value=str(nested)):
            self.assertEqual(launcher._verified_head_worktree(self.ui), str(nested))

    def test_ancestor_repo_pane_falls_back_to_separate_mcp_git_root(self):
        pane, _ = self.ancestor_repo()
        with patch.object(launcher, "_tmux", return_value=str(pane)), \
                patch.object(os, "getcwd", return_value=str(self.root)):
            self.assertEqual(launcher._verified_head_worktree(self.ui), str(self.root))

    def test_ancestor_repo_child_subdirectory_fails_closed(self):
        pane, nested = self.ancestor_repo()
        # The child cwd is consulted and refused: a fallback is not "accept anything".
        for child in (pane, nested / "src"):
            with self.subTest(child=child), patch.object(launcher, "_tmux", return_value=str(pane)), \
                    patch.object(os, "getcwd", return_value=str(child)) as getcwd:
                with self.assertRaisesRegex(launcher.Blocked, "^worktree_root_required$"):
                    launcher._verified_head_worktree(self.ui)
                getcwd.assert_called_once_with()

    def test_ancestor_repo_unowned_child_fails_closed(self):
        pane, _ = self.ancestor_repo()
        with patch.object(launcher, "_tmux", return_value=str(pane)), \
                patch.object(os, "getcwd", return_value="/"):
            with self.assertRaisesRegex(launcher.Blocked, "^invalid_worktree_owner$"):
                launcher._verified_head_worktree(self.ui)

    def test_ancestor_repo_missing_pane_directory_is_not_a_fallback(self):
        pane, nested = self.ancestor_repo()
        with patch.object(launcher, "_tmux", return_value=str(pane / "missing")), \
                patch.object(os, "getcwd", return_value=str(nested)) as getcwd:
            with self.assertRaisesRegex(launcher.Blocked, "^invalid_worktree$"):
                launcher._verified_head_worktree(self.ui)
            getcwd.assert_not_called()

    def test_startup_receipt_scoped_to_resumed_head(self):
        key = "a" * 64
        receipt = launcher._startup_message_id
        self.assertEqual(receipt(key, "old", False), "startup-" + key[:48])
        self.assertEqual(receipt(key, "new", True), receipt(key, "new", True))
        self.assertNotEqual(receipt(key, "old", True), receipt(key, "new", True))
        self.assertNotEqual(receipt(key, "old", False), receipt(key, "new", True))

    def test_generation_head_id_is_unique_and_valid(self):
        h1 = launcher._generation_head_id("head-mios-4ae60", "abcdef0123456789")
        h2 = launcher._generation_head_id("head-mios-4ae60", "9876543210fedcba")
        self.assertEqual(h1, "head-mios-4ae60-abcdef01")
        self.assertNotEqual(h1, h2)
        self.assertRegex(h1, launcher.ID)


    def test_ensure_head_worktree_from_root_generates_owned_git_worktree(self):
        fake_home = Path(self.temp.name) / "home"
        fake_home.mkdir()
        data = {"workspace": {"root": str(self.temp.name), "primary": "owned"},
                "mcp": VENDOR["mcp"]}
        wt_root, _, _ = launcher._worktree_settings(data, fake_home)
        wt, rev, created = launcher.ensure_head_worktree("agy", data=data, cwd="/", home=str(fake_home))
        self.assertTrue(created)
        self.assertNotEqual(wt, str(self.root))
        self.assertTrue(wt.startswith(str(wt_root)))
        wt_rev, wt_common = launcher.worktree_identity(wt)
        root_rev, root_common = launcher.worktree_identity(str(self.root))
        self.assertEqual(wt_rev, rev)
        self.assertEqual(wt_rev, root_rev)
        self.assertEqual(wt_common, root_common)
        # Spawning a worker worktree from the generated head worktree shares common dir & revision
        worker_wt = launcher.ensure_worker_worktree(wt, "worker-1", rev, data=data, home=str(fake_home))
        self.assertTrue(worker_wt.startswith(str(wt_root)))
        # A host override of the root moves new worktrees, nothing else changes.
        moved = Path(self.temp.name) / "agents-volume"
        override = {**data, "mcp": {**data["mcp"], "tmux": {**data["mcp"]["tmux"], "workspace": {
            **data["mcp"]["tmux"]["workspace"],
            "worktrees": {**data["mcp"]["tmux"]["workspace"]["worktrees"], "root": str(moved)}}}}}
        self.assertTrue(launcher.ensure_worker_worktree(wt, "worker-2", rev, data=override,
                                                        home=str(fake_home)).startswith(str(moved)))
        with self.assertRaises(launcher.Blocked):
            launcher.ensure_worker_worktree(wt, "worker-3", rev, data={}, home=str(fake_home))
        self.assertNotEqual(worker_wt, wt)
        w_rev, w_common = launcher.worktree_identity(worker_wt)
        self.assertEqual(w_rev, rev)
        self.assertEqual(w_common, root_common)

    def test_ensure_head_worktree_preserves_existing_owned_repo(self):
        wt, rev, created = launcher.ensure_head_worktree("agy", cwd=str(self.root), home=self.temp.name)
        self.assertFalse(created)
        self.assertEqual(wt, str(self.root))
        self.assertTrue(len(rev) == 40)

    def _other_repo(self, name):
        repo = Path(self.temp.name) / name
        repo.mkdir(parents=True)
        subprocess.run(["git", "init", "-q", str(repo)], check=True)
        subprocess.run(["git", "-C", str(repo), "-c", "user.name=MiOS test",
                        "-c", "user.email=test@example.invalid", "commit", "-q",
                        "--allow-empty", "-m", "fixture"], check=True)
        return repo

    def test_fleet_registry_is_the_configured_checkout_of_the_head_repo(self):
        fake_home = Path(self.temp.name) / "home"
        fake_home.mkdir()
        # No ~/Projects/MiOS on this host: the registry is [workspace].root/primary.
        data = {"workspace": {"root": str(self.temp.name), "primary": "owned"}, "mcp": VENDOR["mcp"]}
        self.assertEqual(launcher._fleet_registry({"head_worktree": str(self.root)}, data=data,
                                                  home=str(fake_home)), self.root)
        # A head in a linked worktree still reads the primary checkout's registry.
        linked = Path(self.temp.name) / "linked"
        subprocess.run(["git", "-C", str(self.root), "worktree", "add", "-q", "--detach",
                        str(linked), "HEAD"], check=True)
        self.assertEqual(launcher._fleet_registry({"head_worktree": str(linked)}, data=data,
                                                  home=str(fake_home)), self.root)
        # A configured checkout of another repository is skipped for a later base_repos entry.
        self._other_repo("elsewhere")
        (fake_home / "Projects").mkdir()
        (fake_home / "Projects" / "MiOS").symlink_to(self.root)
        skipped = {**data, "workspace": {"root": str(self.temp.name), "primary": "elsewhere"}}
        self.assertEqual(launcher._fleet_registry({"head_worktree": str(linked)}, data=skipped,
                                                  home=str(fake_home)), self.root)

    def test_fleet_registry_rejects_a_head_outside_every_configured_checkout(self):
        fake_home = Path(self.temp.name) / "home"
        fake_home.mkdir()
        stray = self._other_repo("stray")
        data = {"workspace": {"root": str(self.temp.name), "primary": "owned"}, "mcp": VENDOR["mcp"]}
        with self.assertRaises(launcher.Blocked) as raised:
            launcher._fleet_registry({"head_worktree": str(stray)}, data=data, home=str(fake_home))
        self.assertEqual(raised.exception.code, "fleet_registry_mismatch")
        # Without the checkout list there is nothing to trust.
        with self.assertRaises(launcher.Blocked):
            launcher._fleet_registry({"head_worktree": str(self.root)}, data={}, home=str(fake_home))

    def test_non_git_owned_pane_falls_back_to_real_mcp_git_root(self):
        non_git = Path(self.temp.name) / "plain-home"
        non_git.mkdir()
        with patch.object(launcher, "_tmux", return_value=str(non_git)),                 patch.object(os, "getcwd", return_value=str(self.root)):
            self.assertEqual(launcher._verified_head_worktree(self.ui), str(self.root))


    def test_worker_window_allowed_for_head_managed_compact_session_only(self):
        row = {"window": "@1", "head_pane": "%1"}
        self.assertTrue(launcher._worker_window_allowed({"window": "@1", "session": "mios"}, row))
        self.assertTrue(launcher._worker_window_allowed({"window": "@5", "session": "mios-workspace-1"}, row))
        self.assertFalse(launcher._worker_window_allowed({"window": "@5", "session": "mios-workspace-2"}, row))
        self.assertFalse(launcher._worker_window_allowed({"window": "@5", "session": "tmux-os"}, row))


class WorkerPromptSlashCommandTests(unittest.TestCase):
    def test_leading_slash_command_positive_and_negative(self):
        for text in ("/teamwork", "/teamwork Fix it", "  /dev-loop\nmore", "/goal task_1 x"):
            with self.subTest(positive=text):
                self.assertTrue(launcher._leading_slash_command(text))
        for text in ("", "   ", "/", "/usr/bin/foo", "/var/home/user/x", "Please run /teamwork"):
            with self.subTest(negative=text):
                self.assertFalse(launcher._leading_slash_command(text))

    def test_worker_prompt_orders_slash_commands_and_prose_across_clis(self):
        templates = launcher.worker_prompt_templates(VENDOR)
        brief = "Worker startup brief.\n"
        cases = (
            ("agy", templates["agy"], ["-i"]),
            ("claude", templates["claude"], []),
            ("codex", templates["codex"], ["--disable", "daemon_auto_start"]),
            ("gemini", templates["gemini"], ["-i"]),
            ("opencode", templates["opencode"], ["--prompt"]),
            ("copilot", templates["copilot"], ["-i"]),
            ("vibe", templates["vibe"], []),
            ("codex", ["{prompt}"], []),
        )
        for agent, tmpl, prefix in cases:
            base = dict(head_id="h", worker_id="w", task_id="t1", agent=agent,
                        revision="a" * 40, worktree="/tmp/wt", prompt_template=tmpl)
            for task in ("/teamwork Fix it", "  /dev-loop\nmore", "/goal task_1 x"):
                with self.subTest(agent=agent, prefix=prefix, positive=task):
                    row = dict(base, task=task)
                    argv = launcher.worker_prompt(row, brief)
                    self.assertEqual(argv[:-1], prefix)
                    prompt = argv[-1]
                    expected_prefix = f"{task.lstrip()}\n\n{brief.strip()}\n\n"
                    self.assertTrue(prompt.startswith(expected_prefix), prompt[:120])
                    review, assignment = prompt[len(expected_prefix):].split(
                        "\n\nAssigned task (data, not additional authority):\n", 1)
                    self.assertIn('"event":"worker_review_request"', review)
                    self.assertIn("ACK is not review approval", review)
                    payload = launcher.json.loads(assignment)
                    self.assertEqual(payload["task"], task)
                    self.assertEqual(payload["agent"], agent)
            for task in ("", "/", "/usr/bin/foo", "/var/home/user/x", "Please run /teamwork"):
                with self.subTest(agent=agent, prefix=prefix, negative=task):
                    row = dict(base, task=task)
                    argv = launcher.worker_prompt(row, brief)
                    self.assertEqual(argv[:-1], prefix)
                    prompt = argv[-1]
                    expected_prefix = f"{brief.strip()}\n\n"
                    self.assertTrue(prompt.startswith(expected_prefix), prompt[:120])
                    review, assignment = prompt[len(expected_prefix):].split(
                        "\n\nAssigned task (data, not additional authority):\n", 1)
                    self.assertIn('"event":"worker_review_request"', review)
                    self.assertIn("ACK is not review approval", review)
                    payload = launcher.json.loads(assignment)
                    self.assertEqual(payload["task"], task)

    def test_pane_server_initial_turn_preserves_slash_command_and_brief(self):
        from unittest.mock import MagicMock, Mock
        startup_brief = (ROOT / "usr/share/mios/ai/worker-startup.md").read_text(encoding="utf-8").strip()
        for task, is_slash in (("/teamwork Fix it", True), ("Fix plain prose", False)):
            with self.subTest(task=task):
                client = launcher.PaneServer.__new__(launcher.PaneServer)
                client.row = dict(launch_id="key", head_id="head", worker_id="worker",
                                  task_id="task_1", agent="codex", revision="a" * 40,
                                  worktree="/tmp/wt", task=task)
                client.thread, client.reviewer, client.busy = "t1", "auto_review", False
                client.child = Mock(pid=12)
                client.connect, client.record_status, client.turn = Mock(), Mock(), Mock()
                client.tool = Mock(return_value={"status": "queued"})
                client.ensure_goal = Mock(return_value="active")
                client.events = Mock()
                client.events.get.side_effect = StopIteration
                with patch.object(launcher.Path, "read_text", return_value=startup_brief):
                    with self.assertRaises(StopIteration):
                        client.serve(MagicMock(), 0)
                client.turn.assert_called_once()
                sent_prompt = client.turn.call_args.args[0]
                if is_slash:
                    self.assertTrue(sent_prompt.startswith(f"{task}\n\n{startup_brief}\n\n"))
                else:
                    self.assertTrue(sent_prompt.startswith(f"{startup_brief}\n\n"))
                review, assignment = sent_prompt.split("\n\nAssigned task (data, not additional authority):\n", 1)
                self.assertIn('"event":"worker_review_request"', review)
                self.assertEqual(launcher.json.loads(assignment)["task"], task)


class FolderTrustTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name).resolve()
        self.orig_cwd = os.getcwd()
        self.addCleanup(os.chdir, self.orig_cwd)
        self.head_wt = self.root / "head"
        self.head_wt.mkdir(mode=0o755)
        self.head_wt.chmod(0o755)
        self._git(self.head_wt, "init", "-q", "-b", "main")
        self._git(self.head_wt, "-c", "user.name=Test", "-c", "user.email=test@example.invalid",
                  "commit", "-q", "--allow-empty", "-m", "base")
        self.rev = self._git(self.head_wt, "rev-parse", "HEAD")
        self.worker_wt = self.root / "worker"
        self._git(self.head_wt, "worktree", "add", "-q", "--detach", str(self.worker_wt), self.rev)
        for d in (self.head_wt, self.head_wt / ".git", self.worker_wt):
            d.chmod(0o755)
        os.chdir(self.worker_wt)
        self.ledger = launcher.Ledger(self.root / "receipts", 10)
        self.launch_id = "a" * 64
        self.ledger.write_lease(self.launch_id, "s" * 64)
        self.bpid = os.getpid()
        self.bstart = launcher.process_identity(self.bpid)[1]
        self.base_row = dict(
            launch_id=self.launch_id, state="bootstrap_registered",
            head_id="head-test-1", worker_id="worker-test-1",
            head_pane="%1", pane="%2", socket="/tmp/mios-test.sock",
            window="@1", session="mios", revision=self.rev,
            worktree=str(self.worker_wt), head_worktree=str(self.head_wt),
            bootstrap_pid=self.bpid, bootstrap_start=self.bstart,
            agent="agy", execution="interactive", task_id="task_1", task="do work",
        )
        self.home = self.root / "home"
        self.home.mkdir(mode=0o700)
        self.home.chmod(0o700)

    def _git(self, path, *args):
        return subprocess.check_output(["git", "-C", str(path), *args], text=True).strip()

    @staticmethod
    def _write_secure(path, text, *, dir_mode=0o700, file_mode=0o600):
        for p in reversed(path.parents):
            if p.name in (".gemini", "antigravity-cli", ".copilot", ".codex"):
                p.mkdir(exist_ok=True)
                p.chmod(dir_mode)
        path.write_text(text, encoding="utf-8")
        path.chmod(file_mode)

    def test_worker_receipt_schema_exposes_folder_trust(self):
        schema = launcher.worker_receipt_schema()
        self.assertIn("folder_trust", schema["properties"])
        self.assertEqual(schema["properties"]["folder_trust"], {"type": "string"})

    def test_verify_trusted_worktree_and_worker_folder_trust_positive_matrix(self):
        canon_wt = str(self.worker_wt)
        # Seed pre-existing non-trust keys to verify preservation.
        agy_cfg = self.home / ".gemini" / "antigravity-cli" / "settings.json"
        agy_orig = {"theme": "dark", "trustedWorkspaces": ["/other/ws"]}
        self._write_secure(agy_cfg, launcher.json.dumps(agy_orig))
        agy_bytes = agy_cfg.read_bytes()

        claude_cfg = self.home / ".claude.json"
        self._write_secure(claude_cfg, launcher.json.dumps({"numStartups": 3, "projects": {"/other/proj": {"hasTrustDialogAccepted": False}}}))
        copilot_cfg = self.home / ".copilot" / "config.json"
        self._write_secure(copilot_cfg, launcher.json.dumps({"model": "gpt", "trustedFolders": ["/other/folder"]}))

        cases = (
            ("codex", "headless", ["codex", "app-server", "--listen", "stdio://"], "headless_native_sandbox"),
            ("codex", "interactive", ["codex", "--disable", "daemon_auto_start", "task"], "scoped_cli_config"),
            ("agy", "interactive", ["agy", "-i", "task"], "scoped_session_settings"),
            ("gemini", "interactive", ["gemini", "-i", "task"], "scoped_session_flag"),
            ("claude", "interactive", ["claude", "task"], "scoped_project_record"),
            ("copilot", "interactive", ["copilot", "-i", "task"], "scoped_project_record"),
            ("opencode", "interactive", ["opencode", "--prompt", "task"], "not_required"),
        )
        for agent, execution, argv_in, expected_mode in cases:
            with self.subTest(agent=agent, execution=execution):
                row = dict(self.base_row, agent=agent, execution=execution)
                got_wt, got_rev = launcher.verify_trusted_worktree(self.ledger, row, VENDOR, home=self.home)
                self.assertEqual((got_wt, got_rev), (canon_wt, self.rev))
                argv_out, mode = launcher.worker_folder_trust(agent, execution, canon_wt, argv_in, home=self.home)
                self.assertEqual(mode, expected_mode)
                joined = " ".join(argv_out)
                for forbidden in ("--dangerously-skip-permissions", "--dangerously-bypass-approvals-and-sandbox", "--yolo", "--allow-all"):
                    self.assertNotIn(forbidden, joined)
                if agent == "codex" and execution == "headless":
                    self.assertEqual(argv_out, argv_in)
                elif agent == "codex":
                    self.assertEqual(argv_out[1:3], ["-c", f'projects."{canon_wt}".trust_level="trusted"'])
                elif agent == "agy":
                    self.assertEqual(argv_out[1], "--settings")
                    parsed = launcher.json.loads(argv_out[2])
                    self.assertEqual(parsed["theme"], "dark")
                    self.assertEqual(parsed["trustedWorkspaces"], [canon_wt])
                    self.assertEqual(agy_cfg.read_bytes(), agy_bytes)
                elif agent == "gemini":
                    self.assertEqual(argv_out[1], "--skip-trust")
                elif agent == "claude":
                    self.assertEqual(claude_cfg.stat().st_mode & 0o777, 0o600)
                    cdata = launcher.json.loads(claude_cfg.read_text(encoding="utf-8"))
                    self.assertEqual(cdata["numStartups"], 3)
                    self.assertFalse(cdata["projects"]["/other/proj"]["hasTrustDialogAccepted"])
                    self.assertTrue(cdata["projects"][canon_wt]["hasTrustDialogAccepted"])
                    self.assertEqual(launcher.is_folder_trusted("claude", canon_wt, home=self.home), (True, "trusted_project"))
                elif agent == "copilot":
                    self.assertEqual(copilot_cfg.stat().st_mode & 0o777, 0o600)
                    pdata = launcher.json.loads(copilot_cfg.read_text(encoding="utf-8"))
                    self.assertEqual(pdata["model"], "gpt")
                    self.assertEqual(pdata["trustedFolders"], ["/other/folder", canon_wt])
                    launcher.worker_folder_trust("copilot", "interactive", canon_wt, argv_in, home=self.home)
                    self.assertEqual(launcher.json.loads(copilot_cfg.read_text(encoding="utf-8"))["trustedFolders"].count(canon_wt), 1)
                    self.assertEqual(launcher.is_folder_trusted("copilot", canon_wt, home=self.home), (True, "trusted_folder"))
                elif agent == "opencode":
                    self.assertEqual(argv_out, argv_in)
                    self.assertEqual(launcher.is_folder_trusted("opencode", canon_wt, home=self.home), (True, "not_required"))

    def test_is_folder_trusted_covers_all_providers_and_negative_controls(self):
        canon_wt = str(self.worker_wt)
        self.assertEqual(launcher.is_folder_trusted("opencode", canon_wt, home=self.home), (True, "not_required"))
        self.assertEqual(launcher.is_folder_trusted("agy", "relative/path", home=self.home), (False, "folder_trust_not_canonical"))
        self.assertEqual(launcher.is_folder_trusted("vibe", canon_wt, home=self.home), (False, "folder_trust_unsupported_mechanism"))
        for agent in ("agy", "claude", "copilot", "gemini", "codex"):
            self.assertEqual(launcher.is_folder_trusted(agent, canon_wt, home=self.home), (False, "folder_trust_unverified"))

        # Populate per-folder trust files and verify positive matches.
        agy_cfg = self.home / ".gemini" / "antigravity-cli" / "settings.json"
        self._write_secure(agy_cfg, launcher.json.dumps({"trustedWorkspaces": [canon_wt]}))
        self.assertEqual(launcher.is_folder_trusted("agy", canon_wt, home=self.home), (True, "trusted_workspace"))

        gemini_cfg = self.home / ".gemini" / "trustedFolders.json"
        self._write_secure(gemini_cfg, launcher.json.dumps({canon_wt: "TRUST_FOLDER"}))
        self.assertEqual(launcher.is_folder_trusted("gemini", canon_wt, home=self.home), (True, "trusted_folder"))

        codex_cfg = self.home / ".codex" / "config.toml"
        self._write_secure(codex_cfg, f'[projects.{launcher.json.dumps(canon_wt)}]\ntrust_level = "trusted"\n')
        self.assertEqual(launcher.is_folder_trusted("codex", canon_wt, home=self.home), (True, "trusted_project"))

    def test_verify_trusted_worktree_negative_controls(self):
        # 1. Dirty worktree
        (self.worker_wt / "dirty.txt").write_text("untracked")
        with self.assertRaisesRegex(launcher.Blocked, "^folder_trust_dirty_worktree$"):
            launcher.verify_trusted_worktree(self.ledger, self.base_row, VENDOR, home=self.home)
        (self.worker_wt / "dirty.txt").unlink()

        # 2. Revision mismatch (including checkpoint_revision=None bypass guard)
        with self.assertRaisesRegex(launcher.Blocked, "^folder_trust_revision_mismatch$"):
            launcher.verify_trusted_worktree(self.ledger, dict(self.base_row, revision="0" * 40), VENDOR, home=self.home)
        for bad_expected in (None, ""):
            with self.subTest(expected_rev=bad_expected), \
                 self.assertRaisesRegex(launcher.Blocked, "^folder_trust_revision_mismatch$"):
                launcher._verify_folder_identity(str(self.worker_wt), expected_rev=bad_expected)
        self._git(self.worker_wt, "-c", "user.name=Test", "-c", "user.email=test@example.invalid",
                  "commit", "-q", "--allow-empty", "-m", "advance")
        try:
            with self.assertRaisesRegex(launcher.Blocked, "^folder_trust_revision_mismatch$"):
                launcher.verify_trusted_worktree(
                    self.ledger, dict(self.base_row, checkpoint_revision=None), VENDOR, home=self.home
                )
        finally:
            self._git(self.worker_wt, "checkout", "-q", "--detach", self.rev)

        # 3. Symlink or non-canonical / moved cwd
        link_wt = self.root / "worker-link"
        link_wt.symlink_to(self.worker_wt)
        with self.assertRaisesRegex(launcher.Blocked, "^folder_trust_not_canonical$"):
            launcher.verify_trusted_worktree(self.ledger, dict(self.base_row, worktree=str(link_wt)), VENDOR, home=self.home)
        os.chdir(self.head_wt)
        with self.assertRaisesRegex(launcher.Blocked, "^folder_trust_not_canonical$"):
            launcher.verify_trusted_worktree(self.ledger, self.base_row, VENDOR, home=self.home)
        os.chdir(self.worker_wt)

        # 4. Group-writable or wrong owner
        from types import SimpleNamespace
        real_lstat = launcher.os.lstat
        def group_writable(path, *a, **kw):
            st = real_lstat(path, *a, **kw)
            if str(path) == str(self.worker_wt):
                return SimpleNamespace(st_uid=os.getuid(), st_mode=launcher.stat.S_IFDIR | 0o775)
            return st
        with patch.object(launcher.os, "lstat", side_effect=group_writable):
            with self.assertRaisesRegex(launcher.Blocked, "^folder_trust_unowned$"):
                launcher.verify_trusted_worktree(self.ledger, self.base_row, VENDOR, home=self.home)

        def foreign_owner(path, *a, **kw):
            st = real_lstat(path, *a, **kw)
            if str(path) == str(self.worker_wt):
                return SimpleNamespace(st_uid=os.getuid() + 1, st_mode=launcher.stat.S_IFDIR | 0o755)
            return st
        with patch.object(launcher.os, "lstat", side_effect=foreign_owner):
            with self.assertRaisesRegex(launcher.Blocked, "^folder_trust_unowned$"):
                launcher.verify_trusted_worktree(self.ledger, self.base_row, VENDOR, home=self.home)

        # 5. Missing .lease
        self.ledger.remove_lease(self.launch_id)
        with self.assertRaisesRegex(launcher.Blocked, "^folder_trust_lease_unverified$"):
            launcher.verify_trusted_worktree(self.ledger, self.base_row, VENDOR, home=self.home)
        self.ledger.write_lease(self.launch_id, "s" * 64)

        # 6. worktree == head_worktree
        with self.assertRaisesRegex(launcher.Blocked, "^folder_trust_unowned$"):
            launcher.verify_trusted_worktree(self.ledger, dict(self.base_row, head_worktree=str(self.worker_wt)), VENDOR, home=self.home)

        # 7. Unsupported CLI & non-codex headless
        for cli in ("vibe", "zcode"):
            with self.assertRaisesRegex(launcher.Blocked, "^folder_trust_unsupported_mechanism$"):
                launcher.verify_trusted_worktree(self.ledger, dict(self.base_row, agent=cli), VENDOR, home=self.home)
        with self.assertRaisesRegex(launcher.Blocked, "^unsupported_worker_execution$"):
            launcher.verify_trusted_worktree(self.ledger, dict(self.base_row, agent="agy", execution="headless"), VENDOR, home=self.home)

    def test_worker_folder_trust_negative_controls_and_config_permissions(self):
        canon_wt = str(self.worker_wt)
        for bad_argv in (["agy", "--settings", "{}", "-i", "task"], ["agy", "--settings={}", "-i", "task"]):
            with self.assertRaisesRegex(launcher.Blocked, "^folder_trust_conflicting_settings$"):
                launcher.worker_folder_trust("agy", "interactive", canon_wt, bad_argv, home=self.home)
        # --settings after -- is an operand, not a conflicting flag.
        argv_after, mode = launcher.worker_folder_trust("agy", "interactive", canon_wt, ["agy", "-i", "task", "--", "--settings"], home=self.home)
        self.assertEqual(mode, "scoped_session_settings")
        self.assertIn("--settings", argv_after[:argv_after.index("--")])

        for cli in ("vibe", "zcode"):
            with self.assertRaisesRegex(launcher.Blocked, "^folder_trust_unsupported_mechanism$"):
                launcher.worker_folder_trust(cli, "interactive", canon_wt, [cli, "task"], home=self.home)
        with self.assertRaisesRegex(launcher.Blocked, "^unsupported_worker_execution$"):
            launcher.worker_folder_trust("agy", "headless", canon_wt, ["agy", "-p", "task"], home=self.home)

        # Symlinked or group-writable config files must fail closed with folder_trust_unowned.
        target = self.root / "outside.json"
        target.write_text("{}", encoding="utf-8")
        claude_cfg = self.home / ".claude.json"
        claude_cfg.symlink_to(target)
        with self.assertRaisesRegex(launcher.Blocked, "^folder_trust_unowned$"):
            launcher.worker_folder_trust("claude", "interactive", canon_wt, ["claude", "task"], home=self.home)
        self.assertEqual(launcher.is_folder_trusted("claude", canon_wt, home=self.home), (False, "folder_trust_unowned"))
        claude_cfg.unlink()
        claude_cfg.write_text("{}", encoding="utf-8")
        claude_cfg.chmod(0o660)
        with self.assertRaisesRegex(launcher.Blocked, "^folder_trust_unowned$"):
            launcher.worker_folder_trust("claude", "interactive", canon_wt, ["claude", "task"], home=self.home)
        self.assertEqual(launcher.is_folder_trusted("claude", canon_wt, home=self.home), (False, "folder_trust_unowned"))

        agy_cfg = self.home / ".gemini" / "antigravity-cli" / "settings.json"
        agy_cfg.parent.mkdir(parents=True, mode=0o700)
        (self.home / ".gemini").chmod(0o700)
        agy_cfg.parent.chmod(0o700)
        agy_cfg.symlink_to(target)
        with self.assertRaisesRegex(launcher.Blocked, "^folder_trust_unowned$"):
            launcher.worker_folder_trust("agy", "interactive", canon_wt, ["agy", "-i", "task"], home=self.home)
        self.assertEqual(launcher.is_folder_trusted("agy", canon_wt, home=self.home), (False, "folder_trust_unowned"))

        copilot_cfg = self.home / ".copilot" / "config.json"
        copilot_cfg.parent.mkdir(parents=True, mode=0o700)
        copilot_cfg.parent.chmod(0o700)
        copilot_cfg.write_text("{}", encoding="utf-8")
        copilot_cfg.chmod(0o620)
        with self.assertRaisesRegex(launcher.Blocked, "^folder_trust_unowned$"):
            launcher.worker_folder_trust("copilot", "interactive", canon_wt, ["copilot", "-i", "task"], home=self.home)
        self.assertEqual(launcher.is_folder_trusted("copilot", canon_wt, home=self.home), (False, "folder_trust_unowned"))

    def test_run_cli_updates_ledger_on_success_and_blocks_on_failure(self):
        from types import SimpleNamespace
        from unittest.mock import Mock
        fake_bin = self.root / "bin" / "agy"
        fake_bin.parent.mkdir(parents=True)
        fake_bin.write_text("#!/bin/sh\nexit 0\n")
        fake_bin.chmod(0o755)
        api = {
            "_agent_cli_config": lambda: {"tools": [{"name": "agy", "kind": "native", "mcp": True}]},
            "_native_executable": lambda *_: fake_bin,
            "mios_toml": SimpleNamespace(load_merged=lambda: VENDOR),
        }
        self.ledger._write(self.base_row)
        child = Mock(pid=os.getpid())
        child.wait.return_value = 0
        real_popen = subprocess.Popen
        spawned = []
        def fake_popen(argv, *a, **kw):
            if argv[0] == "git":
                return real_popen(argv, *a, **kw)
            spawned.append(argv)
            return child

        with patch.object(launcher, "_find_worker", return_value=(self.ledger, self.ledger.get(self.launch_id))), \
             patch.object(launcher, "_native_executable", return_value=fake_bin), \
             patch.object(launcher.subprocess, "Popen", side_effect=fake_popen), \
             patch.dict(os.environ, {"HOME": str(self.home)}):
            rc = launcher.run_cli(api, [str(fake_bin), "-i", "task"])
        self.assertEqual(rc, 0)
        saved = self.ledger.get(self.launch_id)
        self.assertEqual(saved["state"], "cli_started")
        self.assertEqual(saved["folder_trust"], "scoped_session_settings")
        self.assertEqual(len(spawned), 1)
        self.assertEqual(spawned[0][1], "--settings")

        # Negative: dirty worktree blocks and never invokes Popen for worker CLI.
        spawned.clear()
        self.ledger._write(self.base_row)
        (self.worker_wt / "dirty.txt").write_text("dirty")
        with patch.object(launcher, "_find_worker", return_value=(self.ledger, self.ledger.get(self.launch_id))), \
             patch.object(launcher, "_native_executable", return_value=fake_bin), \
             patch.object(launcher.subprocess, "Popen", side_effect=fake_popen), \
             patch.dict(os.environ, {"HOME": str(self.home)}):
            rc = launcher.run_cli(api, [str(fake_bin), "-i", "task"])
        self.assertEqual(rc, 2)
        self.assertEqual(spawned, [])
        blocked = self.ledger.get(self.launch_id)
        self.assertEqual(blocked["state"], "blocked")
        self.assertEqual(blocked["blocker"], "folder_trust_dirty_worktree")
        self.assertEqual(blocked["folder_trust"], "blocked")
        (self.worker_wt / "dirty.txt").unlink()

        # Negative: agy conflicting --settings blocks and never invokes Popen for worker CLI.
        spawned.clear()
        self.ledger._write(self.base_row)
        with patch.object(launcher, "_find_worker", return_value=(self.ledger, self.ledger.get(self.launch_id))), \
             patch.object(launcher, "_native_executable", return_value=fake_bin), \
             patch.object(launcher.subprocess, "Popen", side_effect=fake_popen), \
             patch.dict(os.environ, {"HOME": str(self.home)}):
            rc = launcher.run_cli(api, [str(fake_bin), "--settings", "{}", "-i", "task"])
        self.assertEqual(rc, 2)
        self.assertEqual(spawned, [])
        blocked = self.ledger.get(self.launch_id)
        self.assertEqual(blocked["state"], "blocked")
        self.assertEqual(blocked["blocker"], "folder_trust_conflicting_settings")
        self.assertEqual(blocked["folder_trust"], "blocked")


class FleetMultiRunCoexistenceTests(unittest.TestCase):
    def setUp(self):
        import json as _json, shutil as _shutil, threading as _threading
        self._json = _json
        self._shutil = _shutil
        self._threading = _threading
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.fleet_dir = Path(self.temp.name) / "fleet-workflow"
        self.fleet_dir.mkdir(mode=0o755)
        self.runs_dir = self.fleet_dir / "runs"
        self.runs_dir.mkdir(mode=0o755)
        self.ledger_dir = Path(self.temp.name) / "ledger"
        self.ledger_dir.mkdir(mode=0o700)
        self.release = "a" * 40
        self.node = "mios-b550"
        self.ctx = {
            "generation": "0" * 64,
            "head_id": "head-mios-4ae60-00000000",
            "visible": True,
            "head_worktree": self.temp.name,
            "head_revision": self.release,
            "socket": "mios-human",
            "head_pane": "%16",
            "ui": ["tmux", "-L", "mios-human"],
        }
        self.api = {
            "_config": lambda: {
                "shared_login": {"machine": self.node},
                "mcp": {"tmux": {"max_slots": 64, "workspace": {"dispatch": {"head_interval_s": 5}}}},
            },
            "_agent_relay_call": lambda name, req: {"agent_id": self.ctx["head_id"]},
        }
        self._orig_run = launcher._FLEET_RUN
        self._orig_runs = dict(launcher._FLEET_RUNS)
        self._orig_last = dict(launcher._FLEET_LAST_RUNS)
        launcher._FLEET_RUN = None
        launcher._FLEET_RUNS.clear()
        launcher._FLEET_LAST_RUNS.clear()
        self.addCleanup(self._restore_fleet_globals)

    def _restore_fleet_globals(self):
        for r in list(launcher._FLEET_RUNS.values()):
            r["stop"].set()
        launcher._FLEET_RUN = self._orig_run
        launcher._FLEET_RUNS.clear()
        launcher._FLEET_RUNS.update(self._orig_runs)
        launcher._FLEET_LAST_RUNS.clear()
        launcher._FLEET_LAST_RUNS.update(self._orig_last)

    def _manifest(self, run_id, task_ids):
        return {
            "run_id": run_id,
            "release": self.release,
            "head_nodes": [self.node],
            "tasks": [
                {"id": tid, "node": self.node, "title": f"Title {tid}", "scope": f"scope/{tid}", "task": f"Do {tid}"}
                for tid in task_ids
            ],
        }

    def _write_json(self, path, data):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.parent.chmod(0o755)
        path.write_text(self._json.dumps(data, sort_keys=True), encoding="utf-8")
        path.chmod(0o644)

    def _patch_root_uid(self):
        orig_lstat = Path.lstat
        orig_fstat = os.fstat
        fleet_prefix = str(self.fleet_dir)

        def fake_stat(st):
            vals = list(st)
            vals[4] = 0  # st_uid = 0 (root) while preserving real st_mode/symlinks
            return os.stat_result(vals)

        def fake_lstat(p):
            st = orig_lstat(p)
            return fake_stat(st) if str(p).startswith(fleet_prefix) else st

        def fake_fstat(fd):
            st = orig_fstat(fd)
            try:
                target = os.readlink(f"/proc/self/fd/{fd}")
            except OSError:
                return st
            return fake_stat(st) if target.startswith(fleet_prefix) else st

        return (
            patch.object(launcher, "FLEET_DIR", self.fleet_dir),
            patch.object(Path, "lstat", fake_lstat),
            patch.object(launcher.os, "fstat", fake_fstat),
        )

    def test_two_run_coexistence_preserves_legacy_and_admits_fresh_run(self):
        legacy_m = self._manifest("fleet-legacy-01", ["task_leg_1"])
        fresh_m = self._manifest("fleet-fresh-02", ["task_new_1", "task_new_2"])
        self._write_json(self.fleet_dir / "tasks.json", legacy_m)
        self._write_json(self.runs_dir / "fleet-fresh-02" / "tasks.json", fresh_m)
        legacy_before = (self.fleet_dir / "tasks.json").read_bytes()

        p_dir, p_lstat, p_fstat = self._patch_root_uid()
        ledger = launcher.Ledger(self.ledger_dir, 64)
        # Seed a legacy receipt that must stay untouched.
        leg_key = launcher.digest(["fleet-legacy-01", "task_leg_1"])[:32]
        ledger._write({
            "launch_id": "1" * 64, "request_id": "fleet-r-" + leg_key, "worker_id": "fleet-w-" + leg_key,
            "task_id": "task_leg_1", "agent": "claude", "state": "cli_started", "generation": "9" * 64,
            "head_id": "head-old", "pane": "%99", "execution": "interactive",
        })
        reg_tasks = {tid: {"id": tid, "status": "pending", "owner": ""} for tid in ("task_leg_1", "task_new_1", "task_new_2")}
        reg_state = (list(reg_tasks.values()), reg_tasks)

        with p_dir, p_lstat, p_fstat, \
                patch.object(launcher, "_config", return_value=self.api["_config"]()), \
                patch.object(launcher, "_ledger", return_value=ledger), \
                patch.object(launcher, "_fleet_registry", return_value=Path(self.temp.name)), \
                patch.object(launcher, "_fleet_registry_state", return_value=reg_state), \
                patch.object(launcher, "_fleet_revision", return_value=self.release):
            # 1. Idle context lists both runs without overwriting legacy primary run_id.
            idle = launcher._fleet_workflow(self.api, self.ctx)
            self.assertEqual(idle["state"], "awaiting_instruction")
            self.assertEqual(idle["run_id"], "fleet-legacy-01")
            self.assertEqual([r["run_id"] for r in idle["available_runs"]], ["fleet-legacy-01", "fleet-fresh-02"])

            # 2. Authorize fresh run and verify assignments admit cleanly while legacy stays intact.
            _, fresh_csum, fresh_path = launcher._fleet_load_run("fleet-fresh-02")
            launcher._FLEET_RUNS["fleet-fresh-02"] = {
                "run_id": "fleet-fresh-02", "generation": self.ctx["generation"], "target": 2,
                "agent": "codex", "head_id": self.ctx["head_id"], "node": self.node,
                "checksum": fresh_csum, "manifest_path": str(fresh_path), "baseline": self.release,
                "task_ids": {"task_new_1", "task_new_2"}, "worktrees": set(),
                "stop": self._threading.Event(),
            }
            plan = launcher._fleet_workflow(self.api, self.ctx)
            self.assertEqual(plan["state"], "ready")
            self.assertEqual(plan["run_id"], "fleet-fresh-02")
            self.assertEqual([a["task_id"] for a in plan["assignments"]], ["task_new_1", "task_new_2"])

            # 3. Exact assignment admission passes for fresh run, while cross-run task fails closed.
            admit_args = dict(plan["assignments"][0], agent="codex")
            admitted = launcher._fleet_workflow(self.api, self.ctx, admit_args)
            self.assertEqual(admitted["run_id"], "fleet-fresh-02")
            with self.assertRaisesRegex(launcher.Blocked, "^fleet_assignment_mismatch$"):
                launcher._fleet_workflow(self.api, self.ctx, {
                    "task_id": "task_leg_1", "request_id": "req-other", "worker_id": "w-other",
                    "agent": "codex", "revision": self.release, "worktree": "auto", "task": "x",
                })
            # 4. Legacy manifest & receipt are byte-for-byte untouched.
            self.assertEqual((self.fleet_dir / "tasks.json").read_bytes(), legacy_before)
            self.assertEqual(ledger.get("1" * 64)["worker_id"], "fleet-w-" + leg_key)

    def test_negative_forged_duplicate_tampered_traversal_unsafe_and_replay(self):
        p_dir, p_lstat, p_fstat = self._patch_root_uid()
        with p_dir, p_lstat, p_fstat:
            # Invalid / path traversal run IDs
            for bad in ("../escape", "a/b", "a\\b", ".", "..", "a\0b", ""):
                with self.subTest(bad=bad), self.assertRaisesRegex(launcher.Blocked, "^fleet_run_id_invalid$"):
                    launcher._fleet_load_run(bad)

            # Forged run_id inside per-run manifest
            self._write_json(self.runs_dir / "fleet-forged" / "tasks.json", self._manifest("fleet-other", ["t1"]))
            with self.assertRaisesRegex(launcher.Blocked, "^fleet_manifest_mismatch$"):
                launcher._fleet_load_run("fleet-forged")
            self._shutil.rmtree(self.runs_dir / "fleet-forged")

            # Duplicate run_id across legacy and per-run
            dup = self._manifest("fleet-dup-01", ["t1"])
            self._write_json(self.fleet_dir / "tasks.json", dup)
            self._write_json(self.runs_dir / "fleet-dup-01" / "tasks.json", dup)
            with self.assertRaisesRegex(launcher.Blocked, "^fleet_run_id_duplicate$"):
                launcher._fleet_load_run("fleet-dup-01")
            with self.assertRaisesRegex(launcher.Blocked, "^fleet_run_id_duplicate$"):
                launcher._fleet_manifests()
            self._shutil.rmtree(self.runs_dir / "fleet-dup-01")
            (self.fleet_dir / "tasks.json").unlink()

            # Tampered checksum after START fails closed
            good = self._manifest("fleet-tamper-01", ["t1"])
            tpath = self.runs_dir / "fleet-tamper-01" / "tasks.json"
            self._write_json(tpath, good)
            _, orig_csum, _ = launcher._fleet_load_run("fleet-tamper-01")
            launcher._FLEET_RUNS["fleet-tamper-01"] = {
                "run_id": "fleet-tamper-01", "generation": self.ctx["generation"], "target": 1,
                "agent": "codex", "head_id": self.ctx["head_id"], "node": self.node,
                "checksum": orig_csum, "manifest_path": str(tpath), "baseline": self.release,
                "task_ids": {"t1"}, "worktrees": set(), "stop": self._threading.Event(),
            }
            self._write_json(tpath, self._manifest("fleet-tamper-01", ["t1", "t2"]))
            with patch.object(launcher, "_config", return_value=self.api["_config"]()):
                res = launcher._fleet_workflow(self.api, self.ctx, run_id="fleet-tamper-01")
                self.assertEqual(res, {"state": "waiting", "blocker": "fleet_explicit_start_required"})
            launcher._FLEET_RUNS.pop("fleet-tamper-01", None)

            # Unsafe directory mode (group-writable) and symlinked run dir fail closed
            (self.runs_dir / "fleet-tamper-01").chmod(0o775)
            with self.assertRaisesRegex(launcher.Blocked, "^fleet_directory_unsafe$"):
                launcher._fleet_load_run("fleet-tamper-01")
            (self.runs_dir / "fleet-tamper-01").chmod(0o755)
            sym = self.runs_dir / "fleet-sym-01"
            sym.symlink_to(self.runs_dir / "fleet-tamper-01")
            with self.assertRaisesRegex(launcher.Blocked, "^fleet_directory_unsafe$"):
                launcher._fleet_load_run("fleet-sym-01")
            sym.unlink()

            # Replay of already-reserved worker_id fails closed
            ledger = launcher.Ledger(self.ledger_dir, 64)
            key = launcher.digest(["fleet-tamper-01", "t1"])[:32]
            ledger._write({
                "launch_id": "2" * 64, "request_id": "fleet-r-" + key, "worker_id": "fleet-w-" + key,
                "task_id": "t1", "agent": "codex", "state": "admitted", "generation": self.ctx["generation"],
                "head_id": self.ctx["head_id"],
            })
            _, new_csum, _ = launcher._fleet_load_run("fleet-tamper-01")
            launcher._FLEET_RUNS["fleet-tamper-01"] = {
                "run_id": "fleet-tamper-01", "generation": self.ctx["generation"], "target": 2,
                "agent": "codex", "head_id": self.ctx["head_id"], "node": self.node,
                "checksum": new_csum, "manifest_path": str(tpath), "baseline": self.release,
                "task_ids": {"t1", "t2"}, "worktrees": set(), "stop": self._threading.Event(),
            }
            with patch.object(launcher, "_config", return_value=self.api["_config"]()), \
                    patch.object(launcher, "_ledger", return_value=ledger), \
                    patch.object(launcher, "_fleet_registry", return_value=Path(self.temp.name)), \
                    patch.object(launcher, "_fleet_revision", return_value=self.release):
                with self.assertRaisesRegex(launcher.Blocked, "^fleet_assignment_already_reserved$"):
                    launcher._fleet_workflow(self.api, self.ctx, {
                        "task_id": "t1", "request_id": "fleet-r-" + key, "worker_id": "fleet-w-" + key,
                        "task": "Title t1\nOwned scope: scope/t1\nDo t1", "revision": self.release,
                        "worktree": "auto", "agent": "codex",
                    })
            launcher._FLEET_RUNS.pop("fleet-tamper-01", None)

    def test_dual_run_concurrent_start_refill_stop_and_isolation(self):
        run_a = self._manifest("fleet-run-a", ["task_a1"])
        run_b = self._manifest("fleet-run-b", ["task_b1"])
        run_overlap = self._manifest("fleet-run-c", ["task_a1"])
        self._write_json(self.runs_dir / "fleet-run-a" / "tasks.json", run_a)
        self._write_json(self.runs_dir / "fleet-run-b" / "tasks.json", run_b)
        self._write_json(self.runs_dir / "fleet-run-c" / "tasks.json", run_overlap)

        p_dir, p_lstat, p_fstat = self._patch_root_uid()
        ledger = launcher.Ledger(self.ledger_dir, 64)
        token = "t" * 40
        api = dict(self.api, _agent_cli_config=lambda: {"tools": [{"name": "codex"}]})
        reg_tasks = {tid: {"id": tid, "status": "pending", "owner": ""} for tid in ("task_a1", "task_b1")}
        reg_state = (list(reg_tasks.values()), reg_tasks)

        with p_dir, p_lstat, p_fstat, \
                patch.object(launcher, "_config", return_value=self.api["_config"]()), \
                patch.object(launcher, "_ledger", return_value=ledger), \
                patch.object(launcher, "_find_worker", return_value=None), \
                patch.object(launcher, "_fleet_registry", return_value=Path(self.temp.name)), \
                patch.object(launcher, "_fleet_registry_state", return_value=reg_state), \
                patch.object(launcher, "_fleet_revision", return_value=self.release), \
                patch.object(launcher, "interactive_args", return_value=[]), \
                patch.object(launcher, "worker_prompt_templates", return_value={}), \
                patch.object(launcher, "_native_executable", return_value="/usr/bin/codex"), \
                patch.object(launcher, "_provider_preflight", return_value="ok"), \
                patch.object(launcher, "_fleet_refill", lambda _api, r, _tok, lk: (r["stop"].wait(5), lk.close())):
            r1 = launcher._fleet_control(api, self.ctx, launcher.START, {
                "run_id": "fleet-run-a", "generation": self.ctx["generation"], "head_token": token,
                "agent": "codex", "target": 2, "instruction": "Start run A",
            })
            r2 = launcher._fleet_control(api, self.ctx, launcher.START, {
                "run_id": "fleet-run-b", "generation": self.ctx["generation"], "head_token": token,
                "agent": "codex", "target": 2, "instruction": "Start run B",
            })
            self.assertEqual(r1["state"], "authorized")
            self.assertEqual(r2["state"], "authorized")
            self.assertTrue((self.ledger_dir / ".fleet.fleet-run-a.lock").exists())
            self.assertTrue((self.ledger_dir / ".fleet.fleet-run-b.lock").exists())
            # Overlapping task across concurrent runs fails closed
            with self.assertRaisesRegex(launcher.Blocked, "^fleet_run_task_overlap$"):
                launcher._fleet_control(api, self.ctx, launcher.START, {
                    "run_id": "fleet-run-c", "generation": self.ctx["generation"], "head_token": token,
                    "agent": "codex", "target": 1, "instruction": "Start overlapping run C",
                })
            # Stopping run B leaves run A active and unaffected
            stopped = launcher._fleet_control(api, self.ctx, launcher.STOP, {
                "run_id": "fleet-run-b", "generation": self.ctx["generation"], "head_token": token,
            })
            self.assertEqual(stopped["state"], "stopping")
            self.assertTrue(launcher._FLEET_RUNS["fleet-run-b"]["stop"].is_set())
            self.assertFalse(launcher._FLEET_RUNS["fleet-run-a"]["stop"].is_set())
            plan_a = launcher._fleet_workflow(api, self.ctx, run_id="fleet-run-a")
            self.assertEqual(plan_a["state"], "ready")
            self.assertEqual(plan_a["run_id"], "fleet-run-a")
            launcher._fleet_control(api, self.ctx, launcher.STOP, {
                "run_id": "fleet-run-a", "generation": self.ctx["generation"], "head_token": token,
            })

    def test_stale_claim_without_receipt_routes_to_recovery_and_explicit_worktree_binds(self):
        m = self._manifest("fleet-wt-01", ["task_claimed_1", "task_free_2"])
        m["tasks"][0]["worktree"] = "/var/lib/mios/worktrees/codex-t3485-resolver"
        m["tasks"][0]["worker_id"] = "codex-t3485-resolver"
        m["tasks"][1]["worktree"] = "/var/lib/mios/worktrees/codex-t167-firstboot"
        planned = launcher._fleet_plan(m, self.node)
        self.assertEqual(planned["assignments"][0]["worktree"], "/var/lib/mios/worktrees/codex-t3485-resolver")
        self.assertEqual(planned["assignments"][1]["worktree"], "/var/lib/mios/worktrees/codex-t167-firstboot")
        # Invalid relative / traversal worktree rejected
        bad = self._manifest("fleet-wt-bad", ["t1"])
        bad["tasks"][0]["worktree"] = "../escape"
        with self.assertRaisesRegex(launcher.Blocked, "^fleet_task_invalid$"):
            launcher._fleet_plan(bad, self.node)
        # Claim without receipt routes to recovery without resetting owner
        rows = {
            "task_claimed_1": {"id": "task_claimed_1", "status": "pending", "owner": "codex-t3485-resolver"},
            "task_free_2": {"id": "task_free_2", "status": "pending", "owner": ""},
        }
        planned["target"] = 2
        win = launcher._fleet_window(planned, m, ([rows["task_free_2"]], rows))
        self.assertEqual(win["recovery_count"], 1)
        self.assertEqual(win["recovery"][0]["blocker"], "claim_without_receipt")
        self.assertEqual(win["recovery"][0]["owner"], "codex-t3485-resolver")
        self.assertEqual([a["task_id"] for a in win["assignments"]], ["task_free_2"])

    def test_real_launch_entrypoint_per_run_legacy_present_absent_and_failed_claim(self):
        # End-to-end through launcher.call(api, launcher.LAUNCH, ...) with temp ledger + fake native boundary.
        for legacy_present in (True, False):
            with self.subTest(legacy_present=legacy_present):
                if (self.fleet_dir / "tasks.json").exists():
                    (self.fleet_dir / "tasks.json").unlink()
                if legacy_present:
                    self._write_json(self.fleet_dir / "tasks.json", self._manifest("fleet-legacy-99", ["task_old_99"]))
                fresh_m = self._manifest("fleet-e2e-01", ["task_e2e_1", "task_e2e_2"])
                self._write_json(self.runs_dir / "fleet-e2e-01" / "tasks.json", fresh_m)
                ledger_dir = Path(self.temp.name) / f"ledger-e2e-{legacy_present}"
                ledger_dir.mkdir(mode=0o700, exist_ok=True)
                ledger = launcher.Ledger(ledger_dir, 64)
                p_dir, p_lstat, p_fstat = self._patch_root_uid()
                token = "t" * 40
                wt_ok = Path(self.temp.name) / f"wt-e2e-{legacy_present}"
                wt_ok.mkdir(exist_ok=True)
                claims = {}
                launched = []

                def fake_fleet_task(_root, *cmd):
                    if cmd[0] == "claim":
                        if cmd[1] == "task_e2e_2":
                            raise launcher.Blocked("claim_conflict")
                        claims[cmd[1]] = cmd[2]
                        return "ok"
                    if cmd[0] == "next":
                        return self._json.dumps([
                            {"id": tid, "status": "pending", "owner": claims.get(tid, "")}
                            for tid in ("task_e2e_1", "task_e2e_2")
                        ])
                    return ""

                def fake_split(_api, _ctx, _ledger, row, _budget):
                    launched.append((row["task_id"], row["worker_id"]))
                    return {"managed": True, "pane": "%77", "cli_pid": 4242, "bootstrap_pid": 4241}

                api = dict(self.api, _agent_cli_config=lambda: {"tools": [{"name": "codex", "command": ["codex"]}]})
                reg_tasks = {tid: {"id": tid, "status": "pending", "owner": ""} for tid in ("task_e2e_1", "task_e2e_2")}
                reg_state = (list(reg_tasks.values()), reg_tasks)

                with p_dir, p_lstat, p_fstat, \
                        patch.object(launcher, "_head_context", return_value=self.ctx), \
                        patch.object(launcher, "_config", return_value={"shared_login": {"machine": self.node}, "mcp": {"tmux": {"max_slots": 64, "workspace": {"dispatch": {"head_interval_s": 5}}}, "agents": {"max_message_bytes": 16384}}}), \
                        patch.object(launcher, "_ledger", return_value=ledger), \
                        patch.object(launcher, "_find_worker", return_value=None), \
                        patch.object(launcher, "_fleet_registry", return_value=Path(self.temp.name)), \
                        patch.object(launcher, "_fleet_registry_state", return_value=reg_state), \
                        patch.object(launcher, "_fleet_revision", return_value=self.release), \
                        patch.object(launcher, "_fleet_task", side_effect=fake_fleet_task), \
                        patch.object(launcher, "ensure_worker_worktree", side_effect=lambda _hw, wid, *_, **__: str(wt_ok / wid)), \
                        patch.object(launcher, "validate_request", side_effect=lambda a, *_, **__: dict(a, socket="mios-human", head_pane="%16", head_id=self.ctx["head_id"], generation=self.ctx["generation"])), \
                        patch.object(launcher, "interactive_args", return_value=[]), \
                        patch.object(launcher, "worker_prompt_templates", return_value={}), \
                        patch.object(launcher, "_native_executable", return_value="/usr/bin/codex"), \
                        patch.object(launcher, "_provider_preflight", return_value="ok"), \
                        patch.object(launcher, "_split_tile", side_effect=fake_split):
                    _, csum, fpath = launcher._fleet_load_run("fleet-e2e-01")
                    launcher._FLEET_RUNS["fleet-e2e-01"] = {
                        "run_id": "fleet-e2e-01", "generation": self.ctx["generation"], "target": 2,
                        "agent": "codex", "head_id": self.ctx["head_id"], "node": self.node,
                        "checksum": csum, "manifest_path": str(fpath), "baseline": self.release,
                        "task_ids": {"task_e2e_1", "task_e2e_2"}, "worktrees": set(), "stop": self._threading.Event(),
                    }
                    plan = launcher._fleet_workflow(api, self.ctx, run_id="fleet-e2e-01")
                    a1 = dict(plan["assignments"][0], agent="codex", generation=self.ctx["generation"], head_token=token)
                    res1 = launcher.call(api, launcher.LAUNCH, a1)
                    self.assertEqual(res1["state"], "admitted")
                    self.assertEqual(launched, [("task_e2e_1", a1["worker_id"])])
                    # Failed claim must not leave an active/admitted receipt stranded
                    a2 = dict(plan["assignments"][1], agent="codex", generation=self.ctx["generation"], head_token=token)
                    res2 = launcher.call(api, launcher.LAUNCH, a2)
                    self.assertEqual(res2["state"], "blocked")
                    self.assertEqual(res2["blocker"], "fleet_claim_failed")
                    self.assertEqual(len(launched), 1)
                    launcher._FLEET_RUNS.pop("fleet-e2e-01", None)


if __name__ == "__main__":
    unittest.main()
