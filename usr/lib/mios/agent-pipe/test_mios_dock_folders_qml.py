"""Actual offscreen Quickshell native folder model and expanded grid navigation."""
import json
import os
import pathlib
import shutil
import subprocess
import tempfile
import time
import tomllib
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[4]
SHELL = ROOT / "usr/share/mios/quickshell"
QS = shutil.which("quickshell")
POLICY = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())["desktop"]

class FolderPolicy(unittest.TestCase):
    def test_explicit_native_coverage_no_duplicate_ids(self):
        groups = POLICY["dock"]["app_folders"]["groups"]
        ids = [i for g in groups for i in g["ids"]]
        self.assertEqual(len(ids), len(set(ids)))
        self.assertEqual(len({g["id"] for g in groups}), len(groups))
        self.assertEqual(sum(g.get("mesh_services", False) for g in groups), 1)
        self.assertEqual(set(POLICY["launchers"]) - set(ids) - {k for k in POLICY["launchers"] if k.startswith("mios-svc-")}, set())
        self.assertNotIn("org.gnome.Nautilus", ids)

@unittest.skipUnless(QS, "Quickshell is not installed")
class DockFoldersQml(unittest.TestCase):
    def test_model_navigation_and_search(self):
        with tempfile.TemporaryDirectory(prefix="mios-dock-folders-", dir="/var/tmp") as name:
            d=pathlib.Path(name); shutil.copytree(SHELL,d/"qs",symlinks=True)
            (d/"run").mkdir(mode=0o700)
            shell=d/"qs/shell.qml"
            shell.write_text("""import QtQuick
import Quickshell
import Quickshell.Io
ShellRoot {
    property var apps: [
      { id: "mios-portal.desktop", name:"Portal", genericName:"Browser", icon:"web-browser", keywords:[] },
      { id: "mios-terminal.desktop", name:"Terminal", genericName:"Shell", icon:"utilities-terminal", keywords:["console"] },
      { id: "mios-configurator.desktop", name:"Settings", genericName:"System", icon:"preferences-system", keywords:[] },
      { id: "mios-svc-code-server.desktop", name:"MiOS Code", icon:"text-editor", meshService:true, meshState:"online" },
      { id: "mios-svc-code-server", name:"Duplicate Code", icon:"text-editor", meshService:true, meshState:"online" },
      { id: "org.gnome.Nautilus.desktop", name:"Files", genericName:"File Manager", icon:"system-file-manager", keywords:[] },
      { id: "mios-agent-apps-claude.desktop", name:"Claude", genericName:"AI", icon:"applications-internet", keywords:[] }
    ]
    property var stars: [apps[1]]
    property QtObject fake: QtObject {
       property var applications: apps
       property var starredApplications: stars
       property string launched: ""
       function launch(entry, rect) { launched = entry.id }
    }
    property DockExpanded grid: DockExpanded {
       width:640
       height:600
       theme:Theme {}
       dockRoot:fake
       open:true
    }
    IpcHandler {
       target:"foldertest"
       function snapshot(): string {
          DockConfig.table = FOLDER_POLICY
          DockConfig.loaded = true
          const rows = grid.appRows
          return JSON.stringify({loaded:DockConfig.loaded, rows:rows.map(r=>({id:r.id,folder:!!r.folder,count:r.apps ? r.apps.length : 0})),
            folder:grid.openFolder, launched:fake.launched,
            search:DockLamp.appGridRows(apps,stars,"console","").map(r=>r.id),
            all:DockLamp.appGridRows(apps,stars,"code","web-ai").map(r=>r.id)})
       }
       function enter():void { grid.activateApp(grid.appRows.find(r=>r.folderId==="web-ai"),null) }
       function back():void { grid.closeOrBack() }
       function child():void { grid.activateApp(grid.appRows.find(r=>r.id==="mios-portal.desktop"), null) }
    }
}
""".replace("FOLDER_POLICY",json.dumps(POLICY["dock"])))
            env={k:v for k,v in os.environ.items() if k not in ("HYPRLAND_INSTANCE_SIGNATURE","WAYLAND_DISPLAY","DISPLAY")}
            env.update(XDG_RUNTIME_DIR=str(d/"run"), HOME=str(d), XDG_CONFIG_HOME=str(d/"config"),
                QT_QPA_PLATFORM="offscreen", MIOS_DOCK_PREFS_JSON=str(d/"prefs.json"), MIOS_TOML_GET="/usr/bin/false",
                MIOS_DOCK_BACKEND="/usr/bin/false", MIOS_PORTS_AGENT_PIPE="9")
            log=d/"log"
            with log.open("w") as out:
                proc=subprocess.Popen([QS,"--path",str(shell)],env=env,stdout=out,stderr=subprocess.STDOUT)
                def call(name):
                    r=subprocess.run([QS,"ipc","--path",str(shell),"call","foldertest",name],env=env,capture_output=True,text=True,timeout=5)
                    return r.stdout
                def wait(pred):
                    until=time.monotonic()+12
                    while time.monotonic()<until:
                        if proc.poll() is not None:self.fail(log.read_text()[-3000:])
                        try:
                            v=json.loads(call("snapshot"))
                            if pred(v):return v
                        except ValueError:pass
                        time.sleep(.2)
                    self.fail(log.read_text()[-3000:])
                try:
                    v=wait(lambda v:v["loaded"] and any(r["folder"] for r in v["rows"]))
                    ids=[r["id"] for r in v["rows"]]
                    self.assertEqual(ids[0],"mios-terminal.desktop")
                    self.assertIn("mios-folder-web-ai",ids); self.assertIn("mios-folder-system",ids)
                    self.assertIn("mios-folder-mesh-services",ids); self.assertIn("org.gnome.Nautilus.desktop",ids)
                    self.assertIn("mios-agent-apps-claude.desktop",ids)
                    self.assertNotIn("mios-portal.desktop",ids)
                    self.assertEqual(v["search"],["mios-terminal.desktop"])
                    self.assertEqual(v["all"],["mios-svc-code-server.desktop"])
                    call("enter"); v=wait(lambda v:v["folder"]=="web-ai")
                    self.assertEqual([r["id"] for r in v["rows"]],["mios-folder-back","mios-portal.desktop"])
                    self.assertEqual(v["launched"],"")
                    call("child"); self.assertEqual(wait(lambda v:bool(v["launched"]))["launched"],"mios-portal.desktop")
                    call("back"); v=wait(lambda v:v["folder"]==""); self.assertIn("mios-folder-web-ai",[r["id"] for r in v["rows"]])
                finally:
                    proc.terminate(); proc.wait(timeout=10)

if __name__=="__main__": unittest.main()
