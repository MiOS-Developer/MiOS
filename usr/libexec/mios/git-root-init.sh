#!/usr/bin/env bash
# AI-hint: Activate the verified local image Git seed without checkout/reset, then add a nonconflicting Forge remote while preserving all existing history and working files.
# AI-related: tools/native/mios-gen/src/source_stage.rs (stages usr/share/mios/source/revision.json and git-seed), forge-firstboot.sh
# AI-doc: usr/share/doc/mios/manual/mios.md
set -euo pipefail
CRED=/usr/libexec/mios/mios-credential
_get() { "$CRED" get "$1"; }
root="$(_get services.forge.root_path)"
store="$(_get paths.var_root_git_dir)"
source_dir="$(_get services.forge.source_seed_dir)"
remote="$(_get services.forge.root_remote)"
user="$(_get services.forge.admin_user)"
[[ -n "$user" ]] || user="$("$CRED" identity username --operator)"
repo="$(_get services.forge.initial_repo)"
# The Forge's one canonical address is [urls].forge (ADR-0016 Decision 1), read
# as the resolver renders it into install.env; the helper checks it is loopback.
_mios_lib=""
for _cand in "${MIOS_LIB:-}" \
             "$(cd "$(dirname "$(readlink -f "${BASH_SOURCE[0]:-$0}")")/../../lib/mios" 2>/dev/null && pwd || true)" \
             "/usr/lib/mios"; do
    if [[ -n "$_cand" && -r "$_cand/mios_toml.py" ]]; then
        _mios_lib="$_cand"
        break
    fi
done
forge_url="$(python3 - "$_mios_lib" <<'PYURL'
import sys
_lib = sys.argv[1] if len(sys.argv) > 1 else ""
try:
    if not _lib:
        raise ImportError("mios_toml.py not found")
    sys.path.insert(0, _lib)
    import mios_toml
    print(mios_toml.resolved_export("MIOS_URLS_FORGE"))
except (ImportError, KeyError, ValueError) as exc:
    msg = exc.args[0] if isinstance(exc, KeyError) and exc.args else str(exc)
    sys.exit(f"[git-root-init] FAILED: {msg}")
PYURL
)"
python3 - "$root" "$store" "$source_dir" "$remote" "$user" "$repo" "$forge_url" <<'PYROOT'
import ctypes, errno, hashlib, ipaddress, json, os, pathlib, re, shutil, socket, stat, subprocess, sys, tempfile
root, store, source, remote, user, repo, forge_url = sys.argv[1:]
root, store, source = map(pathlib.Path, (root, store, source))

def refuse(message):
    raise RuntimeError(message)

def trusted_dir(path, ancestor=False):
    st = path.lstat()
    if not stat.S_ISDIR(st.st_mode) or st.st_uid not in (0,os.geteuid()) or (st.st_mode & 0o022 and not (ancestor and st.st_uid==0 and st.st_mode & stat.S_ISVTX)):
        refuse("source/store directory is not protected")

def trusted_ancestors(path):
    for parent in reversed(path.parents):trusted_dir(parent,ancestor=True)
    trusted_dir(path)

def read_file(path, maximum=None):
    descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    try:
        st = os.fstat(descriptor)
        if not stat.S_ISREG(st.st_mode) or st.st_nlink != 1 or st.st_uid != os.geteuid() or st.st_mode & 0o022:
            refuse("image source file is not protected and regular")
        if maximum is not None and st.st_size > maximum:refuse("image source metadata exceeds its limit")
        with os.fdopen(descriptor, "rb", closefd=False) as stream:return stream.read() if maximum is None else stream.read(maximum+1)
    finally:os.close(descriptor)

def digest_file(path):
    descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW)
    try:
        st = os.fstat(descriptor)
        if not stat.S_ISREG(st.st_mode) or st.st_nlink != 1 or st.st_uid != os.geteuid() or st.st_mode & 0o022:refuse("unsafe Git pack")
        digest=hashlib.sha256()
        with os.fdopen(descriptor,"rb",closefd=False) as stream:
            for chunk in iter(lambda:stream.read(1024*1024),b""):digest.update(chunk)
        return digest.hexdigest()
    finally:os.close(descriptor)

