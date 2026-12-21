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
    def test_both_processes_gone_and_no_owner(self):
        ctx = dict(generation="new", socket="/socket", ui={})
        row = dict(state="cli_started", generation="old", execution="headless",
                   worker_id="w", launch_id="a"*64, cli_pid=40000001,
                   bootstrap_pid=40000002, socket="/socket")
        with tempfile.TemporaryDirectory() as tmp, patch.object(w, "_tmux", return_value="") as pane:
            root = Path(tmp)
            state = root / "state.json"
            state.write_text('{"agents":{}}')
            def inspect(**changes):
                return w._fleet_retired_receipts(ctx, [dict(row, **changes)], root)
            self.assertEqual(inspect(), {row["launch_id"]})
            self.assertEqual(row["state"], "cli_started")
            for change in (dict(generation="new"), dict(cli_pid=os.getpid()),
                           dict(bootstrap_pid=os.getpid()), dict(cli_pid=None),
                           dict(state="dispatching"), dict(execution="interactive"),
                           dict(socket="/other")):
                self.assertFalse(inspect(**change))
            pane.return_value = row["launch_id"]
            self.assertFalse(inspect())
            pane.return_value = ""
            state.write_text(json.dumps({"agents":{"w":{"expires":time.time()+300}}}))
            self.assertFalse(inspect())
            state.write_text("broken")
            self.assertFalse(inspect())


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
            ctx=dict(head_id="head",visible=True)
            row=dict(ctx,worker_id="worker",task_id="task_1",state="cli_started",cli_pid=5,
                     handoff_capable_pid=5,mcp_verified=True,checkout_status="current",headless_status="waiting")
            ledger._read.return_value=row
            state={"agents":{"head":{"expires":time.time()+60},"worker":{"expires":time.time()+60,"parent_agent_id":"head"}},"messages":[]}
            (d/"state.json").write_text(json.dumps(state))
            task=dict(owner="worker",status="pending")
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
