#!/usr/bin/env python3
"""Private synthetic bus + compositor socket protocol canary; never a real desktop."""
import json,os,pathlib,socket,subprocess,sys,tempfile,threading
from gi.repository import Gio,GLib

helper=["bash",str(pathlib.Path(sys.argv[1]).resolve()),"mios-osk-focus.py"]  # tools/lib/miosd.sh
mode=sys.argv[2] if len(sys.argv)>2 else 'event'
assert mode in ('event','bootstrap')
with tempfile.TemporaryDirectory() as d:
    runtime=pathlib.Path(d); runtime.chmod(0o700)
    env=dict(os.environ,XDG_RUNTIME_DIR=d,HYPRLAND_INSTANCE_SIGNATURE="synthetic_1")
    p=runtime/"hypr"/"synthetic_1";p.mkdir(parents=True)
    sock=socket.socket(socket.AF_UNIX);sock.bind(str(p/".socket.sock"));sock.listen(8)
    def server():
        while True:
            try:
                s,_=sock.accept()
                with s:
                    if s.recv(64)==b"j/activewindow":
                        s.sendall(json.dumps(dict(address="0x123",pid=os.getpid(),mapped=True)).encode())
            except OSError:return
    threading.Thread(target=server,daemon=True).start()
    conn=Gio.bus_get_sync(Gio.BusType.SESSION,None)
    xml="""<node>
    <interface name="org.a11y.Bus"><method name="GetAddress"><arg direction="out" type="s"/></method></interface>
    <interface name="org.a11y.atspi.Registry"><method name="RegisterEvent"><arg direction="in" type="s"/><arg direction="in" type="as"/><arg direction="in" type="s"/></method></interface>
    <interface name="org.a11y.atspi.Accessible">
      <method name="GetState"><arg direction="out" type="au"/></method>
      <method name="GetRole"><arg direction="out" type="u"/></method>
      <method name="GetChildren"><arg direction="out" type="a(so)"/></method>
      <property name="Parent" type="(so)" access="read"/>
    </interface>
    <interface name="org.a11y.atspi.Collection">
      <method name="GetMatches"><arg direction="in" type="(aiia{ss}iaiiasib)"/><arg direction="in" type="u"/><arg direction="in" type="i"/><arg direction="in" type="b"/><arg direction="out" type="a(so)"/></method>
    </interface></node>"""
    interfaces=Gio.DBusNodeInfo.new_for_xml(xml).interfaces
    for name in ("org.a11y.Bus","org.a11y.atspi.Registry"):
        conn.call_sync("org.freedesktop.DBus","/org/freedesktop/DBus","org.freedesktop.DBus","RequestName",GLib.Variant("(su)",(name,0)),None,Gio.DBusCallFlags.NONE,1000,None)
    sender=conn.get_unique_name(); state={"focused":mode=="bootstrap","queries":0}
    def signal(focus):
        state["focused"]=focus
        conn.emit_signal(None,"/entry","org.a11y.atspi.Event.Object","StateChanged",GLib.Variant("(siiva{sv})",("focused",int(focus),0,GLib.Variant("s","DO_NOT_READ"),{})))
        return False
    def call(c,sender_,path,interface,method,params,inv):
        if method=="GetAddress":inv.return_value(GLib.Variant("(s)",(os.environ["DBUS_SESSION_BUS_ADDRESS"],)))
        elif method=="RegisterEvent":
            assert params.unpack()[0]=="object:state-changed:focused"
            inv.return_value(GLib.Variant("()",()))
            if mode=="event":GLib.timeout_add(80,lambda:signal(True))
            GLib.timeout_add(850,lambda:signal(False))
            GLib.timeout_add(1250,lambda:(loop.quit(),False)[1])
        elif method=="GetChildren":
            inv.return_value(GLib.Variant("(a(so))",([(sender,"/app")] if mode=="bootstrap" else [],)))
        elif method=="GetMatches":
            assert path=="/app" and mode=="bootstrap"
            rule,sort,count,traverse=params.unpack()
            assert rule[0]==[sum(1<<b for b in (7,8,12,24)),0] and rule[1]==1
            assert sort==1 and count==2 and traverse
            state["queries"]+=1
            inv.return_value(GLib.Variant("(a(so))",([(sender,"/entry")] if state["focused"] else [],)))
        elif method=="GetRole":inv.return_value(GLib.Variant("(u)",(40 if path=="/entry" else 23,)))
        elif method=="GetState":
            bits=(7,8,24,12) if path=="/entry" and state["focused"] else ((1,) if path=="/frame" else (7,8,24))
            inv.return_value(GLib.Variant("(au)",([sum(1<<b for b in bits),0],)))
        else:inv.return_dbus_error("org.test.Unknown","Unexpected")
    def prop(c,s,p,i,n):
        return GLib.Variant("(so)",(sender,"/frame"))
    conn.register_object("/org/a11y/bus",interfaces[0],call,None,None)
    conn.register_object("/org/a11y/atspi/registry",interfaces[1],call,None,None)
    conn.register_object("/entry",interfaces[2],call,prop,None)
    conn.register_object("/frame",interfaces[2],call,prop,None)
    conn.register_object("/org/a11y/atspi/accessible/root",interfaces[2],call,prop,None)
    conn.register_object("/app",interfaces[3],call,None,None)
    child=subprocess.Popen(helper,env=env,stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True)
    rows=[]
    def read():
        for line in child.stdout:rows.append(json.loads(line))
    threading.Thread(target=read,daemon=True).start()
    loop=GLib.MainLoop()
    GLib.timeout_add(10000,lambda:(loop.quit(),False)[1])
    loop.run()
    child.terminate();child.wait(timeout=2);sock.close()
    assert any(r["address"]=="0x123" and r["sensitive"] for r in rows), "focus was not admitted"
    assert rows[-1]["address"]=="", "blur did not clear proof"
    if mode=="bootstrap": assert state["queries"]==1, "startup query should not poll while admitted"
    assert all(set(r)=={"address","sensitive","generation"} for r in rows)
    print("AT-SPI private DBus focus/blur protocol proof PASS")
