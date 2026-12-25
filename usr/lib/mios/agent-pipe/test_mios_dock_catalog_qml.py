# AI-hint: Runs the Dock's service rows and mesh list in an offscreen Quickshell against a local HTTP server.
# AI-related: usr/share/mios/quickshell/shell.qml, usr/lib/mios/agent-pipe/mios_pipe/dock_catalog.py
"""Actual Quickshell service rows and mesh-model merge, offscreen."""
import json
import os
import pathlib
import shutil
import subprocess
import tempfile
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

ROOT = pathlib.Path(__file__).resolve().parents[4]
SHELL = ROOT / "usr/share/mios/quickshell"
QS = shutil.which("quickshell")


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_args): pass
    def do_GET(self):
        if self.path == "/portal/dock-catalog":
            status, data = self.server.status, {"services": self.server.rows}
        else:
            status, data = 200, {"revision": 1, "pins": ["mios-svc-code-server"]}
        body = json.dumps(data).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


@unittest.skipUnless(QS, "Quickshell is not installed")
class DockCatalogQml(unittest.TestCase):
    def test_real_model_and_rows(self):
        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        server.daemon_threads = True
        server.status = 200
        server.rows = [{"id": "mios-svc-code-server", "service": "code-server", "name": "MiOS Code",
                        "icon": "text-editor-symbolic", "state": "online", "local_port": 8900,
                        "href": "https://code-server.tail-test.ts.net/"}]
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            with tempfile.TemporaryDirectory(prefix="mios-dock-catalog-", dir="/var/tmp") as name:
                d = pathlib.Path(name)
                shutil.copytree(SHELL, d / "qs", symlinks=True)
                shell = d / "qs/shell.qml"
                shell.write_text("""import QtQuick
import Quickshell
import Quickshell.Io
ShellRoot {
    property ServicesView testView: ServicesView {
        portal: PortalData {}
        theme: Theme {}
    }
    IpcHandler {
        target: "catalogtest"
        function snapshot(): string {
            DockLamp.refreshCatalog()
            const local = [{id:"mios-svc-code-server.desktop",name:"old local IDE"}, {id:"local.desktop",name:"local app"}]
            const entries = DockLamp.meshApplications(local, ["mios-svc-code-server"])
            return JSON.stringify({ready:DockLamp.catalogReady, catalog:DockLamp.serviceCatalog, rows:testView.serviceRows,
                entries:entries, nativeIpc:JSON.parse(DockLamp.ipc.state()).mesh_catalog, valid:DockLamp.serviceHrefValid("https://code-server.tail-test.ts.net/", "code-server"),
                spoof:DockLamp.serviceHrefValid("https://evil.tail-test.ts.net/", "code-server")})
        }
    }
}
""")
                (d / "run").mkdir(mode=0o700)
                env = {k: v for k, v in os.environ.items() if k not in ("HYPRLAND_INSTANCE_SIGNATURE", "WAYLAND_DISPLAY", "DISPLAY")}
                env.update(XDG_RUNTIME_DIR=str(d / "run"), HOME=str(d), XDG_CONFIG_HOME=str(d / "config"),
                           QT_QPA_PLATFORM="offscreen", MIOS_DOCK_PREFS_JSON=str(d / "prefs.json"),
                           MIOS_PORTS_AGENT_PIPE=str(server.server_port), MIOS_TOML_GET="/usr/bin/mios-toml-get")
                log = d / "log"
                def wait_for(predicate):
                    deadline = time.monotonic() + 20
                    while time.monotonic() < deadline:
                        if proc.poll() is not None:
                            self.fail(log.read_text()[-4000:])
                        r = subprocess.run([QS, "ipc", "--path", str(shell), "call", "catalogtest", "snapshot"],
                                           env=env, capture_output=True, text=True, timeout=5)
                        try:
                            data = json.loads(r.stdout)
                            if predicate(data): return data
                        except ValueError:
                            pass
                        time.sleep(.25)
                    self.fail("catalog did not update: " + log.read_text()[-4000:])
                with log.open("w") as out:
                    proc = subprocess.Popen([QS, "--path", str(shell)], env=env, stdout=out, stderr=subprocess.STDOUT)
                    try:
                        data = wait_for(lambda d: d.get("ready"))
                        self.assertTrue(data["valid"])
                        self.assertFalse(data["spoof"])
                        self.assertEqual([e["id"] for e in data["entries"]], ["local.desktop", "mios-svc-code-server.desktop"])
                        self.assertEqual(data["entries"][1]["meshState"], "online")
                        self.assertEqual(data["rows"][0]["id"], "mios-svc-code-server")
                        self.assertEqual(data["rows"][0]["state"], "online")
                        self.assertEqual(data["nativeIpc"], {"ready": True, "rows": [{"id":"mios-svc-code-server", "state":"online"}]})
                        server.rows = [{**server.rows[0], "state": "offline", "href": ""}]
                        data = wait_for(lambda d: d["catalog"] and d["catalog"][0]["state"] == "offline")
                        self.assertEqual(data["entries"][1]["meshState"], "offline")
                        self.assertEqual(data["rows"][0]["state"], "offline")
                        self.assertEqual(data["nativeIpc"]["rows"][0]["state"], "offline")
                        server.status = 503
                        data = wait_for(lambda d: d["catalog"] and d["catalog"][0]["state"] == "unknown")
                        self.assertEqual(data["entries"][1]["meshState"], "unknown")
                        server.status = 403
                        data = wait_for(lambda d: not d["ready"] and not d["catalog"])
                        self.assertFalse(any(e.get("meshService") for e in data["entries"]))
                        self.assertEqual(data["nativeIpc"], {"ready": False, "rows": []})
                    finally:
                        proc.terminate()
                        proc.wait(timeout=10)
        finally:
            server.shutdown()
            server.server_close()


if __name__ == "__main__":
    unittest.main()
