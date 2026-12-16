import sys,unittest,runpy,tempfile,json,time
from pathlib import Path
from unittest.mock import patch,Mock
root=Path(__file__).resolve().parents[1]
sys.path.insert(0,str(root/"usr/lib/mios"))
import mios_worker_launch as w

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
        tm=Mock(return_value="%1|head||||Old\n%2|worker|a|||\n%3|worker|b|||")
        with patch.dict(mod["sync_titles"].__globals__,tm=tm):
            mod["sync_titles"]("%1",roster,{"task_X":{"number":9,"title":"Tune portal navigation"}})
        names=[x.args[-1] for x in tm.call_args_list if x.args[0]=="select-pane"]
        alias=mod["callsign"]("a","task_9",set())
        self.assertEqual(names,["MiOS Head · Orchestrator",alias+" · Tune portal navigation"])
        tm.assert_any_call("set-option","-p","-t","%2","@mios-workspace-short-name",alias)
        self.assertNotEqual(alias,mod["callsign"]("a","task_10",set()))
        used=set()
        self.assertEqual(len({mod["callsign"](str(i),"same",used) for i in range(64)}),64)
if __name__=="__main__":unittest.main()
