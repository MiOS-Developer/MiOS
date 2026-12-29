#!/usr/bin/env python3
"""Read-only focused/editable metadata fallback for clients without text-input-v3.
No Text/EditableText, names, values, property text, clipboard or input events.
Only a trusted foreground compositor address + DBus-authenticated PID is emitted.
"""
import json
import os
import pathlib
import re
import socket
import signal
import sys
import time

ADDRESS = re.compile(r"0x[0-9a-fA-F]+\Z")
OBJECT = re.compile(r"/(?:[A-Za-z0-9_]+/)*[A-Za-z0-9_]+\Z")
BUS = re.compile(r":[0-9]+(?:\.[0-9]+)+\Z")
FOCUSED, EDITABLE, DEFUNCT, ENABLED, SENSITIVE, READ_ONLY, ACTIVE = 12, 7, 6, 8, 24, 43, 1
PASSWORD_TEXT, TEXT, ENTRY = 40, 61, 79
SHOWING, VISIBLE = 25, 30
FRAME_ROLES = {16, 23, 69}  # dialog, frame, window; require independently active ancestor
# Embedded web editors can be more than 32 parents below the active frame.
# Bound traversal by both hop count and the original per-check deadline.
MAX_FRAME_HOPS = 64
NO_TARGET = ("", False)

def state_set(words, bit):
    return len(words) > bit // 32 and bool(words[bit // 32] & (1 << (bit % 32)))

def editable(words, role=None):
    if not all(state_set(words, b) for b in (FOCUSED, EDITABLE, SENSITIVE)):
        return False
    if any(state_set(words, b) for b in (DEFUNCT, READ_ONLY)):
        return False
    # GTK4 reports sensitive, focused text controls without AT-SPI ENABLED.
    # Only visible, showing text controls may use that narrower state set.
    return state_set(words, ENABLED) or (
        role in (PASSWORD_TEXT, TEXT, ENTRY) and state_set(words, SHOWING) and state_set(words, VISIBLE))

def foreground():
    # Same trusted user runtime and compositor socket as this shell; bounded reply, no command dispatch.
    runtime = pathlib.Path(os.environ.get("XDG_RUNTIME_DIR", ""))
    instance = os.environ.get("HYPRLAND_INSTANCE_SIGNATURE", "")
    if not runtime.is_absolute() or not re.fullmatch(r"[A-Za-z0-9_]+", instance):
        return None
    path = runtime / "hypr" / instance / ".socket.sock"
    try:
        if runtime.stat().st_uid != os.getuid() or path.stat().st_uid != os.getuid():
            return None
        with socket.socket(socket.AF_UNIX) as c:
            c.settimeout(0.15); c.connect(str(path)); c.sendall(b"j/activewindow")
            buf = bytearray()
            while len(buf) <= 32768:
                b = c.recv(4096)
                if not b: break
                buf.extend(b)
            else: return None
        o=json.loads(buf)
        address,pid=o.get("address"),o.get("pid")
        if not isinstance(address,str) or not ADDRESS.fullmatch(address) or type(pid) is not int or pid<2:
            return None
        if o.get("hidden") or o.get("mapped") is False: return None
        return address.lower(),pid
    except (OSError,ValueError,TypeError): return None

def flatpak_scope(pid):
    try:
        for line in pathlib.Path(f"/proc/{pid}/cgroup").read_text().splitlines():
            if line.startswith("0::"):
                path=line[3:]; leaf=path.rsplit("/",1)[-1]
                if leaf.startswith("app-flatpak-") and leaf.endswith(".scope"):
                    return path
    except OSError: pass
    return None

def owner_matches(owner, pid):
    if owner==pid: return True
    scope=flatpak_scope(pid)
    return scope is not None and scope==flatpak_scope(owner)

