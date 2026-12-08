#!/usr/bin/env python3
"""Prove the embedded browser sends ttyd initialization before resize."""
import ast
import html
import shutil
import subprocess
import unittest
from pathlib import Path


class PortalTerminalInit(unittest.TestCase):
    @unittest.skipUnless(shutil.which("node"), "Node is needed for the browser handshake test")
    def test_first_packet_is_plain_json_and_resize_keeps_its_prefix(self):
        path = Path(__file__).resolve().parents[1] / "usr/lib/mios/agent-pipe/mios_pipe/routing/portal_proxy.py"
        tree = ast.parse(path.read_text())
        fn = next(n for n in tree.body if isinstance(n, ast.FunctionDef) and n.name == "render_terminal_html")
        scope = {"html": html}
        exec(compile(ast.Module(body=[fn], type_ignores=[]), str(path), "exec"), scope)
        script = scope["render_terminal_html"](8310, "Terminal").split("<script>")[1].split("</script>")[0]
        node = r"""
const assert = require("node:assert/strict");
let resize, input, sock;
const frames = [];
global.document = {getElementById(){return {};}, title: ""};
global.window = {addEventListener(){}};
global.location = {protocol:"https:", host:"mios.test"};
global.Terminal = class {
  constructor(){this.cols=92; this.rows=31;}
  loadAddon(){} open(){} focus(){}
  onData(fn){input=fn;} onResize(fn){resize=fn;}
};
global.FitAddon = {FitAddon: class { fit(){} }};
global.WebSocket = class {
  constructor(url, protocols){this.readyState=1; sock=this;
    assert.equal(url,"wss://mios.test/portal/term/8310");
    assert.deepEqual(protocols,["tty"]);
  }
  send(d){frames.push(new TextDecoder().decode(d));}
};
"""
        check = r"""
sock.onopen(); resize(); input("x");
assert.deepEqual(JSON.parse(frames[0]),{AuthToken:"",columns:92,rows:31});
assert.equal(frames[1][0],"1");
assert.equal(frames[2],"0x");
"""
        subprocess.run(["node", "-"], input=node + script + check, text=True, check=True)


if __name__ == "__main__":
    unittest.main()
