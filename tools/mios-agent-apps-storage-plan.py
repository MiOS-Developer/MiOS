#!/usr/bin/env python3
"""Read-only private-sidecar local XFS relocation plan. Never copies or activates."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import tomllib

DIGEST=re.compile(r"sha256:[0-9a-f]{64}\Z")
TOKEN=re.compile(r"[/a-zA-Z0-9_.-]+\Z")

def store_token(parent,owner):
    return f"mios-agent-apps-store-{owner}-{hashlib.sha256(str(parent).encode()).hexdigest()[:16]}"

def plan(base,source_cfg,source_store,mount,xfs,runtime,owner,image_id,image_digest,free_bytes):
    base=Path(base);source_cfg=Path(source_cfg);runtime=Path(runtime)
    if not all(p.is_absolute() and TOKEN.fullmatch(str(p)) and ".." not in p.parts for p in (base,source_cfg,runtime)):
        raise ValueError("noncanonical store path")
    if not DIGEST.fullmatch(image_id) or not DIGEST.fullmatch(image_digest):
        raise ValueError("immutable image ID and manifest digest required")
    if (mount["target"]!=str(base) or mount["fstype"]!="xfs" or not mount["source"].startswith("/dev/")
            or "rw" not in mount["options"].split(",") or "ftype=1" not in xfs):
        raise ValueError("destination must be a distinct mounted local writable XFS with ftype=1")
    if free_bytes<32*1024**3:
        raise ValueError("insufficient destination headroom for verified image relocation")
    if runtime!=Path(f"/run/user/{owner}"):
        raise ValueError("invalid canonical operator runtime")
    if source_store["driver"]!="overlay":
        raise ValueError("unsupported existing image store driver")
    source_graph=Path(source_store["graphroot"]);source_run=Path(source_store["runroot"])
    if not all(p.is_absolute() and TOKEN.fullmatch(str(p)) and p.is_relative_to(source_cfg.parent)
               for p in (source_graph,source_run)):
        raise ValueError("source store outside private config parent")
    target=base/f".mios-agent-apps-store-{owner}"
    graph=target/"graph"
    runroot=runtime/store_token(target,owner)
    # Transport spec is local, explicit and immutable; no registry destination,
    # no implicit default store, no credentials, no storage ownership remap.
    source_ref=f"containers-storage:[overlay@{source_graph}+{source_run}]{image_id.removeprefix('sha256:')}"
    target_ref=f"containers-storage:[overlay@{graph}+{runroot}]localhost/mios-agent-apps:relocated-{image_id.split(':')[1][:16]}"
    return {"schema_version":1,"activation":False,"copy_started":False,
            "source_config":str(source_cfg),"message":"plan only, no directories created",
            "source_image_id":image_id,"source_manifest_digest":image_digest,
            "destination":{"filesystem":"local-xfs","source":mount["source"],"store":str(target),
                "config":str(target/"storage.conf"),"graphroot":str(graph),"runroot":str(runroot),
                "owner":owner,"mode":"0700","free_bytes":free_bytes},
            "steps":["both voters ready and sustained low pressure; no active private canaries",
                "prove destination rootless isolated overlay canary and normal SELinux rootless graph labeling",
                "materialize private config and empty graph/run root; never modify source or shared store",
                "verify source manifest; copy directly local-to-local preserving digest",
                "verify destination exact image ID, manifest digest, recipe, membership and installed package receipts",
                "verify destination default uid map, byte/frame sandbox proof, no remap",
                "explicitly authorize atomic local catalog/storage reference switch; retain old store for rollback"],
            "copy_argv":["skopeo","copy","--preserve-digests",source_ref,target_ref],
            "warning":"if digest preservation or SELinux/UID proof fails, stop; never fall back to mutable tag or chown image layers"}

def private_dir(path,owner,mode):
    s=path.lstat()
    if path.resolve()!=path or not stat.S_ISDIR(s.st_mode) or s.st_uid!=owner or s.st_mode & mode:
        raise ValueError("destination/source directory is not isolated owner-controlled")

def mounted(path):
    return json.loads(subprocess.check_output(["findmnt","--json","-o","SOURCE,TARGET,FSTYPE,OPTIONS","--target",str(path)],text=True,timeout=5))["filesystems"][0]

def validate_split_layout(parent,graph,runroot,owner,graph_mount,runtime_mount,xfs):
    """Pure admission gate for the planned split graph/run storage layout."""
    base=parent.parent
    expected_run=Path(f"/run/user/{owner}")/store_token(parent,owner)
    if (parent.name!=f".mios-agent-apps-store-{owner}" or graph!=parent/"graph"
            or runroot!=expected_run or graph_mount["target"]!=str(base)
            or graph_mount["fstype"]!="xfs" or not graph_mount["source"].startswith("/dev/")
            or "rw" not in graph_mount["options"].split(",") or "ftype=1" not in xfs
            or runtime_mount["fstype"]!="tmpfs"):
        raise ValueError("split graph/run store is not the exact admitted local XFS + tmpfs layout")

def validate_storage_config(path):
    """Owner-private old layout or explicit local XFS graph + exact tmpfs runroot."""
    path=Path(path)
    owner=os.getuid()
    st=path.lstat()
    if path.resolve()!=path or not stat.S_ISREG(st.st_mode) or st.st_uid!=owner or st.st_mode & 0o022:
        raise ValueError("invalid private storage configuration")
    parent=path.parent
    private_dir(parent,owner,0o077)
    with path.open("rb") as f: spec=tomllib.load(f)["storage"]
    graph=Path(spec["graphroot"]);runroot=Path(spec["runroot"])
    private_dir(graph,owner,0o077);private_dir(runroot,owner,0o077)
    if not graph.is_relative_to(parent):
        raise ValueError("graphroot outside private store")
    if not runroot.is_relative_to(parent):
        if spec.get("driver")!="overlay": raise ValueError("split layout requires overlay")
        validate_split_layout(parent,graph,runroot,owner,mounted(graph),mounted(runroot),
            subprocess.check_output(["xfs_info",str(parent.parent)],text=True,timeout=5))
        # Standard policy admission: no permissive relabel, disable-label or
        # owner/global ACL changes. Confirm the configured default equivalence.
        expected=subprocess.check_output(["matchpathcon","-n",str(Path.home()/".local/share/containers/storage")],text=True,timeout=5).strip()
        actual=subprocess.check_output(["matchpathcon","-n",str(graph)],text=True,timeout=5).strip()
        if expected.split(":")[2:3]!=actual.split(":")[2:3] or not expected.split(":")[2:3]:
            raise ValueError("relocated graphroot lacks standard rootless SELinux equivalence")
        subprocess.run(["matchpathcon","-V",str(graph)],check=True,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,timeout=5)
    return path

def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--base",type=Path,required=True)
    p.add_argument("--source-config",type=Path,required=True)
    p.add_argument("--image-id",required=True)
    p.add_argument("--image-digest",required=True)
    args=p.parse_args()
    owner=os.getuid()
    if owner!=1000: p.error("rootless operator UID1000 required")
    base=args.base
    private_dir(base,owner,0o022)
    cfg=args.source_config
    private_dir(cfg.parent,owner,0o077)
    st=cfg.lstat()
    if cfg.resolve()!=cfg or not stat.S_ISREG(st.st_mode) or st.st_uid!=owner or st.st_mode & 0o022:
        p.error("invalid private source configuration")
    with cfg.open("rb") as f: source=tomllib.load(f)["storage"]
    for k in ("graphroot","runroot"): private_dir(Path(source[k]),owner,0o077)
    mount=json.loads(subprocess.check_output(["findmnt","--json","-o","SOURCE,TARGET,FSTYPE,OPTIONS","--target",str(base)],text=True,timeout=5))["filesystems"][0]
    xfs=subprocess.check_output(["xfs_info",str(base)],text=True,timeout=5)
    runtime=Path(os.environ["XDG_RUNTIME_DIR"])
    private_dir(runtime,owner,0o077)
    runtime_mount=json.loads(subprocess.check_output(["findmnt","--json","-o","FSTYPE","--target",str(runtime)],text=True,timeout=5))["filesystems"][0]
    if runtime_mount["fstype"]!="tmpfs": p.error("operator runroot must remain tmpfs")
    vfs=os.statvfs(base)
    result=plan(base,cfg,source,mount,xfs,runtime,owner,args.image_id,args.image_digest,vfs.f_bavail*vfs.f_frsize)
    target=Path(result["destination"]["store"])
    runroot=Path(result["destination"]["runroot"])
    if target.exists() or target.is_symlink() or runroot.exists() or runroot.is_symlink():
        p.error("destination not empty/new; refuse automatic overwrite")
    print(json.dumps(result,indent=2))
if __name__=="__main__": main()
