#!/usr/bin/env python3
# AI-hint: Verify descriptor transfer to a rootless fixture over one private synthetic transport channel.
"""Developer-only synthetic SCM_RIGHTS test across existing rootless confinement.
No actual compositor or Waypipe, no broad mounts, no credentials.
"""
import argparse
import hashlib
import os
from pathlib import Path
import re
import runpy
import socket
import stat
import subprocess
import tempfile

ROOT=Path(__file__).resolve().parents[1]
BROKER=runpy.run_path(str(ROOT/"tools/mios-agent-apps-waypipe-transport.py"))["TransportBroker"]
INSPECT=runpy.run_path(str(ROOT/"tools/mios-agent-apps-dock-catalog.py"))["inspect"]

def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--storage-config",type=Path,required=True)
    p.add_argument("--image-id",required=True)
    p.add_argument("--fixture",type=Path,required=True)
    p.add_argument("--fixture-sha256",required=True)
    args=p.parse_args()
    if os.getuid()!=1000 or not re.fullmatch(r"sha256:[0-9a-f]{64}",args.image_id):
        p.error("exact rootless operator/image required")
    fixture=args.fixture
    st=fixture.lstat()
    if (not stat.S_ISREG(st.st_mode) or fixture.resolve()!=fixture or st.st_uid!=1000
            or st.st_mode & 0o022 or not st.st_size<1024*1024
            or hashlib.sha256(fixture.read_bytes()).hexdigest()!=args.fixture_sha256):
        p.error("fixture identity mismatch")
    metadata=INSPECT(args.storage_config,args.image_id)
    if metadata["Id"].removeprefix("sha256:")!=args.image_id.removeprefix("sha256:"):
        p.error("image identity mismatch")
    env={k:v for k,v in os.environ.items() if k in {"HOME","USER","LOGNAME","PATH","LANG","LC_ALL","XDG_RUNTIME_DIR"}}
    env["CONTAINERS_STORAGE_CONF"]=str(args.storage_config)
    pod=["podman","--remote=false"]
    mapping=subprocess.check_output(pod+["unshare","cat","/proc/self/uid_map"],env=env,text=True,timeout=5)
    rows = [tuple(map(int, line.split())) for line in mapping.splitlines()]
    if rows!=[(0,1000,1),(1,100000,65536)]:
        p.error("unexpected actual rootless UID map")
    expected_uid=100000+999
    name=f"mios-agent-apps-transport-proof-{os.getpid()}"
    runtime=Path("/run/user/1000")
    runtime_stat=runtime.lstat()
    if runtime.resolve()!=runtime or not stat.S_ISDIR(runtime_stat.st_mode) or runtime_stat.st_uid!=1000 or runtime_stat.st_mode & 0o077:
        p.error("invalid private operator runtime")
    with tempfile.TemporaryDirectory(prefix="transport-proof-",dir=runtime) as temp:
        endpoint=Path(temp)/"synthetic-waypipe-transport"
        child,host=socket.socketpair(socket.AF_UNIX,socket.SOCK_SEQPACKET)
        with child,host,socket.socket(socket.AF_UNIX,socket.SOCK_STREAM) as listener:
            if child.fileno() != 3:
                p.error("unexpected control FD; no overwrite")
            listener.bind(str(endpoint))
            listener.listen(1)
            listener.settimeout(5)
            host.settimeout(5)
            broker=BROKER(host,endpoint,expected_uid,os.getpid(),os.getuid(),max_channels=1)
            command=pod+["run","--rm","--pull=never","--network=none","--read-only","--userns=host",
                "--user=1000:1000","--cap-drop=all","--security-opt=no-new-privileges","--memory=128m",
                "--preserve-fds=1","--name",name,"--label",f"io.mios.agent-apps.transport-proof={os.getpid()}",
                "--volume",f"{fixture}:/fd-canary:ro,Z",args.image_id,"/fd-canary"]
            proc=subprocess.Popen(command,env=env,pass_fds=(3,),stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True)
            child.close()
            failure=None
            try:
                if not broker.serve_one() or broker.opened!=1:
                    raise RuntimeError("no admitted control request")
                with listener.accept()[0] as conn:
                    conn.settimeout(5)
                    data=conn.recv(4)
                    if data != b"ping":
                        raise RuntimeError("synthetic endpoint payload mismatch")
                    conn.sendall(b"pong")
            except (OSError,RuntimeError) as exc:
                failure=exc
            try:
                out,err=proc.communicate(timeout=8)
            except subprocess.TimeoutExpired:
                proc.terminate()
                try:
                    out, err = proc.communicate(timeout=4)
                except subprocess.TimeoutExpired:
                    # Stop only this exact owned, labelled canary if still live.
                    check=subprocess.run(pod+["inspect","--format",'{{index .Config.Labels "io.mios.agent-apps.transport-proof"}}',name],env=env,capture_output=True,text=True,timeout=4)
                    if check.returncode==0 and check.stdout.strip()==str(os.getpid()):
                        subprocess.run(pod+["stop","--time","2",name],env=env,timeout=6,check=False)
                    proc.kill()
                    out, err = proc.communicate()
                failure=failure or RuntimeError("fixture timed out")
            print(out,end="")
            print(err,end="")
            if failure or proc.returncode:
                raise RuntimeError(f"transport proof failed: {failure or proc.returncode}")
            print(f"actual subordinate UID {expected_uid}, exact private synthetic descriptor, no network or host display")


if __name__ == "__main__":
    main()
