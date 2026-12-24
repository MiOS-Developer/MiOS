#!/usr/bin/env python3
"""No actual input or private app data: the reporter on private buses, and the shell's side of the contract.

The focus rules themselves are tested in src/mios-rs/mios-runtime/src/port/mios_osk_focus.rs."""
import importlib.util
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
ROOT=pathlib.Path(__file__).resolve().parents[1]
MIOSD_SH=ROOT/"tools/lib/miosd.sh"

class ProtocolTests(unittest.TestCase):
    def private_proof(self,fixture,*args):
        # Without a compositor it stops at once; 127 says that no built miosd here knows it.
        probe=subprocess.run(["bash",str(MIOSD_SH),"mios-osk-focus.py"],env={"PATH":os.environ["PATH"]},
                             capture_output=True,text=True,timeout=20)
        if probe.returncode==127:self.skipTest(probe.stderr.strip())
        with tempfile.TemporaryDirectory(prefix="osk-private-bus-") as runtime:
            env=dict(os.environ,XDG_RUNTIME_DIR=runtime,GSETTINGS_BACKEND="memory",
                     ATSPI_DBUS_IMPLEMENTATION="dbus-daemon")
            for key in ("DISPLAY","WAYLAND_DISPLAY","HYPRLAND_INSTANCE_SIGNATURE",
                        "DBUS_SESSION_BUS_ADDRESS","DBUS_STARTER_ADDRESS","DBUS_STARTER_BUS_TYPE",
                        "AT_SPI_BUS_ADDRESS"):
                env.pop(key,None)
            result=subprocess.run(["dbus-run-session","--",sys.executable,str(fixture),str(MIOSD_SH),*args],
                                  env=env,capture_output=True,text=True,timeout=20)
        self.assertEqual(result.returncode,0,result.stderr)
        self.assertIn("protocol proof PASS",result.stdout)

    @unittest.skipUnless(shutil.which("dbus-run-session") and importlib.util.find_spec("gi"),
                         "private Gio/DBus fixture dependencies missing")
    def test_private_bus_protocol(self):
        fixture=ROOT/"tests/fixtures/osk-focused-fallback/dbus_proof.py"
        for mode in ("event","bootstrap"):
            with self.subTest(mode=mode):self.private_proof(fixture,mode)

    @unittest.skipUnless(shutil.which("dbus-run-session") and shutil.which("dbus-daemon") and importlib.util.find_spec("gi"),
                         "private Gio/DBus fixture dependencies missing")
    def test_private_bus_disconnect_and_recovery(self):
        self.private_proof(ROOT/"tests/fixtures/osk-focused-fallback/dbus_disconnect_proof.py")

