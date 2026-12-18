#!/usr/bin/env python3
"""task_3796: the Portal status renderer is a Bun/TS module (status.ts -> status.js), not a string in Python."""
import json, os, re, shutil, subprocess, sys, unittest

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
TS = os.path.join(ROOT, "usr/lib/mios/ts/portal/status.ts")
JS = os.path.join(ROOT, "usr/share/mios/portal/status.js")
ASSETS = os.path.join(ROOT, "usr/lib/mios/agent-pipe/mios_pipe/routing/portal_assets.py")
PSTATUS = os.path.join(ROOT, "usr/lib/mios/agent-pipe/mios_pipe/portal_status.py")
BUNDLE = os.path.join(ROOT, "usr/lib/mios/ts/portal/bundle.ts")


def read(p):
    with open(p, encoding="utf-8") as f:
        return f.read()


def unsafe(js):
    bad = [m.strip() for m in re.findall(r"innerHTML\s*=\s*([^;]+)", js) if m.strip() not in ('""', "''")]
    bad += re.findall(r"outerHTML|insertAdjacentHTML|document\.write|https?://", js)
    return bad


class StatusRenderer(unittest.TestCase):
    def test_ts_source_and_generated_js(self):
        self.assertTrue(os.path.isfile(TS), "status.ts missing")
        self.assertTrue(os.path.isfile(JS), "status.js missing")
        js = read(JS)
        self.assertIn("MiosStatus", js)
        self.assertEqual(js.count("var RETRY_MAX_S=0;"), 1)
        self.assertIn('fetch("/portal/status",{credentials:"same-origin",cache:"no-store"})', js)
        self.assertEqual(unsafe(js), [])

    def test_python_no_longer_carries_js(self):
        self.assertNotIn("MiosStatus", read(ASSETS))
        self.assertNotIn("_PORTAL_STATUS_JS = ", read(ASSETS))
        self.assertIn("status.js", read(PSTATUS))
        self.assertIn("status.ts", read(BUNDLE))

    def test_negative_innerhtml_is_caught(self):
        js = read(JS)
        self.assertTrue(unsafe(js.replace("ui.ver.textContent=", "ui.ver.innerHTML=")))
        self.assertTrue(unsafe(js.replace('"/portal/status"', '"http://x/portal/status"')))

    def test_bundle_check_matches(self):
        node = shutil.which("node")
        if not node:
            self.skipTest("node missing")
        r = subprocess.run([node, "--no-warnings", BUNDLE, "--root", ROOT, "--check"], capture_output=True, text=True)
        self.assertIn("status.js matches its sources", r.stdout + r.stderr)

    def test_dom_textcontent_and_backoff(self):
        node = shutil.which("node")
        if not node:
            self.skipTest("node missing")
        js = read(JS).replace("var RETRY_MAX_S=0;", "var RETRY_MAX_S=8;")
        harness = r"""
const {js,fail}=JSON.parse(require('fs').readFileSync(0,'utf8'));
let html=[],timers=[],text=[];
function E(t){return {tag:t,children:[],style:{},set className(v){},set innerHTML(v){html.push(v)},
 set textContent(v){text.push(String(v));if(v==='')this.children=[]},appendChild(c){this.children.push(c);return c}}}
const grid=E('div');
global.window={};global.document={hidden:false,createElement:E,addEventListener(){}};
global.setTimeout=(f,ms)=>{timers.push(ms);return 1};global.clearTimeout=()=>{};
global.fetch=()=>fail?Promise.resolve({ok:false}):Promise.resolve({ok:true,json:()=>Promise.resolve({object:"mios.portal.status",refresh_s:7,ts:1,node:"n",
 nodes:[{name:"<b>x</b>",state:"ok"}],agents:{},tasks:{},sources:[]})});
eval(js);window.MiosStatus.mount({grid,ver:null});
setTimeout=global.setTimeout;
setImmediate(()=>setImmediate(()=>console.log(JSON.stringify({html,timers,text}))));
"""
        def run(fail):
            p = subprocess.run([node, "-e", harness], input=json.dumps({"js": js, "fail": fail}), capture_output=True, text=True, timeout=30)
            return json.loads(p.stdout)
        ok = run(False)
        self.assertEqual(ok["html"], [])
        self.assertIn("<b>x</b> (this node)".replace(" (this node)", ""), ok["text"])
        self.assertEqual(ok["timers"], [7000])
        bad = run(True)
        self.assertEqual(bad["timers"], [1000])  # first-poll backoff starts at 1s, capped at RETRY_MAX_S


if __name__ == "__main__":
    unittest.main()
