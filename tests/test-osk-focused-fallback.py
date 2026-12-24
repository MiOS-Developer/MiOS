#!/usr/bin/env python3
"""No actual input or private app data; focused metadata contract and stale guards."""
import importlib.util
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import unittest
ROOT=pathlib.Path(__file__).resolve().parents[1]
spec=importlib.util.spec_from_file_location("focus",ROOT/"usr/libexec/mios/mios-osk-focus.py")
m=importlib.util.module_from_spec(spec);spec.loader.exec_module(m)

def flags(*bits):
    words=[0,0]
    for b in bits:words[b//32] |= 1<<(b%32)
    return words

class FocusTests(unittest.TestCase):
    def setUp(self):
        self.front=("0xabc",100)
        self.owner=100
        self.focused=flags(m.FOCUSED,m.EDITABLE,m.ENABLED,m.SENSITIVE)
        self.active=flags(m.ACTIVE)
        self.role=79
        self.events=[]
        self.model=m.Focus(lambda:self.front,lambda _:self.owner,
            lambda s,p:self.focused if p.startswith("/entry") else self.active,
            lambda s,p:self.role if p.startswith("/entry") else 23,
            lambda s,p:(s,"/frame"),lambda *args:self.events.append(args))
    def event(self,p="/entry1",focused=True):self.model.event(":1.2",p,focused)
    def test_focus(self):
        self.event();self.assertEqual(self.events,[("0xabc",False,1)])
        self.model.tick(); self.assertEqual(self.events[-1],("0xabc",False,1))
    def test_noneditable(self):
        self.focused=flags(m.FOCUSED,m.ENABLED,m.SENSITIVE)
        self.event();self.assertFalse(self.events)
    def test_readonly(self):
        self.focused=flags(m.FOCUSED,m.EDITABLE,m.ENABLED,m.SENSITIVE,m.READ_ONLY)
        self.event();self.assertFalse(self.events)
    def test_password_metadata_only(self):
        self.role=m.PASSWORD_TEXT;self.event()
        self.assertEqual(self.events,[("0xabc",True,1)])
    def test_foreign_pid(self):
        self.owner=999999;self.event();self.assertFalse(self.events)
    def test_inactive_frame(self):
        self.active=flags();self.event();self.assertFalse(self.events)
    def test_target_changes(self):
        self.event();self.front=("0xdef",100);self.model.tick()
        self.assertEqual(self.events[-1],("",False,2))
    def test_switch_field_generation(self):
        self.event();self.event("/entry2");self.assertEqual(self.events[-1],("0xabc",False,2))
    def test_blur_stale(self):
        self.event();self.event("/entry2")
        self.event("/entry1",False);self.assertEqual(self.events[-1],("0xabc",False,2))
        self.event("/entry2",False);self.assertEqual(self.events[-1],("",False,3))
    def test_defunct(self):
        self.event();self.focused=flags(m.DEFUNCT);self.model.tick();self.assertEqual(self.events[-1],("",False,2))
    def test_bus_error_clears(self):
        self.event();self.model.state=lambda *a: (_ for _ in ()).throw(OSError())
        self.model.tick();self.assertEqual(self.events[-1],("",False,2))
    def test_cross_bus_parent(self):
        self.model.parent=lambda *a:(":1.3","/frame")
        self.event();self.assertFalse(self.events)
    def test_bootstrap_existing_field_only_foreground_app(self):
        self.model.owner=lambda sender:100 if sender==":1.2" else 999999
        queried=[]
        def matches(sender,path):
            queried.append((sender,path));return [(sender,"/entry1")]
        self.model.bootstrap(lambda:[(":1.3","/other"),(":1.2","/app")],matches)
        self.assertEqual(queried,[(":1.2","/app")])
        self.assertEqual(self.events,[("0xabc",False,1)])
        self.model.bootstrap(lambda: self.fail("requery after focus"),matches)
        self.event("/entry2");self.assertEqual(self.events[-1],("0xabc",False,2))
    def test_bootstrap_ambiguous_refused(self):
        self.model.bootstrap(lambda:[(":1.2","/app")],lambda s,p:[(s,"/entry1"),(s,"/entry2")])
        self.assertFalse(self.events)
    def test_bootstrap_cross_bus_refused(self):
        self.model.bootstrap(lambda:[(":1.2","/app")],lambda s,p:[(":1.3","/entry1")])
        self.assertFalse(self.events)
    def test_bootstrap_unsupported_falls_back_to_event(self):
        def missing(*a):raise OSError("unsupported Collection")
        self.model.bootstrap(lambda:[(":1.2","/app")],missing)
        self.assertFalse(self.events);self.event();self.assertEqual(self.events,[("0xabc",False,1)])
    def test_bootstrap_registry_bound(self):
        self.model.bootstrap(lambda:[(":1.2","/app")]*129,lambda *a:self.fail("unbounded registry"))
        self.assertFalse(self.events)
    def test_same_window_race(self):
        calls=iter([("0xabc",100),("0xdef",100),("0xdef",100)])
        self.model.front=lambda:next(calls,None);self.event();self.assertFalse(self.events)

class ProtocolTests(unittest.TestCase):
    def private_proof(self,fixture,*args):
        helper=ROOT/"usr/libexec/mios/mios-osk-focus.py"
        with tempfile.TemporaryDirectory(prefix="osk-private-bus-") as runtime:
            env=dict(os.environ,XDG_RUNTIME_DIR=runtime,GSETTINGS_BACKEND="memory",
                     ATSPI_DBUS_IMPLEMENTATION="dbus-daemon")
            for key in ("DISPLAY","WAYLAND_DISPLAY","HYPRLAND_INSTANCE_SIGNATURE",
                        "DBUS_SESSION_BUS_ADDRESS","DBUS_STARTER_ADDRESS","DBUS_STARTER_BUS_TYPE",
                        "AT_SPI_BUS_ADDRESS"):
                env.pop(key,None)
            result=subprocess.run(["dbus-run-session","--",sys.executable,str(fixture),str(helper),*args],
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
    def test_scope_and_privacy(self):
        text=(ROOT/"usr/libexec/mios/mios-osk-focus.py").read_text()
        self.assertNotIn("GetText",text)
        self.assertNotIn("GetItems",text)
        self.assertNotIn("GetName",text)
        self.assertIn("GetConnectionUnixUser",text)
        self.assertIn("GetConnectionUnixProcessID",text)
        self.assertIn("object:state-changed:focused",text)
        self.assertIn("org.a11y.atspi.Collection",text)
        self.assertIn("GetMatches",text)
        self.assertIn("return refs(r,2)",text)
    def test_native_precedence_and_local_policy(self):
        q=ROOT/"usr/share/mios/quickshell"
        b=(q/"OskBridge.qml").read_text();c=(q/"Config.qml").read_text();v=(q/"VirtualKeyboard.qml").read_text()
        self.assertIn("active || fallbackActive",b)
        self.assertIn("bridge.physicalKeyboard === false",b)
        self.assertIn("oskBridge.physicalKeyboard === false",c)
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
    def test_manual_routing_gate(self):
        r=(ROOT/"tools/native/mios-inputd/src/osk.rs").read_text()
        self.assertIn("self.visible && self.local && ((self.im.available && self.im.active) || self.navigation)",r)
        self.assertIn("if !v { routing.navigation = false; }",r)
        self.assertIn("routing.navigation = v && routing.visible",r)
        self.assertIn("wl.im_state.available && wl.im_state.active && committable",r)
if __name__=="__main__":unittest.main()
