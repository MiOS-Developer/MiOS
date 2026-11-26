#!/usr/bin/env python3
# AI-hint: Artifact-first mutable-host planner and reversible MiOS-owned payload updater; never a root-image extractor.
# AI-related: usr/share/doc/mios/concepts/deploy-model.md, test_mios_mutable_deploy.py
from __future__ import annotations

import argparse
import base64
from contextlib import contextmanager
import fcntl
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import uuid

SCHEMA = 1
_UNSET = object()
# Hardware and state are never overwritten by a common image. Package changes
# are a separately reviewed transaction, not copied RPM-managed files.
PRESERVE = ("etc", "var", "home", "root", "boot", "srv", "run", "proc", "sys", "dev",
            "tmp", "mnt", "media", "opt", "usr/local", "usr/lib/modules",
            "usr/lib/firmware", "usr/lib/kernel", "usr/lib/sysimage", ".git")
KERNEL_PACKAGE = re.compile(r"^(kernel(?:-|$)|linux-ps5(?:-|$)|.*firmware(?:-|$))")
GIT_ENV = dict(os.environ, GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL="/dev/null",
               GIT_TERMINAL_PROMPT="0", GIT_NO_REPLACE_OBJECTS="1",
               GIT_GRAFT_FILE="/dev/null")


class Refusal(RuntimeError):
    pass


def canonical(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":")).encode()


