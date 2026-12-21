#!/usr/bin/env python3
# AI-hint: Read-only release admission for the exact upstream MiOS build, separate from CI/preview preflight.
# AI-related: Justfile, usr/share/mios/mios.toml [preflight.build], CONTRIBUTING.md
"""Check release inputs without cleaning, building, deploying or creating evidence."""

import argparse
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys
import tomllib


GIB = 1024 ** 3
SHA = re.compile(r"[0-9a-f]{40}")
ORIGIN = re.compile(r"(?:https://github\.com/|git@github\.com:|ssh://git@github\.com/)"
                    r"mios-developer/mios(?:\.git)?/?", re.IGNORECASE)


class Refused(Exception):
    pass


def command(root, *args):
    try:
        return subprocess.run(
            args, cwd=root, check=True, capture_output=True, text=True, timeout=25,
            env={**os.environ, "GIT_OPTIONAL_LOCKS": "0", "GIT_TERMINAL_PROMPT": "0"},
        ).stdout.strip()
    except (OSError, subprocess.SubprocessError):
        # Child errors may contain an authenticated remote URL. Never echo them.
        raise Refused(f"could not verify {' '.join(args[:2])}") from None


def release_revision(root):
    if not (root / ".git").is_dir():
        raise Refused("build from a full MiOS clone, not a linked worktree")
    origin = command(root, "git", "remote", "get-url", "origin")
    if not ORIGIN.fullmatch(origin):
        raise Refused("origin is not the canonical MiOS repository")
    head = command(root, "git", "rev-parse", "--verify", "HEAD^{commit}")
    remote = command(root, "git", "ls-remote", "--exit-code", "origin", "refs/heads/main")
    if not SHA.fullmatch(head) or remote != f"{head}\trefs/heads/main":
        raise Refused("checkout HEAD does not match the current upstream main")
    if command(root, "git", "status", "--porcelain=v1", "--untracked-files=all",
               "--ignore-submodules=none"):
        raise Refused("worktree is dirty; preserve and review its changes, do not reset or clean it")
    # Sparse checkout and assume-unchanged can hide missing or modified build inputs.
    indexed = command(root, "git", "ls-files", "-v", "-z")
    if any(entry and (entry[0] == "S" or entry[0].islower()) for entry in indexed.split("\0")):
        raise Refused("index contains skip-worktree or assume-unchanged paths; use an unmodified full clone")
    if (root / ".staged-portal").exists() or (root / ".staged-portal").is_symlink():
        raise Refused("existing .staged-portal blocks the build; inspect it before changing it")
    return head


def check_headroom(root, backing_store):
    cfg = tomllib.loads((root / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))
    floor = cfg["preflight"]["build"]["min_disk_free_gb"]
    if type(floor) is not int or floor < 1:
        raise Refused("invalid SSOT build disk floor")
    wsl = "microsoft" in platform.release().lower()
    if wsl and backing_store is None:
        raise Refused("WSL requires --backing-store on the Windows volume holding the build VHDX")
    if wsl and (not backing_store.is_absolute() or backing_store.stat().st_dev == Path("/").stat().st_dev):
        raise Refused("WSL backing-store path must be on the mounted Windows host volume, not inside the guest")
    if os.environ.get("CONTAINER_HOST") or os.environ.get("CONTAINER_CONNECTION"):
        raise Refused("select the local Podman builder, not a remote connection")
    store = json.loads(command(root, "podman", "info", "--format", "{{json .Store}}"))
    graph = store.get("graphRoot")
    if not isinstance(graph, str) or not Path(graph).is_absolute():
        raise Refused("Podman did not report an absolute local graph root")
    temp = store.get("imageCopyTmpDir") or os.environ.get("TMPDIR") or "/var/tmp"
    # "storage" means a temporary directory under graphRoot, not its own disk.
    disks = {"checkout": root, "Podman graph root": Path(graph),
             "Podman temporary files": Path(graph if temp == "storage" else temp)}
    # Store.imageStore reports image counts. Writable image-store paths are in
    # graphOptions; additionalImageStores are read-only and not build destinations.
    graph_options = store.get("graphOptions") or {}
    for option in ("imagestore", "overlay.imagestore"):
        if graph_options.get(option):
            disks[f"Podman {option}"] = Path(graph_options[option])
    if backing_store is not None:
        disks["backing host volume"] = backing_store
    for label, disk in disks.items():
        if not disk.is_absolute() or not disk.is_dir():
            raise Refused(f"{label} is not an accessible absolute directory")
        free = shutil.disk_usage(disk).free
        if free < floor * GIB:
            raise Refused(f"{label}: {free / GIB:.1f} GiB free, below the {floor} GiB working floor")
        print(f"[release-prep] {label}: {free / GIB:.1f} GiB free (floor {floor} GiB)")


def timestamp(value):
    try:
        result = datetime.fromisoformat(value)
        if result.tzinfo is not None:
            return result
    except (TypeError, ValueError):
        pass
    raise Refused("evidence timestamps must be ISO 8601 with a time zone")


def text(value):
    return isinstance(value, str) and bool(value.strip())


def check_evidence(data, commit, hosts, now):
    if (not isinstance(data, dict) or data.get("source_commit") != commit
            or data.get("required_work_committed") is not True or not text(data.get("reviewed_by"))):
        raise Refused("evidence must identify this main commit, reviewer and completed required source work")
    approved = timestamp(data.get("reviewed_at"))
    expires = timestamp(data.get("expires_at"))
    if not approved <= now < expires:
        raise Refused("evidence review is future-dated or expired")
    entries = data.get("live")
    if not isinstance(entries, dict) or set(entries) != hosts:
        raise Refused("evidence must cover exactly the required live hosts")
    for host in sorted(hosts):
        row = entries[host]
        if (not isinstance(row, dict) or row.get("status") != "verified"
                or row.get("running_revision") != commit or not text(row.get("evidence_ref"))):
            raise Refused(f"{host}: no reviewed live verification for this revision")
        if timestamp(row.get("checked_at")) > approved:
            raise Refused(f"{host}: the recorded verification happened after review")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("evidence", type=Path, help="operator-reviewed live verification JSON")
    parser.add_argument("hosts", nargs="+", help="exact required live host names")
    backing_default = os.environ.get("MIOS_RELEASE_BACKING_STORE")
    parser.add_argument("--backing-store", type=Path, default=Path(backing_default) if backing_default else None,
                        help="Windows volume directory holding the WSL build VHDX (or MIOS_RELEASE_BACKING_STORE)")
    args = parser.parse_args()
    try:
        if os.name != "posix":
            raise Refused("run inside the Linux build environment, not the Windows host")
        if len(set(args.hosts)) != len(args.hosts) or any(not host.strip() for host in args.hosts):
            raise Refused("required host names must be nonempty and unique")
        root = Path(__file__).resolve().parents[1]
        commit = release_revision(root)
        check_headroom(root, args.backing_store)
        check_evidence(json.loads(args.evidence.read_text(encoding="utf-8")), commit,
                       set(args.hosts), datetime.now(timezone.utc))
    except Refused as exc:
        sys.exit(f"[release-prep] refused: {exc}")
    except (OSError, ValueError, TypeError, KeyError, AttributeError):
        sys.exit("[release-prep] refused: unreadable build storage, SSOT or evidence")
    print(f"[release-prep] {commit}: inputs checked against operator-reviewed evidence; no build started")


if __name__ == "__main__":
    main()