class Focus:
    """Event target is retained only while exact authenticated foreground + state stay current."""
    def __init__(self, front, owner, state, role, parent, emit):
        self.front,self.owner,self.state,self.role,self.parent,self.emit=front,owner,state,role,parent,emit
        self.current=None; self.target=NO_TARGET; self.generation=0
        self.last_front=None; self.retry_at=0.0
    def clear(self):
        if self.current: self.generation+=1
        self.current=None; self.publish(NO_TARGET)
    def publish(self,result):
        if result!=self.target: self.target=result;self.emit(*result,self.generation)
    def check(self, sender, path):
        try:
            deadline=time.monotonic()+0.25
            front=self.front()
            if not front or not owner_matches(self.owner(sender),front[1]): return NO_TARGET
            words=self.state(sender,path)
            role=self.role(sender,path)
            if not editable(words,role): return NO_TARGET
            # An active ancestor is needed when the same process owns several windows.
            seen={path}; cur=path
            for _ in range(MAX_FRAME_HOPS):
                if time.monotonic()>deadline: return NO_TARGET
                bus,cur=self.parent(sender,cur)
                if bus!=sender or not OBJECT.fullmatch(cur) or cur in seen: return NO_TARGET
                seen.add(cur)
                if self.role(sender,cur) in FRAME_ROLES:
                    if not state_set(self.state(sender,cur), ACTIVE): return NO_TARGET
                    # Re-check focus, ownership and exact foreground after async bus work.
                    if (self.front()!=front or not owner_matches(self.owner(sender),front[1])
                            or self.role(sender,path)!=role or not editable(self.state(sender,path),role)):
                        return NO_TARGET
                    if time.monotonic()>deadline: return NO_TARGET
                    return front[0],role==PASSWORD_TEXT
            return NO_TARGET
        except Exception: return NO_TARGET  # fail closed; do not log application metadata
    def admit(self,sender,path,result):
        target=(sender,path,result[0])
        self.last_front=self.front()
        self.retry_at=time.monotonic()+2.0
        if self.current!=target:
            self.current=target; self.generation+=1; self.target=result
            self.emit(*result,self.generation)
        else:self.publish(result)

    def bootstrap(self, applications, matches):
        """One bounded metadata-only query for focus which predates our subscription.
        Never enumerate descendants: Collection returns at most two matching refs
        from the authenticated foreground application; unsupported toolkits fail closed.
        """
        if self.current:
            return False
        deadline=time.monotonic()+0.5
        try:
            front=self.front()
            if not front:return False
            roots=applications()
            if len(roots)>128:return False
            chosen=[]
            for sender,path in set(roots):
                if time.monotonic()>deadline:return False
                if not BUS.fullmatch(sender) or not OBJECT.fullmatch(path):continue
                try:
                    owner=self.owner(sender)
                except Exception:continue
                if not owner_matches(owner,front[1]):continue
                if self.front()!=front:return False
                refs=matches(sender,path)
                if len(refs)>1:return False  # ambiguous or capped: never infer one
                if not refs:continue
                candidate_sender,candidate_path=refs[0]
                if candidate_sender!=sender or not OBJECT.fullmatch(candidate_path):return False
                result=self.check(sender,candidate_path)
                if result[0]==front[0]:chosen.append((sender,candidate_path,result))
                if len(chosen)>1:return False
            if len(chosen)==1 and time.monotonic()<=deadline and self.front()==front and not self.current:
                self.admit(*chosen[0])
        except Exception:
            pass  # optional Collection might be unavailable; await a normal focus event
        return False

    def event(self,sender,path,focused):
        if not isinstance(sender,str) or not BUS.fullmatch(sender) or not isinstance(path,str) or not OBJECT.fullmatch(path):
            return
        if not focused:
            if self.current and self.current[:2]==(sender,path): self.clear()
            return
        # Unrelated app events cannot replace an admitted current foreground.
        result=self.check(sender,path)
        if result==NO_TARGET:
            try:
                front=self.front()
                matches=front is not None and owner_matches(self.owner(sender),front[1])
            except Exception: matches=False
            if matches: self.clear()
            return
        self.admit(sender,path,result)
    def tick(self):
        if self.current:
            sender,path,address=self.current
            result=self.check(sender,path)
            if result[0]!=address: self.clear()
            elif result!=self.target: self.publish(result)
            else: self.emit(*result,self.generation)  # heartbeat: shell expires stale fallback evidence
        return True

    def reconcile(self, applications, matches):
        """Recover an already focused editor after switching windows or attaching a late renderer."""
        self.tick()
        if self.current:
            self.retry_at=time.monotonic()+2.0
            return True
        front=self.front()
        now=time.monotonic()
        if front!=self.last_front:
            self.last_front=front
            self.retry_at=now
        if front and now>=self.retry_at:
            self.retry_at=now+2.0
            self.bootstrap(applications,matches)
        return True

def failure(reason):
    # Fixed diagnostics only; never include bus paths, application metadata or exception text.
    print("mios-osk-focus: "+reason,file=sys.stderr,flush=True)
    return 1

