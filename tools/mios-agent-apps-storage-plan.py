#!/usr/bin/env python3
"""Private-sidecar local XFS relocation planning and explicit session runroot setup."""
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
                "materialize private config and empty graph; initialize only its deterministic session runroot",
                "verify source manifest; copy directly local-to-local preserving digest",
                "verify destination exact image ID, manifest digest, recipe, membership and installed package receipts",
                "verify destination default uid map, byte/frame sandbox proof, no remap",
                "explicitly authorize atomic local catalog/storage reference switch; retain old store for rollback"],
            "copy_argv":["skopeo","copy","--preserve-digests",source_ref,target_ref],
            "warning":"if digest preservation or SELinux/UID proof fails, stop; never fall back to mutable tag or chown image layers"}

def private_dir(path,owner,mode):
    s=path.lstat()
    if path.resolve(strict=True)!=path or not stat.S_ISDIR(s.st_mode) or s.st_uid!=owner or s.st_mode & mode:
        raise ValueError("destination/source directory is not isolated owner-controlled")
    return s


def mounted(path):
    return json.loads(subprocess.check_output(["findmnt","--json","-o","SOURCE,TARGET,FSTYPE,OPTIONS","--target",str(path)],text=True,timeout=5))["filesystems"][0]


def exact_runtime_mount(runtime,mount):
    return (mount.get("target")==str(runtime) and mount.get("fstype")=="tmpfs"
            and "rw" in mount.get("options","").split(","))


def validate_split_layout(parent,graph,runroot,owner,graph_mount,runtime_mount,xfs):
    """Pure admission gate for the planned split graph/run storage layout."""
    base=parent.parent
    runtime=Path(f"/run/user/{owner}")
    expected_run=runtime/store_token(parent,owner)
    if (parent.name!=f".mios-agent-apps-store-{owner}" or graph!=parent/"graph"
            or runroot!=expected_run or graph_mount["target"]!=str(base)
            or graph_mount["fstype"]!="xfs" or not graph_mount["source"].startswith("/dev/")
            or "rw" not in graph_mount["options"].split(",") or "ftype=1" not in xfs
            or not exact_runtime_mount(runtime,runtime_mount)):
        raise ValueError("split graph/run store is not the exact admitted local XFS + session tmpfs layout")


def ensure_runtime_child(runtime,runroot,owner,*,create=False):
    """Open/create only an already-admitted immediate child, with no symlink walk.

    The caller first admits the exact token, mount and persistent graph. Never
    chown/chmod an existing directory, repair unrelated paths or create parents.
    A read-only caller cannot create this child.
    """
    if runroot.parent!=runtime or not re.fullmatch(rf"mios-agent-apps-store-{owner}-[0-9a-f]{{16}}",runroot.name):
        raise ValueError("invalid deterministic runtime child")
    parent=private_dir(runtime,owner,0o077)
    if stat.S_IMODE(parent.st_mode)!=0o700 or not exact_runtime_mount(runtime,mounted(runtime)):
        raise ValueError("operator runtime is not the exact writable private session tmpfs")
    flags=os.O_RDONLY|os.O_DIRECTORY|os.O_NOFOLLOW|os.O_CLOEXEC
    parent_fd=os.open(runtime,flags)
    created=False
    try:
        actual=os.fstat(parent_fd)
        if ((actual.st_dev,actual.st_ino)!=(parent.st_dev,parent.st_ino)
                or actual.st_uid!=owner or stat.S_IMODE(actual.st_mode)!=0o700):
            raise ValueError("operator runtime identity changed")
        if create:
            try:
                os.mkdir(runroot.name,mode=0o700,dir_fd=parent_fd)
                created=True
            except FileExistsError:
                pass
        try:
            child_fd=os.open(runroot.name,flags,dir_fd=parent_fd)
        except FileNotFoundError as exc:
            raise ValueError("private session runroot is absent; explicitly initialize the configured runtime") from exc
        try:
            child=os.fstat(child_fd)
            by_name=os.stat(runroot.name,dir_fd=parent_fd,follow_symlinks=False)
            by_path=private_dir(runroot,owner,0o077)
            if (not stat.S_ISDIR(child.st_mode) or child.st_uid!=owner
                    or stat.S_IMODE(child.st_mode)!=0o700 or child.st_dev!=actual.st_dev
                    or (child.st_dev,child.st_ino)!=(by_name.st_dev,by_name.st_ino)
                    or (child.st_dev,child.st_ino)!=(by_path.st_dev,by_path.st_ino)
                    or not exact_runtime_mount(runtime,mounted(runroot))):
                raise ValueError("runtime child is not an exact owner-private session directory")
        finally:
            os.close(child_fd)
    finally:
        os.close(parent_fd)
    return created