def sha(path):
    with open(path, "rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def document(path):
    return json.loads(Path(path).read_text())


def sync_directory(path):
    descriptor = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
    try:
        os.fsync(descriptor)
    finally:
        os.close(descriptor)


def make_directories(path, mode):
    path = Path(path)
    absent = []
    cursor = path
    while not cursor.exists():
        absent.append(cursor)
        cursor = cursor.parent
    if not cursor.is_dir():
        raise Refusal("directory ancestor is not a directory")
    for directory in reversed(absent):
        directory.mkdir(mode=mode)
        sync_directory(directory.parent)


def sync_tree(path):
    for directory, _, files in os.walk(path, topdown=False):
        for name in files:
            leaf_path = Path(directory) / name
            with open(leaf_path, "rb") as stream:
                os.fsync(stream.fileno())
        sync_directory(directory)


def atomic_json(path, data):
    path = Path(path)
    make_directories(path.parent, 0o700)
    fd, temp = tempfile.mkstemp(prefix=".mios-", dir=path.parent)
    try:
        with os.fdopen(fd, "wb") as stream:
            stream.write(json.dumps(data, indent=2, sort_keys=True).encode() + b"\n")
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(temp, path)
        sync_directory(path.parent)
    finally:
        if os.path.exists(temp):
            os.unlink(temp)


def relative(value):
    if not isinstance(value, str) or not value or any(ord(c) < 32 for c in value):
        raise Refusal("invalid artifact path")
    path = PurePosixPath(value)
    if path.is_absolute() or str(path) != value or any(x in ("", ".", "..") for x in path.parts):
        raise Refusal("artifact path must be canonical and relative: " + value)
    return value


def preserved(path):
    return any(path == base or path.startswith(base + "/") for base in PRESERVE)


def protected_package(name):
    return bool(KERNEL_PACKAGE.match(name))


def leaf(root, name):
    """Reject ancestor links; a leaf link is described/replaced without following it."""
    name = relative(name)
    root = Path(root)
    current = root
    for part in PurePosixPath(name).parts[:-1]:
        current /= part
        if current.is_symlink():
            raise Refusal("symlink ancestor: " + str(current))
        if current.exists() and not current.is_dir():
            raise Refusal("non-directory ancestor: " + str(current))
    return root / name


def describe(path):
    path = Path(path)
    try:
        meta = path.lstat()
    except FileNotFoundError:
        return None
    item = {"mode": stat.S_IMODE(meta.st_mode), "uid": meta.st_uid, "gid": meta.st_gid}
    if stat.S_ISREG(meta.st_mode):
        item.update(kind="file", sha256=sha(path), size=meta.st_size)
        item["xattrs"] = {name: base64.b64encode(os.getxattr(path, name, follow_symlinks=False)).decode()
                          for name in sorted(os.listxattr(path, follow_symlinks=False))}
    elif stat.S_ISLNK(meta.st_mode):
        item.update(kind="symlink", target=os.readlink(path))
    elif stat.S_ISDIR(meta.st_mode):
        item.update(kind="directory")
    else:
        raise Refusal("special file is outside mutable payload: " + str(path))
    return item


def run(argv, **kwargs):
    result = subprocess.run(argv, text=True, capture_output=True, check=False, **kwargs)
    if result.returncode:
        raise Refusal("command failed: " + argv[0] + ": " + result.stderr.strip()[:500])
    return result.stdout


def git(gitdir, worktree, *args):
    return run(["git", "-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false",
                "--git-dir=" + str(gitdir), "--work-tree=" + str(worktree), *args], env=GIT_ENV)


def git_state(root, gitdir=None):
    path = Path(gitdir) if gitdir else Path(root) / ".git"
    if not path.exists() and not path.is_symlink():
        return None
    if path.is_symlink() or not path.is_dir():
        raise Refusal("root .git must be a real directory")
    entries = []
    for directory, dirs, files in os.walk(path, followlinks=False):
        for name in sorted(dirs + files):
            target = Path(directory) / name
            if target.is_symlink():
                raise Refusal("root Git metadata contains a symlink")
            if target.is_file():
                entries.append((str(target.relative_to(path)), sha(target)))
    try:
        branch = git(path, root, "symbolic-ref", "--quiet", "HEAD").strip()
    except Refusal:
        branch = None
    staged = bool(git(path, root, "diff", "--cached", "--no-ext-diff",
                      "--no-textconv", "--name-only", "HEAD").strip())
    return {"head": git(path, root, "rev-parse", "HEAD").strip(), "branch": branch,
            "staged": staged, "sha256": hashlib.sha256(canonical(sorted(entries))).hexdigest()}


def add_bundle_boundary(bundle, commit, gitdir):
    sidecar = Path(bundle).parent / "source.shallow"
    if not sidecar.exists():
        return
    if sidecar.read_text().splitlines() != [commit]:
        raise Refusal("source.shallow must contain only the exact release commit")
    path = Path(gitdir) / "shallow"
    previous = path.read_text().splitlines() if path.exists() else []
    path.write_text("\n".join(sorted(set(previous + [commit]))) + "\n")


def source_repository(bundle, commit, destination):
    if not re.fullmatch(r"[0-9a-f]{40}|[0-9a-f]{64}", commit):
        raise Refusal("release_commit must be an exact Git object ID")
    run(["git", "init", "--bare", str(destination)], env=GIT_ENV)
    add_bundle_boundary(bundle, commit, destination)
    git(destination, destination.parent, "bundle", "verify", str(bundle))
    git(destination, destination.parent, "fetch", "--no-tags", str(bundle), "HEAD:refs/heads/main")
    actual = git(destination, destination.parent, "rev-parse", "refs/heads/main").strip()
    if actual != commit:
        raise Refusal("source bundle HEAD does not match release_commit")
    git(destination, destination.parent, "symbolic-ref", "HEAD", "refs/heads/main")
    git(destination, destination.parent, "read-tree", commit)
    git(destination, destination.parent, "fsck", "--full", "--strict")
    return [relative(name) for name in git(destination, destination.parent, "ls-tree", "-rz",
                                          "--name-only", commit).split("\0") if name]


def os_release(root):
    path = Path(root) / "usr/lib/os-release"
    data = {}
    if path.is_file():
        for line in path.read_text().splitlines():
            key, sep, value = line.partition("=")
            if sep and key in ("ID", "VERSION_ID"):
                data[key] = value.strip('"')
    return data


def rpm_inventory(root):
    # Query only: RPM scriptlets and dependency solvers never run in this helper.
    rows = run(["rpm", "--root", str(Path(root).resolve()), "-qa",
                "--qf", "%{NAME}\t%{ARCH}\t%{EPOCHNUM}:%{VERSION}-%{RELEASE}\n"])
    result = []
    for line in rows.splitlines():
        name, arch, evr = line.split("\t")
        result.append({"name": name, "arch": arch, "evr": evr})
    return sorted(result, key=lambda row: (row["name"], row["arch"], row["evr"]))


def verified_seed(root, commit):
    seed = Path(root) / "usr/share/mios/source/git-seed"
    if not seed.is_dir() or seed.is_symlink():
        raise Refusal("baked source git-seed is absent or not a directory")
    allowed = re.compile(r"HEAD|shallow|refs/heads/main|objects/pack/pack-[0-9a-f]+\.(?:pack|idx)")
    found = {}
    for directory, dirs, files in os.walk(seed, followlinks=False):
        for name in dirs + files:
            path = Path(directory) / name
            if path.is_symlink():
                raise Refusal("Git seed contains a symlink")
            relative_name = str(path.relative_to(seed))
            if path.is_dir() and relative_name not in ("refs", "refs/heads", "objects", "objects/pack"):
                raise Refusal("Git seed contains non-release directory: " + relative_name)
            if path.is_file():
                relative_name = str(path.relative_to(seed))
                if not allowed.fullmatch(relative_name):
                    raise Refusal("Git seed contains non-release metadata: " + relative_name)
                found[relative_name] = sha(path)
    if (seed / "HEAD").read_text() != "ref: refs/heads/main\n":
        raise Refusal("Git seed HEAD is not main")
    if (seed / "refs/heads/main").read_text().strip() != commit:
        raise Refusal("Git seed main differs from release commit")
    if (seed / "shallow").read_text().splitlines() != [commit]:
        raise Refusal("Git seed shallow boundary differs from release commit")
    receipt = document(seed.parent / "revision.json")
    expected_packs = receipt.get("pack_sha256")
    actual_packs = {Path(name).name: digest for name, digest in found.items()
                    if name.startswith("objects/pack/")}
    if receipt.get("commit") != commit or not actual_packs or expected_packs != actual_packs:
        raise Refusal("Git seed revision/pack receipt mismatch")
    tree = git(seed, root, "rev-parse", commit + "^{tree}").strip()
    if receipt.get("tree") != tree:
        raise Refusal("Git seed tree differs from revision receipt")
    return seed


def fedora_abi(packages):
    versions = {p["evr"].split(":", 1)[-1].split("-", 1)[0]
                for p in packages if p["name"] == "fedora-release-common"}
    if len(versions) != 1:
        raise Refusal("exact Fedora release package identity is unavailable")
    return {"family": "fedora", "release": versions.pop()}


def rpm_payload_owner(path, item, reference):
    if not reference:
        return "mios"
    name, digest, link, mode, algorithm, caps = reference
    if item["mode"] != stat.S_IMODE(int(mode)):
        return "mios-overlay:" + name
    if item["kind"] == "symlink":
        pristine = item["target"] == link
    elif item["kind"] == "file":
        algorithms = {"1": "md5", "2": "sha1", "8": "sha256", "9": "sha384", "10": "sha512"}
        if algorithm not in algorithms or not digest:
            raise Refusal("RPM file digest is unavailable: " + str(path))
        if algorithm == "8":
            pristine = item["sha256"] == digest
        else:
            with open(path, "rb") as stream:
                pristine = hashlib.file_digest(stream, algorithms[algorithm]).hexdigest() == digest
        # Only capability-bearing files need a libcap text conversion.
        actual_caps = ""
        if caps or "security.capability" in item.get("xattrs", {}):
            actual_caps = run(["getcap", str(path)]).strip()
            actual_caps = actual_caps[len(str(path)):].strip() if actual_caps else ""
        pristine = pristine and actual_caps == caps
    else:
        pristine = True
    return ("rpm:" if pristine else "mios-overlay:") + name


def seal(artifact, commit, image_digest):
    artifact = Path(artifact).resolve()
    root = artifact / "rootfs"
    bundle = artifact / "source.bundle"
    if not root.is_dir():
        raise Refusal("artifact requires rootfs/")
    if not bundle.exists():
        seed = verified_seed(root, commit)
        if git(seed, root, "rev-parse", "HEAD").strip() != commit:
            raise Refusal("baked Git seed HEAD differs from release commit")
        git(seed, root, "bundle", "create", str(bundle), "HEAD")
        if (seed / "shallow").exists():
            if (seed / "shallow").read_text().splitlines() != [commit]:
                raise Refusal("baked Git seed has an unexpected shallow boundary")
            shutil.copyfile(seed / "shallow", artifact / "source.shallow")
    if not re.fullmatch(r"sha256:[0-9a-f]{64}", image_digest):
        raise Refusal("image_digest must be the verified OCI manifest digest")
    with tempfile.TemporaryDirectory(prefix="mios-release-git-") as temp:
        tracked = source_repository(bundle, commit, Path(temp) / "git")
    packages = rpm_inventory(root)
    if not packages:
        raise Refusal("full image has no RPM package inventory")
    ownership = {}
    rows = run(["rpm", "--root", str(root), "-qa", "--qf",
                "[%{FILENAMES}\t%{=NAME}\t%{FILEDIGESTS}\t%{FILELINKTOS}\t%{FILEMODES}\t%{=FILEDIGESTALGO}\t%{FILECAPS}\n]"])
    for row in rows.splitlines():
        filename, *reference = row.split("\t")
        if len(reference) != 6:
            raise Refusal("RPM payload metadata is malformed")
        reference[-1] = "" if reference[-1] == "(none)" else reference[-1]
        ownership[filename.lstrip("/")] = reference
    candidates = {name for name in ("bin", "sbin", "lib", "lib64")
                  if (root / name).exists() or (root / name).is_symlink()}
    for prefix in ("usr", "v1"):
        for directory, dirs, files in os.walk(root / prefix, followlinks=False):
            for name in files + [name for name in dirs if (Path(directory) / name).is_symlink()]:
                candidates.add(str((Path(directory) / name).relative_to(root)))
    candidates.update(name for name in tracked if not preserved(name))
    files = {}
    omitted = []
    for name in sorted(candidates):
        relative(name)
        reference = ownership.get(name)
        if preserved(name) or (reference and protected_package(reference[0])):
            omitted.append(name)
            continue
        item = describe(leaf(root, name))
        if item is None:
            raise Refusal("source-tracked payload missing from built image: " + name)
        if item["kind"] == "directory":
            continue
        files[name] = {"expected": item, "owner": rpm_payload_owner(leaf(root, name), item, reference)}
    manifest = {"schema": SCHEMA, "release_commit": commit, "image_digest": image_digest,
                "source_bundle_sha256": sha(bundle),
                "source_shallow_sha256": sha(artifact / "source.shallow") if (artifact / "source.shallow").exists() else None,
                "os_release": os_release(root), "abi": fedora_abi(packages),
                "files": files, "packages": packages, "preserved_image_paths": omitted,
                "scope": "full-image-owned-files-and-rpm",
                "activation": "separate coordinated service/trust/containers refresh; no automatic restart"}
    if not manifest["os_release"].get("VERSION_ID"):
        raise Refusal("image Fedora release identity is missing")
    atomic_json(artifact / "release.json", manifest)
    return manifest


def validate_artifact(artifact):
    artifact = Path(artifact).resolve()
    manifest = document(artifact / "release.json")
    if manifest.get("schema") != SCHEMA or manifest.get("scope") != "full-image-owned-files-and-rpm":
        raise Refusal("unsupported or incomplete release manifest")
    if not re.fullmatch(r"sha256:[0-9a-f]{64}", manifest.get("image_digest", "")):
        raise Refusal("missing verified OCI digest")
    if sha(artifact / "source.bundle") != manifest["source_bundle_sha256"]:
        raise Refusal("source bundle digest changed")
    shallow = artifact / "source.shallow"
    actual_shallow = sha(shallow) if shallow.exists() else None
    if actual_shallow != manifest.get("source_shallow_sha256"):
        raise Refusal("source shallow boundary digest changed")
    if not manifest.get("packages"):
        raise Refusal("full image package inventory is missing")
    if not isinstance(manifest.get("files"), dict) or not manifest["files"]:
        raise Refusal("release has no owned payload")
    for name, entry in manifest["files"].items():
        relative(name)
        if preserved(name) or entry.get("owner", "").startswith("rpm:") and protected_package(entry["owner"][4:]):
            raise Refusal("manifest attempts a preserved hardware/state path: " + name)
        if describe(leaf(artifact / "rootfs", name)) != entry["expected"]:
            raise Refusal("artifact payload changed: " + name)
    with tempfile.TemporaryDirectory(prefix="mios-verify-git-") as temp:
        source_repository(artifact / "source.bundle", manifest["release_commit"], Path(temp) / "git")
    return manifest


def inventory(root, manifest):
    root = Path(root).resolve()
    files, errors = {}, {}
    for name in manifest["files"]:
        try:
            files[name] = describe(leaf(root, name))
        except (Refusal, OSError) as error:
            errors[name] = str(error)
    try:
        repository = git_state(root)
    except Refusal as error:
        repository = {"error": str(error)}
    packages = rpm_inventory(root)
    identity = root / "etc/machine-id"
    host_id = sha(identity) if identity.is_file() else None
    return {"schema": SCHEMA, "root": str(root), "host_id": host_id,
            "os_release": os_release(root), "abi": fedora_abi(packages),
            "bootc": (root / "run/ostree-booted").exists(),
            "packages": packages, "files": files, "errors": errors,
            "git": repository}


def package_plan(manifest, live):
    available = {(p["name"], p["arch"], p["evr"]) for p in live["packages"]}
    result = []
    for package in manifest["packages"]:
        if protected_package(package["name"]):
            continue
        if (package["name"], package["arch"], package["evr"]) not in available:
            current = [p["evr"] for p in live["packages"]
                       if p["name"] == package["name"] and p["arch"] == package["arch"]]
            result.append(dict(package, current=sorted(current),
                               action="replace" if current else "install",
                               requires_reviewed_rpm_transaction=True))
    return result


def plan(manifest, live, baseline=None, reviews=None):
    baseline, reviews = baseline or {}, reviews or {}
    actions, blockers = [], []
    if manifest.get("scope") != "full-image-owned-files-and-rpm" or not manifest.get("packages"):
        blockers.append("complete verified image artifact is absent")
    if live.get("bootc"):
        blockers.append("host is bootc-managed")
    if manifest.get("abi") != live.get("abi") or not manifest.get("abi"):
        blockers.append("Fedora userspace identity differs; reviewed package/ABI migration required")
    packages = package_plan(manifest, live)
    if packages:
        blockers.append("RPM transaction required before owned-file apply")
    for name, entry in manifest["files"].items():
        before = live["files"].get(name)
        desired = entry["expected"]
        if name in live.get("errors", {}):
            blockers.append(name + ": " + live["errors"][name])
            continue
        if before == desired:
            actions.append({"path": name, "action": "keep", "before": before, "after": desired})
            continue
        if entry["owner"].startswith("rpm:"):
            blockers.append(name + ": RPM-owned bytes differ; package repair required")
            continue
        if before is not None and before["kind"] == "directory":
            blockers.append(name + ": refuses directory replacement")
            continue
        known = baseline.get("files", {}).get(name)
        reviewed = reviews.get("files", {}).get(name)
        if before is not None and before != known and before != reviewed:
            blockers.append(name + ": live change has no matching baseline or reviewed fingerprint")
            continue
        actions.append({"path": name, "action": "install" if before is None else "replace",
                        "before": before, "after": desired})
    current_git = live.get("git")
    if current_git and current_git.get("staged"):
        blockers.append("root Git index has staged operator changes")
    if current_git and current_git.get("branch") != "refs/heads/main":
        blockers.append("root Git HEAD is not the owned main branch")
    if current_git is not None and ("error" in current_git or
            current_git != baseline.get("git") and current_git != reviews.get("git")):
        blockers.append("root Git metadata has no matching baseline or reviewed fingerprint")
    result = {"schema": SCHEMA, "manifest_sha256": hashlib.sha256(canonical(manifest)).hexdigest(),
              "inventory_sha256": hashlib.sha256(canonical(live)).hexdigest(),
              "release_commit": manifest["release_commit"], "image_digest": manifest["image_digest"],
              "root": live["root"], "actions": actions, "package_plan": packages,
              "blockers": blockers, "ready": not blockers, "before_git": current_git,
              "preserve_prefixes": list(PRESERVE), "deletions": [], "restarts": [],
              "baseline": baseline, "reviews": reviews}
    return result


def copy_leaf(source, destination, expected, before=_UNSET):
    destination = Path(destination)
    make_directories(destination.parent, 0o755)
    temporary = destination.parent / (".mios-stage-" + uuid.uuid4().hex)
    try:
        if expected["kind"] == "symlink":
            os.symlink(expected["target"], temporary)
        elif expected["kind"] == "file":
            shutil.copyfile(source, temporary, follow_symlinks=False)
            os.chmod(temporary, expected["mode"])
            for name, value in expected.get("xattrs", {}).items():
                os.setxattr(temporary, name, base64.b64decode(value), follow_symlinks=False)
        else:
            raise Refusal("unsupported payload leaf")
        os.chown(temporary, expected["uid"], expected["gid"], follow_symlinks=False)
        if expected["kind"] == "file":
            os.chmod(temporary, expected["mode"])
            for name, value in expected.get("xattrs", {}).items():
                os.setxattr(temporary, name, base64.b64decode(value), follow_symlinks=False)
        if describe(temporary) != expected:
            raise Refusal("staged copy does not match artifact: " + str(destination))
        if before is not _UNSET and describe(destination) != before:
            raise Refusal("destination changed while staging: " + str(destination))
        if expected["kind"] == "file":
            with open(temporary, "rb") as stream:
                os.fsync(stream.fileno())
        os.replace(temporary, destination)
        sync_directory(destination.parent)
    finally:
        if temporary.exists() or temporary.is_symlink():
            temporary.unlink()


def assert_private_transaction(transaction):
    if transaction.exists():
        raise Refusal("transaction directory already exists")
    make_directories(transaction, 0o700)
    if transaction.is_symlink() or transaction.stat().st_uid != os.geteuid():
        raise Refusal("transaction directory is not private")


@contextmanager
def update_lock(root):
    directory = leaf(Path(root).resolve(), "run/lock")
    directory.mkdir(mode=0o755, parents=True, exist_ok=True)
    path = directory / "mios-mutable-deploy.lock"
    descriptor = os.open(path, os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
    try:
        metadata = os.fstat(descriptor)
        if metadata.st_uid != os.geteuid() or metadata.st_mode & 0o022:
            raise Refusal("unsafe deployment lock ownership or permissions")
        try:
            fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as error:
            raise Refusal("another mutable deployment/rollback is running") from error
        yield
    finally:
        os.close(descriptor)


def rollback(transaction, root):
    with update_lock(root):
        return rollback_locked(transaction, root)


def rollback_locked(transaction, root):
    transaction, root = Path(transaction).resolve(), Path(root).resolve()
    journal = document(transaction / "journal.json")
    if journal["root"] != str(root):
        raise Refusal("rollback root differs from journal")
    blockers = []
    # Verify every applied file before changing any of them.
    for item in journal["applied"]:
        current = describe(leaf(root, item["path"]))
        if current != item["after"] and current != item["before"]:
            blockers.append(item["path"])
    current_git = git_state(root)
    if journal.get("git_intent"):
        before_git, after_git = journal["before_git"], journal["after_git"]
        backup = Path(journal["git_backup"])
        if current_git not in (before_git, after_git, None):
            blockers.append(".git")
        if current_git != before_git and before_git is not None:
            if not backup.is_dir() or git_state(root, backup) != before_git:
                blockers.append(".git backup")
    elif current_git != journal["before_git"]:
        blockers.append(".git")
    if blockers:
        raise Refusal("rollback preserves post-deploy edits: " + ", ".join(blockers))
    if journal.get("git_intent") and current_git != journal["before_git"]:
        if current_git is not None:
            moved = root / (".git.mios-rolled-back-" + journal["id"])
            os.rename(root / ".git", moved)
            sync_directory(root)
        if journal["before_git"] is not None:
            os.rename(Path(journal["git_backup"]), root / ".git")
            sync_directory(root)
        journal["git_installed"] = False
        atomic_json(transaction / "journal.json", journal)
    for item in reversed(journal["applied"]):
        path = leaf(root, item["path"])
        if describe(path) == item["before"]:
            continue
        if item["before"] is None:
            path.unlink()  # Only the exact new leaf recorded above, never a directory tree.
            sync_directory(path.parent)
        else:
            copy_leaf(transaction / "backup" / item["backup"], path, item["before"], before=item["after"])
    journal["state"] = "rolled-back"
    atomic_json(transaction / "journal.json", journal)
    return journal


def apply(artifact, root, saved_plan, transaction):
    with update_lock(root):
        return apply_locked(artifact, root, saved_plan, transaction)


def apply_locked(artifact, root, saved_plan, transaction):
    artifact, root, transaction = Path(artifact).resolve(), Path(root).resolve(), Path(transaction).resolve()
    manifest = validate_artifact(artifact)
    live = inventory(root, manifest)
    fresh = plan(manifest, live, saved_plan.get("baseline"), saved_plan.get("reviews"))
    if not fresh["ready"] or canonical(fresh) != canonical(saved_plan):
        raise Refusal("plan is blocked or stale; inventory and review again")
    if root == artifact or artifact.is_relative_to(root) and root != Path("/"):
        raise Refusal("artifact must be outside fixture root")
    payload_bytes = sum(item["after"].get("size", 0) + (item["before"] or {}).get("size", 0)
                        for item in fresh["actions"] if item["action"] != "keep")
    metadata_bytes = 3 * (artifact / "source.bundle").stat().st_size
    ancestor = transaction.parent
    while not ancestor.exists():
        ancestor = ancestor.parent
    required_bytes = payload_bytes + metadata_bytes + 16 * 1024 * 1024
    if min(shutil.disk_usage(root).free, shutil.disk_usage(ancestor).free) < required_bytes:
        raise Refusal("insufficient space for staged payload and rollback backups")
    assert_private_transaction(transaction)
    (transaction / "backup").mkdir(mode=0o700)
    source_git = transaction / "source.git"
    source_repository(artifact / "source.bundle", manifest["release_commit"], source_git)
    git(source_git, root, "config", "core.bare", "false")
    git(source_git, root, "config", "core.worktree", str(root))
    git(source_git, root, "config", "core.hooksPath", "/dev/null")
    git(source_git, root, "config", "core.fsmonitor", "false")
    journal = {"schema": SCHEMA, "id": uuid.uuid4().hex, "root": str(root),
               "release_commit": manifest["release_commit"], "before_git": live["git"],
               "applied": [], "state": "prepared", "git_installed": False}
    atomic_json(transaction / "plan.json", saved_plan)
    atomic_json(transaction / "journal.json", journal)
    try:
        for item in fresh["actions"]:
            if item["action"] == "keep":
                continue
            path = leaf(root, item["path"])
            if describe(path) != item["before"]:
                raise Refusal("live file changed during apply: " + item["path"])
            record = dict(item, backup=str(len(journal["applied"])))
            if item["before"] is not None:
                copy_leaf(path, transaction / "backup" / record["backup"], item["before"])
            # Intent is persisted before replacing the leaf; recovery accepts either
            # before or after fingerprint if the process stopped between these writes.
            journal["applied"].append(record)
            atomic_json(transaction / "journal.json", journal)
            copy_leaf(leaf(artifact / "rootfs", item["path"]), path, item["after"], before=item["before"])
        if git_state(root) != live["git"]:
            raise Refusal("root Git metadata changed during apply")
        staged_git = root / (".git.mios-stage-" + journal["id"])
        if live["git"] is None:
            shutil.copytree(source_git, staged_git)
        else:
            # Keep operator history/branches/remotes/config/hooks usable. Only
            # the owned main ref and committed index move to the release.
            shutil.copytree(root / ".git", staged_git)
            add_bundle_boundary(artifact / "source.bundle", manifest["release_commit"], staged_git)
            git(staged_git, root, "fetch", "--no-tags", "--no-write-fetch-head",
                str(artifact / "source.bundle"), "HEAD")
            git(staged_git, root, "update-ref", "refs/mios/deploy-backup/" + journal["id"],
                live["git"]["head"])
            git(staged_git, root, "update-ref", "refs/heads/main",
                manifest["release_commit"], live["git"]["head"])
            git(staged_git, root, "read-tree", manifest["release_commit"])
            git(staged_git, root, "fsck", "--full", "--strict")
        os.chmod(staged_git, 0o700)
        sync_tree(staged_git)
        backup_git = root / (".git.mios-backup-" + journal["id"])
        journal["git_backup"] = str(backup_git)
        journal["git_staged"] = str(staged_git)
        journal["state"] = "git-swap-prepared"
        journal["git_intent"] = True
        journal["after_git"] = git_state(root, staged_git)
        atomic_json(transaction / "journal.json", journal)
        if live["git"] is not None:
            os.rename(root / ".git", backup_git)
            sync_directory(root)
        os.rename(staged_git, root / ".git")
        sync_directory(root)
        journal["git_installed"] = True
        journal["after_git"] = git_state(root)
        atomic_json(transaction / "journal.json", journal)
        verified = inventory(root, manifest)
        differences = [name for name, entry in manifest["files"].items()
                       if verified["files"].get(name) != entry["expected"]]
        if differences or verified["errors"] or package_plan(manifest, verified):
            raise Refusal("post-apply artifact parity failed")
        receipt = {"schema": SCHEMA, "release_commit": manifest["release_commit"],
                   "image_digest": manifest["image_digest"], "files": verified["files"],
                   "git": verified["git"], "package_parity": True,
                   "activation_complete": False, "transaction": str(transaction)}
        atomic_json(transaction / "receipt.json", receipt)
        journal["state"] = "installed-awaiting-coordinated-activation"
        atomic_json(transaction / "journal.json", journal)
        return receipt
    except BaseException:
        # Durable intent makes both sides of the Git rename gap recoverable.
        rollback_locked(transaction, root)
        raise


def main():
    parser = argparse.ArgumentParser(description=__doc__ or "Safe mutable MiOS release deployment")
    commands = parser.add_subparsers(dest="verb", required=True)
    p = commands.add_parser("seal")
    p.add_argument("--artifact", required=True)
    p.add_argument("--commit", required=True)
    p.add_argument("--image-digest", required=True)
    p = commands.add_parser("inventory")
    p.add_argument("--manifest", required=True)
    p.add_argument("--root", default="/")
    p.add_argument("--output", required=True)
    p = commands.add_parser("plan")
    p.add_argument("--artifact", required=True)
    p.add_argument("--inventory", required=True)
    p.add_argument("--baseline")
    p.add_argument("--reviews")
    p.add_argument("--output", required=True)
    p = commands.add_parser("apply")
    p.add_argument("--artifact", required=True)
    p.add_argument("--root", default="/")
    p.add_argument("--plan", required=True)
    p.add_argument("--transaction", required=True)
    p = commands.add_parser("rollback")
    p.add_argument("--root", default="/")
    p.add_argument("--transaction", required=True)
    args = parser.parse_args()
    if args.verb == "seal":
        result = seal(args.artifact, args.commit, args.image_digest)
        print(json.dumps({"sealed_files": len(result["files"]), "release_commit": result["release_commit"]}))
    elif args.verb == "inventory":
        result = inventory(args.root, document(args.manifest))
        if args.output == "-":
            print(json.dumps(result, sort_keys=True))
        else:
            atomic_json(args.output, result)
    elif args.verb == "plan":
        result = plan(validate_artifact(args.artifact), document(args.inventory),
                      document(args.baseline) if args.baseline else None,
                      document(args.reviews) if args.reviews else None)
        atomic_json(args.output, result)
        print(json.dumps({"ready": result["ready"], "blockers": result["blockers"],
                          "package_changes": len(result["package_plan"]), "actions": len(result["actions"])}))
        return 0 if result["ready"] else 3
    elif args.verb == "apply":
        result = apply(args.artifact, args.root, document(args.plan), args.transaction)
        print(json.dumps({"release_commit": result["release_commit"], "activation_complete": False,
                          "transaction": result["transaction"]}))
    else:
        print(json.dumps({"state": rollback(args.transaction, args.root)["state"]}))
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (Refusal, OSError, ValueError, KeyError) as error:
        print("mios-mutable-deploy: " + str(error), file=sys.stderr)
        sys.exit(2)
