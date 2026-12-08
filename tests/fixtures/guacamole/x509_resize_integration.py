"""Loopback Guacamole login and resize test: GUACD_PORT VNC_PORT [decoder.so] [--reject-resize|--browser-fit] [--raw] [--duplex|--sustained] [--diagnose-encoding|--diagnose-tls-reset|--diagnose-tls-close]."""
import base64, contextlib, ctypes, os, socket, ssl, struct, threading, sys, time
guacd_port, vnc_port = map(int, sys.argv[1:3])
reject_resize = "--reject-resize" in sys.argv[3:]
browser_fit = "--browser-fit" in sys.argv[3:]
raw_only = "--raw" in sys.argv[3:]
sustained = "--sustained" in sys.argv[3:]
duplex = sustained or "--duplex" in sys.argv[3:]
rounds = 20 if sustained else 1
interval = 2 if sustained else 0
assert not duplex or browser_fit, "--duplex requires --browser-fit"
diagnose_encoding = "--diagnose-encoding" in sys.argv[3:]
diagnose_tls_reset = "--diagnose-tls-reset" in sys.argv[3:]
diagnose_tls_close = "--diagnose-tls-close" in sys.argv[3:]
diagnose_failure = diagnose_encoding or diagnose_tls_reset or diagnose_tls_close
assert not (diagnose_failure and (reject_resize or browser_fit))
assert sum((diagnose_encoding, diagnose_tls_reset, diagnose_tls_close)) <= 1
assert not (reject_resize and browser_fit)
args = [arg for arg in sys.argv[3:] if not arg.startswith("--")]
class NeatVncLayout(ctypes.Structure):
    _fields_ = [
        ("display", ctypes.c_void_p), ("id", ctypes.c_uint32),
        ("x", ctypes.c_uint16), ("y", ctypes.c_uint16),
        ("width", ctypes.c_uint16), ("height", ctypes.c_uint16)
    ]
read_layout = None
if args:
    read_layout = ctypes.CDLL(args[0]).nvnc_display_layout_init
    read_layout.argtypes = [ctypes.POINTER(NeatVncLayout), ctypes.c_void_p]
    read_layout.restype = None
I=lambda x:struct.pack(">I",x)
def get(s,n):
    v=b""
    while len(v)<n:
        p=s.recv(n-len(v))
        if not p: break
        v+=p
    return v
def instruction(f):
    items=[]
    while True:
        n=b""
        while True:
            c=f.read(1)
            if not c: raise EOFError()
            if c==b".": break
            n+=c
        items.append(f.read(int(n)).decode())
        if f.read(1)==b";": return items
def send(s,*args):
    s.sendall((",".join(f"{len(a)}.{a}" for a in args)+";").encode())
