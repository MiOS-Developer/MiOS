import sys,os,unittest,runpy,tempfile,json,time,re,subprocess,importlib.machinery,importlib.util
from pathlib import Path
from unittest.mock import patch,Mock
root=Path(__file__).resolve().parents[1]
sys.path.insert(0,str(root/"usr/lib/mios"))
import mios_worker_launch as w

HEAD={"_VERIFIED_WORKSPACE":"workspace_head"}
EXISTING_CONTEXT={"generation","head_id","visible","eligible_harnesses","head_worktree","head_revision","auto_worktree"}

def load_server():
    """The real MCP server module from this checkout; it shares the imported launcher."""
    loader=importlib.machinery.SourceFileLoader("mios_mcp_server_plan_test",str(root/"usr/libexec/mios/mios-mcp-server"))
    mod=importlib.util.module_from_spec(importlib.util.spec_from_loader(loader.name,loader))
    loader.exec_module(mod)
    return mod

class RetiredFleet(unittest.TestCase):
    CURRENT_BOOT = "00000000-0000-0000-0000-000000000001"
    PRIOR_BOOT = "00000000-0000-0000-0000-000000000002"
    CURRENT_BTIME = 1798478554

    def classify(self, row, *, agents=None, pane_ids="", boot=CURRENT_BOOT,
                 boot_time=CURRENT_BTIME, stat=None, state_text=None):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            if state_text is None:
                state_text = json.dumps({"agents": agents if agents is not None else {"w": {"expires": time.time()-1}}})
            (root / "state.json").write_text(state_text)
            with patch.object(w, "_current_boot_id", return_value=boot), \
                 patch.object(w, "_current_boot_time", return_value=boot_time), \
                 patch.object(w, "_tmux", return_value=pane_ids), \
                 patch.object(w.os, "stat", side_effect=stat or FileNotFoundError):
                return w._fleet_capacity_retired_receipts(
                    dict(generation="new", socket="/socket", ui={}), [row], root)

    def receipt(self, execution="headless", **changes):
        row = dict(state="cli_started", generation="old", execution=execution,
                   worker_id="w", launch_id="a"*64, cli_pid=40000001,
                   bootstrap_pid=40000002, socket="/socket", boot_id=self.PRIOR_BOOT,
                   task_id="task_old", current_task_id="task_old", scope="WS-OLD",
                   created=(self.CURRENT_BTIME-100)*1_000_000_000,
                   updated=(self.CURRENT_BTIME-100)*1_000_000_000)
        row.update(changes)
        return row

    def test_dead_previous_generation_execution_modes_free_capacity_only(self):
        for execution in ("headless", "interactive", None, "legacy"):
            with self.subTest(execution=execution):
                row = self.receipt(execution)
                before = dict(row)
                self.assertEqual(self.classify(row), {row["launch_id"]})
                self.assertEqual(row, before)

    def test_retirement_requires_expired_registration_current_boot_and_no_pane(self):
        row = self.receipt("interactive")
        self.assertFalse(self.classify(row, agents={"w": {"expires": time.time()+300}}))
        # A valid, parsed registry can prune an old-boot lease. Its absence is
        # enough only with the old boot witness plus the process/pane checks.
        self.assertEqual(self.classify(row, agents={}), {row["launch_id"]})
        self.assertFalse(self.classify(row, pane_ids=row["launch_id"]))
        self.assertFalse(self.classify(row, boot=None))
        self.assertFalse(self.classify(dict(row, boot_id="malformed")))
        self.assertFalse(self.classify(dict(row, boot_id=self.CURRENT_BOOT), agents={}))
        legacy_old = dict(row, boot_id=None,
                          created=(self.CURRENT_BTIME-1)*1_000_000_000,
                          updated=(self.CURRENT_BTIME-1)*1_000_000_000)
        self.assertEqual(self.classify(legacy_old, agents={}), {row["launch_id"]})
        self.assertFalse(self.classify(dict(legacy_old, updated=(self.CURRENT_BTIME+1)*1_000_000_000), agents={}))
        self.assertFalse(self.classify(dict(row, boot_id=self.CURRENT_BOOT), agents={"w": {"online": False}}))
        self.assertFalse(self.classify(dict(row, generation="new")))
        self.assertFalse(self.classify(dict(row, socket="/other")))
        self.assertFalse(self.classify(dict(row, state="outcome_unknown")))
        self.assertFalse(self.classify(dict(row, execution="future-mode")))
        self.assertFalse(self.classify(row, state_text="broken"))

    def test_live_cli_or_bootstrap_pid_keeps_capacity(self):
        row = self.receipt(None)
        def cli_alive(path):
            if path == "/proc/40000001":
                return object()
            raise FileNotFoundError(path)
        def bootstrap_alive(path):
            if path == "/proc/40000002":
                return object()
            raise FileNotFoundError(path)
        self.assertFalse(self.classify(row, stat=cli_alive))
        self.assertFalse(self.classify(row, stat=bootstrap_alive))
        self.assertFalse(self.classify(dict(row, cli_pid=None)))
        self.assertFalse(self.classify(dict(row, bootstrap_pid=None)))

    def test_pruned_legacy_manifest_subset_retires_only_with_old_boot_and_dead_processes(self):
        modes = ["interactive"]*38 + ["headless"]*22 + [None]*2
        old_ns = (self.CURRENT_BTIME-100)*1_000_000_000
        manifest = {"run_id": "fleet-legacy", "head_nodes": ["node-a"], "release": "a"*40,
                    "tasks": [{"id": f"task-{i}", "node": "node-a", "title": f"Task {i}",
                               "scope": f"WS-{i}", "task": f"Task body {i}"}
                              for i in range(1, 63)]}
        plan = w._fleet_plan(manifest, "node-a")
        worker_assignments = {a["worker_id"]: a for a in plan["assignments"]}
        task_assignments = {a["task_id"]: a for a in plan["assignments"]}
        rows = []
        targets = []
        for index, execution in enumerate(modes, 1):
            row = self.receipt(execution, boot_id=None, created=old_ns, updated=old_ns)
            row.update(worker_id=f"retired-worker-{index}", launch_id=f"{index:064x}",
                       task_id=f"task-{index}", current_task_id=f"task-{index}")
            rows.append(row)
            targets.append(w._fleet_receipt_assignment(row, worker_assignments, task_assignments))
        self.assertEqual(len([target for target in targets if target is not None]), 62)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "state.json").write_text(json.dumps({"agents": {
                f"live-worker-{index}": {"expires": time.time()+300} for index in range(14)
            }}))
            with patch.object(w, "_current_boot_id", return_value=self.CURRENT_BOOT), \
                 patch.object(w, "_current_boot_time", return_value=self.CURRENT_BTIME), \
                 patch.object(w, "_tmux", return_value=""), \
                 patch.object(w.os, "stat", side_effect=FileNotFoundError):
                retired = w._fleet_capacity_retired_receipts(
                    dict(generation="new", socket="/socket", ui={}), rows, root)
        self.assertEqual(len(retired), 62)
        self.assertEqual(retired, {row["launch_id"] for row in rows})

    def test_receipt_assignment_prefers_live_worker_then_exact_current_task(self):
        by_worker = {"worker-live": {"task_id": "task-original"}}
        by_task = {"task-original": by_worker["worker-live"],
                   "task-current": {"task_id": "task-current"}}
        self.assertIs(w._fleet_receipt_assignment(
            {"worker_id": "worker-live", "task_id": "task-original", "current_task_id": "task-current"},
            by_worker, by_task), by_worker["worker-live"])
        self.assertIs(w._fleet_receipt_assignment(
            {"worker_id": "retired-worker", "task_id": "task-original", "current_task_id": "task-current"},
            by_worker, by_task), by_task["task-current"])
        self.assertIs(w._fleet_receipt_assignment(
            {"worker_id": "retired-worker", "task_id": "task-original"},
            by_worker, by_task), by_task["task-original"])
        self.assertIsNone(w._fleet_receipt_assignment(
            {"worker_id": "unknown", "task_id": "unknown"}, by_worker, by_task))

    def test_task_adoption_retirement_fence_stays_headless_only(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "state.json").write_text(json.dumps({"agents": {"w": {"expires": time.time()-1}}}))
            ctx = dict(generation="new", socket="/socket", ui={})
            with patch.object(w, "_tmux", return_value=""), \
                 patch.object(w.os, "stat", side_effect=FileNotFoundError):
                self.assertEqual(w._fleet_retired_receipts(ctx, [self.receipt("headless")], root),
                                 {"a"*64})
                self.assertFalse(w._fleet_retired_receipts(ctx, [self.receipt("interactive")], root))
                self.assertFalse(w._fleet_retired_receipts(ctx, [self.receipt(None)], root))

    def test_new_worker_receipt_records_kernel_boot_identity(self):
        args = dict(request_id="request-1", generation="gen-1", worker_id="worker-1",
                    task_id="task_1", agent="codex", worktree="/worker",
                    revision="a"*40, task="bounded task", head_token="t"*40,
                    execution="headless")
        ctx = dict(head_id="head-1", generation="gen-1", profile={},
                   head_worktree="/head", head_pane="%1", socket="/socket",
                   window="@1", session="mios")
        catalog = [dict(name="codex", mcp=True, kind="npm")]
        with patch.object(w, "check_profile"), patch.object(w, "_current_boot_id", return_value=self.CURRENT_BOOT):
            row = w.validate_request(args, ctx, catalog, {"codex": ["{prompt}"]},
                                     16384, "/home/test",
                                     worktree=lambda _path: ("a"*40, "repo"))
        self.assertEqual(row["boot_id"], self.CURRENT_BOOT)

    def test_capacity_views_free_only_proven_dead_receipts_and_keep_their_scopes(self):
        manifest = {"run_id": "fleet-test", "head_nodes": ["node-a"],
                    "release": "a"*40, "tasks": [
                        {"id": "task-old", "node": "node-a", "title": "Old", "scope": "WS-OLD", "task": "old"},
                        {"id": "task-live", "node": "node-a", "title": "Live", "scope": "WS-LIVE", "task": "live"},
                        {"id": "task-same-scope", "node": "node-a", "title": "Same", "scope": "WS-OLD", "task": "same"},
                        {"id": "task-free", "node": "node-a", "title": "Free", "scope": "WS-FREE", "task": "free"},
                    ]}
        plan = dict(w._fleet_plan(manifest, "node-a"), target=2)
        assignments = {row["task_id"]: row for row in plan["assignments"]}
        old = dict(state="cli_started", generation="old", execution="interactive",
                   worker_id=assignments["task-old"]["worker_id"], task_id="task-old",
                   launch_id="e"*64, cli_pid=40000001, bootstrap_pid=40000002,
                   socket="/socket", boot_id=self.PRIOR_BOOT)
        live = dict(state="cli_started", generation="old", execution=None,
                    worker_id=assignments["task-live"]["worker_id"], task_id="task-live",
                    launch_id="f"*64, cli_pid=40000003, bootstrap_pid=40000004,
                    socket="/socket", boot_id=self.PRIOR_BOOT)
        receipts = [old, live]
        before = [dict(row) for row in receipts]
        rows = {task["id"]: dict(task, status="pending", owner="") for task in manifest["tasks"]}
        rows["task-old"]["owner"] = old["worker_id"]
        rows["task-live"]["owner"] = live["worker_id"]
        eligible = [rows["task-same-scope"], rows["task-free"]]

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "state.json").write_text(json.dumps({"agents": {
                old["worker_id"]: {"expires": time.time()-1},
                live["worker_id"]: {"expires": time.time()-1},
            }}))
            def proc(path):
                if path in ("/proc/40000003", "/proc/40000004"):
                    return object()
                raise FileNotFoundError(path)
            with patch.object(w, "_current_boot_id", return_value=self.CURRENT_BOOT), \
                 patch.object(w, "_current_boot_time", return_value=self.CURRENT_BTIME), \
                 patch.object(w, "_tmux", return_value=""), patch.object(w.os, "stat", side_effect=proc):
                views = w._fleet_capacity_receipt_views(
                    dict(generation="new", socket="/socket", ui={}), receipts, root)

        self.assertEqual(views[old["launch_id"]]["state"], "exited")
        self.assertEqual(views[live["launch_id"]]["state"], "cli_started")
        self.assertEqual(receipts, before)
        for receipt in receipts:
            assignments[receipt["task_id"]]["receipt"] = views[receipt["launch_id"]]
        page = w._fleet_window(plan, manifest, (eligible, rows))
        self.assertEqual(page["active_count"], 1)
        self.assertEqual(page["recovery_count"], 1)
        self.assertEqual([item["task_id"] for item in page["assignments"]], ["task-free"])
        self.assertEqual(rows["task-old"]["owner"], old["worker_id"])
        self.assertEqual(rows["task-old"]["status"], "pending")

    def test_duplicate_live_receipts_for_one_task_each_consume_capacity(self):
        manifest = {"run_id": "fleet-duplicate", "head_nodes": ["node-a"],
                    "release": "a"*40, "tasks": [
                        {"id": "task-live", "node": "node-a", "title": "Live", "scope": "WS-LIVE", "task": "live"},
                        {"id": "task-free", "node": "node-a", "title": "Free", "scope": "WS-FREE", "task": "free"},
                    ]}
        plan = dict(w._fleet_plan(manifest, "node-a"), target=2)
        assignments = {row["task_id"]: row for row in plan["assignments"]}
        first = dict(state="cli_started", generation="old", execution="interactive",
                     worker_id=assignments["task-live"]["worker_id"], task_id="task-live",
                     launch_id="1"*64, cli_pid=41000001, bootstrap_pid=41000002, socket="/socket")
        second = dict(state="cli_started", generation="old", execution="legacy",
                      worker_id="retired-worker", task_id="task-live", current_task_id="task-live",
                      launch_id="2"*64, cli_pid=41000003, bootstrap_pid=41000004, socket="/socket")
        receipts = [first, second]
        rows = {task["id"]: dict(task, status="pending", owner="") for task in manifest["tasks"]}
        rows["task-live"]["owner"] = first["worker_id"]
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "state.json").write_text(json.dumps({"agents": {}}))
            def proc(path):
                if path in {"/proc/41000001", "/proc/41000002", "/proc/41000003", "/proc/41000004"}:
                    return object()
                raise FileNotFoundError(path)
            with patch.object(w, "_current_boot_id", return_value=self.CURRENT_BOOT), \
                 patch.object(w, "_current_boot_time", return_value=self.CURRENT_BTIME), \
                 patch.object(w, "_tmux", return_value=""), patch.object(w.os, "stat", side_effect=proc):
                views = w._fleet_capacity_receipt_views(
                    dict(generation="new", socket="/socket", ui={}), receipts, root)
        plan["extra_active_receipt_count"] = w._fleet_attach_capacity_receipts(plan, receipts, views)
        page = w._fleet_window(plan, manifest, ([rows["task-free"]], rows))
        self.assertEqual(page["active_count"], 2)
        self.assertFalse(page["assignments"])

    def test_previous_generation_live_receipt_keeps_capacity_after_task_completion(self):
        manifest = {"run_id": "fleet-completed-live", "head_nodes": ["node-a"],
                    "release": "a"*40, "tasks": [
                        {"id": "task-done", "node": "node-a", "title": "Done", "scope": "WS-DONE", "task": "done"},
                        {"id": "task-next", "node": "node-a", "title": "Next", "scope": "WS-NEXT", "task": "next"},
                    ]}
        plan = dict(w._fleet_plan(manifest, "node-a"), target=1, _capacity_generation="new")
        assignment = next(row for row in plan["assignments"] if row["task_id"] == "task-done")
        assignment["receipt"] = dict(state="cli_started", generation="old", execution="interactive",
                                     worker_id=assignment["worker_id"], task_id="task-done")
        rows = {"task-done": dict(id="task-done", status="completed", owner=assignment["worker_id"],
                                  verification_evidence="reviewed"),
                "task-next": dict(id="task-next", status="pending", owner="")}
        page = w._fleet_window(plan, manifest, ([rows["task-next"]], rows))
        self.assertEqual(page["active_count"], 1)
        self.assertEqual(page["verified_count"], 1)
        self.assertFalse(page["assignments"])


