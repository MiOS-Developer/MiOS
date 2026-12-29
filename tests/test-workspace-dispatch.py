#!/usr/bin/python3
"""Controls for live delivery, blocked chats, replay and grid repair."""
import copy
import fcntl
import importlib.machinery
import importlib.util
import json
import os
import pathlib
import runpy
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
import tomllib
from unittest.mock import Mock, patch

ROOT = pathlib.Path(__file__).resolve().parents[1]
os.environ.setdefault("MIOS_TOML_ROOT", str(ROOT))
DISPATCH = ROOT/"usr/libexec/mios/mios-workspace-dispatch"
mod = runpy.run_path(str(DISPATCH))
env = mod["dispatch"].__globals__
cfg = tomllib.loads((ROOT/"usr/share/mios/mios.toml").read_text(encoding="utf-8"))
mod["configure"](cfg)


sys.path.insert(0, str(ROOT/"usr/lib/mios"))
import mios_worker_launch as native


class Dispatch(unittest.TestCase):
    def test_missing_role_requires_live_bound_adapter_and_unchanged_pane(self):
        r = dict(worker_id="w", execution="headless", mcp_verified=True, cli_pid=12,
                 verified_reviewer_pid=12, pane="%2", launch_id="a", bootstrap_pid=9, head_pane="%1")
        state = dict(agents={"w": dict(parent_agent_id="h", expires=10**11)})
        witness = "0|9||a|a|%1"
        with patch.dict(env, tm=Mock(return_value=witness)):
            repair = mod["restore_role"]
            self.assertTrue(repair(r, state, "h", True))
            self.assertEqual(env["tm"].call_count, 1)
            self.assertTrue(repair(r, state, "h", False))
            env["tm"].assert_called_with("set-option", "-p", "-t", "%2", "@mios-agent-role", "worker")
            for bad in ("0|9|head|a|a|%1", "0|10||a|a|%1", "0|9||a|b|%1"):
                env["tm"].return_value = bad
                self.assertFalse(repair(r, state, "h", False))
            env["tm"].return_value = witness
            self.assertFalse(repair(r, state, "other", False))
            self.assertFalse(repair(dict(r, cli_pid=13), state, "h", False))
            state["agents"]["w"]["expires"] = 0
            self.assertFalse(repair(r, state, "h", False))

    def test_refill_review_only_after_report_and_empty_mailbox(self):
        workers = {"w": ("%2", "headless-waiting", 1, "/", "t")}
        sent = {"from": "h", "to": "w", "created": 10, "status": "received"}
        reply = {"from": "w", "to": "h", "created": 11, "message_id": "report"}
        checks = mod["deadlines"]
        self.assertEqual(checks([sent, reply], "h", workers, 15), [("%2", "refill-review", "w-10")])
        self.assertFalse(checks([sent, dict(reply, message_id="startup-a")], "h", workers, 15))
        self.assertFalse(checks([dict(sent, status="queued"), reply], "h", workers, 15))
        self.assertFalse(checks([sent, reply, dict(sent, created=12)], "h", workers, 15))
        workers["w"] = ("%2", "headless", 1, "/", "t")
        self.assertFalse(checks([sent, reply], "h", workers, 15))

    def test_approval_reviewer_does_not_hide_the_main_chat(self):
        import os
        from contextlib import ExitStack
        with tempfile.TemporaryDirectory() as root, ExitStack() as stack:
            sessions = pathlib.Path(root)/".codex/sessions"
            sessions.mkdir(parents=True)
            stack.enter_context(patch.object(pathlib.Path, "home", return_value=pathlib.Path(root)))
            def add(n, reviewer=False):
                tid = f"01234567-1234-4321-a123-{n:012d}"
                path = sessions/f"rollout-test-{tid}.jsonl"
                payload = dict(id=tid, cwd=os.getcwd(), thread_source="user", source="cli")
                if reviewer:
                    payload.update(thread_source="guardian_review",
                                   source={"subagent":{"other":"guardian"}})
                path.write_text(json.dumps(dict(payload=payload))+"\n")
                stack.enter_context(path.open())
                return tid
            add(1, True)
            self.assertIsNone(mod["chat"](os.getpid(),os.getcwd()))
            user = add(2)
            self.assertEqual(mod["chat"](os.getpid(),os.getcwd()),user)
            add(3)
            self.assertIsNone(mod["chat"](os.getpid(),os.getcwd()))

    def test_only_verified_tool_dialog(self):
        title = "[ ! ] Action Required | Worker"
        prompt = ('Field 1/1 Allow the mios-control MCP server to run tool "system_status"? '
                  '› 1. Allow Run the tool and continue option 1/4 | enter to submit | esc to')
        self.assertEqual(native.routine_prompt(title,prompt),"system_status")
        self.assertIsNone(native.routine_prompt("Worker", prompt))
        for sample in (prompt.replace("system_status","run_in_shell"),
                       prompt.replace("system_status","powershell_run"),
                       prompt.replace("mios-control","foreign"),
                       prompt.replace("› 1.","› 2."), "Log text "+prompt):
            self.assertIsNone(native.routine_prompt(title, sample))

    def test_stale_native_queue_requires_oldest_and_newest_to_be_stale(self):
        import sqlite3
        with tempfile.TemporaryDirectory() as root:
            with sqlite3.connect(pathlib.Path(root)/"queue_1.sqlite") as db:
                db.execute("CREATE TABLE queued_items(thread_id TEXT,updated_at_ms INTEGER)")
                db.execute("INSERT INTO queued_items VALUES ('h',1000)")
                db.commit()
                self.assertTrue(mod["queue_busy"]("h",root,stale_before=2))
                db.execute("INSERT INTO queued_items VALUES ('h',3000)")
                db.commit()
                self.assertFalse(mod["queue_busy"]("h",root,stale_before=2))
                self.assertFalse(mod["queue_busy"]("x",root,stale_before=2))

    def test_one_busy_mailbox_does_not_starve_other_waiting_workers(self):
        team = mod["Roster"]()
        for w in ("fresh","queued","paused","overdue","busy"):
            team[w] = ("%3","headless-running" if w == "busy" else "headless-waiting")
            team.launches[w] = w
        state = dict(agents={"paused":{"paused":True}},messages=[
            {"to":"fresh","from":"h","status":"received","created":9999},
            {"to":"queued","from":"h","status":"queued","created":1},
            {"to":"overdue","from":"h","status":"received","created":1}])
        self.assertEqual(mod["wake_candidates"]("h",team,state,10000),{"overdue"})

    def test_busy_head_with_stale_queue_and_no_persistent_footer(self):
        screen = ("Reviewing (5m • esc to interrupt)\n• Queued follow-up inputs\n"
                  "shift+← edit last queued message\n› Ask Codex to do anything\n"
                  "GPT medium · ~/work · Investigate worker\nleases\n← for agents · ? for shortcuts")
        self.assertTrue(mod["wake_screen"](screen))
        self.assertFalse(mod["wake_screen"](screen.replace("esc to interrupt","finished")))
        self.assertFalse(mod["wake_screen"](screen.replace("Ask Codex to do anything","my pending edit")))
        self.assertFalse(mod["wake_screen"]("Approval request\n" + screen))

    def test_stale_wake_only_for_verified_empty_active_head(self):
        screen = "› Ask Codex to do anything\nPursuing goal"
        draft = screen.replace("Ask Codex to do anything",mod["REFILL_WAKE"])
        wrapped = draft.replace("Pursuing", "Model · /work · MiOS AI\nworkspace\ntab to queue message   Pursuing")
        self.assertTrue(mod["wake_screen"](wrapped,True))
        empty = wrapped.replace(mod["REFILL_WAKE"],"Ask Codex to do anything").replace("tab to queue message","← for agents")
        self.assertTrue(mod["wake_screen"](empty))
        self.assertFalse(mod["wake_screen"](empty.replace("← for agents", "unknown footer")))
        self.assertFalse(mod["wake_screen"](wrapped.replace("Model · /work · MiOS AI", "user draft"),True))
        for block in ("Compacting context","Reviewing approval request","Goal paused","Queued message",
                      "Messages to be submitted","Conversation interrupted","Esc to cancel"):
            self.assertFalse(mod["wake_screen"](block+"\n"+screen))
        self.assertFalse(mod["wake_screen"](draft.replace("pauses.","pauses. edited"),True))
        self.assertFalse(mod["wake_screen"]("› Ask Codex to do anything"))
        self.assertFalse(mod["wake_screen"](draft.replace("Pursuing", "extra line\nPursuing"),True))
        team = mod["Roster"]()
        team["w"] = ("%3","headless-waiting",12,"/wt","orig")
        team.launches["w"] = "launch"
        team.generation = "g"
        state = dict(agents={"h":dict(runtime_pid=70, runtime_start=71, expires=10**11), "w":{}},messages=[])
        client = Mock()
        client.process_identity.return_value = (123,42)
        keys = []
        def tm(cmd,*args):
            if cmd == "display-message":return "%1|0|0|head|%1|123|100"
            if cmd == "capture-pane":return draft if keys else screen
            keys.append(args)
        exe = Mock(name="exe")
        exe.name = "codex"
        exe.stat.return_value.st_uid = 0
        last = {}
        def tick(now=10000):
            mod["wake_stalled"]("h",team,("%1","codex",5,"/head","head"),state,last,now)
        with patch.dict(env,tm=tm,chat=Mock(return_value="t"),read=Mock(return_value=state),
                        queue_busy=Mock(return_value=True),record=Mock(),renewal_witness=Mock(return_value=True),
                        API={"mios_worker_launch":client}), patch.object(pathlib.Path,"resolve",return_value=exe):
            state["agents"]["h"]["paused"] = True
            tick()
            state["agents"]["h"]["paused"] = False
            state["messages"] = [dict(to="w",status="queued")]
            tick()
            self.assertFalse(keys)
            team["busy"] = ("%4","headless",13,"/other","another")
            state["messages"] = [dict(to="busy",status="received",created=9999,**{"from":"h"})]
            tick()
            tick()
            self.assertEqual(keys,[("-t","%1","-l",mod["REFILL_WAKE"])])
            tick(10000 + env["EVIDENCE"])
            self.assertEqual(env["record"].call_args.args[0]["status"],"feeder-draft-blocked")
            self.assertEqual(len(keys),1)
            self.assertNotIn("draft:h",last)
            state["messages"] = []
            keys.clear()
            last.clear()
            original = draft
            draft = wrapped
            tick()
            self.assertEqual(keys[-1], ("-t","%1","Tab"))
            del team["busy"]
            keys.clear()
            last.clear()
            for suffix in ("", " edited", " ", "\nextra line"):
                keys.clear()
                last.clear()
                def redraw(cmd,*args):
                    if cmd == "capture-pane" and keys:
                        return "Compacting context\nMaking room to continue.\n"+draft
                    return tm(cmd,*args)
                with patch.dict(env,tm=redraw):
                    tick()
                self.assertEqual(len(keys),1)
                held = last["draft:h"]
                for who in ("h","w"):
                    state["agents"][who]["paused"] = True
                    tick()
                    state["agents"][who]["paused"] = False
                for gate in ("queue_busy","renewal_witness"):
                    with patch.dict(env,{gate:Mock(return_value=False)}):
                        tick()
                with patch.dict(env,read=Mock(side_effect=OSError)):
                    tick()
                self.assertIs(last["draft:h"],held)
                self.assertEqual(len(keys),1)
                original = draft
                draft = draft.replace("pauses.", "pauses."+suffix)
                tick()
                draft = original
                tick()
                self.assertEqual(len(keys),1 if suffix else 2)
                self.assertNotIn("draft:h",last)
            for mismatch in ("restart","generation","start","thread"):
                keys.clear()
                last.clear()
                with patch.dict(env,tm=redraw):
                    tick()
                if mismatch=="restart":last.clear()
                if mismatch=="generation":team.generation="changed"
                if mismatch=="start":client.process_identity.return_value=(123,43)
                with patch.dict(env,chat=Mock(return_value="changed" if mismatch=="thread" else "t")):
                    tick()
                self.assertNotIn("draft:h",last)
                self.assertEqual(len(keys),1)
                team.generation="g"
                client.process_identity.return_value=(123,42)
            keys.clear()
            last.clear()
            with patch.dict(env,chat=Mock(side_effect=["t","t","changed"])):
                tick()
            self.assertEqual(len(keys),1)

    def test_busy_queue_only_for_head_with_backoff(self):
        notify = mod["can_notify"]
        busy = "Working (6m • esc to interrupt) › Ask Codex to do anything"
        self.assertTrue(notify(busy, True, True, 30))
        self.assertFalse(notify(busy, True, False, 119))
        self.assertTrue(notify(busy, True, False, 120))
        self.assertFalse(notify(busy, False, True, 999))
        for text in ("Conversation interrupted", "esc to cancel", "Enter to submit", "Queued message", "Compacting context"):
            self.assertFalse(notify(text+" "+busy, True, True, 999))
        self.assertFalse(notify(busy.replace("Ask Codex to do anything", "draft"), True, True, 999))

    def test_stalled_goal_is_head_only_and_never_submitted(self):
        head = ("%0","codex",41,"/head","head")
        worker = ("%1","codex",51,"/wt","task-1")
        text = "› Ask Codex to do anything Goal stalled (/goal resume)"
        def tm(cmd, *args):
            if cmd == "display-message":
                return "Worker|0|0|42"
            self.assertEqual(cmd, "capture-pane")
            return text if args[1]=="%1" else ""
        api = Mock()
        api.descendant.return_value = True
        with patch.dict(env, tm=tm, chat=Mock(return_value="uuid")):
            self.assertEqual(mod["blockers"]({"w":worker},head,api,False),
                             [("%1","goal-stalled","task-1")])
            api.descendant.return_value = False
            self.assertEqual(mod["blockers"]({"w":worker},head,api,False), [])
        self.assertFalse(mod["stalled"]("Conversation interrupted "+text))
        self.assertFalse(mod["stalled"](text.replace("stalled","paused")))

    def test_native_summary_checks_team_pane_task_and_liveness(self):
        worker = {"w":("%3","codex",5,"/wt","task")}
        slot = dict(workerId="w", paneId="%3", taskId="task", source="fleet", isAlive=True)
        def summary(*slots, pane="%1"):
            return mod["slot_summary"](dict(visible=True, headPane=pane, slots=slots), "%1", worker)
        self.assertIn("1/1 worker panes matched [%3]", summary(slot,slot))
        self.assertIn("unavailable", summary(slot,pane="%0"))
        for field, bad in (("workerId","other"),("paneId","%4"),("source","helper"),
                           ("taskId","other"),("isAlive",False)):
            self.assertIn("0/1 worker panes",summary(dict(slot, **{field:bad})))
        self.assertFalse(mod["idle"]("Making room to continue. › Ask Codex to do anything"))

    def test_cadence(self):
        import copy
        changed = copy.deepcopy(cfg)
        policy = changed["mcp"]["tmux"]["workspace"]["dispatch"]
        with patch.dict(env):
            policy.update(poll_s=7, busy_interval_s=65, evidence_s=65, deliverable_s=111)
            mod["configure"](changed)
            self.assertEqual(env["POLL"],7)
            self.assertEqual(env["BUSY_INTERVAL"],65)
            messages = [{"from":"h","to":"w","created":0}]
            self.assertEqual(mod["deadlines"](messages,"h",{"w":("%1",)},66)[0][1],"65s-no-report")
            policy["poll_s"] = 0
            with self.assertRaises(ValueError):
                mod["configure"](changed)

    def test_handoff_uses_live_claims_and_evidence_only(self):
        team = {"one":("%8","codex",10,"/wt","a"), "two":("%7","codex",11,"/wt2","b")}
        rows = {"a":dict(status="done",owner="one"),"b":dict(status="pending",owner="two"),
                "c":dict(status="pending"),"d":dict(status="pending",owner="other")}
        check = lambda: mod["task_progress"](team,([{"id":"c"},{"id":"d"}],rows))
        self.assertIn("1 missing evidence, 1 unowned",check())
        rows["a"].update(verification_evidence="tests and release receipts")
        self.assertIn("1 attached tasks marked done",check())
        rows["a"]["owner"]="other"
        self.assertIn("0 attached tasks marked done",check())
        self.assertNotIn("%8",check())

    def test_attachment_and_later_mail_cannot_hide_unread_assignment(self):
        check = mod["deadlines"]
        team = {"w": ("%5", "headless-waiting")}
        send = {"from":"h", "to":"w", "created":10, "status":"queued"}
        reconnect = {"from":"w", "to":"h", "created":15, "message_id":"attached-id"}
        checks = check([send, reconnect], "h", team, 310)
        self.assertEqual([v[1] for v in checks], ["5m-receipt-pending", "5m-no-report"])
        later = dict(send, created=900, status="received")
        reply = dict(reconnect, created=901, message_id="review")
        self.assertEqual(check([send, later, reply], "h", team, 910),
                         [("%5", "15m-receipt-pending", "w-10")])
        self.assertEqual(check([dict(send, status="received"), later, reply], "h", team, 910),
                         [("%5", "refill-review", "w-900")])

    def test_progress_does_not_cancel_delivery_review(self):
        team = {"w": ("%5", "headless")}
        msgs = [{"from":"h","to":"w","created":10}, {"from":"w","to":"h","created":20}]
        self.assertFalse(mod["deadlines"](msgs, "h", team, 909))
        self.assertEqual(mod["deadlines"](msgs, "h", team, 910),
                         [("%5", "15m-verify-delivery", "w-10")])

    def test_recovery_wake_only_names_ready_blockers(self):
        team = mod["Roster"]()
        for n in range(20):
            team[str(n)] = (f"%{n}", "headless-waiting")
            team.activity[str(n)] = "blocked"
        team.activity["0"] = "running"
        text = mod["recovery_prompt"](team, set(team)-{"1"}, 2, 4)
        self.assertLess(len(text), 400)
        self.assertIn("--worker-recovery", text)
        self.assertIn("mios_agent_plan", text)
        self.assertNotIn("%0,", text)
        self.assertNotIn("%1,", text)
        self.assertIn("+6", text)
        self.assertIn("Honor pauses", text)
        self.assertIn("cheapest roadmap", text)
        self.assertIn("Only reply with new resolutions", text)
        self.assertEqual(mod["activity"](dict(mcp_verified=True,
            native_goal="goal_dispatch_deferred_blocked")), "blocked")

    def test_review_completion_alongside_blockers_without_automatic_release(self):
        team = mod["Roster"]()
        team["w"] = ("%9", "headless-waiting")
        team["b"] = ("%4", "headless-waiting")
        team.activity.update(w="done", b="blocked")
        team.launches["w"] = "current-launch"
        row = dict(worker_id="w", pane="%9", launch_id="current-launch", from_task_id="original",
                   checkout="updated", acknowledged=True)
        snapshot = dict(waiting=[row], completed=[("w", "original", "current-launch")])
        hint = mod["rotation_review"](snapshot, team, set(team))
        msg = mod["recovery_prompt"](team, set(team), 1, 2, hint)
        self.assertIn("Review %9", msg)
        self.assertIn("Blocked %4", msg)
        self.assertNotIn("first", msg)
        self.assertNotIn("original", msg)
        self.assertIn("before release", msg)
        self.assertEqual(mod["rotation_review"](snapshot, team, {"b"}), "")
        for delta in (dict(checkout="edit-conflict"), dict(acknowledged=False),
                      dict(launch_id="stale"), dict(from_task_id="other"), dict(pane="%44")):
            old = dict(snapshot, waiting=[dict(row, **delta)])
            self.assertEqual(mod["rotation_review"](old, team, set(team)), "")
        self.assertEqual(mod["rotation_review"](None, team, set(team)), "")

    def test_head_refills_use_native_goal_format(self):
        for msg in (mod["REFILL_WAKE"], mod["prompt"](True, 1, "review")):
            self.assertIn("/goal <current_task_id> <objective>", msg)
            self.assertIn("Honor pauses", msg)
        self.assertNotIn("/goal", mod["prompt"](False, 0, ""))

    def test_compact_review_retains_each_pane_and_receipt_guard(self):
        checks = [f"%{n} refill-review" for n in range(25)] + ["%3 5m-receipt-pending"]
        text = mod["compact_checks"](checks)
        self.assertLess(len(text), 220)
        self.assertIn("%3 5m-receipt-pending", text)
        self.assertIn("Never replay", text)
        self.assertIn(",".join(f"%{n}" for n in range(25)), text)
        self.assertIn("Honor pauses", mod["prompt"](True, 2, ""))
        self.assertIn("No new authority", mod["prompt"](True, 0, ""))
        sample = mod["compact_sample"]("Fresh native ownership check for %1: 24/25 worker panes matched []",
                                      "Task registry unavailable. Keep existing claims.")
        self.assertEqual(sample, "Bound 24/25. Task registry unavailable. Keep existing claims.")

    def test_additional_claims_are_not_automatic_assignment_changes(self):
        team = {"w": ("%3", "headless-waiting", 12, "/wt", "orig")}
        rows = {k: dict(owner="w", status="pending", title="private text")
                for k in ("orig", "next", "hold", "done", "foreign")}
        rows["hold"]["status"] = "paused"
        rows["done"]["status"] = "completed"
        rows["foreign"]["owner"] = "other"
        result = mod["claim_review"](team, ([{"id":"next"}], rows))
        self.assertEqual(result["w"]["launch"], "orig")
        self.assertEqual([(c["id"],c["eligible"]) for c in result["w"]["claims"]],
                         [("next", True), ("hold", False)])
        self.assertNotIn("private text", json.dumps(result))
        self.assertIn("1 with multiple", mod["review_hint"](result))
        self.assertEqual(team["w"][4], "orig")
        self.assertEqual(mod["review_hint"]({}), "")

    def test_verified_handoff_tracks_progress_without_replacing_slot(self):
        team = mod["Roster"]()
        team["w"] = ("%3", "headless-waiting", 12, "/wt", "orig")
        row = dict(worker_id="w", task_id="orig", current_task_id="next", cli_pid=12,
                   execution="headless", mcp_verified=True, verified_reviewer_pid=12, handoff_capable_pid=11)
        state = {"agents":{"w":dict(parent_agent_id="h", expires=10**11)}}
        rows = {"orig":dict(owner="w", status="done", verification_evidence="prior"),
                "next":dict(owner="w", status="pending")}
        team.bind(row, state, "h")
        self.assertFalse(team.current)
        row["handoff_capable_pid"] = 12
        team.bind(row, state, "wrong")
        self.assertFalse(team.current)
        team.bind(row, state, "h")
        self.assertEqual(team["w"][4], "orig")
        review = mod["claim_review"](team, ([],rows))
        self.assertEqual(review["w"]["current"], "next")
        self.assertIn("1 explicitly bound", mod["review_hint"](review))
        progress = lambda: mod["task_progress"](team, ([],rows))
        self.assertIn("0 attached tasks", progress())
        rows["next"].update(status="done", verification_evidence="new")
        self.assertIn("1 attached tasks", progress())
        rows["next"]["owner"] = ""
        self.assertIn("0 attached tasks", progress())

    def test_oldest_unanswered_report_keeps_priority_across_new_evidence(self):
        team = mod["Roster"]()
        for index,w in enumerate(("later","first")):
            team[w] = ("%"+str(index),"headless-waiting",index,"/wt",w)
            team.launches[w] = w
        def msg(src,dst,stamp):
            return dict(message_id=str(stamp),created=stamp,status="received",to=dst,**{"from":src})
        relay = dict(agents={"h":{}},messages=[msg("later","h",1),msg("first","h",2),
                     msg("h","later",3),msg("later","h",4),msg("first","h",5)])
        review = mod["review_snapshot"]("h",team,relay,([],{}),10)
        self.assertEqual([(r["worker_id"],r["waiting_since"],r["report_id"]) for r in review["waiting"]],
                         [("first",2,"5"),("later",4,"4")])
        relay["messages"].append(msg("h","first",6))
        self.assertEqual([r["worker_id"] for r in mod["review_snapshot"]("h",team,relay,([],{}),10)["waiting"]],["later"])

    def test_private_sample_is_fresh_without_queue_or_assignment(self):
        team = mod["Roster"]()
        team["w"] = ("%3","headless-waiting",12,"/wt","orig")
        team.launches["w"] = "launch"
        team.current["w"] = "active"
        rows = {k:dict(id=k,owner=None,status="pending",title="private text",priority="P1",size="S")
                for k in ("active","next","blocked")}
        rows["active"]["owner"] = rows["blocked"]["owner"] = "w"
        registry = ([dict(id="blocked"),dict(id="next")], rows)
        msg = dict(message_id="r",created=9,status="received",to="h",message="private text",**{"from":"w"})
        relay = dict(agents={"h":{}, "w":{}},messages=[msg])
        sample = lambda: mod["review_snapshot"]("h",team,relay,registry,10)
        self.assertEqual(sample()["waiting"][0]["from_task_id"],"active")
        self.assertEqual([c["id"] for c in sample()["candidates"]],["next"])
        self.assertNotIn("private text",json.dumps(sample()))
        self.assertNotIn("task_id",sample()["waiting"][0])
        team.changed["w"] = 9
        self.assertFalse(sample()["waiting"])
        team.changed.clear()
        relay["messages"].append(dict(msg,to="w",created=11,status="queued",**{"from":"h"}))
        self.assertFalse(sample()["waiting"])
        relay["messages"][-1]["status"] = "received"
        self.assertFalse(sample()["waiting"])
        relay["messages"].pop()
        rows["active"]["status"] = "paused"
        self.assertFalse(sample()["waiting"])
        rows["active"]["status"] = "pending"
        fake = Mock(Blocked=native.Blocked)
        fake._fleet_registry_state.return_value = registry
        with tempfile.TemporaryDirectory() as root, patch.dict(env,STATE=pathlib.Path(root),API={"mios_worker_launch":fake}):
            last = {}
            for now in (10,11):
                mod["refresh_review"]("h",team,"/head",relay,last,now)
            fake._fleet_registry_state.assert_called_once()
            path, = pathlib.Path(root).glob("refill-*.json")
            self.assertEqual(path.stat().st_mode & 0o777,0o600)
            self.assertEqual(json.loads(path.read_text()),sample())
            self.assertIsNone(rows["next"]["owner"])

    def test_completed_without_mail_refreshes_once_per_shortlist(self):
        team = mod["Roster"]()
        team["w"] = ("%3", "headless-waiting", 12, "/wt", "old")
        team.launches["w"] = "launch"
        team.activity["w"] = "done"
        state = dict(agents={"h": {}, "w": {}}, messages=[])
        row = dict(id="next", number=110, status="pending", title="private")
        def hint(now):
            snap = mod["review_snapshot"]("h", team, state, ([row], {"next":row}), now)
            return mod["roadmap_hint"](snap)
        tag, prompt = hint(30)
        self.assertTrue(tag)
        self.assertIn("110", prompt)
        self.assertNotIn("private", prompt)
        self.assertEqual(hint(60)[0], tag)
        row["number"] = 120
        self.assertNotEqual(hint(90)[0], tag)
        state["agents"]["w"]["paused"] = True
        self.assertEqual(hint(120), ("", ""))
        state["agents"]["w"].clear()
        row["owner"] = "peer"
        self.assertEqual(hint(150), ("", ""))
        row.update(owner=None, number="untrusted")
        self.assertEqual(hint(180), ("", ""))

    def test_registry_outage_does_not_suppress_delivery(self):
        api = Mock(Blocked=native.Blocked)
        api._fleet_registry.side_effect = native.Blocked("fleet_registry_mismatch")
        review = {}
        self.assertIn("unavailable", mod["release_context"](api, "/wt", {}, review))
        self.assertFalse(review)

    def test_missing_report_deadlines(self):
        f = mod["deadlines"]
        team = {"worker":("%19",)}
        messages = [{"from":"head","to":"worker","created":50}]
        self.assertFalse(f(messages,"head",team,349))
        self.assertEqual(f(messages,"head",team,350)[0][1],"5m-no-report")
        self.assertEqual(f(messages,"head",team,950)[0][1],"15m-no-report")
        messages.append({"from":"worker","to":"head","created":100})
        self.assertFalse(f(messages,"head",team,950))

    def test_queue_backpressure_is_thread_specific_and_readonly(self):
        import sqlite3
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            self.assertFalse(mod["queue_busy"]("a",root))
            db = root/"queue_42.sqlite"
            con = sqlite3.connect(db)
            con.execute("CREATE TABLE queued_items(thread_id TEXT)")
            con.execute("INSERT INTO queued_items VALUES ('a')")
            con.commit()
            self.assertTrue(mod["queue_busy"]("a",root))
            self.assertFalse(mod["queue_busy"]("b",root))
            self.assertEqual(con.execute("SELECT * FROM queued_items").fetchall(),[("a",)])
            con.execute("DELETE FROM queued_items")
            con.commit()
            self.assertFalse(mod["queue_busy"]("a",root))
            con.close()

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

    def test_empty_line_editor_prompt_is_idle(self):
        # Screens built from the SSOT: an empty prompt line is idle, the same line
        # with text in it is not, and every busy marker vetoes idle.
        goal = cfg["mcp"]["tmux"]["workspace"]["feed"]["global_goal"]
        empty = "│ > │"
        self.assertTrue(any(p.search(empty) for p in env["IDLE_PROMPT"]))
        self.assertTrue(mod["idle"](goal+"\n"+empty))
        self.assertFalse(mod["idle"](goal+"\n│ > "+goal+" │"))
        for marker in cfg["mcp"]["tmux"]["workspace"]["dispatch"]["busy_markers"]:
            self.assertFalse(mod["idle"](marker+"\n"+empty), marker)

    def test_faint_prompt_hint_is_empty_but_typed_text_is_a_draft(self):
        # tmux capture-pane -e: a prompt glyph, a no-break space, then a dimmed
        # suggestion. The hint is not a draft; the same words undimmed are.
        glyph = "\x1b[38;5;248m❯\xa0\x1b[39m"
        ghost = glyph + "\x1b[2mTry \"fix lint errors\"\x1b[22m"
        self.assertTrue(any(p.search("❯ ") for p in env["IDLE_PROMPT"]))
        self.assertTrue(mod["idle"]("output\n" + glyph))
        self.assertTrue(mod["idle"]("output\n" + ghost))
        self.assertFalse(mod["idle"]("output\n" + glyph + "Try \"fix lint errors\""))
        self.assertFalse(mod["idle"]("output\n" + glyph + "typed\x1b[2m ghost\x1b[0m"))
        self.assertFalse(mod["idle"]("output\n" + glyph + "\x1b[2mghost\x1b[22m typed"))
        # Without the faint handling a hint in no known wording reads as a typed
        # draft: the control (the wording fallback only covers known hints).
        odd = glyph + "\x1b[2mrefactor the parser\x1b[22m"
        self.assertTrue(mod["idle"]("output\n" + odd))
        self.assertFalse(mod["idle"]("output\n" + mod["screen_text"](odd)))
        # A busy marker vetoes idle even when it is itself dimmed.
        for marker in cfg["mcp"]["tmux"]["workspace"]["dispatch"]["busy_markers"]:
            self.assertFalse(mod["idle"]("\x1b[2m" + marker + "\x1b[0m\n" + ghost), marker)

    def test_screen_text_decodes_colour_and_faint_runs(self):
        raw = "\x1b[38;5;2mgreen\x1b[0m \x1b[38;2;1;2;3;2mdim\x1b[22m plain\xa0end"
        self.assertEqual(mod["screen_text"](raw), "green dim plain end")
        self.assertEqual(mod["screen_text"](raw, faint=False), "green  plain end")
        # 38;5;2 is a palette index, not the faint attribute.
        self.assertEqual(mod["screen_text"]("\x1b[38;5;2mkept\x1b[0m", faint=False), "kept")

    def test_can_notify_and_stalled_read_escaped_captures(self):
        busy = "\x1b[1mWorking\x1b[0m (esc to interrupt)\n\x1b[2m› Ask Codex to do anything\x1b[0m"
        self.assertFalse(mod["can_notify"](busy, False, True, 10**6))
        self.assertTrue(mod["can_notify"](busy, True, True, 0))
        self.assertTrue(mod["stalled"]("\x1b[31mGoal stalled (/goal resume)\x1b[0m\n› Ask Codex to do anything"))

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

    def test_auto_reflows_parked_workers_only_on_viewport_change(self):
        call = Mock()
        ui = dict(window="@3", pane="%1")
        states = ["59x33|59x33|0|auto|portrait", "274x62|59x33|1|auto|portrait",
                  "274x62|59x33|0|compact|compact", "274x62|59x33|0|workers|compact",
                  "274x62|59x33|0|auto|portrait", "180x110|90x30|0|auto|compact",
                  "274x62|152x46|0|auto|workers_expanded"]
        with patch.dict(env, API={"_workspace_call":call, "_WORKSPACE_OBSERVER_COMMAND":"watch"},
                        LAYOUT={}, tm=Mock(side_effect=states)):
            for index in range(len(states)):
                mod["retile"](ui, {"worker":("%3",)})
                self.assertEqual(call.call_count, max(0, index-3))
            call.assert_called_with("resize", ui, observer_command="watch")

    def test_silent_stall_notifies_busy_head_once(self):
        state = {"agents":{"h":{"kind":"codex"}}, "messages":[]}
        group = [("h", {"w":("%1","codex",5,"/wt","task")}, ("%0","codex",4,"/head","head"))]
        queue = Mock(return_value=Mock(returncode=0))
        seen, last = set(), {"health:h":9999999999}
        exe = Mock()
        exe.name = "codex"
        exe.stat.return_value.st_uid = 0
        def tm(cmd, *args):
            return "0" if cmd=="display-message" else "Working (esc to interrupt) › Ask Codex to do anything"
        with patch.dict(env, API={"mios_worker_launch":native},
                        blockers=Mock(return_value=[("%1","goal-stalled","task")]),
                        inventory=Mock(return_value="verified sample"), release_context=Mock(return_value="live claims"),
                        recipients=Mock(return_value=group), chat=Mock(return_value="uuid"),
                        tm=tm, read=Mock(return_value=state), record=Mock()), \
                patch.object(pathlib.Path,"resolve",return_value=exe), \
                patch.object(env["subprocess"],"run",queue):
            with patch.dict(env, queue_busy=Mock(return_value=True)):
                mod["dispatch"](state,seen,last)
                queue.assert_not_called()
                self.assertFalse(seen)
            mod["dispatch"](state,seen,last)
            last.pop("h")
            mod["dispatch"](state,seen,last)
            queue.assert_called_once()
            self.assertEqual(queue.call_args.kwargs["cwd"],"/head")
            self.assertIn("%1 goal-stalled",queue.call_args.args[0][-1])
            self.assertIn("verified sample",queue.call_args.args[0][-1])
            self.assertIn("live claims",queue.call_args.args[0][-1])
            self.assertIn("next eligible task",queue.call_args.args[0][-1])
            self.assertNotIn("--resume",queue.call_args.args[0])

    def test_notify_once_and_only_owned(self):
        state = {"agents":{"h":{"kind":"codex"}}, "messages":[
            dict(message_id="m",created=1,status="queued",to="w",**{"from":"h"})]}
        group = [("h", {"w":("%1","codex",5,"/wt","task")}, ("%0","codex",4,"/head","head"))]
        queue = Mock(return_value=Mock(returncode=0))
        seen, last = set(), {"health:h":9999999999}
        exe = Mock(name="executable")
        exe.name="codex"
        exe.stat.return_value.st_uid=0
        with patch.dict(env, API={"mios_worker_launch":native}, blockers=Mock(return_value=[]), deadlines=Mock(return_value=[]), recipients=Mock(return_value=group), chat=Mock(return_value="uuid"),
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


    def test_non_codex_idle_prompts_and_negative_controls(self):
        positives = [
            ("agy", "│ > Type your message... │"),
            ("claude", '❯ Try "fix tests"'),
            ("gemini", "> Type your message"),
            ("copilot", "> Ask anything"),
            ("opencode", "> Enter a prompt"),
            ("generic", "> What would you like to do?"),
            ("line_scoped_what_would_you_like_ok", "Ready\n│ > What would you like to do? │"),
            ("empty", "│ > │"),
            ("codex", "› Ask Codex to do anything"),
        ]
        for kind, screen in positives:
            with self.subTest(positive=kind):
                self.assertTrue(mod["idle"](screen))

        negatives = [
            *[(f"non_codex_busy:{m}", f"{m}\n│ > Type your message... │") for m in env["NON_CODEX_BUSY"]],
            *[(f"busy_marker:{m}", f"{m}\n> Enter a prompt") for m in env["BUSY_MARKERS"]],
            ("draft_box", "│ > my edit │"),
            ("draft_codex", "› draft text"),
            ("draft_claude", "❯ some user draft"),
            ("draft_multiline", "> editing\n> second line"),
            ("real_would_you_like_empty", "Would you like to run shell?\n│ > │"),
            ("real_would_you_like_codex", "Do you want to proceed? Would you like to apply?\n› Ask Codex to do anything"),
            ("real_would_you_like_hint", "Would you like to allow?\n> Type your message"),
            ("line_scoped_what_would_you_like_veto", "What would you like to run?\n│ > What would you like to do? │"),
        ]
        for label, screen in negatives:
            with self.subTest(negative=label):
                self.assertFalse(mod["idle"](screen))

    def test_non_codex_sync_titles_head_status(self):
        roster = mod["Roster"]()
        cases = [
            ("Thinking...\n> ", "running"),
            ("Running tool read_file\n│ > │", "running"),
            ("Streaming · Press Esc", "running"),
            ("Allow once\n> Type your message", "blocked"),
            ("Allow always\n> Enter a prompt", "blocked"),
            ("Waiting for permission\n❯ ", "blocked"),
            ("Goal stalled (/goal resume)\n│ > │", "blocked"),
            ("│ > Type your message... │", "waiting"),
            ('❯ Try "refactor"', "waiting"),
            ("> Ask anything", "waiting"),
        ]
        for screen, expected in cases:
            with self.subTest(expected=expected, screen=screen):
                def tm(cmd, *args, scr=screen):
                    if cmd == "list-panes":
                        return "%1|head||||unknown||Old"
                    if cmd == "capture-pane":
                        return scr
                    return ""
                mock_tm = Mock(side_effect=tm)
                with patch.dict(env, tm=mock_tm):
                    mod["sync_titles"]("%1", roster, {})
                mock_tm.assert_any_call("set-option", "-p", "-t", "%1", "@mios-agent-state", expected)

    def test_recipients_worker_kind_fallback_and_adopted_exclusion(self):
        import stat
        namespace = mod["workspace_socket"]
        current = {"terminal": {"desktop": {"namespace": "owned-1"}}}
        legacy = {"keybindings": {"socket_name": "owned-1"}}
        for data in (current, legacy, current | legacy):
            self.assertEqual(namespace(data), "owned-1")
        for name in ("", "../foreign", "other", None, 3):
            with self.assertRaises(ValueError):
                namespace(legacy | {"terminal": {"desktop": {"namespace": name}}})
        for data in ({}, {"keybindings": {"socket_name": "../bad"}}, legacy | {"terminal": None}):
            with self.assertRaises(ValueError):
                namespace(data)
        pid = os.getpid()
        active_launch = "a" * 64
        adopted_launch = "b" * 64
        with tempfile.TemporaryDirectory() as root:
            state_dir = pathlib.Path(root)
            launches = state_dir / "worker-launches"
            launches.mkdir()
            common = dict(state="cli_started", head_id="head-key", head_pane="%1", generation="g1",
                          socket="/run/tmux/sock", window="@1", bootstrap_pid=pid, bootstrap_start=100,
                          cli_pid=pid, execution="interactive", task_id="task-1", worktree=root)
            (launches / f"{active_launch}.json").write_text(json.dumps(
                dict(common, worker_id="w-fallback", pane="%2", launch_id=active_launch, agent="claude", adopted=False)))
            (launches / f"{adopted_launch}.json").write_text(json.dumps(
                dict(common, worker_id="w-adopted", pane="%3", launch_id=adopted_launch, agent="agy", adopted=True)))
            panes = "\n".join([
                f"%1|head|agy|{pid}|0|%1|||",
                f"%2|worker||{pid}|0||{active_launch}|%1|{active_launch}",
                f"%3|worker|agy|{pid}|0||{adopted_launch}|%1|{adopted_launch}",
            ])
            state = {"agents": {"head-key": {"expires": time.time() + 60, "runtime_pid": pid, "runtime_start": 100}}}
            fake_native = Mock()
            fake_native._generation_head_id.return_value = "head-key"
            fake_native.process_identity.return_value = (pid, 100)
            fake_native.descendant.return_value = True
            fake_api = {
                "mios_worker_launch": fake_native,
                "mios_toml": Mock(load_merged=Mock(return_value={"mcp": {"tmux": {"workspace": {"head": {}}}}})),
                "_head_brief_args": Mock(return_value=([], {"MIOS_HEAD_RELAY_ID": "head"})),
                "_human_tmux_context": Mock(return_value={"socket": "/run/tmux/sock", "window": "@1"}),
                "_workspace_call": Mock(return_value={"managed": True, "head": "%1", "window": "@1", "generation": "g1"}),
            }
            def tm(cmd, *args):
                if cmd == "list-panes":
                    return panes
                if cmd == "display-message":
                    return "/run/tmux/sock"
                return ""
            with patch.dict(env, API=fake_api, STATE=state_dir, tm=tm), \
                 patch.object(pathlib.Path, "lstat", return_value=Mock(st_mode=stat.S_IFSOCK, st_uid=os.getuid())) as node:
                rows = list(mod["recipients"](state, dry=True))
                node.return_value.st_uid += 1
                self.assertFalse(list(mod["recipients"](state, dry=True)))
                node.return_value = Mock(st_mode=stat.S_IFLNK, st_uid=os.getuid())
                self.assertFalse(list(mod["recipients"](state, dry=True)))
        self.assertEqual(len(rows), 1)
        key, workers, head = rows[0]
        self.assertEqual(key, "head-key")
        self.assertEqual(head[:2], ("%1", "agy"))
        self.assertEqual(list(workers.keys()), ["w-fallback"])
        self.assertEqual(workers["w-fallback"][1], "claude")

    def test_non_codex_blockers_cwd_and_prompts_without_auto_approve(self):
        import os
        pid = os.getpid()
        cwd = os.getcwd()
        head = ("%0", "agy", pid, cwd, "head")
        for kind in ("agy", "claude", "gemini", "opencode", "copilot"):
            worker = ("%1", kind, pid, cwd, "task-1")
            with self.subTest(kind=kind, case="goal-stalled"):
                def tm_stalled(cmd, *args):
                    if cmd == "display-message":
                        return f"Worker|0|0|{pid}"
                    return "Goal stalled (/goal resume)\n│ > Type your message... │" if args[1] == "%1" else ""
                api = Mock(descendant=Mock(return_value=True), routine_prompt=Mock(side_effect=AssertionError("no codex auto-approve")))
                mock_tm = Mock(side_effect=tm_stalled)
                with patch.dict(env, tm=mock_tm, chat=Mock(side_effect=AssertionError("no codex chat"))):
                    self.assertEqual(mod["blockers"]({"w": worker}, head, api, False), [("%1", "goal-stalled", "task-1")])
                self.assertFalse(any(c.args[0] == "send-keys" for c in mock_tm.call_args_list))

            with self.subTest(kind=kind, case="action-required"):
                prompt_screen = ('Allow the mios-control MCP server to run tool "system_status"? '
                                 'Allow once | Allow always')
                def tm_action(cmd, *args):
                    if cmd == "display-message":
                        title = "[ ! ] Action Required | Worker" if args[1] == "%1" else "Head"
                        return f"{title}|0|0|{pid}"
                    return prompt_screen if args[1] == "%1" else ""
                api = Mock(descendant=Mock(return_value=True), routine_prompt=Mock(return_value="system_status"))
                mock_tm = Mock(side_effect=tm_action)
                with patch.dict(env, tm=mock_tm, chat=Mock(side_effect=AssertionError("no codex chat"))):
                    alerts = mod["blockers"]({"w": worker}, head, api, False)
                self.assertEqual(len(alerts), 1)
                self.assertEqual(alerts[0][:2], ("%1", "system_status"))
                api.routine_prompt.assert_not_called()
                self.assertFalse(any(c.args[0] == "send-keys" for c in mock_tm.call_args_list))

            with self.subTest(kind=kind, case="negative-wrong-cwd-and-descendant"):
                with tempfile.TemporaryDirectory() as other_dir:
                    bad_cwd_worker = ("%1", kind, pid, other_dir, "task-1")
                    api = Mock(descendant=Mock(return_value=True))
                    with patch.dict(env, tm=lambda cmd, *a: f"Worker|0|0|{pid}" if cmd == "display-message" else ("Allow once" if a[1] == "%1" else "")):
                        self.assertEqual(mod["blockers"]({"w": bad_cwd_worker}, head, api, False), [])
                api = Mock(descendant=Mock(return_value=False))
                with patch.dict(env, tm=lambda cmd, *a: f"Worker|0|0|{pid}" if cmd == "display-message" else ("Allow once" if a[1] == "%1" else "")):
                    self.assertEqual(mod["blockers"]({"w": worker}, head, api, False), [])

    def test_deadlines_verify_delivery_for_non_codex_kinds(self):
        sent = {"from": "h", "to": "w", "created": 10, "status": "received"}
        reply = {"from": "w", "to": "h", "created": 20, "message_id": "progress"}
        for kind in ("agy", "claude", "gemini", "opencode", "copilot", "vibe"):
            with self.subTest(kind=kind):
                workers = {"w": ("%2", kind, 1, "/", "t")}
                self.assertFalse(mod["deadlines"]([sent, reply], "h", workers, 909))
                self.assertEqual(mod["deadlines"]([sent, reply], "h", workers, 910),
                                 [("%2", "15m-verify-delivery", "w-10")])
        self.assertFalse(mod["deadlines"]([sent, reply], "h", {"w": ("%2", "", 1, "/", "t")}, 910))

    def test_non_codex_dispatch_positive_head_and_worker_matrix(self):
        now = 1_000_000
        cases = [
            ("agy", "│ > Type your message... │", False),
            ("claude", '❯ Try "fix tests"', False),
            ("gemini", "> Type your message", False),
            ("opencode", "> Enter a prompt", False),
            ("copilot", "> Ask anything", False),
            ("agy", "│ > Type your message... │", True),
            ("claude", '❯ Try "review"', True),
        ]
        for kind, idle_screen, wake_head in cases:
            with self.subTest(kind=kind, wake_head=wake_head), tempfile.TemporaryDirectory() as root:
                state_dir = pathlib.Path(root)
                journal = state_dir / "journal.jsonl"
                src, dst = ("w", "h") if wake_head else ("h", "w")
                state = {
                    "agents": {"h": {"kind": kind if wake_head else "agy", "expires": now + 600},
                               "w": {"kind": kind, "expires": now + 600}},
                    "messages": [{"message_id": "m1", "created": now - 5, "status": "queued", "to": dst, "from": src}],
                }
                workers = mod["Roster"]()
                workers["w"] = ("%2", kind, 5, "/wt", "task-1")
                head = ("%1", kind if wake_head else "agy", 4, "/head", "head")
                group = [("h", workers, head)]
                seen, last = set(), {"health:h": now + 9999}
                last["h" if not wake_head else "w"] = now
                sent_keys = []
                draft = [None]
                target_pane = "%1" if wake_head else "%2"
                target_role = "head" if wake_head else "worker"
                def tm(cmd, *args):
                    if cmd == "display-message":
                        owner = target_pane if wake_head else "%1"
                        return f"{target_pane}|0|0|{target_role}|{owner}|{owner}|120"
                    if cmd == "capture-pane":
                        return f"│ > {draft[0]} │" if draft[0] is not None else idle_screen
                    if cmd == "send-keys":
                        sent_keys.append(args)
                        if len(args) >= 4 and args[2] == "-l":
                            draft[0] = args[3]
                        return ""
                    return ""
                with patch.dict(env, STATE=state_dir, JOURNAL=journal,
                                API={"mios_worker_launch": None},
                                blockers=Mock(return_value=[]), deadlines=Mock(return_value=[]),
                                refresh_review=Mock(return_value=None), wake_stalled=Mock(),
                                recipients=Mock(return_value=group), tm=tm), \
                     patch.object(env["time"], "time", return_value=now), \
                     patch.object(env["time"], "sleep", Mock()):
                    mod["dispatch"](state, seen, last)
                self.assertEqual(len(sent_keys), 2)
                self.assertEqual(sent_keys[0], ("-t", target_pane, "-l", TEXT))
                self.assertEqual(sent_keys[1], ("-t", target_pane, "Enter"))
                events = [json.loads(line) for line in journal.read_text().splitlines()]
                self.assertEqual([e["status"] for e in events], ["wake-attempt", "wake-submitted"])

    def test_non_codex_dispatch_negative_controls_and_headless_skip(self):
        now = 1_000_000
        scenarios = [
            "landed_missing",
            "landed_busy_marker",
            "not_idle",
            "screen_changed",
            "owner_failed",
            "headless_skipped",
            "headless_waiting_skipped",
        ]
        for scenario in scenarios:
            with self.subTest(scenario=scenario), tempfile.TemporaryDirectory() as root:
                state_dir = pathlib.Path(root)
                journal = state_dir / "journal.jsonl"
                wkind = ("headless" if scenario == "headless_skipped" else
                         "headless-waiting" if scenario == "headless_waiting_skipped" else "claude")
                state = {
                    "agents": {"h": {"kind": "agy", "expires": now + 600},
                               "w": {"kind": wkind, "expires": now + 600}},
                    "messages": [{"message_id": "m1", "created": now - 5, "status": "queued", "to": "w", "from": "h"}],
                }
                workers = mod["Roster"]()
                workers["w"] = ("%2", wkind, 5, "/wt", "task-1")
                group = [("h", workers, ("%1", "agy", 4, "/head", "head"))]
                seen, last = set(), {"health:h": now + 9999, "h": now}
                sent_keys = []
                captures = []
                def tm(cmd, *args):
                    if cmd == "display-message":
                        if scenario == "owner_failed":
                            return "%2|0|0|worker|%999|%999|120"
                        return "%2|0|0|worker|%1|%1|120"
                    if cmd == "capture-pane":
                        captures.append(len(captures))
                        idx = len(captures)
                        if scenario == "not_idle":
                            return "Thinking...\n❯ "
                        if scenario == "screen_changed" and idx >= 2:
                            return '❯ user typed something'
                        if idx >= 3:
                            if scenario == "landed_missing":
                                return '❯ Try "fix"'
                            if scenario == "landed_busy_marker":
                                return "Allow once MiOS Workspace"
                        return '❯ Try "fix"'
                    if cmd == "send-keys":
                        sent_keys.append(args)
                        return ""
                    return ""
                with patch.dict(env, STATE=state_dir, JOURNAL=journal,
                                API={"mios_worker_launch": None},
                                blockers=Mock(return_value=[]), deadlines=Mock(return_value=[]),
                                refresh_review=Mock(return_value=None), wake_stalled=Mock(),
                                recipients=Mock(return_value=group), tm=tm), \
                     patch.object(env["time"], "time", return_value=now), \
                     patch.object(env["time"], "sleep", Mock()):
                    mod["dispatch"](state, seen, last)
                self.assertFalse(any(len(a) >= 2 and a[-1] == "Enter" for a in sent_keys))
                if scenario in ("landed_missing", "landed_busy_marker"):
                    self.assertEqual(len(sent_keys), 1)
                    self.assertEqual([json.loads(line)["status"] for line in journal.read_text().splitlines()],
                                     ["wake-attempt", "wake-unverified"])
                elif scenario in ("headless_skipped", "headless_waiting_skipped"):
                    self.assertEqual(sent_keys, [])
                    self.assertFalse(journal.exists())
                elif scenario == "screen_changed":
                    self.assertEqual(sent_keys, [])
                    self.assertEqual([json.loads(line)["status"] for line in journal.read_text().splitlines()],
                                     ["wake-attempt", "wake-skipped"])
                else:
                    self.assertEqual(sent_keys, [])
                    self.assertEqual([json.loads(line)["status"] for line in journal.read_text().splitlines()],
                                     ["wake-skipped"])

    def test_codex_and_non_codex_mixed_dispatch_regression(self):
        now = 1_000_000
        with tempfile.TemporaryDirectory() as root:
            state_dir = pathlib.Path(root)
            journal = state_dir / "journal.jsonl"
            state = {
                "agents": {"h": {"kind": "codex", "expires": now + 600}},
                "messages": [
                    {"message_id": "m-codex", "created": now - 5, "status": "queued", "to": "wc", "from": "h"},
                    {"message_id": "m-agy", "created": now - 5, "status": "queued", "to": "wa", "from": "h"},
                    {"message_id": "m-hl", "created": now - 5, "status": "queued", "to": "wh", "from": "h"},
                ],
            }
            (state_dir / "state.json").write_text(json.dumps(state))
            workers = mod["Roster"]()
            workers["wc"] = ("%2", "codex", 5, "/wt-c", "t1")
            workers["wa"] = ("%3", "agy", 6, "/wt-a", "t2")
            workers["wh"] = ("%4", "headless-waiting", 7, "/wt-h", "t3")
            group = [("h", workers, ("%1", "codex", 4, "/head", "head"))]
            seen, last = set(), {"health:h": now + 9999, "h": now}
            sent_keys, agy_draft = [], [None]
            def tm(cmd, *args):
                pane = args[1] if len(args) > 1 and args[0] in ("-t", "-pt") else ""
                if cmd == "display-message":
                    return "0" if pane == "%2" else "%3|0|0|worker|%1|%1|120"
                if cmd == "capture-pane":
                    if pane == "%2":
                        return "› Ask Codex to do anything"
                    return f"│ > {agy_draft[0]} │" if agy_draft[0] is not None else "│ > Type your message... │"
                if cmd == "send-keys":
                    sent_keys.append(args)
                    if len(args) >= 4 and args[2] == "-l":
                        agy_draft[0] = args[3]
                return ""
            exe = Mock()
            exe.name = "codex"
            exe.stat.return_value.st_uid = 0
            exe.is_relative_to.return_value = True
            queue = Mock(return_value=Mock(returncode=0))
            fake_native = Mock(descendant=Mock(return_value=True))
            with patch.dict(env, STATE=state_dir, JOURNAL=journal,
                            API={"mios_worker_launch": fake_native},
                            blockers=Mock(return_value=[]), deadlines=Mock(return_value=[]),
                            refresh_review=Mock(return_value=None), wake_stalled=Mock(),
                            recipients=Mock(return_value=group), chat=Mock(return_value="uuid"), tm=tm), \
                 patch.object(env["time"], "time", return_value=now), \
                 patch.object(env["time"], "sleep", Mock()), \
                 patch.object(pathlib.Path, "resolve", return_value=exe), \
                 patch.object(env["subprocess"], "run", queue):
                mod["dispatch"](state, seen, last)
            queue.assert_called_once()
            self.assertEqual(queue.call_args.kwargs["cwd"], "/wt-c")
            self.assertEqual(sent_keys, [("-t", "%3", "-l", TEXT), ("-t", "%3", "Enter")])
            self.assertEqual(len(seen), 1)

    def test_non_codex_dispatch_delayed_echo_and_poll_abort(self):
        now = 1_000_000
        idle_screen = "│ > Type your message... │"
        for scenario in ("delayed_echo", "busy_during_poll"):
            with self.subTest(scenario=scenario), tempfile.TemporaryDirectory() as root:
                state_dir = pathlib.Path(root)
                journal = state_dir / "journal.jsonl"
                state = {
                    "agents": {"h": {"kind": "agy", "expires": now + 600},
                               "w": {"kind": "claude", "expires": now + 600}},
                    "messages": [{"message_id": "m1", "created": now - 5, "status": "queued", "to": "w", "from": "h"}],
                }
                workers = mod["Roster"]()
                workers["w"] = ("%2", "claude", 5, "/wt", "task-1")
                group = [("h", workers, ("%1", "agy", 4, "/head", "head"))]
                seen, last = set(), {"health:h": now + 9999, "h": now}
                sent_keys, draft, poll_calls = [], [None], [0]
                def tm(cmd, *args):
                    if cmd == "display-message":
                        return "%2|0|0|worker|%1|%1|120"
                    if cmd == "capture-pane":
                        if draft[0] is None:
                            return idle_screen
                        poll_calls[0] += 1
                        if scenario == "delayed_echo":
                            return f"│ > {draft[0]} │" if poll_calls[0] >= 3 else idle_screen
                        return "Allow once\n│ > Type your message... │" if poll_calls[0] >= 2 else idle_screen
                    if cmd == "send-keys":
                        sent_keys.append(args)
                        if len(args) >= 4 and args[2] == "-l":
                            draft[0] = args[3]
                    return ""
                with patch.dict(env, STATE=state_dir, JOURNAL=journal,
                                API={"mios_worker_launch": None},
                                blockers=Mock(return_value=[]), deadlines=Mock(return_value=[]),
                                refresh_review=Mock(return_value=None), wake_stalled=Mock(),
                                recipients=Mock(return_value=group), tm=tm), \
                     patch.object(env["time"], "time", return_value=now), \
                     patch.object(env["time"], "sleep", Mock()):
                    mod["dispatch"](state, seen, last)
                events = [json.loads(line)["status"] for line in journal.read_text().splitlines()]
                if scenario == "delayed_echo":
                    self.assertEqual(poll_calls[0], 4)
                    self.assertEqual(len(sent_keys), 2)
                    self.assertEqual(sent_keys[1], ("-t", "%2", "Enter"))
                    self.assertEqual(events, ["wake-attempt", "wake-submitted"])
                else:
                    self.assertEqual(poll_calls[0], 2)
                    self.assertEqual(len(sent_keys), 1)
                    self.assertEqual(events, ["wake-attempt", "wake-unverified"])



# Per-kind relay wake against a private tmux server and stub clients; never a live pane.
WORKSPACE = cfg["mcp"]["tmux"]["workspace"]
POLICY = WORKSPACE["dispatch"]
TEXT = POLICY["wake_text"]
BUSY, DIALOG = POLICY["busy_markers"][0], POLICY["busy_markers"][-2]
TEMPLATES = {**WORKSPACE["head"].get("prompt_args", {}), **WORKSPACE.get("worker_prompt_args", {})}
# Every catalogued CLI that can run as an interactive worker or head.
INTERACTIVE = sorted(row["name"] for row in cfg["agent_cli"]["tools"]
                     if row.get("mcp") and row.get("kind") != "cloud" and row["name"] in TEMPLATES)
TYPED = [kind for kind in INTERACTIVE if POLICY["wake"].get(kind) == "type"]
LIVE_SOCKET = os.environ.get("TMUX", "").rsplit(",", 2)[0]

# A stand-in for an agent CLI: one input line, a log of every submitted line.
STUB = r'''
import os, sys, termios, tty
shape, mode, marker, log = sys.argv[1:5]
buf = "operator text" if mode == "draft" else ""
def draw():
    shown = buf.upper() if mode == "mangle" else buf
    rows = ["\x1b[2J\x1b[H" + "stub client", "last reply line"]
    if mode in ("busy", "dialog"):
        rows.append(marker)
    if mode == "ghost" and not buf:
        # The last prompt offered again as a dim suggestion: on screen, not typed.
        shown = "\u00a0\x1b[2mprevious prompt text\x1b[0m" + " " * 40
    rows.append(("| > " + shown.ljust(60) + " |") if shape == "box" else ("> " + shown))
    sys.stdout.write("\r\n".join(rows))
    sys.stdout.flush()
tty.setcbreak(0)
draw()
while True:
    ch = os.read(0, 1).decode(errors="ignore")
    if ch in "\r\n":
        with open(log, "a") as f:
            f.write(buf + "\n")
        buf = ""
    elif ch.isprintable():
        buf += ch
    draw()
'''


class PrivateWorkspace(unittest.TestCase):
    def setUp(self):
        self.tmux_bin = shutil.which("tmux")
        self.assertTrue(self.tmux_bin, "tmux is required for this test")
        self.tmp = pathlib.Path(tempfile.mkdtemp(prefix="mios-wake-kinds-")).resolve()
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        self.socket = "mios-wake-kinds-%d" % os.getpid()
        self.assertNotEqual(self.socket, cfg["terminal"]["desktop"]["namespace"])
        self.shell_env = {"PATH": os.environ["PATH"], "HOME": str(self.tmp), "TMUX_TMPDIR": str(self.tmp)}
        self.assertNotEqual(str(self.tmp/("tmux-%d" % os.getuid())/self.socket), LIVE_SOCKET)
        (self.tmp/"stub.py").write_text(STUB)
        self.state_dir = self.tmp/"state"
        self.state_dir.mkdir(mode=0o700)
        self.journal = self.state_dir/"workspace-delivery.jsonl"
        self.count = 0
        # A foreground server is this test's own child, so the test can reap it:
        # PID 1 of a container may never collect a daemonised one.
        self.server = subprocess.Popen([self.tmux_bin, "-L", self.socket, "-f", "/dev/null", "-D"],
                                       env=self.shell_env, stdin=subprocess.DEVNULL,
                                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        deadline = time.monotonic() + 10
        while not (self.tmp/("tmux-%d" % os.getuid())/self.socket).exists():
            self.assertLess(time.monotonic(), deadline, "private tmux server did not start")
            time.sleep(.02)
        self.head = self.client("head", POLICY_HEAD_KIND, "idle", first=True)
        self.tag(self.head, "@mios-agent-role", "head")
        self.tag(self.head, "@mios-workspace-head", self.head)
        self.addCleanup(self.stop_server)
        patches = patch.dict(env, SOCKET=self.socket, STATE=self.state_dir, JOURNAL=self.journal,
                             API={"mios_worker_launch": None}, blockers=Mock(return_value=[]),
                             deadlines=Mock(return_value=[]), refresh_review=Mock(return_value=None),
                             wake_stalled=Mock())
        patches.start()
        self.addCleanup(patches.stop)
        scoped = patch.dict(os.environ, self.shell_env, clear=True)
        scoped.start()
        self.addCleanup(scoped.stop)
        self.workers = mod["Roster"]()
        self.messages = []
        self.seen, self.last = set(), {}
        self.now = 1_000_000

    def stop_server(self):
        """End the stub clients while the server can still collect them, then collect the server."""
        quiet = dict(env=self.shell_env, capture_output=True, timeout=5)
        subprocess.run([self.tmux_bin, "-L", self.socket, "kill-session", "-t", "wake-kinds"], **quiet)
        deadline = time.monotonic() + 3
        while time.monotonic() < deadline and subprocess.run(
                ["pgrep", "-P", str(self.server.pid)], capture_output=True).returncode == 0:
            time.sleep(.05)
        subprocess.run([self.tmux_bin, "-L", self.socket, "kill-server"], **quiet)
        try:
            self.server.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.server.kill()
            self.server.wait()

    def tmux(self, *args):
        return subprocess.run([self.tmux_bin, "-L", self.socket, *args], env=self.shell_env,
                              capture_output=True, text=True, check=True, timeout=5).stdout.strip()

    def tag(self, pane, key, value):
        self.tmux("set-option", "-p", "-t", pane, key, value)

    def log(self, name):
        path = self.tmp/(name + ".log")
        return path.read_text().splitlines() if path.exists() else []

    def client(self, name, kind, mode, first=False):
        """A stub client pane; the prompt shape alternates so both idle patterns are exercised."""
        self.count += 1
        shape = "box" if self.count % 2 else "line"
        marker = DIALOG if mode == "dialog" else BUSY
        command = [sys.executable, str(self.tmp/"stub.py"), shape, mode, marker, str(self.tmp/(name + ".log"))]
        line = " ".join("'" + part + "'" for part in command)
        if first:
            self.tmux("new-session", "-d", "-s", "wake-kinds", "-x", "120", "-y", "30", line)
            pane = self.tmux("display-message", "-p", "#{pane_id}")
        else:
            pane = self.tmux("new-window", "-d", "-P", "-F", "#{pane_id}", line)
        deadline = time.monotonic() + 10
        while "stub client" not in self.tmux("capture-pane", "-pt", pane):
            self.assertLess(time.monotonic(), deadline, "stub client did not start")
            time.sleep(.05)
        return pane

    def worker(self, name, kind, mode="idle", owner=None, mail=True):
        pane = self.client(name, kind, mode)
        self.tag(pane, "@mios-agent-role", "worker")
        self.tag(pane, "@mios-workspace-worker", owner or self.head)
        self.workers[name] = (pane, kind, 1, "/wt", "task")
        if mail:
            self.mail("h", name)
        return pane

    def mail(self, sender, to):
        self.messages.append({"message_id": "m%d" % len(self.messages), "created": 1,
                              "status": "queued", "to": to, "from": sender})

    def dispatch(self, advance=0):
        self.now += advance
        state = {"agents": {"h": {}}, "messages": list(self.messages)}
        group = [("h", self.workers, (self.head, POLICY_HEAD_KIND, 1, "/head", "head"))]
        with patch.dict(env, recipients=Mock(return_value=group)), \
                patch.object(env["time"], "time", return_value=self.now):
            mod["dispatch"](state, self.seen, self.last)

    def settle(self, name, lines):
        """Wait for a stub to log what was submitted to it."""
        deadline = time.monotonic() + 5
        while len(self.log(name)) < lines and time.monotonic() < deadline:
            time.sleep(.05)
        return self.log(name)

    def rows(self, recipient=None):
        if not self.journal.exists():
            return []
        rows = [json.loads(line) for line in self.journal.read_text().splitlines()]
        return [row for row in rows if recipient in (None, row["recipient"])]

    def statuses(self, recipient):
        return [row["status"] for row in self.rows(recipient)]


# The head in these tests is a typed kind, so head delivery never needs a client queue.
POLICY_HEAD_KIND = TYPED[0] if TYPED else ""


class WakeEveryKind(PrivateWorkspace):
    def test_every_interactive_kind_has_a_wake_method(self):
        self.assertTrue(TYPED)
        self.assertEqual([kind for kind in INTERACTIVE if kind not in POLICY["wake"]], [])

    def test_idle_worker_of_each_typed_kind_gets_exactly_one_wake(self):
        for kind in TYPED:
            self.worker("w-" + kind, kind)
        self.dispatch()
        for kind in TYPED:
            with self.subTest(kind=kind):
                self.assertEqual(self.settle("w-" + kind, 1), [TEXT], f"{kind} worker was never woken")
                self.assertEqual(self.statuses("w-" + kind), ["wake-attempt", "wake-submitted"], kind)
        # The same unread mail is not typed again before the retry spacing.
        self.dispatch(advance=POLICY["worker_interval_s"])
        time.sleep(.5)
        for kind in TYPED:
            self.assertEqual(self.log("w-" + kind), [TEXT], kind)

    def test_dim_suggestion_on_the_input_line_is_not_typed_text(self):
        for name in ("ghost-box", "ghost-line"):
            pane = self.worker(name, TYPED[0], "ghost")
            self.assertIn("previous prompt text", self.tmux("capture-pane", "-pt", pane))
        self.dispatch()
        for name in ("ghost-box", "ghost-line"):
            with self.subTest(pane=name):
                self.assertEqual(self.settle(name, 1), [TEXT], f"{name}: a dim suggestion blocked the wake")
                self.assertEqual(self.statuses(name), ["wake-attempt", "wake-submitted"])

    def test_idle_worker_without_mail_is_left_alone(self):
        self.worker("quiet", TYPED[0], mail=False)
        self.dispatch()
        time.sleep(.5)
        self.assertEqual(self.log("quiet"), [])
        self.assertEqual(self.rows("quiet"), [])

    def test_busy_dialog_typed_text_mode_and_foreign_panes_get_nothing(self):
        kind = TYPED[0]
        panes = {
            "busy": self.worker("busy", kind, "busy"),
            "dialog": self.worker("dialog", kind, "dialog"),
            "draft": self.worker("draft", kind, "draft"),
            "foreign": self.worker("foreign", kind, owner="%999"),
            "mode": self.worker("mode", kind),
        }
        self.tmux("copy-mode", "-t", panes["mode"])
        before = {name: self.tmux("capture-pane", "-pt", pane) for name, pane in panes.items() if name != "mode"}
        self.dispatch()
        time.sleep(.5)
        reasons = {"busy": "busy", "dialog": "busy", "draft": "input-not-empty",
                   "foreign": "not-owned", "mode": "mode"}
        for name, reason in reasons.items():
            self.assertEqual(self.log(name), [], name)
            self.assertEqual([(row["status"], row["reason"]) for row in self.rows(name)],
                             [("wake-skipped", reason)], name)
        for name, screen in before.items():
            self.assertEqual(self.tmux("capture-pane", "-pt", panes[name]), screen, name)
        # A skipped pane is journalled once per reason, not once per poll.
        self.dispatch(advance=POLICY["poll_s"])
        self.assertEqual(len(self.rows("busy")), 1)

    def test_enter_is_not_pressed_when_the_line_is_not_exactly_ours(self):
        pane = self.worker("mangle", TYPED[0], "mangle")
        self.dispatch()
        time.sleep(.5)
        self.assertEqual(self.log("mangle"), [])
        self.assertEqual(self.statuses("mangle"), ["wake-attempt", "wake-unverified"])
        self.assertIn(TEXT.upper(), self.tmux("capture-pane", "-pt", pane))

    def test_unanswered_wakes_stop_and_the_head_is_told(self):
        pane = self.worker("deaf", TYPED[0])
        for attempt in range(POLICY["wake_attempts"]):
            self.dispatch(advance=POLICY["wake_retry_s"])
            self.assertEqual(self.settle("deaf", attempt + 1), [TEXT] * (attempt + 1))
        self.dispatch(advance=POLICY["wake_retry_s"])
        time.sleep(.5)
        self.assertEqual(self.log("deaf"), [TEXT] * POLICY["wake_attempts"])
        last = self.rows("deaf")[-1]
        self.assertEqual((last["status"], last["reason"], last["attempts"]),
                         ("undeliverable", "unanswered", POLICY["wake_attempts"]))
        self.assertEqual(self.tmux("show-options", "-pqv", "-t", pane, "@mios-workspace-undeliverable"), "unanswered")
        # The head's next wake names the pane, once.
        report = TEXT + POLICY["undeliverable_text"].format(panes=pane)
        self.dispatch(advance=POLICY["head_interval_s"])
        self.assertEqual(self.settle("head", 1), [report])
        self.dispatch(advance=POLICY["wake_retry_s"])
        time.sleep(.5)
        self.assertEqual(self.log("head"), [report])
        # Read mail clears the mark.
        self.messages.clear()
        self.dispatch(advance=POLICY["poll_s"])
        self.assertEqual(self.statuses("deaf")[-1], "wake-cleared")
        self.assertEqual(self.tmux("show-options", "-pqv", "-t", pane, "@mios-workspace-undeliverable"), "")

    def test_kind_without_a_wake_entry_is_reported_not_woken(self):
        self.assertNotIn("no-such-kind", POLICY["wake"])
        pane = self.worker("orphan", "no-such-kind")
        self.dispatch()
        time.sleep(.5)
        self.assertEqual(self.log("orphan"), [])
        self.assertEqual([(row["status"], row["reason"]) for row in self.rows("orphan")],
                         [("undeliverable", "no-method")])
        self.dispatch(advance=POLICY["head_interval_s"])
        self.assertEqual(self.settle("head", 1), [TEXT + POLICY["undeliverable_text"].format(panes=pane)])

    def test_pane_that_stays_blocked_is_reported_after_the_delivery_deadline(self):
        self.worker("stuck", TYPED[0], "dialog")
        self.dispatch()
        self.dispatch(advance=POLICY["deliverable_s"])
        self.assertEqual([(row["status"], row["reason"]) for row in self.rows("stuck")],
                         [("wake-skipped", "busy"), ("undeliverable", "busy")])
        self.assertEqual(self.log("stuck"), [])


class WakeHead(PrivateWorkspace):
    def test_idle_head_with_worker_mail_gets_one_wake(self):
        self.workers["w"] = ("%998", TYPED[0], 1, "/wt", "task")
        self.mail("w", "h")
        self.dispatch()
        self.assertEqual(self.settle("head", 1), [TEXT], f"{POLICY_HEAD_KIND} head was never woken")
        self.assertEqual(self.statuses("h"), ["wake-attempt", "wake-submitted"])

    def test_operator_text_in_the_head_pane_means_no_wake(self):
        self.workers["w"] = ("%998", TYPED[0], 1, "/wt", "task")
        self.mail("w", "h")
        self.tmux("send-keys", "-t", self.head, "-l", "operator is typing")
        deadline = time.monotonic() + 5
        while "operator is typing" not in self.tmux("capture-pane", "-pt", self.head):
            self.assertLess(time.monotonic(), deadline)
            time.sleep(.05)
        before = self.tmux("capture-pane", "-pt", self.head)
        self.dispatch()
        time.sleep(.5)
        self.assertEqual(self.log("head"), [])
        self.assertEqual(self.tmux("capture-pane", "-pt", self.head), before)
        self.assertEqual([(row["status"], row["reason"]) for row in self.rows("h")],
                         [("wake-skipped", "input-not-empty")])


class SelfStart(unittest.TestCase):
    """Without a systemd user manager the head's own server starts delivery."""

    @classmethod
    def setUpClass(cls):
        loader = importlib.machinery.SourceFileLoader(
            "mios_mcp_server_wake_kinds", str(ROOT/"usr/libexec/mios/mios-mcp-server"))
        cls.server = importlib.util.module_from_spec(importlib.util.spec_from_loader(loader.name, loader))
        loader.exec_module(cls.server)

    def start(self, enabled, manager):
        server = self.server
        merged = copy.deepcopy(cfg)
        merged["mcp"]["tmux"]["workspace"]["dispatch"]["self_start"] = enabled
        answer = manager if isinstance(manager, Exception) else Mock(returncode=manager)
        with patch.object(server.mios_toml, "load_merged", return_value=merged), \
                patch.object(server.subprocess, "run", side_effect=[answer]), \
                patch.object(server.subprocess, "Popen") as spawn, \
                patch("atexit.register") as on_exit:
            server._start_workspace_delivery()
        return spawn, on_exit

    def test_starts_once_when_no_user_manager_answers(self):
        for manager in (1, FileNotFoundError()):
            spawn, on_exit = self.start(True, manager)
            spawn.assert_called_once()
            argv = spawn.call_args.args[0]
            self.assertEqual(argv[-2:], [str(DISPATCH), "--self-exit"])
            self.assertTrue(spawn.call_args.kwargs["start_new_session"])
            on_exit.assert_called_once()
            # The server stops its child and collects it, so no orphan is left for PID 1.
            child = spawn.return_value
            child.poll.return_value = None
            on_exit.call_args.args[0]()
            child.terminate.assert_called_once()
            child.wait.assert_called_once()

    def test_not_started_under_a_user_manager_or_when_switched_off(self):
        for enabled, manager in ((True, 0), (False, 1)):
            spawn, _ = self.start(enabled, manager)
            spawn.assert_not_called()


class SelfExit(PrivateWorkspace):
    def run_main(self):
        merged = copy.deepcopy(cfg)
        merged["terminal"]["desktop"]["namespace"] = self.socket
        merged["mcp"]["tmux"]["workspace"]["dispatch"].update(idle_exit_s=1, poll_s=1)
        api = {"mios_toml": Mock(load_merged=Mock(return_value=merged))}
        relay = self.state_dir.parent/"xdg"/merged["mcp"]["agents"]["state_directory"]
        self.addCleanup(mod["configure"], cfg)
        with patch.dict(os.environ, {"XDG_STATE_HOME": str(self.state_dir.parent/"xdg")}), \
                patch.object(env["runpy"], "run_path", return_value=api), \
                patch.object(sys, "argv", ["mios-workspace-dispatch", "--self-exit"]), \
                patch.object(env["os"], "dup2"), \
                patch.dict(env, dispatch=Mock()):
            started = time.monotonic()
            mod["main"]()
        return time.monotonic() - started, relay

    def test_head_pane_is_seen_only_while_it_is_tagged_and_alive(self):
        self.assertTrue(mod["head_alive"]())
        self.tmux("set-option", "-pu", "-t", self.head, "@mios-agent-role")
        self.assertFalse(mod["head_alive"]())

    def test_leaves_when_no_head_pane_is_left_and_logs_privately(self):
        self.tmux("set-option", "-pu", "-t", self.head, "@mios-agent-role")
        elapsed, relay = self.run_main()
        self.assertLess(elapsed, 15)
        self.assertEqual((relay/"workspace-delivery.log").stat().st_mode & 0o777, 0o600)

    def test_second_instance_leaves_at_once(self):
        relay = self.state_dir.parent/"xdg"/cfg["mcp"]["agents"]["state_directory"]
        relay.mkdir(mode=0o700, parents=True)
        with (relay/"workspace-delivery.lock").open("a") as held:
            fcntl.flock(held, fcntl.LOCK_EX | fcntl.LOCK_NB)
            elapsed, _ = self.run_main()
        self.assertLess(elapsed, 1)


if __name__ == "__main__":
    unittest.main()