with socket.socket() as rfb:
    rfb.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    rfb.bind(("127.0.0.1",vnc_port)); rfb.listen(); rfb.settimeout(10)
    credential=[]
    sizes=[]
    post_frame_request = threading.Event()
    pointer_samples = []
    service_errors = []
    def raw_pixels(bpp, delta=0):
        # Non-uniform pixels prevent guacd from optimizing this update into a
        # solid fill. The fixture checks the browser receives actual image data.
        row = (bytes([0x2a, 0x60, 0x9c, 0])[:bpp]
               + bytes([0x3c, 0x89, 0x2e, 0])[:bpp]) * 220
        return (bytes(c ^ delta for c in row) if delta else row) * 832
    def service():
        with rfb.accept()[0] as peer:
            peer.settimeout(8); peer.sendall(b"RFB 003.008\n")
            assert get(peer,12)==b"RFB 003.008\n"
            peer.sendall(bytes([1,19])); assert get(peer,1)==bytes([19])
            peer.sendall(bytes([0,2])); assert get(peer,2)==bytes([0,2])
            peer.sendall(bytes([0,2])+I(259)+I(262)); assert get(peer,4)==I(262)
            peer.sendall(bytes([1]))
            tls=ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            tls.load_cert_chain("cert.pem","key.pem")
            with tls.wrap_socket(peer,server_side=True) as sec:
                u,p=struct.unpack(">II",get(sec,8))
                credential.append((get(sec,u),get(sec,p)))
                # Complete a normal authenticated session and advertise its actual display ID.
                sec.sendall(I(0)); assert get(sec,1)
                name=b"Private MiOS integration fixture"
                pixel=struct.pack(">BBBBHHHBBB3x",32,24,0,1,255,255,255,16,8,0)
                sec.sendall(struct.pack(">HH",440,832)+pixel+I(len(name))+name)
                screen_id=37
                def desktop_size(w,h,reason=0,status=0):
                    return (struct.pack(">BBH",0,0,1)+struct.pack(">HHHHi",reason,status,w,h,-308)
                        +struct.pack(">B3xIHHHHI",1,screen_id,0,0,w,h,0))
                advertised=False
                bpp=4
                sent_rejected_frame=False
                while True:
                    opcode=get(sec,1)
                    if opcode==bytes([0]):
                        fmt=get(sec,19)
                        assert len(fmt)==19
                        bpp=fmt[3]//8
                    elif opcode==bytes([2]):
                        _, n=struct.unpack(">BH",get(sec,3))
                        advertised_encodings = struct.unpack(">"+str(n)+"i",get(sec,4*n))
                        if raw_only:
                            # Non-negative IDs are framebuffer encodings, not
                            # resize/cursor pseudo-encodings.
                            assert {e for e in advertised_encodings if e>=0} == {0}, advertised_encodings
                    elif opcode==bytes([3]):
                        req=get(sec,9)
                        assert len(req)==9
                        if sent_rejected_frame and struct.unpack(">BHHHH",req)==(1,0,0,440,832):
                            post_frame_request.set()
                        if not advertised:
                            advertised=True
                            if diagnose_tls_close:
                                # Send the normal TLS close_notify while the
                                # receiver is waiting for the rest of a frame.
                                sec.sendall(struct.pack(">BBH",0,0,1)[:1])
                                sec.settimeout(0.5)
                                with contextlib.suppress(OSError):
                                    sec.unwrap().close()
                                break
                            if diagnose_tls_reset:
                                # Exercise a real SSL_ERROR_SYSCALL with fake
                                # credentials, using only this loopback socket.
                                sec.sendall(struct.pack(">BBH",0,0,1)[:1])
                                time.sleep(0.1)
                                sec.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack("ii",1,0))
                                os.close(sec.detach())
                                break
                            if diagnose_encoding:
                                # Synthetic unsupported framebuffer codec, no
                                # untrusted text or real credentials in the test.
                                sec.sendall(struct.pack(">BBHHHHHi",0,0,1,0,0,1,1,12345))
                                break
                            if browser_fit:
                                # Mobile viewport differs from the active desktop.
                                # The browser scales it without an RFB resize.
                                sec.sendall(struct.pack(">BBH",0,0,2)
                                            + desktop_size(440,832)[4:]
                                            + struct.pack(">HHHHi",0,0,440,832,0)
                                            + raw_pixels(bpp))
                                sent_rejected_frame=True
                            else:
                                sec.sendall(desktop_size(440,832))
                    elif opcode==bytes([5]) and duplex:
                        mask,x,y=struct.unpack(">BHH",get(sec,5))
                        sequence = len(pointer_samples) + 1
                        if (mask,x,y)==(1,72 + sequence,137) and sequence <= rounds:
                            pointer_samples.append((x, y))
                            sec.sendall(struct.pack(">BBHHHHHi",0,0,1,0,0,440,832,0)
                                        + raw_pixels(bpp, delta=(sequence * 21) % 127 + 1))
                    elif opcode==bytes([251]):
                        assert not browser_fit, "Browser fit sent an RFB resize"
                        _,w,h,n,_=struct.unpack(">BHHBB",get(sec,7))
                        wire=get(sec,16)
                        display,x,y,sw,sh,flags=struct.unpack(">IHHHHI",wire)
                        if read_layout:
                            decoded=NeatVncLayout()
                            read_layout(ctypes.byref(decoded),ctypes.create_string_buffer(wire))
                            assert (decoded.id,decoded.x,decoded.y,decoded.width,decoded.height)==(screen_id,0,0,w,h)
                        assert (n,display,x,y,sw,sh,flags)==(1,screen_id,0,0,w,h,0), (display,screen_id)
                        assert (w,h)==(800,600), (w,h)
                        sizes.append((w,h))
                        if reject_resize:
                            # The server rejects 800x600 but continues sending
                            # the original 440x832 framebuffer.
                            # Both rectangles belong to one update, so the
                            # next incremental request proves it was decoded.
                            refused=desktop_size(w,h,1,3)
                            sec.sendall(struct.pack(">BBH",0,0,2) + refused[4:]
                                        + struct.pack(">HHHHi",0,0,440,832,0)
                                        + raw_pixels(bpp))
                            sent_rejected_frame=True
                        else:
                            sec.sendall(desktop_size(w,h,1))
                            break
                    elif not opcode and (reject_resize or browser_fit):
                        break
                    else:
                        raise AssertionError(f"Unexpected fixture opcode: {opcode!r}")
    def monitored_service():
        try:
            service()
        except Exception as exc:
            service_errors.append(exc)
    t=threading.Thread(target=monitored_service, daemon=True); t.start()
    with socket.create_connection(("127.0.0.1",guacd_port),timeout=10) as g:
        f=g.makefile("rb"); send(g,"select","vnc")
        arg=instruction(f); assert arg[0]=="args",arg
        values={"hostname":"127.0.0.1","port":str(rfb.getsockname()[1]),"username":"dummy-user"}
        if raw_only:
            values["encodings"] = "raw"
        if browser_fit:
            values["disable-display-resize"] = "true"
        send(g,"size","800","600","96")
        send(g,"audio")
        send(g,"video")
        send(g,"image","image/png")
        send(g,"connect",arg[1],*(values.get(a,"") for a in arg[2:]))
        while True:
            msg=instruction(f)
            if msg[0]=="error": raise RuntimeError(msg)
            if msg[0]=="required":
                assert msg[1:]==["password"],msg
                break
        send(g,"argv","0","text/plain","password")
        send(g,"blob","0",base64.b64encode(b"dummy-password").decode())
        send(g,"end","0")
        if diagnose_failure:
            while True:
                msg = instruction(f)
                if msg[0] == "error":
                    assert msg[1:] == ["Aborted. See logs.", "515"], msg
                    break
        if reject_resize or browser_fit:
            # An incremental RFB request alone only proves that guacd advanced
            # the backend. Assert it also emitted a complete image stream for
            # the actual desktop layer, not merely a pointer/cursor image.
            images = {}
            previous_image = None
            sent = completed = 0
            first_picture_at = None
            while True:
                msg = instruction(f)
                if msg[0] in {"error", "disconnect"}:
                    raise RuntimeError(msg)
                if msg[0] == "sync":
                    send(g, "sync", msg[1])
                    if duplex and previous_image is not None and sent == completed:
                        if interval:
                            time.sleep(interval)
                        sent += 1
                        send(g, "mouse", str(72 + sent), "137", "1")
                elif msg[0] == "img" and msg[3] == "0" and (msg[4] == "image/png"
                        or (duplex and sent > completed and msg[4] == "image/jpeg")):
                    images[msg[1]] = (msg[4], bytearray())
                elif msg[0] == "blob" and msg[1] in images:
                    images[msg[1]][1].extend(base64.b64decode(msg[2], validate=True))
                elif msg[0] == "end" and msg[1] in images:
                    mime, image = images.pop(msg[1])
                    if mime == "image/png":
                        assert image.startswith(b"\x89PNG\r\n\x1a\n") and b"IEND" in image
                    else:
                        assert image.startswith(b"\xff\xd8") and image.endswith(b"\xff\xd9")
                    if duplex:
                        if previous_image is None:
                            previous_image = image
                            first_picture_at = time.monotonic()
                            continue
                        if sent == completed or len(pointer_samples) < sent or image == previous_image:
                            continue
                        previous_image = image
                        completed += 1
                        if completed < rounds:
                            continue
                        assert completed == sent == len(pointer_samples) == rounds
                        if sustained:
                            assert time.monotonic() - first_picture_at >= rounds * interval
                    break
            assert post_frame_request.wait(7), "no incremental request for the original framebuffer"
            send(g,"disconnect")
        t.join(10)
        assert not t.is_alive()
        if service_errors:
            raise service_errors[0]
        assert sizes==([] if browser_fit or diagnose_failure else [(800,600)]),sizes
        assert credential==[(b"dummy-user",b"dummy-password")],credential
    if diagnose_tls_close: print("PASS ordinary TLS peer close is handled without leaking diagnostic detail to the browser")
    elif diagnose_tls_reset: print("PASS browser receives a generic upstream error for synthetic TLS reset")
    elif diagnose_encoding: print("PASS browser receives an ordinary upstream error for unsupported video")
    elif sustained: print(f"PASS {rounds} pointer events and changed complete images over at least {rounds * interval}s")
    elif duplex: print("PASS browser fit: desktop frames continue after guest pointer input")
    elif browser_fit: print("PASS browser fit: streamed at the server size without issuing a resize")
    elif reject_resize: print("PASS rejected resize: Guacamole received the original framebuffer")
    else: print("PASS full guacd: verified TLS and emitted valid browser size with the advertised display ID")
