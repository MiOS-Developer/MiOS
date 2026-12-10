"""Loopback-only integration test; invoke after starting candidate guacd on 34822."""
import base64, socket, ssl, struct, threading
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
    rfb.bind(("127.0.0.1",34823)); rfb.listen(); rfb.settimeout(10)
    credential=[]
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
    t=threading.Thread(target=service,daemon=True); t.start()
    with socket.create_connection(("127.0.0.1",34822),timeout=10) as g:
        f=g.makefile("rb"); send(g,"select","vnc")
        arg=instruction(f); assert arg[0]=="args",arg
        values={"hostname":"127.0.0.1","port":str(rfb.getsockname()[1]),"username":"dummy-user"}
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
        t.join(10)
        assert credential==[(b"dummy-user",b"dummy-password")],credential
    print("PASS full guacd: omitted password prompted after TLS; supplied password reached only the verified X509Plain mock")
