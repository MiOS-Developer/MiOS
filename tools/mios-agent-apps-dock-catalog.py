#!/usr/bin/env python3
"""Developer-only projection until native miosd dock-catalog is installed.
Read-only inspect; no Podman run, desktop Exec, app paths or credentials.
"""
import argparse
import configparser
import hashlib
import io
import struct
import tarfile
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

MAX_SOURCE = 2 * 1024 * 1024
MAX_OUTPUT = 256 * 1024
MAX_DIM = 256
MAX_SOURCE_DIM = 1024

def vendor_paths(cfg, doc):
    """Paths come from canonical package metadata, never from dock/user input."""
    specs = cfg["agent_cli"]["desktop_apps"]["apps"]
    paths = {}
    for row in doc["apps"]:
        spec = specs[row["id"]]
        meta, icon, asset = (spec[k] for k in ("vendor_icon_metadata","vendor_icon_name","vendor_icon_asset"))
        for path in (meta, asset):
            pp = Path(path)
            if (not pp.is_absolute() or ".." in pp.parts
                    or not any(pp.is_relative_to(Path(root)) for root in
                         ("/usr/share/applications","/usr/share/icons","/usr/share/pixmaps","/opt/mios-agent-apps"))):
                raise ValueError("vendor asset outside canonical package paths")
        if not asset.endswith(".png") or not meta.endswith((".desktop",".json")):
            raise ValueError("unsupported vendor icon format")
        paths[row["id"]] = (meta, icon, asset)
    return paths

def read_icon_inputs(storage, image, paths):
    files = {x.lstrip("/") for meta,_,asset in paths.values() for x in (meta,asset)}
    env={k:v for k,v in os.environ.items() if k in {"HOME","USER","LOGNAME","PATH","LANG","LC_ALL","XDG_RUNTIME_DIR"}}
    env["CONTAINERS_STORAGE_CONF"]=str(storage)
    # Only exact admitted regular files, not directory trees or host bind mounts.
    cmd = ["podman","--remote=false","run","--rm","--pull=never","--network=none",
           "--read-only","--userns=host","--user=1000:1000","--cap-drop=all",
           "--security-opt=no-new-privileges","--memory=128m","--workdir","/",
           image,"sh","-ec",
           'for f do test -f "$f"; test ! -L "$f"; test "$(stat -c %s -- "$f")" -le 2097152; done; exec tar --no-recursion -cf - -- "$@"',
           "icon-inputs",*sorted(files)]
    raw=subprocess.check_output(cmd,env=env,timeout=20)
    if len(raw)>MAX_SOURCE*len(files)+65536:
        raise ValueError("oversized icon archive")
    result={}
    with tarfile.open(fileobj=io.BytesIO(raw),mode="r:") as archive:
        for member in archive:
            if member.name not in files or member.name in result or not member.isreg() or not 0 < member.size <= MAX_SOURCE:
                raise ValueError("unexpected icon input member")
            source=archive.extractfile(member)
            if source is None: raise ValueError("missing icon input")
            data=source.read(MAX_SOURCE+1)
            if len(data)!=member.size: raise ValueError("truncated icon input")
            result[member.name]=data
    if set(result)!=files: raise ValueError("missing icon inputs")
    return result

def validate_icon_association(meta, expected, asset, data):
    if len(data)>65536: raise ValueError("oversized vendor icon metadata")
    if meta.endswith(".desktop"):
        conf=configparser.ConfigParser(interpolation=None,strict=True)
        conf.read_string(data.decode("utf-8"))
        actual=conf["Desktop Entry"]["Icon"]
        if Path(asset).name!=expected+".png":
            raise ValueError("vendor desktop icon does not match asset name")
    else:
        actual=json.loads(data)["linuxIconName"]
        # Archive IDE's official product resource uses resources/linux/code.png.
        if not asset.endswith("/resources/app/resources/linux/code.png"):
            raise ValueError("unexpected archive IDE icon resource")
    if actual!=expected: raise ValueError("vendor icon association mismatch")