class Plan(unittest.TestCase):
    def test_only_verified_head(self):
        with self.assertRaises(w.Blocked):
            w.head_plan({},{"plan":[]})
        with patch.object(w,"_find_worker",return_value=None):
            self.assertEqual(w.project_relay_rows({},[]),[])
            names={r["name"] for r in w.project_relay_rows({"_VERIFIED_WORKSPACE":"workspace_head"},[])}
            self.assertEqual(names,{"mios_agent_plan","mios_agent_next"})

    def test_batch(self):
        with tempfile.TemporaryDirectory() as tmp:
            d=Path(tmp)
            (d/"launch").mkdir()
            ledger=Mock(root=d/"launch")
            (ledger.root/("a"*64+".json")).touch()
            ctx=dict(head_id="head",visible=True,head_worktree="/owned")
            row=dict(ctx,worker_id="worker",task_id="task_1",state="cli_started",cli_pid=5,
                     handoff_capable_pid=5,mcp_verified=True,checkout_status="current",headless_status="waiting")
            ledger._read.return_value=row
            state={"agents":{"head":{"expires":time.time()+60},"worker":{"expires":time.time()+60,"parent_agent_id":"head"}},"messages":[]}
            (d/"state.json").write_text(json.dumps(state))
            task=dict(id="task_1",owner="worker",status="pending")
            plan=dict(worker="worker",task="task_1",objective="Finish scoped edit",id="msg-1")
            mail=Mock(return_value={"status":"queued"})
            with patch.multiple(w,_head_context=lambda a:ctx,_bound_head=lambda a:("head",),_ledger=lambda a:ledger,
                                _fleet_registry=lambda c:d,_fleet_registry_state=lambda d:([],{"task_1":task}),_head_mail=mail):
                with self.assertRaises(w.Blocked):
                    w.head_plan({},{"plan":[plan,plan]})
                for key,value in (("paused",True),("native_goal","blocked"),("native_goal","complete"),("checkout_status","operation"),("headless_status","running")):
                    with patch.dict(row,{key:value}):
                        self.assertNotEqual(w.head_plan({},{"plan":[plan]})["receipts"][0][1],"queued")
                with patch.dict(task,owner="other"):
                    self.assertEqual(w.head_plan({},{"plan":[plan]})["receipts"][0][1],"claim_changed")
                mail.assert_not_called()
                self.assertEqual(w.head_plan({},{"plan":[plan]})["receipts"],[["msg-1","queued"]])
                self.assertEqual(mail.call_args.args[-1]["message"],"/goal task_1 Finish scoped edit")

    def test_titles(self):
        mod=runpy.run_path(str(root/"usr/libexec/mios/mios-workspace-dispatch"))
        roster=mod["Roster"]()
        roster["w"]=("%2","codex",1,"/wt","task_9")
        roster.launches["w"]="a"
        tm=Mock(return_value="%1|head||||||Old\n%2|worker|a|||||\n%3|worker|b|||||")
        with patch.dict(mod["sync_titles"].__globals__,tm=tm):
            mod["sync_titles"]("%1",roster,{"task_X":{"number":9,"title":"Tune portal navigation"}})
        names=[x.args[-1] for x in tm.call_args_list if x.args[0]=="select-pane"]
        self.assertEqual(names,["MiOS Head · Orchestrator","Tune portal naviga"])
        tm.assert_any_call("set-option","-p","-t","%2","@mios-agent-state","waiting")
        for goal,expected in [("complete","done"),("blocked","blocked"),("paused","parked")]:
            self.assertEqual(mod["activity"](dict(mcp_verified=True,native_goal=goal)),expected)

    def test_sync_titles_non_codex_head_status(self):
        mod=runpy.run_path(str(root/"usr/libexec/mios/mios-workspace-dispatch"))
        roster=mod["Roster"]()
        for screen,expected in [
                ("Thinking...\n> ","running"),
                ("Running tool bash\n│ > │","running"),
                ("Press Esc","running"),
                ("Allow once\n> Type your message","blocked"),
                ("Allow always\n> Enter a prompt","blocked"),
                ("Waiting for permission\n❯ ","blocked"),
                ("│ > Type your message... │","waiting")]:
            with self.subTest(expected=expected,screen=screen):
                tm=Mock(side_effect=lambda cmd,*a,s=screen:"%1|head||||unknown||Old" if cmd=="list-panes" else (s if cmd=="capture-pane" else ""))
                with patch.dict(mod["sync_titles"].__globals__,tm=tm):
                    mod["sync_titles"]("%1",roster,{})
                tm.assert_any_call("set-option","-p","-t","%1","@mios-agent-state",expected)