class SourceTests(unittest.TestCase):
    def test_native_precedence_and_local_policy(self):
        q=ROOT/"usr/share/mios/quickshell"
        b=(q/"OskBridge.qml").read_text();c=(q/"Config.qml").read_text();v=(q/"VirtualKeyboard.qml").read_text()
        self.assertIn("active || fallbackActive",b)
        self.assertIn("bridge.physicalKeyboard === false",b)
        self.assertIn("physicalKeyboard: oskBridge.physicalKeyboard",c)
        self.assertIn("physicalKeyboard === false",(q/"OskPresentation.qml").read_text())
        self.assertIn("imBridge.active && !ctrlActive",v)
        self.assertIn("DockLamp.addressOf(Hyprland.activeToplevel) !== address",v)
        self.assertNotIn('window = \\"activewindow\\"',v)
        self.assertIn("fallbackLease",b)
        self.assertIn("oskManualTarget !== targetAddress",c)
    def test_fallback_retry_keeps_hardware_policy_and_bounded_delay(self):
        b=(ROOT/"usr/share/mios/quickshell/OskBridge.qml").read_text()
        self.assertIn("fallbackEligible: bridge.serving && bridge.local && bridge.physicalKeyboard === false",b)
        self.assertIn("onFallbackEligibleChanged: syncFallback()",b)
        self.assertIn("if (!fallbackEligible) return",b)
        self.assertIn("fallbackProc.running = false",b)
        self.assertIn("fallbackRetry.stop()",b)
        self.assertIn("Math.min(30000, fallbackRetryDelay * 2)",b)
        self.assertIn("onTriggered: bridge.syncFallback()",b)
        self.assertNotIn("if (code !== 0) fallbackRetry.restart()",b)
    def test_presentation_routes_only_admitted_visible_docks(self):
        q=ROOT/"usr/share/mios/quickshell"
        c=(q/"Config.qml").read_text(); b=(q/"OskBridge.qml").read_text()
        p=(q/"OskPresentation.qml").read_text(); s=(q/"Sidebar.qml").read_text()
        self.assertIn("keyboardVisible: oskPresentation.routeVisible",c)
        self.assertIn("physicalKeyboard: oskBridge.physicalKeyboard",c)
        self.assertIn("independentDockVisible: Object.keys(shellRoot.oskIndependentDocks).length > 0",c)
        self.assertIn("independentKeyboardShown: dock.keyboardOpen && root.mobile && root.oskWanted",s)
        self.assertIn("!graceOnly",p)
        self.assertIn("(autoActive && !dismissed) || independentDockVisible",p)
        self.assertIn("active && keyboardVisible && local && !!targetAddress",b)

    @unittest.skipUnless(shutil.which("node"),"node unavailable for actual QML JS functions")
    def test_external_typing_blocked_during_grace(self):
        q=ROOT/"usr/share/mios/quickshell"
        b=(q/"OskBridge.qml").read_text(); v=(q/"VirtualKeyboard.qml").read_text()
        def fn(source,name):
            return re.search(r"^    function "+name+r"\(.*?^    \}$",source,re.S|re.M).group(0)
        script="""const sent=[]; const send=x=>sent.push(x);
let active=true, local=true, keyboardVisible=false, targetAddress='0x123';
let imBridge={active:true,local:true,keyboardVisible:false,targetAddress:'0x123',navigationRequested:false};
let focused='0x123';
const Hyprland={dispatch:e=>sent.push(e),get activeToplevel(){return focused;}};
const DockLamp={addressOf:x=>x};
"""
        script+=fn(b,"commit")+"\n"+fn(v,"shortcutExpr")+"\n"+fn(v,"sendHyprShortcut")+"\n"
        script+="""
commit('a');sendHyprShortcut('','A');
if(sent.length!==0) throw Error('grace sent input');
keyboardVisible=true;imBridge.keyboardVisible=true;
commit('a');sendHyprShortcut('','A');
if(sent.length!==2 || sent[0].commit!=='a' || !sent[1].includes('address:0x123')) throw Error('eligible route failed');
focused='0x456';sendHyprShortcut('','A');
if(sent.length!==2) throw Error('stale shortcut target accepted');
"""
        r=subprocess.run(["node","-e",script],text=True,capture_output=True,timeout=5)
        self.assertEqual(r.returncode,0,r.stderr)
    def test_actual_qml_presentation_timing(self):
        runner=shutil.which("qmltestrunner") or next(
            (str(p) for p in (pathlib.Path("/usr/lib64/qt6/bin/qmltestrunner"),
                              pathlib.Path("/usr/lib/qt6/bin/qmltestrunner")) if p.is_file()),None)
        if not runner:self.skipTest("Qt6 qmltestrunner missing")
        fixture=ROOT/"tests/fixtures/osk-focused-fallback/tst_osk_presentation.qml"
        with tempfile.TemporaryDirectory(prefix="osk-presentation-") as runtime:
            home=pathlib.Path(runtime)/"home";home.mkdir()
            env=dict(os.environ,HOME=str(home),XDG_RUNTIME_DIR=runtime,
                     XDG_CONFIG_HOME=str(home/".config"),QT_QPA_PLATFORM="offscreen",
                     QT_LINUX_ACCESSIBILITY_ALWAYS_ON="0",QT_ACCESSIBILITY="0",
                     NO_AT_BRIDGE="1",GSETTINGS_BACKEND="memory")
            for key in ("DISPLAY","WAYLAND_DISPLAY","HYPRLAND_INSTANCE_SIGNATURE",
                        "DBUS_SESSION_BUS_ADDRESS","DBUS_STARTER_ADDRESS","DBUS_STARTER_BUS_TYPE",
                        "AT_SPI_BUS_ADDRESS"):
                env.pop(key,None)
            r=subprocess.run([runner,"-input",str(fixture)],env=env,text=True,capture_output=True,timeout=15)
        self.assertEqual(r.returncode,0,r.stdout+r.stderr)
        self.assertIn("0 failed",r.stdout)
    def test_manual_routing_gate(self):
        r=(ROOT/"tools/native/mios-inputd/src/osk.rs").read_text()
        self.assertIn("self.visible && self.local && ((self.im.available && self.im.active) || self.navigation)",r)
        self.assertIn("if !v { routing.navigation = false; }",r)
        self.assertIn("routing.navigation = v && routing.visible",r)
        self.assertIn("wl.im_state.available && wl.im_state.active && committable",r)
if __name__=="__main__":unittest.main()
