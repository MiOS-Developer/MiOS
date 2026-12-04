# AI-hint: Isolated socket-activation regression checks against the source server; TCP and UNIX peer credentials.
# AI-related: /usr/lib/mios/agent-pipe/server.py
# AI-functions: functions, worker, SocketActivation
from __future__ import annotations
import ast,asyncio,http.client,json,logging,os,pathlib,shutil,socket,subprocess,sys,tempfile,time,unittest
from typing import Any,Optional
ROOT=pathlib.Path(__file__).parent
SOURCE=ROOT/"server.py"
def functions():
    tree=ast.parse(SOURCE.read_text())
    names={"_systemd_listen_sockets","extract_peercred","_make_peercred_protocol"}
    code=ast.Module(body=[n for n in tree.body if isinstance(n,ast.FunctionDef) and n.name in names],type_ignores=[])
    space={"os":os,"_socket":socket,"Any":Any,"Optional":Optional,"log":logging.getLogger("test")}
    exec(compile(code,str(SOURCE),"exec"),space)
    return space
def worker(case):
    space=functions()
    adopt=space["_systemd_listen_sockets"]
    names=("LISTEN_PID","LISTEN_FDS","LISTEN_PIDFDID","LISTEN_FDNAMES")
    for key in names: os.environ.pop(key,None)
    sockets=[]
    def stream():
        s=socket.socket()
        s.bind(("127.0.0.1",0))
        s.listen()
        return s
    if case=="key":                     # OpenFile= adds a file that is no listener
        import types
        taken=[]
        package=sys.modules["mios_pipe"]=types.ModuleType("mios_pipe")
        package.shared_login=types.SimpleNamespace(take_key=lambda fd:taken.append(os.read(fd,9)))
        key=tempfile.TemporaryFile();key.write(b"the key");key.seek(0)
        listener=stream()
        os.dup2(key.fileno(),5);os.dup2(listener.fileno(),6);os.dup2(6,3);os.dup2(5,4)
        os.environ.update(LISTEN_PID=str(os.getpid()),LISTEN_FDS="2",LISTEN_FDNAMES="mios-agent-pipe.socket:login-key")
        assert [s.getsockname() for s in adopt()]==[socket.socket(fileno=6).getsockname()]
        assert taken==[b"the key"],taken
        os._exit(0)
    if case in ("valid","invalid_second","http"):
        sockets=[stream(),socket.socket(socket.AF_UNIX,socket.SOCK_STREAM)]
        tmp=tempfile.mkdtemp(prefix="mios-socket-")
        uds=str(pathlib.Path(tmp)/"pipe.sock")
        sockets[1].bind(uds)
        if case!="invalid_second": sockets[1].listen()
    elif case=="file":
        sockets=[open("/dev/null","rb")]
    elif case=="datagram":
        sockets=[socket.socket(type=socket.SOCK_DGRAM)]
    elif case=="unlistening":
        sockets=[socket.socket()]
    elif case not in ("absent","zero","closed","malformed_pid","malformed_fds","negative"):
        sockets=[stream()]
    original_fds=[s.fileno() for s in sockets]
    assert original_fds==list(range(3,3+len(sockets))),original_fds
    endpoints=[s.getsockname() for s in sockets if isinstance(s,socket.socket)]
    for fd in original_fds: os.set_inheritable(fd,True)
    if case!="absent":
        os.environ.update(LISTEN_PID=str(os.getpid()),LISTEN_FDS=str(len(sockets)),LISTEN_FDNAMES="test")
    if case=="foreign": os.environ["LISTEN_PID"]=str(os.getpid()+1)
    if case=="missing_pid": os.environ.pop("LISTEN_PID")
    if case=="malformed_pid": os.environ["LISTEN_PID"]="invalid"
    if case=="malformed_fds": os.environ["LISTEN_FDS"]="invalid"
    if case=="negative": os.environ["LISTEN_FDS"]="-1"
    if case=="closed": os.environ["LISTEN_FDS"]="1"
    if case in ("valid","http"):
        for s in sockets: s.detach()
    error=False
    try: result=adopt()
    except RuntimeError: error=True; result=[]
    assert not any(k in os.environ for k in names)
    expected_error=case in ("zero","file","datagram","unlistening","invalid_second","malformed_pid","malformed_fds","negative","closed")
    assert error==expected_error,(case,error)
    if case in ("valid","http"):
        assert len(result)==2
        assert [s.getsockname() for s in result]==endpoints
        assert all(not os.get_inheritable(s.fileno()) for s in result)
        for fd in original_fds:
            try: os.fstat(fd)
            except OSError: pass
            else: raise AssertionError("original fd still open")
        if case=="http":
            import uvicorn
            async def app(scope,receive,send):
                assert scope["type"]=="http"
                body=json.dumps({"unix":scope.get("is_unix_socket"),"peercred":scope.get("peercred")}).encode()
                await send({"type":"http.response.start","status":200,"headers":[(b"content-type",b"application/json")]})
                await send({"type":"http.response.body","body":body})
            config=uvicorn.Config(app,http=space["_make_peercred_protocol"](),lifespan="off",log_level="error",access_log=False)
            print(json.dumps({"tcp":endpoints[0],"uds":endpoints[1]}),flush=True)
            asyncio.run(uvicorn.Server(config).serve(sockets=result))
        for s in result:s.close()
    elif original_fds:
        assert all(os.fstat(fd) for fd in original_fds),"validation stole original descriptor"
    if case in ("valid","invalid_second","http"):
        shutil.rmtree(tmp)