class Context(unittest.TestCase):
    """mios_tmux_worker_context tells a head whether this MCP session witnessed it."""
    def context(self,verified,ctx=None,error=None):
        ctx=ctx or dict(generation="g1",head_id="head-x-g1",visible=True,head_worktree=None,worktree_blocker="worktree_root_required")
        head=Mock(side_effect=error) if error else Mock(return_value=ctx)
        api={"_VERIFIED_WORKSPACE":verified,"_agent_cli_config":lambda:{"tools":[]}}
        with patch.multiple(w,_head_context=head,_config=Mock(return_value={}),
                            worker_prompt_templates=Mock(return_value={}),_fleet_workflow=Mock(return_value=None)):
            result=w.call(api,w.CONTEXT,{})
        head.assert_called_once()
        return result

    def test_unwitnessed_head_names_missing_tools(self):
        result=self.context(None)
        self.assertIs(result["witnessed"],False)
        self.assertEqual(result["missing_tools"],["mios_agent_next","mios_agent_plan"])
        # Exactly the head-only rows that a witnessed session would be listed.
        with patch.object(w,"_find_worker",return_value=None):
            head_only={r["name"] for r in w.project_relay_rows(HEAD,[])}-{r["name"] for r in w.project_relay_rows({},[])}
        self.assertEqual(set(result["missing_tools"]),head_only)
        self.assertIsInstance(result["hint"],str)
        self.assertNotIn("\n",result["hint"])
        for name in result["missing_tools"]:
            self.assertIn(name,result["hint"])
        self.assertLessEqual(EXISTING_CONTEXT|{"worktree_blocker"},set(result))
        self.assertEqual(result["worktree_blocker"],"worktree_root_required")

    def test_witnessed_head_has_no_missing_tools(self):
        ctx=dict(generation="g1",head_id="head-x-g1",visible=True,head_worktree="/nonexistent-head-worktree",worktree_blocker=None)
        result=self.context("workspace_head",ctx)
        self.assertIs(result["witnessed"],True)
        self.assertNotIn("missing_tools",result)
        self.assertNotIn("hint",result)
        self.assertLessEqual(EXISTING_CONTEXT,set(result))

    def test_non_head_pane_is_refused_without_tool_advice(self):
        self.assertEqual(self.context(None,error=w.Blocked("not_workspace_head")),
                         {"state":"blocked","blocker":"not_workspace_head"})

