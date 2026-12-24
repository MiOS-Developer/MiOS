#!/usr/bin/env python3
"""Two disposable accessibility buses prove disconnect/clear and fresh recovery."""
import json, os, pathlib, socket, subprocess, sys, tempfile, threading, time
from gi.repository import Gio, GLib

helper=["bash",str(pathlib.Path(sys.argv[1]).resolve()),"mios-osk-focus.py"]  # tools/lib/miosd.sh
FLAGS=Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT|Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION
with tempfile.TemporaryDirectory(prefix="osk-reconnect-") as d:
    root=pathlib.Path(d)
    root.chmod(0o700)
    env=dict(os.environ,XDG_RUNTIME_DIR=d,HYPRLAND_INSTANCE_SIGNATURE="synthetic_reconnect")
    p=root/"hypr"/"synthetic_reconnect";p.mkdir(parents=True)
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
    session=Gio.bus_get_sync(Gio.BusType.SESSION,None)
    def request(conn,name):
        conn.call_sync("org.freedesktop.DBus","/org/freedesktop/DBus","org.freedesktop.DBus","RequestName",
            GLib.Variant("(su)",(name,0)),None,Gio.DBusCallFlags.NONE,1000,None)
    request(session,"org.a11y.Bus")
    address=[None]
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
    def session_call(c,s,path,i,m,params,inv):
        assert m=="GetAddress"
        inv.return_value(GLib.Variant("(s)",(address[0],)))
    session.register_object("/org/a11y/bus",interfaces[0],session_call,None,None)

    def run(attempt,disconnect):
        bus_path=root/f"a11y-{attempt}"
        address[0]="unix:path="+str(bus_path)
        daemon=subprocess.Popen(["dbus-daemon","--session","--nofork","--nopidfile","--address="+address[0]],
                                env=env,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        child=None
        conn=None
        try:
            deadline=time.monotonic()+3
            while not bus_path.is_socket() and time.monotonic()<deadline:time.sleep(.01)
            assert bus_path.is_socket(),"no private accessibility socket"
            conn=Gio.DBusConnection.new_for_address_sync(address[0],FLAGS,None,None)
            conn.set_exit_on_close(False)
            request(conn,"org.a11y.atspi.Registry")
            sender=conn.get_unique_name()
            def call(c,s,path,i,m,params,inv):
                if m=="RegisterEvent":
                    assert params.unpack()[0]=="object:state-changed:focused"
                    inv.return_value(GLib.Variant("()",()))
                elif m=="GetChildren":
                    inv.return_value(GLib.Variant("(a(so))",([(sender,"/app")],)))
                elif m=="GetMatches":
                    rule,sort,count,traverse=params.unpack()
                    assert path=="/app" and count==2 and traverse
                    inv.return_value(GLib.Variant("(a(so))",([(sender,"/entry")],)))
                elif m=="GetRole":
                    inv.return_value(GLib.Variant("(u)",(40 if path=="/entry" else 23,)))
                elif m=="GetState":
                    bits=(7,8,12,24) if path=="/entry" else (1,)
                    inv.return_value(GLib.Variant("(au)",([sum(1<<b for b in bits),0],)))
                else:inv.return_dbus_error("org.test.Unknown","Unexpected")
            def prop(c,s,p,i,n):
                return GLib.Variant("(so)",(sender,"/frame"))
            conn.register_object("/org/a11y/atspi/registry",interfaces[1],call,None,None)
            conn.register_object("/org/a11y/atspi/accessible/root",interfaces[2],call,prop,None)
            conn.register_object("/app",interfaces[3],call,None,None)
            for obj in ("/entry","/frame"):
                conn.register_object(obj,interfaces[2],call,prop,None)

            child=subprocess.Popen(helper,env=env,stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True)
            rows=[]
            def read():
                for line in child.stdout:rows.append(json.loads(line))
            observer=threading.Thread(target=read,daemon=True);observer.start()
            loop=GLib.MainLoop()
            started=time.monotonic(); acted=[False]
            def poll():
                if not acted[0] and any(r["address"]=="0x123" for r in rows):
                    acted[0]=True
                    if disconnect:daemon.terminate()
                    else:child.terminate()
                if child.poll() is not None or time.monotonic()-started>5:
                    loop.quit();return False
                return True
            GLib.timeout_add(25,poll)
            loop.run()
            code=child.wait(timeout=2);observer.join(1)
            err=child.stderr.read().strip()
            assert acted[0],"focus not admitted before disconnect/teardown"
            assert rows[-1]["address"]=="","last admitted target not cleared"
            assert all(set(row)=={"address","sensitive","generation"} for row in rows)
            if disconnect:
                assert code==1 and err=="mios-osk-focus: bus-closed",(code,err)
            else:
                assert code==0 and not err,(code,err)
        finally:
            if child and child.poll() is None:
                child.kill();child.wait(timeout=2)
            if conn and not conn.is_closed():conn.close_sync(None)
            if daemon.poll() is None:daemon.terminate()
            daemon.wait(timeout=2)
    # The exact original fault: session service returns a stale address.
    address[0]="unix:path="+str(root/"missing")
    unavailable=subprocess.Popen(helper,env=env,stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True)
    try:
        loop=GLib.MainLoop(); start=time.monotonic()
        def wait_exit():
            if unavailable.poll() is not None or time.monotonic()-start>3:
                loop.quit();return False
            return True
        GLib.timeout_add(25,wait_exit);loop.run()
        out,err=unavailable.communicate(timeout=1)
        assert unavailable.returncode==1 and not out,unavailable.returncode
        assert err.strip()=="mios-osk-focus: accessibility-bus-unavailable",err
    finally:
        if unavailable.poll() is None:
            unavailable.kill();unavailable.wait(timeout=2)
    run(1,True)
    # A fresh process asks the same trusted session service for the new bus,
    # proving that bounded shell rearm can recover without retaining old focus.
    run(2,False)
    sock.close()
    print("AT-SPI private disconnect/clear/recovery protocol proof PASS")