def normalize_png(raw):
    from PIL import Image
    if (len(raw)>MAX_SOURCE or len(raw)<33 or raw[:16]!=b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR"):
        raise ValueError("not a bounded PNG")
    width,height=struct.unpack(">II",raw[16:24])
    if not 1<=width<=MAX_SOURCE_DIM or not 1<=height<=MAX_SOURCE_DIM:
        raise ValueError("oversized source PNG dimensions")
    with Image.open(io.BytesIO(raw),formats=["PNG"]) as source:
        if source.size!=(width,height) or getattr(source,"n_frames",1)!=1:
            raise ValueError("invalid or animated source PNG")
        source.verify()
    with Image.open(io.BytesIO(raw),formats=["PNG"]) as source:
        rgba=source.convert("RGBA")
        # Recreate pixels without source text/EXIF/ICC or other metadata.
        clean=Image.frombytes("RGBA",rgba.size,rgba.tobytes())
        clean.thumbnail((MAX_DIM,MAX_DIM),Image.Resampling.LANCZOS)
        out=io.BytesIO()
        clean.save(out,format="PNG",optimize=True)
        payload=out.getvalue()
        if len(payload)>MAX_OUTPUT:
            raise ValueError("oversized projected PNG")
        return payload,clean.size

def icon_projection(cfg,doc,storage,image,runtime,write=False):
    paths=vendor_paths(cfg,doc)
    inputs=read_icon_inputs(storage,image,paths)
    icons=runtime/"mios-agent-apps-icons"
    if write:
        if not icons.exists(): icons.mkdir(mode=0o700)
        private_dir(icons)
    receipts=[]
    for row in doc["apps"]:
        meta,expected,asset=paths[row["id"]]
        raw=inputs[asset.lstrip("/")]
        validate_icon_association(meta,expected,asset,inputs[meta.lstrip("/")])
        payload,(width,height)=normalize_png(raw)
        sha=hashlib.sha256(payload).hexdigest()
        filename=f'{row["id"]}-{sha}.png'
        row["icon_asset"]={"file":filename,"sha256":sha,"width":width,"height":height}
        receipts.append({"id":row["id"],"vendor_icon":expected,"source_sha256":hashlib.sha256(raw).hexdigest(),
                         "source_bytes":len(raw),"projected_sha256":sha,"width":width,"height":height,"bytes":len(payload)})
        if write:
            dest=icons/filename
            if dest.exists() or dest.is_symlink():
                st=dest.lstat()
                if (not stat.S_ISREG(st.st_mode) or st.st_uid!=os.getuid() or st.st_mode & 0o077
                        or st.st_size!=len(payload) or dest.read_bytes()!=payload):
                    raise ValueError("unexpected existing content-addressed icon")
                continue
            fd,temp=tempfile.mkstemp(prefix=".icon-",dir=icons)
            try:
                with os.fdopen(fd,"wb") as out:
                    out.write(payload);out.flush();os.fsync(out.fileno())
                os.link(temp,dest) # never replace existing content-addressed file
            finally:
                os.unlink(temp)
    return receipts

def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--image-id",required=True)
    p.add_argument("--storage-config",type=Path,required=True)
    p.add_argument("--write-runtime",action="store_true")
    p.add_argument("--vendor-icons",action="store_true",help="extract/normalize only SSOT-declared official PNG assets")
    args=p.parse_args()
    if os.getuid()!=1000 or not DIGEST.fullmatch(args.image_id):
        p.error("operator UID1000 and immutable image ID required")
    runtime=private_dir(Path(os.environ["XDG_RUNTIME_DIR"]))
    if runtime!=Path("/run/user/1000"):
        p.error("invalid operator runtime")
    arch={"x86_64":"amd64","aarch64":"arm64"}[platform.machine()]
    with (ROOT/"usr/share/mios/mios.toml").open("rb") as f: cfg=tomllib.load(f)
    doc=projection(cfg,args.image_id,inspect(args.storage_config,args.image_id),arch)
    if args.vendor_icons:
        import sys
        receipts=icon_projection(cfg,doc,args.storage_config,args.image_id,runtime,args.write_runtime)
        print(json.dumps(receipts,indent=2),file=sys.stderr)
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