def main():
    if os.geteuid()==0: return failure("invalid-user")
    import gi
    from gi.repository import Gio,GLib
    flags=Gio.DBusCallFlags.NONE
    def call(conn,dest,path,iface,method,params=None,typ=None):
        return conn.call_sync(dest,path,iface,method,params,GLib.VariantType.new(typ) if typ else None,
                              flags,180,None)
    try:
        session=Gio.bus_get_sync(Gio.BusType.SESSION,None)
        address=call(session,"org.a11y.Bus","/org/a11y/bus","org.a11y.Bus","GetAddress",typ="(s)").get_child_value(0).get_string()
    except Exception:
        return failure("session-bus-unavailable")
    try:
        bus=Gio.DBusConnection.new_for_address_sync(address,
            Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT|Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION,None,None)
        # A disconnected accessibility bus is recoverable; do not let GLib exit
        # without clearing admitted focus and producing a retryable reason.
        bus.set_exit_on_close(False)
    except Exception:
        return failure("accessibility-bus-unavailable")
    def owner(sender):
        uid=call(bus,"org.freedesktop.DBus","/org/freedesktop/DBus","org.freedesktop.DBus","GetConnectionUnixUser",GLib.Variant("(s)",(sender,)), "(u)").get_child_value(0).get_uint32()
        if uid!=os.getuid():raise ValueError("wrong uid")
        return call(bus,"org.freedesktop.DBus","/org/freedesktop/DBus","org.freedesktop.DBus","GetConnectionUnixProcessID",GLib.Variant("(s)",(sender,)), "(u)").get_child_value(0).get_uint32()
    iface="org.a11y.atspi.Accessible"
    def state(s,p):return call(bus,s,p,iface,"GetState",typ="(au)").get_child_value(0).unpack()
    def role(s,p):return call(bus,s,p,iface,"GetRole",typ="(u)").get_child_value(0).get_uint32()
    def parent(s,p):
        reply=call(bus,s,p,"org.freedesktop.DBus.Properties","Get",GLib.Variant("(ss)",(iface,"Parent")),"(v)")
        return reply.get_child_value(0).get_variant().unpack()
    def refs(reply,cap):
        values=reply.get_child_value(0)
        if values.n_children()>cap:raise ValueError("bounded accessibility references exceeded")
        return values.unpack()
    def applications():
        # Registry app references, not any app tree, label, cache or contents.
        r=call(bus,"org.a11y.atspi.Registry","/org/a11y/atspi/accessible/root",iface,"GetChildren",typ="(a(so))")
        return refs(r,128)
    def matches(s,p):
        # Collection returns at most two focused candidates. check() requires
        # the final role/state, active ancestor and exact foreground PID again.
        state_bits=sum(1<<b for b in (FOCUSED,EDITABLE,ENABLED,SENSITIVE))
        rule=([state_bits,0],1,{},1,[0]*5,1,[],1,False)
        args=GLib.Variant("((aiia{ss}iaiiasib)uib)",(rule,1,2,True))
        r=call(bus,s,p,"org.a11y.atspi.Collection","GetMatches",args,"(a(so))")
        return refs(r,2)
    def emit(target,sensitive,generation):print(json.dumps({"address":target,"sensitive":sensitive,"generation":generation}),flush=True)
    f=Focus(foreground,owner,state,role,parent,emit)
    loop=GLib.MainLoop()
    def on_event(conn,sender,path,interface,signal,args):
        # DO NOT unpack the event's variant payload (may contain application content).
        try:
            if args.get_child_value(0).get_string()=="focused":
                f.event(sender,path,args.get_child_value(1).get_int32()!=0)
        except (TypeError,ValueError): pass
    bus.signal_subscribe(None,"org.a11y.atspi.Event.Object","StateChanged",None,None,
                         Gio.DBusSignalFlags.NONE,on_event)
    try:
        call(bus,"org.a11y.atspi.Registry","/org/a11y/atspi/registry","org.a11y.atspi.Registry","RegisterEvent",
             GLib.Variant("(sass)",("object:state-changed:focused",[],"")))
    except Exception:
        return failure("registration-failed")
    stopped=[None]
    def stop(reason):
        if stopped[0] is None:
            stopped[0]=reason
            f.clear()
            loop.quit()
        return False
    bus.connect("closed",lambda *_:stop("bus-closed"))
    # Quickshell deliberately stops the helper on keyboard attachment or loss
    # of the local session. An intentional teardown is not a bus failure.
    for sig in (signal.SIGTERM,signal.SIGINT):
        signal.signal(sig,lambda *_:GLib.idle_add(stop,"requested"))
    if bus.is_closed():
        return failure("bus-closed")
    GLib.timeout_add(300,f.reconcile,applications,matches)
    emit(*NO_TARGET,0)
    # Events are primary. Also reconcile the current foreground after a
    # keyboard disconnect, when an editor can predate our subscription.
    GLib.idle_add(lambda:f.bootstrap(applications,matches))
    loop.run()
    return 0 if stopped[0]=="requested" else failure("bus-closed")
if __name__=="__main__":
    try: raise SystemExit(main())
    except Exception: raise SystemExit(failure("internal-error"))