def _storage_config(path,*,initialize=False):
    """Validate a private store; create only its split session child on explicit admission."""
    path=Path(path)
    owner=os.getuid()
    st=path.lstat()
    if path.resolve(strict=True)!=path or not stat.S_ISREG(st.st_mode) or st.st_uid!=owner or st.st_mode & 0o022:
        raise ValueError("invalid private storage configuration")
    parent=path.parent
    private_dir(parent,owner,0o077)
    with path.open("rb") as f: spec=tomllib.load(f)["storage"]
    graph=Path(spec["graphroot"]);runroot=Path(spec["runroot"])
    private_dir(graph,owner,0o077)
    if not graph.is_relative_to(parent):
        raise ValueError("graphroot outside private store")
    if runroot.is_relative_to(parent):
        # Legacy contained stores remain read-only admissions; never recreate them.
        private_dir(runroot,owner,0o077)
        return path,runroot,False
    if initialize and (owner!=1000 or os.geteuid()!=owner):
        raise ValueError("runtime setup requires graphical MiOS operator UID1000")
    if spec.get("driver")!="overlay": raise ValueError("split layout requires overlay")
    runtime=Path(f"/run/user/{owner}")
    if os.environ.get("XDG_RUNTIME_DIR")!=str(runtime):
        raise ValueError("canonical operator graphical session runtime required")
    private_dir(runtime,owner,0o077)
    validate_split_layout(parent,graph,runroot,owner,mounted(graph),mounted(runtime),
        subprocess.check_output(["xfs_info",str(parent.parent)],text=True,timeout=5))
    # Verify the persistent graph before any creation. No relabel, policy change,
    # default-store fallback, or persistent graph creation is permitted.
    expected=subprocess.check_output(["matchpathcon","-n",str(Path.home()/".local/share/containers/storage")],text=True,timeout=5).strip()
    actual=subprocess.check_output(["matchpathcon","-n",str(graph)],text=True,timeout=5).strip()
    if expected.split(":")[2:3]!=actual.split(":")[2:3] or not expected.split(":")[2:3]:
        raise ValueError("relocated graphroot lacks standard rootless SELinux equivalence")
    subprocess.run(["matchpathcon","-V",str(graph)],check=True,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,timeout=5)
    created=ensure_runtime_child(runtime,runroot,owner,create=initialize)
    return path,runroot,created


def validate_storage_config(path):
    """Strict read-only admission, including dock/catalog inspection."""
    return _storage_config(path,initialize=False)[0]


def prepare_storage_config(path):
    """Apply-only builder/launcher admission after the operator requested it."""
    return _storage_config(path,initialize=True)[0]


def initialize_runtime(path):
    """Explicit user-session setup, independent of image copying or launch."""
    config,runroot,created=_storage_config(path,initialize=True)
    return {"storage_config":str(config),"runroot":str(runroot),"created":created,
            "activation":False,"copy_started":False}

def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--initialize-runtime",type=Path,metavar="STORAGE_CONFIG",help="initialize only the configured owner-private session runroot; never activate")
    p.add_argument("--base",type=Path)
    p.add_argument("--source-config",type=Path)
    p.add_argument("--image-id")
    p.add_argument("--image-digest")
    args=p.parse_args()
    owner=os.getuid()
    if owner!=1000 or os.geteuid()!=owner: p.error("rootless operator UID1000 required")
    plan_args=(args.base,args.source_config,args.image_id,args.image_digest)
    if args.initialize_runtime is not None:
        if any(v is not None for v in plan_args): p.error("runtime initialization is independent of relocation planning")
        print(json.dumps(initialize_runtime(args.initialize_runtime),indent=2))
        return
    if not all(v is not None for v in plan_args): p.error("relocation planning requires --base, --source-config, --image-id and --image-digest")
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
    if not exact_runtime_mount(runtime,mounted(runtime)): p.error("operator runroot must remain exact writable session tmpfs")
    vfs=os.statvfs(base)
    result=plan(base,cfg,source,mount,xfs,runtime,owner,args.image_id,args.image_digest,vfs.f_bavail*vfs.f_frsize)
    target=Path(result["destination"]["store"])
    runroot=Path(result["destination"]["runroot"])
    if target.exists() or target.is_symlink() or runroot.exists() or runroot.is_symlink():
        p.error("destination not empty/new; refuse automatic overwrite")
    print(json.dumps(result,indent=2))
if __name__=="__main__": main()