env = {k:v for k,v in os.environ.items() if not k.startswith("GIT_")}
env.update(GIT_CONFIG_NOSYSTEM="1",GIT_CONFIG_GLOBAL=os.devnull,GIT_TERMINAL_PROMPT="0")
def git(*args, gitdir=None, required=True):
    command=["git","-c","safe.directory="+str(root)]
    command += ["--git-dir="+str(gitdir),"--work-tree="+str(root)] if gitdir else ["-C",str(root)]
    result=subprocess.run(command+list(args),env=env,capture_output=True,text=True,timeout=180)
    if required and result.returncode:refuse("Git metadata validation or configuration failed")
    return result

staging = None
try:
    if any(not p.is_absolute() for p in (root,store,source)) or root.is_symlink() or not root.is_dir():refuse("root/source/store paths must be absolute directories")
    if not re.fullmatch(r"[A-Za-z][A-Za-z0-9_-]*",remote):refuse("invalid Forge remote name")
    import urllib.parse
    forge=urllib.parse.urlsplit(forge_url)
    try:port=forge.port
    except ValueError:port=None
    if forge.scheme!="http" or not forge.hostname or forge.username or forge.password or forge.path not in ("","/") or forge.query or forge.fragment or not port:refuse("invalid Forge address [urls].forge")
    # Loopback only: every address the configured host resolves to must be loopback.
    try:addresses={info[4][0] for info in socket.getaddrinfo(forge.hostname,port,type=socket.SOCK_STREAM)}
    except OSError:refuse("Forge address [urls].forge does not resolve")
    if not addresses or not all(ipaddress.ip_address(a.split("%",1)[0]).is_loopback for a in addresses):refuse("invalid Forge loopback endpoint")
    if not user or not repo or any(c in repo for c in "/\\") or any(ord(c)<32 for c in user+repo):refuse("invalid Forge repository identity")
    url="http://"+forge.netloc+"/"+urllib.parse.quote(user,safe="")+"/"+urllib.parse.quote(repo,safe="")+".git"
    trusted_ancestors(root)
    entry=root/".git"
    exists=os.path.lexists(entry)
    marker=("gitdir: "+str(store)+"\n").encode()
    owned_marker=False
    receipt=None
    # Existing ordinary repositories never depend on a newer image's seed.
    if not exists or (entry.is_file() and not entry.is_symlink() and entry.stat().st_size == len(marker) and entry.read_bytes() == marker):
        trusted_ancestors(source)
        receipt=json.loads(read_file(source/"revision.json",16*1024*1024))
        provenance=receipt.get("root_git") or {}
        owned_marker=(receipt.get("schema")==1 and provenance.get("gitfile_installed") is True and provenance.get("metadata_path")==str(store) and provenance.get("gitfile_sha256")==hashlib.sha256(marker).hexdigest())
        if not owned_marker:refuse("root Git pointer lacks matching image provenance")
    if owned_marker and not exists and os.path.lexists(store):refuse("existing persistent store has no deployed image pointer; preserved")
    if owned_marker and not os.path.lexists(store):
        seed=source/"git-seed";trusted_dir(seed)
        commit,tree=receipt.get("commit"),receipt.get("tree")
        if not all(isinstance(x,str) and re.fullmatch(r"[0-9a-f]{40}",x) for x in (commit,tree)):refuse("invalid source revision receipt")
        packs=receipt.get("pack_sha256")
        if not isinstance(packs,dict) or len(packs)!=2:refuse("invalid source pack receipt")
        names=set(packs)
        if len({n.rsplit(".",1)[0] for n in names})!=1 or {n.rsplit(".",1)[-1] for n in names}!={"idx","pack"} or any(not re.fullmatch(r"pack-[0-9a-f]{40}\.(pack|idx)",n) for n in names):refuse("invalid source pack names")
        expected={"HEAD","refs/heads/main","shallow",*("objects/pack/"+name for name in names)}
        found=set()
        expected_dirs={"refs","refs/heads","objects","objects/pack"}
        for directory,dirs,files in os.walk(seed,followlinks=False):
            trusted_dir(pathlib.Path(directory))
            for name in dirs:
                child=pathlib.Path(directory)/name
                if child.is_symlink() or child.relative_to(seed).as_posix() not in expected_dirs:refuse("source seed contains an unexpected or linked directory")
            for name in files:found.add((pathlib.Path(directory)/name).relative_to(seed).as_posix())
        if found!=expected:refuse("source seed contains unexpected metadata")
        if read_file(seed/"HEAD",128)!=b"ref: refs/heads/main\n" or read_file(seed/"refs/heads/main",128)!=(commit+"\n").encode() or read_file(seed/"shallow",128)!=(commit+"\n").encode():refuse("source seed references do not match its receipt")
        for name,want in packs.items():
            if not isinstance(want,str) or not re.fullmatch(r"[0-9a-f]{64}",want) or digest_file(seed/"objects/pack"/name)!=want:refuse("source pack digest mismatch")
        if git("rev-parse","HEAD^{tree}",gitdir=seed).stdout.strip()!=tree:refuse("source tree differs from receipt")
        git("fsck","--full","--strict","--no-reflogs",gitdir=seed)
        # Create only the configured metadata parent, validating every component.
        current=pathlib.Path("/")
        for part in store.parent.parts[1:]:
            current=current/part
            if not current.exists():current.mkdir(mode=0o755)
            trusted_dir(current,ancestor=True)
        staging=pathlib.Path(tempfile.mkdtemp(prefix=".mios-root-git-",dir=store.parent))
        for relative in sorted(expected):
            target=staging/relative;target.parent.mkdir(parents=True,exist_ok=True)
            shutil.copyfile(seed/relative,target);target.chmod(0o644)
        git("config","core.repositoryformatversion","0",gitdir=staging)
        git("config","core.bare","false",gitdir=staging)
        git("config","core.worktree",str(root),gitdir=staging)
        git("read-tree","HEAD",gitdir=staging)  # index only; never checkout/reset working files
        staging.chmod(0o755)
        libc=ctypes.CDLL(None,use_errno=True)
        rename=getattr(libc,"renameat2",None)
        if rename is None:refuse("atomic no-replace metadata publication is unavailable")
        rename.argtypes=[ctypes.c_int,ctypes.c_char_p,ctypes.c_int,ctypes.c_char_p,ctypes.c_uint]
        if rename(-100,os.fsencode(staging),-100,os.fsencode(store),1)!=0:
            refuse("root Git metadata appeared concurrently; existing store preserved")
        staging=None
        print("[git-root-init] activated exact local image source "+commit)
    if not exists:
        # A mutable root may need the same pointer that the immutable image ships.
        descriptor=os.open(entry,os.O_WRONLY|os.O_CREAT|os.O_EXCL|os.O_NOFOLLOW,0o644)
        with os.fdopen(descriptor,"wb") as stream:stream.write(marker)
    if pathlib.Path(git("rev-parse","--show-toplevel").stdout.strip()).resolve()!=root.resolve():refuse("existing Git worktree is not the deployed root")
    git("rev-parse","--verify","HEAD^{commit}")
    current=git("config","--get-all","remote."+remote+".url",required=False)
    if current.returncode not in (0,1):refuse("existing remote could not be inspected")
    if current.returncode==0:
        if current.stdout.splitlines()!=[url]:refuse("configured Forge remote conflicts with existing configuration; preserved")
    push=git("config","--get-all","remote."+remote+".pushurl",required=False)
    if push.returncode not in (0,1) or (push.returncode==0 and push.stdout.splitlines()!=[url]):refuse("configured Forge push destination conflicts; preserved")
    if current.returncode==1:git("remote","add",remote,url)
    print("[git-root-init] verified root history and Forge remote; working files and origin preserved")
except (OSError,ValueError,RuntimeError,subprocess.SubprocessError) as exc:
    print("[git-root-init] FAILED: "+str(exc),file=sys.stderr)
    sys.exit(1)
finally:
    if staging is not None and staging.parent==store.parent and staging.name.startswith(".mios-root-git-") and not staging.is_symlink():shutil.rmtree(staging)
PYROOT