class HeadList(unittest.TestCase):
    """Witnessed-head mios_agent_list through the real server relay schema and argument checks.
    Only the relay binary (subprocess.run) is stubbed."""
    @classmethod
    def setUpClass(cls):
        cls.srv=load_server()
        if cls.srv.mios_worker_launch is not w:
            raise AssertionError("server did not share the launcher under test")

    def setUp(self):
        self.rows=[dict(agent_id=f"a{i:03}",kind="codex",role="worker",workspace_id="ws",label="x"*40,
                        online=i in (5,50),pending=1 if i==100 else 0) for i in range(110)]
        tmp=tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        reply=lambda argv,**kw:subprocess.CompletedProcess(argv,0,json.dumps({"ok":True,"result":{"agents":self.rows}}),"")
        self.run=Mock(side_effect=reply)
        cfg={"mcp":{"agents":{"enabled":True,"binary":"/nonexistent/mios-agent-relay"}}}
        for p in (patch.object(self.srv.mios_toml,"load_merged",return_value=cfg),
                  patch.object(self.srv.subprocess,"run",self.run),
                  patch.dict(os.environ,MIOS_AGENT_RELAY_STATE=tmp.name),
                  patch.object(w,"_find_worker",return_value=None)):
            p.start()
            self.addCleanup(p.stop)

    def call(self,args,verified="workspace_head"):
        return w.relay_call({**vars(self.srv),"_VERIFIED_WORKSPACE":verified},"mios_agent_list",args)

    def relayed(self):
        self.run.assert_called_once()
        return json.loads(self.run.call_args.kwargs["input"])

    def test_default_page_is_online_or_pending_and_compact(self):
        result=self.call({})
        self.assertEqual([r["agent_id"] for r in result["agents"]],["a005","a050","a100"])
        self.assertEqual({k for r in result["agents"] for k in r},{"agent_id","kind","online","pending"})
        self.assertEqual({k:result[k] for k in ("registered","offline_hidden","returned","truncated")},
                         dict(registered=110,offline_hidden=107,returned=3,truncated=False))
        request=self.relayed()
        self.assertEqual(request["action"],"list")
        self.assertFalse(w.LIST_ARGS&set(request))

    def test_limit_truncates_and_offline_rows_on_request(self):
        for args,ids,counts in [
                ({"limit":"2"},["a005","a050"],(107,2,True)),
                ({"online_only":"true","limit":"3"},["a005","a050","a100"],(107,3,False)),
                ({"online_only":"false"},[f"a{i:03}" for i in range(25)],(0,25,True)),
                ({"online_only":"false","limit":"100"},[f"a{i:03}" for i in range(100)],(0,100,True))]:
            with self.subTest(args=args):
                self.run.reset_mock()
                result=self.call(args)
                self.assertEqual([r["agent_id"] for r in result["agents"]],ids)
                self.assertEqual((result["offline_hidden"],result["returned"],result["truncated"]),counts)
                self.assertEqual(result["registered"],110)
                self.assertFalse(w.LIST_ARGS&set(self.relayed()))

    def test_malformed_bounds_are_refused_before_the_relay(self):
        bad=[({"limit":v},"invalid_list_limit") for v in ("0","101","1000","abc",""," 5","007","2.5",5,None)]
        bad+=[({"online_only":v},"invalid_list_online_only") for v in ("yes","True","1","",True,None)]
        for args,code in bad:
            with self.subTest(args=args):
                with self.assertRaisesRegex(w.Blocked,f"^{code}$"):
                    self.call(args)
        self.run.assert_not_called()

    def test_only_the_new_keys_are_stripped(self):
        with self.assertRaisesRegex(ValueError,"unexpected fields"):
            self.call({"limit":"2","scope":"local"})
        self.run.assert_not_called()

    def test_unwitnessed_path_is_unchanged(self):
        self.assertEqual(self.call({},verified=None),{"agents":self.rows})
        # The relay's own schema refuses the new keys, so stripping them is load-bearing.
        with self.assertRaisesRegex(ValueError,"unexpected fields"):
            self.call({"limit":"2"},verified=None)

    def test_worker_projection_is_unchanged(self):
        with patch.object(w,"_find_worker",return_value=(Mock(),{})):
            result=self.call({},verified="workspace_worker")
            self.assertEqual(set(result),{"agents","registered","offline_hidden"})
            self.assertEqual((len(result["agents"]),result["registered"],result["offline_hidden"]),(3,110,107))
            with self.assertRaisesRegex(ValueError,"unexpected fields"):
                self.call({"limit":"2"},verified="workspace_worker")

    def test_witnessed_schema_advertises_the_accepted_bounds(self):
        rows=self.srv._agent_relay_tools()
        plain=lambda rs:next(r for r in rs if r["name"]=="mios_agent_list")
        self.assertEqual(plain(rows)["inputSchema"]["properties"],{})
        self.assertEqual(w.project_relay_rows({},rows),rows)
        schema=plain(w.project_relay_rows(HEAD,rows))["inputSchema"]
        self.assertEqual(set(schema["properties"]),set(w.LIST_ARGS))
        self.assertEqual(schema["properties"]["online_only"],{"type":"string","enum":["true","false"]})
        self.assertEqual(schema["properties"]["limit"]["type"],"string")
        self.assertFalse(schema["required"])
        self.assertIs(schema["additionalProperties"],False)
        pattern=schema["properties"]["limit"]["pattern"]
        for value in ("1","25","100"):
            self.assertEqual(w.list_bounds({"limit":value})[1],int(value))
            self.assertRegex(value,pattern)
        for value in ("0","abc","007"," 5"):
            self.assertNotRegex(value,pattern)
        self.assertEqual(plain(rows)["inputSchema"]["properties"],{})

if __name__=="__main__":unittest.main()
