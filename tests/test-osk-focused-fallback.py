#!/usr/bin/env python3
"""No actual input or private app data; focused metadata contract and stale guards."""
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
        # An existing editor can regain foreground without a fresh focus event.
        self.front=("0xdef",101)
        self.model.reconcile(lambda:[],lambda *_:[])
        self.assertEqual(self.events[-1][0],"")
        self.front=("0xabc",100)
        self.model.reconcile(lambda:[(":1.2","/root")],lambda *_:[(":1.2","/entry1")])
        self.assertEqual(self.events[-1],("0xabc",False,3))
    def test_noneditable(self):
        self.focused=flags(m.FOCUSED,m.ENABLED,m.SENSITIVE)
        self.event();self.assertFalse(self.events)
        self.focused=flags(m.FOCUSED,m.EDITABLE,m.SENSITIVE,25,30)
        self.role=39;self.event();self.assertFalse(self.events)
        self.role=61;self.event();self.assertEqual(self.events[-1],("0xabc",False,1))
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

        # The XWayland desktop editor has 32 containers before its frame.
        self.model.role=lambda s,p:79 if p=="/entry1" else 23 if p=="/frame" else 39
        def deep_parent(sender,path):
            depth=1 if path=="/entry1" else int(path[2:])+1
            return sender, "/frame" if depth==frame_depth else f"/n{depth}"
        self.model.parent=deep_parent
        frame_depth=33
        self.assertEqual(self.model.check(":1.2","/entry1"),m.NO_TARGET)
        self.active=flags(m.ACTIVE)
        for frame_depth in (33,m.MAX_FRAME_HOPS):
            self.assertEqual(self.model.check(":1.2","/entry1"),("0xabc",False))
        frame_depth=m.MAX_FRAME_HOPS+1
        self.assertEqual(self.model.check(":1.2","/entry1"),m.NO_TARGET)
        self.model.parent=lambda s,p:(s,"/cycle")
        self.assertEqual(self.model.check(":1.2","/entry1"),m.NO_TARGET)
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
const Qt={callLater:fn=>queueMicrotask(fn)};
"""
        script+=fn(b,"commit")+"\n"+fn(v,"shortcutExpr")+"\n"+fn(v,"sendHyprShortcut")+"\n"
        keep=re.search(r"running: (bridge\.voiceBound .*?)\n        onTriggered:", b, re.S).group(1)
        script+="const keepActive=bridge=>!!("+keep+");\n"
        for name in ("microphoneList", "chooseMic", "voiceSend", "voiceAction", "voiceEvent", "cancelVoice", "syncVoiceFocus"):
            script+=fn(b,name)+"\n"
        script+="""
commit('a');sendHyprShortcut('','A');
if(sent.length!==0) throw Error('grace sent input');
keyboardVisible=true;imBridge.keyboardVisible=true;
commit('a');sendHyprShortcut('','A');
if(sent.length!==2 || sent[0].commit!=='a' || !sent[1].includes('address:0x123')) throw Error('eligible route failed');
focused='0x456';sendHyprShortcut('','A');
if(sent.length!==2) throw Error('stale shortcut target accepted');
sent.length=0;
let voiceAllowed=false, voiceBound=false, voiceId=0, voiceState='', voiceText='', voiceTarget='';
let voiceGeneration=0, activationGeneration=7, voiceStartEpoch=0, voiceEpoch=2;
let voiceFallbackGeneration=-1, voiceFallbackBaseline=0, fallbackGeneration=0, fallbackActive=false;
let fallbackAddress='', fallbackSensitive=false;
const mic=(id,serial,name)=>({ready:true,name,id,description:name,properties:{'object.serial':serial,
    'device.id':20,'media.class':'Audio/Source','device.api':'alsa'}});
const pad=mic(157,610,'DualSense'), builtIn=mic(2,22,'other');
let list=microphoneList([builtIn,pad],builtIn);
let selectedMic=chooseMic(list,''),recordingSource=null;
if(selectedMic.node!==pad||chooseMic(microphoneList([builtIn],builtIn),pad.name))
    throw Error('device loss could redirect capture');
let replacement=mic(157,700,'DualSense');
if(chooseMic(microphoneList([replacement],null),pad.name).serial!==700) throw Error('stale serial');
voiceAction('record');
if(sent.length) throw Error('mic opened without admission');
voiceAllowed=true; voiceBound=true; voiceAction('record');
if(sent.length!==1||sent[0].voice.action!=='record'||sent[0].voice.source.join(',')!=='157,610')
    throw Error('expected immediate pinned recording');
voiceEvent({id:voiceId,state:'recording'}); voiceEvent({id:voiceId,state:'partial',text:'Front'});
if(voiceText!=='Front' || sent.length!==1) throw Error('partial was not preview only');
fallbackAddress=targetAddress; fallbackGeneration=1; fallbackActive=true;
syncVoiceFocus();
if(voiceFallbackGeneration!==1 || voiceState!=='recording') throw Error('late same-field metadata ended dictation');
voiceEvent({id:voiceId,state:'stable',text:'Front'});
if(sent[1].voice.action!=='insert'||voiceState!=='recording') throw Error('live chunk missed');
if(!keepActive({voiceBound,voiceState})) throw Error('lost lease between live chunks');
voiceAction('stop'); voiceEvent({id:voiceId,state:'processing'});
voiceBound=false; activationGeneration++;
voiceEvent({id:voiceId,state:'final',text:' center'}); cancelVoice();
voiceEvent({id:voiceId,state:'final',text:'Late'});
if(voiceText || sent.map(x=>x.voice.action).join(',')!=='record,insert,stop,cancel')
    throw Error('stale voice result or insertion');
sent.length=0;
voiceBound=true; voiceAction('record');
voiceEvent({id:voiceId-1,state:'stable',text:'Stale'});
if(voiceState!=='starting') throw Error('old recording reused');
voiceEvent({id:voiceId,state:'recording'});
voiceEvent({id:voiceId,state:'final',text:'Premature'});
if(voiceState!=='recording') throw Error('inserted before Stop');
voiceAction('stop'); voiceEvent({id:voiceId,state:'processing'});
voiceEvent({id:voiceId,state:'final',text:'Front center'});
voiceEvent({id:voiceId,state:'final',text:'Front center'});
if(sent.filter(x=>x.voice.action==='insert').length!==1) throw Error('expected one automatic insert');
if(keepActive({voiceBound,voiceState})) throw Error('late keepalive can drop the last commit');
const last=sent[sent.length-1];
if(last.voice.action!=='insert'||last.voice.generation!==8||last.voice.epoch!==2||last.commit)
    throw Error('unscoped voice insertion');
fallbackGeneration++; syncVoiceFocus();
if(voiceState || sent.at(-1).voice.action!=='cancel') throw Error('replacement editor stayed armed');
for(const [address,secure,step] of [['0x456',false,1],['0x123',true,1],['',false,1],['0x123',false,2]]) {
    fallbackActive=false; fallbackSensitive=false; voiceAction('record');
    fallbackGeneration+=step; fallbackActive=!!address; fallbackAddress=address; fallbackSensitive=secure;
    syncVoiceFocus();
    if(voiceState || sent.at(-1).voice.action!=='cancel') throw Error('unsafe fallback observation');
}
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
