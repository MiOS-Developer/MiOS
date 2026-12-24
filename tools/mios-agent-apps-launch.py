#!/usr/bin/env python3
# AI-hint: Opt-in private graphical agent app image, canonical agent_cli.desktop_apps.
# AI-doc: usr/share/doc/mios/guides/agent-apps.md
"""Launch one locally built app through a dedicated nested Wayland compositor."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import shutil
import socket as socketlib
import stat
import subprocess
import sys
import tempfile
import tomllib

# Actual vendor desktop entrypoints verified from installed packages. A valid
# executable is not sufficient to admit normal graphical launch.
GUI_VERIFIED = set()
# Source-tree tools consume the same canonical catalog as native projection.
def catalog_entries(config=None):
    config = config or Path(__file__).resolve().parents[1] / "usr/share/mios/mios.toml"
    with config.open("rb") as source:
        apps = tomllib.load(source)["agent_cli"]["desktop_apps"]["apps"]
    return {name: [app["entrypoint"], *app.get("launch_flags", [])]
            for name, app in apps.items() if app.get("entrypoint")
            and isinstance(app.get("launch_flags"), list)
            and all(flag == "--ozone-platform=wayland" for flag in app["launch_flags"])}

ENTRY = catalog_entries()


def private_dir(path):
    path.mkdir(parents=True, exist_ok=True, mode=0o700)
    st = path.lstat()
    if (not stat.S_ISDIR(st.st_mode) or st.st_uid != os.getuid()
            or stat.S_IMODE(st.st_mode) & 0o077 or path.resolve() != path):
        raise ValueError("app state must be a canonical owner-private directory")
    return path


def appearance():
    # Exactly the same resolved keys used by MiOS Gen/Sync's Flatpak projection.
    resolver = "/usr/libexec/mios/mios-toml-get"
    theme = subprocess.check_output([resolver, "appearance", "cursor_theme"], text=True).strip()
    size = subprocess.check_output([resolver, "appearance", "cursor_size"], text=True).strip()
    if not re.fullmatch(r"[A-Za-z0-9_.-]+", theme) or theme in {".", ".."}:
        raise ValueError("invalid SSOT cursor theme")
    if not size.isdecimal() or not 8 <= int(size) <= 128:
        raise ValueError("invalid SSOT cursor logical size")
    # Prefer image-owned theme; mios-cursor-ensure can seed the user's
    # canonical icon directory on immutable installs.
    for root in (Path("/usr/share/icons"), Path.home().resolve() / ".local/share/icons"):
        source = root / theme
        if source.is_dir() and not source.is_symlink():
            return theme, size, source
    raise ValueError("MiOS canonical cursor theme not installed; no Debian default fallback")


def stage_cursor_theme(source, target, theme):
    """Copy only a bounded Xcursor theme into the owner's disposable canary.
    Never use :Z on the host system icon path; preserve contained aliases.
    """
    source = source.resolve(strict=True)
    cursor = source / "cursors"
    if not cursor.is_dir() or cursor.is_symlink():
        raise ValueError("canonical Xcursor directory unavailable")
    def trusted(p):
        st = p.lstat()
        return st.st_uid in {0, os.getuid()} and (stat.S_ISLNK(st.st_mode) or not stat.S_IMODE(st.st_mode) & 0o022)
    if not trusted(source) or not trusted(cursor):
        raise ValueError("cursor source not owner-controlled")
    target.mkdir(mode=0o700)
    dest = target / theme
    dest.mkdir(mode=0o700)
    out = dest / "cursors"
    out.mkdir(mode=0o700)
    hashes = {}
    for p in sorted(cursor.iterdir()):
        if not trusted(p):
            raise ValueError(f"untrusted cursor asset {p.name}")
        if p.is_symlink():
            resolved = p.resolve(strict=True)
            if not resolved.is_relative_to(cursor.resolve()) or not resolved.is_file():
                raise ValueError(f"cursor alias escapes theme: {p.name}")
            link = os.readlink(p)
            if Path(link).is_absolute():
                raise ValueError("absolute cursor alias not portable")
            (out / p.name).symlink_to(link)
        elif p.is_file():
            raw = p.read_bytes()
            if raw[:4] != b"Xcur" or len(raw) > 32 * 1024 * 1024:
                raise ValueError(f"invalid Xcursor payload {p.name}")
            hashes[p.name] = hashlib.sha256(raw).hexdigest()
            (out / p.name).write_bytes(raw)
        else:
            raise ValueError(f"unexpected cursor entry {p.name}")
    for name in ("index.theme", "cursor.theme"):
        p = source / name
        if p.exists():
            if not trusted(p) or p.is_symlink() or not p.is_file() or p.stat().st_size > 65536:
                raise ValueError("invalid theme metadata")
            (dest / name).write_bytes(p.read_bytes())
    if "left_ptr" not in hashes:
        raise ValueError("canonical pointer asset missing")
    for p in out.iterdir():
        if p.is_symlink() and not p.resolve(strict=True).is_relative_to(out.resolve()):
            raise ValueError("staged cursor alias escapes theme")
    return hashes


def display_socket(runtime, name):
    if not re.fullmatch(r"wayland-[0-9]+", name or ""):
        raise ValueError("unrecognized compositor socket")
    p = runtime / name
    st = p.lstat()
    if not stat.S_ISSOCK(st.st_mode) or st.st_uid != os.getuid():
        raise ValueError("compositor socket not owned by graphical operator")
    return p, (st.st_dev, st.st_ino)


def launch_args(image, app, state, nested, runtime_state, cursor_state, cursor_theme, cursor_size, canary=False, canary_seccomp=None):
    if not re.fullmatch(r"sha256:[0-9a-f]{64}", image):
        raise ValueError("immutable local image ID required")
    if app not in ENTRY:
        raise ValueError("app launch entry has not passed native validation")
    if any("," in str(x) or ":" in str(x) for x in (state, runtime_state, cursor_state)):
        raise ValueError("invalid bind path")
    argv = ["podman", "--remote=false", "run", "--rm", "--pull=never", "--init",
            "--userns=host" if canary else "--userns=keep-id", "--user=1000:1000", "--cap-drop=all",
            "--security-opt=no-new-privileges",
            "--network=none" if canary else "--network=slirp4netns:allow_host_loopback=false",
            "--memory=1g", "--cpus=1"]
    if canary:
        # Podman rootless default UID map reuses existing image ownership.
        # U=true sets ownership on fresh tmpfs, never recursively chowns image.
        for dest in ("/home/app", "/run/user/1000"):
            argv += ["--mount", f"type=tmpfs,destination={dest},tmpfs-mode=0700,tmpfs-size=128M,U=true,notmpcopyup"]
    else:
        argv += ["--volume", f"{runtime_state}:/run/user/1000:rw,Z", "--volume", f"{state}:/home/app:rw,Z"]
    if canary_seccomp:
        if not canary:
            raise ValueError("seccomp derivative is for disposable canary only")
        original = json.loads(Path("/usr/share/containers/seccomp.json").read_text())
        changed = json.loads(canary_seccomp.read_text())
        def remainder(d):
            return ({k:v for k,v in d.items() if k != "syscalls"},
                    [r for r in d["syscalls"] if "chroot" not in r.get("names",[])])
        rules = [r for r in changed["syscalls"] if "chroot" in r.get("names",[])]
        if (remainder(original) != remainder(changed) or len(rules) != 1
                or rules[0]["names"] != ["chroot"] or rules[0]["action"] != "SCMP_ACT_ALLOW"
                or rules[0].get("args") or rules[0].get("includes") or rules[0].get("excludes")):
            raise ValueError("not the exact single-syscall namespace chroot derivative")
        argv += ["--security-opt", f"seccomp={canary_seccomp}"]
    if canary:
        argv += ["--name", f"mios-agent-apps-canary-{app}", "--read-only",
                 "--env", "WAYLAND_DEBUG=1", "--env", "ELECTRON_ENABLE_LOGGING=1"]
    argv += ["--volume", f"{cursor_state}:/run/mios-cursors:ro,Z",
             "--env", f"XCURSOR_THEME={cursor_theme}", "--env", f"XCURSOR_SIZE={cursor_size}",
             "--env", "XCURSOR_PATH=/run/mios-cursors"]
    # Only known Chromium entrypoints receive Electron-specific flags.
    electron = "--ozone-platform=wayland" in ENTRY[app][1:]
    electron_flags = ["--disable-gpu", "--ui-toolkit=gtk", "--gtk-version=3"] if electron else []
    if electron and canary:
        electron_flags += ["--enable-logging=stderr", "--v=1"]
    return argv + ["--preserve-fds=1", "--env", "WAYLAND_SOCKET=3",
            "--env", "HOME=/home/app", "--env", "XDG_RUNTIME_DIR=/run/user/1000",
            "--env", "GDK_BACKEND=wayland",
            "--env", "XDG_SESSION_TYPE=wayland",
            image, *ENTRY[app], *electron_flags]


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--image", required=True)
    p.add_argument("--app", required=True)
    p.add_argument("--storage-config", type=Path, required=True)
    p.add_argument("--canary", action="store_true", help="no network, read-only root, temporary app home")
    p.add_argument("--canary-seccomp", type=Path, help=argparse.SUPPRESS)
    p.add_argument("--nested", action="store_true", help=argparse.SUPPRESS)
    p.add_argument("--parent-socket", default="", help=argparse.SUPPRESS)
    args = p.parse_args()
    try:
        if os.geteuid() != 1000:
            raise ValueError("launch as graphical MiOS operator UID 1000")
        if args.app not in ENTRY:
            raise ValueError("native app launch entry not admitted; no direct host fallback")
        if not args.canary and args.app not in GUI_VERIFIED:
            raise ValueError("graphical runtime canary not verified; normal launch not admitted")
        runtime = Path(os.environ["XDG_RUNTIME_DIR"]).resolve(strict=True)
        if runtime != Path("/run/user/1000") or runtime.stat().st_uid != os.getuid():
            raise ValueError("operator graphical runtime unavailable")
        socket, identity = display_socket(runtime, os.environ.get("WAYLAND_DISPLAY", ""))
        theme, size, cursor_source = appearance()
        if not args.nested:
            cage = shutil.which("cage")
            if not cage:
                raise ValueError("host nested compositor unavailable")
            # Only the user-requested outer launcher initializes the configured
            # session child. The nested Cage child is always read-only admission.
            prepare_storage=runpy.run_path(str(Path(__file__).resolve().parent/"mios-agent-apps-storage-plan.py"))["prepare_storage_config"]
            args.storage_config=prepare_storage(args.storage_config)
            env = dict(os.environ)
            env.pop("DISPLAY", None)
            env.pop("XAUTHORITY", None)
            env["WLR_BACKENDS"] = "wayland"  # never start a DRM/VT backend
            # Cage loads the same logical cursor scale from canonical SSOT;
            # wlroots tracks the actual Wayland output scale.
            env.update(XCURSOR_THEME=theme, XCURSOR_SIZE=size, XCURSOR_PATH=str(cursor_source.parent))
            subprocess.run([cage, "--", sys.executable, str(Path(__file__).resolve()),
                            "--nested", "--parent-socket", f"{identity[0]}:{identity[1]}",
                            "--image", args.image, "--app", args.app,
                            "--storage-config", str(args.storage_config)] + (["--canary"] if args.canary else []) + (["--canary-seccomp", str(args.canary_seccomp)] if args.canary_seccomp else []), env=env, check=True)
            return
        # The nested mode is accepted only as a child of the real cage
        # executable, not a caller-supplied assertion about a socket.
        parent = Path("/proc") / str(os.getppid())
        cage = shutil.which("cage")
        if not cage or (parent / "exe").resolve(strict=True) != Path(cage).resolve(strict=True):
            raise ValueError("nested launcher must be spawned directly by cage")
        original_display = next((x.split(b"=", 1)[1].decode()
                                 for x in (parent / "environ").read_bytes().split(b"\0")
                                 if x.startswith(b"WAYLAND_DISPLAY=")), "")
        _, parent_identity = display_socket(runtime, original_display)
        if (parent_identity == identity or
                args.parent_socket != f"{parent_identity[0]}:{parent_identity[1]}"):
            raise ValueError("refusing direct host display socket")
        validate_storage=runpy.run_path(str(Path(__file__).resolve().parent/"mios-agent-apps-storage-plan.py"))["validate_storage_config"]
        storage=validate_storage(args.storage_config)
        # Child does not inherit host cloud credentials, DBus, Pulse, SSH or
        # display environment; the only GUI socket is this nested compositor.
        env = {k: v for k, v in os.environ.items() if k in
               {"HOME", "USER", "LOGNAME", "PATH", "LANG", "LC_ALL", "XDG_RUNTIME_DIR"}}
        env["CONTAINERS_STORAGE_CONF"] = str(storage)
        rootless = subprocess.check_output(["podman", "--remote=false", "info", "--format", "{{.Host.Security.Rootless}}"], env=env, text=True).strip()
        if rootless != "true":
            raise ValueError("actual podman store is not rootless")
        # This is a newly created owner-private directory, not the host
        # operator's session runtime or home. Bind only these disposable paths.
        with tempfile.TemporaryDirectory(prefix="mios-agent-apps-", dir=runtime) as temp:
            temp = Path(temp)
            runtime_state = private_dir(temp / "runtime")
            cursor_state = temp / "icons"
            cursor_hashes = stage_cursor_theme(cursor_source, cursor_state, theme)
            if args.canary:
                # Outer temp remains 0700; only nonsecret cursor dirs within
                # this read-only bind are traversable by the subordinate UID.
                for d in (cursor_state, cursor_state / theme, cursor_state / theme / "cursors"):
                    d.chmod(0o755)
                for d in (cursor_state / theme, cursor_state / theme / "cursors"):
                    for asset in d.iterdir():
                        if not asset.is_symlink() and asset.is_file():
                            asset.chmod(0o644)
            print(f"MiOS cursor projection {theme} logical-size={size} left_ptr_sha256={cursor_hashes['left_ptr']}", flush=True)
            state = (private_dir(temp / "home") if args.canary else
                     private_dir(Path.home().resolve() / ".local/share/mios/agent-apps" / args.app))
            # Broker the already-connected private compositor socket only.
            # No socket inode mount is passed into the container.
            with socketlib.socket(socketlib.AF_UNIX, socketlib.SOCK_STREAM) as display:
                display.connect(str(socket))
                if display.fileno() != 3:
                    raise ValueError("unexpected broker descriptor; refuse to overwrite any open descriptor")
                display.set_inheritable(True)
                subprocess.run(launch_args(args.image, args.app, state, socket, runtime_state, cursor_state, theme, size, args.canary, args.canary_seccomp),
                               env=env, check=True, pass_fds=(3,))
    except (ValueError, KeyError, OSError, subprocess.CalledProcessError) as exc:
        p.exit(3, f"agent-apps launch: {exc}\n")


if __name__ == "__main__":
    main()