class SocketActivation(unittest.TestCase):
    def test_protocol_and_negative_controls(self):
        cases=("absent","zero","foreign","missing_pid","malformed_pid","malformed_fds","negative","closed","file","datagram","unlistening","invalid_second","valid","key")
        for case in cases:
            with self.subTest(case=case):
                p=subprocess.run([sys.executable,__file__,"worker",case],capture_output=True,text=True,timeout=10)
                self.assertEqual(p.returncode,0,p.stderr)
    # The private loopback/UNIX listeners need the server's uvicorn; nothing outside the test is reached.
    @unittest.skipUnless(__import__("importlib.util").util.find_spec("uvicorn"),"uvicorn is not installed")
    def test_http_tcp_and_unix_peercred(self):
        p=subprocess.Popen([sys.executable,__file__,"worker","http"],stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True)
        try:
            spec=json.loads(p.stdout.readline())
            data=None
            for _ in range(100):
                try:
                    conn=http.client.HTTPConnection(*spec["tcp"],timeout=2)
                    conn.request("GET","/")
                    response=conn.getresponse()
                    data=json.loads(response.read());conn.close()
                    break
                except (ConnectionError,OSError):time.sleep(.05)
            self.assertEqual(data,{"unix":False,"peercred":None})
            conn=http.client.HTTPConnection("localhost",timeout=2)
            conn.sock=socket.socket(socket.AF_UNIX,socket.SOCK_STREAM)
            conn.sock.settimeout(2);conn.sock.connect(spec["uds"])
            conn.request("GET","/",headers={"Authorization":"Bearer invalid-socket-regression"})
            response=conn.getresponse()
            data=json.loads(response.read());conn.close()
            self.assertTrue(data["unix"])
            self.assertEqual(data["peercred"][1:],[os.getuid(),os.getgid()])
        finally:
            p.terminate()
            _,err=p.communicate(timeout=5)
            self.assertIn(p.returncode,(0,-15),err)
            shutil.rmtree(pathlib.Path(spec["uds"]).parent,ignore_errors=True)
if __name__=="__main__":
    if len(sys.argv)>1 and sys.argv[1]=="worker":worker(sys.argv[2])
    else:unittest.main(verbosity=2)
