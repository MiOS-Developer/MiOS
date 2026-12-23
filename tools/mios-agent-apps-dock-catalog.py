#!/usr/bin/env python3
"""Developer-only projection until native miosd dock-catalog is installed.
Read-only inspect; no Podman run, desktop Exec, app paths or credentials.
"""
import argparse
import json
import os
from pathlib import Path
import platform
import re
import runpy
import stat
import subprocess
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
PLAN = runpy.run_path(str(ROOT / "tools/mios-agent-apps-plan.py"))["plan"]
DIGEST = re.compile(r"sha256:[0-9a-f]{64}\Z")
ID = re.compile(r"[a-z][a-z0-9-]*\Z")
NAME = re.compile(r"[a-zA-Z0-9_.-]+\Z")

def projection(cfg, image_id, metadata, arch):
    raw = metadata.get("Id","").removeprefix("sha256:")
    digest = metadata.get("Digest","")
    labels = metadata.get("Labels",{})
    if (not DIGEST.fullmatch(image_id) or raw != image_id.removeprefix("sha256:")
            or not DIGEST.fullmatch(digest) or metadata.get("Architecture") != arch
            or labels.get("io.mios.agent-apps.distribution") != "local-private-only"
            or not re.fullmatch(r"[0-9a-f]{64}",labels.get("io.mios.agent-apps.recipe",""))):
        raise ValueError("invalid private image identity, architecture or recipe")
    members = labels.get("io.mios.agent-apps.members","").split(",")
    if not all(ID.fullmatch(x) for x in members) or len(set(members)) != len(members):
        raise ValueError("invalid or duplicate image members")
    plan = PLAN(cfg, ",".join(members), arch)
    if plan["blocked"] or {a["id"] for a in plan["apps"]} != set(members):
        raise ValueError("image contains unadmitted or noncanonical member")
    apps = cfg["agent_cli"]["desktop_apps"]["apps"]
    result = []
    for app in members:
        spec = apps[app]
        icon = spec.get("dock_icon","application-x-executable-symbolic")
        aliases = spec.get("native_aliases",[])
        if not NAME.fullmatch(icon) or any(not NAME.fullmatch(a) or not a.endswith(".desktop") for a in aliases):
            raise ValueError("invalid icon or native alias")
        result.append({"id":app,"desktop_id":f"mios-agent-apps.{app}.desktop",
            "title":spec["label"],"icon":icon,"native_aliases":aliases,
            "payload_present":True,"launch_admitted":False,
            "reason":"Built private image; graphical broker admission pending"})
    return {"schema_version":1,"image_id":image_id,"image_digest":digest,"apps":result}

def private_dir(p):
    st = p.lstat()
    if p.resolve(strict=True) != p or not stat.S_ISDIR(st.st_mode) or st.st_uid != os.getuid() or st.st_mode & 0o077:
        raise ValueError("non-private operator directory")
    return p

def inspect(storage,image):
    st=storage.lstat()
    if storage.resolve(strict=True)!=storage or not stat.S_ISREG(st.st_mode) or st.st_uid!=os.getuid() or st.st_mode & 0o022:
        raise ValueError("invalid private storage configuration")
    parent=private_dir(storage.parent)
    with storage.open("rb") as stream: spec=tomllib.load(stream)["storage"]
    for key in ("graphroot","runroot"):
        if not private_dir(Path(spec[key])).is_relative_to(parent):
            raise ValueError("storage outside private store")
    env={k:v for k,v in os.environ.items() if k in {"HOME","USER","LOGNAME","PATH","LANG","LC_ALL","XDG_RUNTIME_DIR"}}
    env["CONTAINERS_STORAGE_CONF"]=str(storage)
    def pod(*args): return subprocess.check_output(["podman","--remote=false",*args],env=env,text=True,timeout=10)
    if pod("info","--format","{{.Host.Security.Rootless}}").strip()!="true":
        raise ValueError("private store not rootless")
    data=json.loads(pod("image","inspect",image))
    if len(data)!=1: raise ValueError("expected one local image")
    return data[0]

def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--image-id",required=True)
    p.add_argument("--storage-config",type=Path,required=True)
    p.add_argument("--write-runtime",action="store_true")
    args=p.parse_args()
    if os.getuid()!=1000 or not DIGEST.fullmatch(args.image_id):
        p.error("operator UID1000 and immutable image ID required")
    runtime=private_dir(Path(os.environ["XDG_RUNTIME_DIR"]))
    if runtime!=Path("/run/user/1000"):
        p.error("invalid operator runtime")
    arch={"x86_64":"amd64","aarch64":"arm64"}[platform.machine()]
    with (ROOT/"usr/share/mios/mios.toml").open("rb") as f: cfg=tomllib.load(f)
    doc=projection(cfg,args.image_id,inspect(args.storage_config,args.image_id),arch)
    blob=json.dumps(doc,indent=2)+"\n"
    if args.write_runtime:
        dest=runtime/"mios-agent-apps-catalog.json"
        if dest.exists() or dest.is_symlink():
            st=dest.lstat()
            if not stat.S_ISREG(st.st_mode) or st.st_uid!=os.getuid() or st.st_mode & 0o077:
                p.error("refusing unexpected catalog destination")
        fd,temp=tempfile.mkstemp(prefix=".mios-agent-apps-catalog-",dir=runtime)
        try:
            with os.fdopen(fd,"w") as out:
                out.write(blob); out.flush(); os.fsync(out.fileno())
            os.replace(temp,dest)
        finally:
            if os.path.exists(temp): os.unlink(temp)
    print(blob,end="")
if __name__=="__main__": main()
