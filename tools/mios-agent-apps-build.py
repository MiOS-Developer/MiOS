#!/usr/bin/env python3
# AI-hint: Opt-in private graphical agent app image, canonical agent_cli.desktop_apps.
# AI-doc: usr/share/doc/mios/guides/agent-apps.md
"""Build a private, opt-in Debian graphical agent image from admitted DEBs."""
import argparse
import hashlib
import json
import os
import platform
import re
import runpy
import subprocess
import tempfile
import tarfile
import posixpath
import tomllib
from pathlib import Path

PLAN = runpy.run_path(str(Path(__file__).with_name("mios-agent-apps-plan.py")))["plan"]


def digest(path, algorithm="sha256"):
    with path.open("rb") as f:
        return hashlib.file_digest(f, algorithm).hexdigest()


def run(*args, **kwargs):
    kwargs.setdefault("check", True)
    return subprocess.run(args, **kwargs)


def fetch(apps, artifacts):
    """Download the pinned vendor files that are not there yet. Nothing unverified gets the final name."""
    artifacts.mkdir(parents=True, exist_ok=True)
    for app in apps:
        asset = app["asset"]
        algorithm = "sha512" if "sha512" in asset else "sha256"
        dest = artifacts / asset["filename"]
        if dest.is_file() and digest(dest, algorithm) == asset[algorithm]:
            continue
        part = dest.with_name(dest.name + ".part")
        run("curl", "--fail", "--silent", "--show-error", "--location", "--proto", "=https", "--proto-redir", "=https",
            "--retry", "3", "--output", str(part), asset["url"])
        if digest(part, algorithm) != asset[algorithm]:
            part.unlink()
            raise ValueError(f"{app['id']}: the downloaded file does not match its pinned checksum")
        part.replace(dest)


def validate_tar(path, root):
    """Reject escaping paths, device/fifo and archive link traversal."""
    entries = {}
    with tarfile.open(path, "r:gz") as archive:
        for member in archive:
            name = member.name.rstrip("/")
            parts = name.split("/")
            if (not name or name.startswith("/") or parts[0] != root
                    or any(x in {"", ".", ".."} for x in parts) or name in entries
                    or not (member.isfile() or member.isdir() or member.issym() or member.islnk())):
                raise ValueError("unsafe vendor archive member")
            target = None
            if member.issym() or member.islnk():
                target = posixpath.normpath(posixpath.join(posixpath.dirname(name), member.linkname)
                                            if member.issym() else member.linkname)
                if target != root and not target.startswith(root + "/"):
                    raise ValueError("vendor archive link escapes root")
            entries[name] = (member.isdir(), target)
    for name, (_, target) in entries.items():
        parts = name.split("/")
        for i in range(1, len(parts)):
            prefix = "/".join(parts[:i])
            if prefix in entries and not entries[prefix][0]:
                raise ValueError("vendor archive member crosses non-directory parent")
        if target is not None:
            seen = {name}
            while target is not None:
                if target not in entries or target in seen:
                    raise ValueError("vendor archive link target missing or cyclic")
                seen.add(target)
                target = entries[target][1]
    if not entries or root not in entries or not entries[root][0]:
        raise ValueError("vendor archive root missing")


def workspace_root(config):
    """Where the operator's apps get the MiOS IDE's checkouts; the mounted image is read-only, so the folder is made here."""
    root = config["workspace"]["root"]
    if not re.fullmatch(r"(/[a-z0-9][a-z0-9._-]*)+", root):
        raise ValueError("invalid [workspace].root")
    return root


def policy_packages(config, result):
    desktop = config["agent_cli"]["desktop_apps"]
    cfg = desktop.get("compatibility_packages", {})
    ide = desktop.get("ide", {})
    client = ide.get("client_packages", []) if ide.get("enabled") else []
    packages = list(dict.fromkeys([*(dep for a in result["apps"] for dep in cfg.get(a["id"], [])), *client]))
    if any(not re.fullmatch(r"[a-z0-9][a-z0-9+.-]*", dep) for dep in packages):
        raise ValueError("invalid compatibility dependency")
    return packages


def recipe_hash(config, result, legacy=False):
    material = result if legacy else {"plan":result, "builder_adapter":2,
                                      "compatibility_packages":policy_packages(config,result),
                                      "workspace_root":workspace_root(config)}
    return hashlib.sha256(json.dumps(material,sort_keys=True,separators=(",",":")).encode()).hexdigest()


def build(config, selection, artifacts, apply, storage_config=None, parent_image=None, parent_selection=None, download=False):
    if os.geteuid() == 0:
        raise ValueError("agent-apps builds must be rootless")
    result = PLAN(config, selection, platform.machine())
    if not result["selected"]:
        return {"built": False, "reason": "no app extra selected"}
    if result["blocked"]:
        raise ValueError("; ".join(result["blocked"]))
    recipe_id = recipe_hash(config, result)
    tag = f"{result['image']}:{result['architecture']}-{recipe_id[:16]}"
    if not apply:
        return {"built": False, "candidate": tag, "plan": result}
    if bool(parent_image) != bool(parent_selection):
        raise ValueError("parent image and exact parent selection must be supplied together")
    # No inherited remote Podman connection or token is passed to the builder.
    env = {key: value for key, value in os.environ.items()
           if key in {"HOME", "PATH", "USER", "LOGNAME", "XDG_RUNTIME_DIR", "LANG", "LC_ALL"}}
    if storage_config:
        validate_storage=runpy.run_path(str(Path(__file__).resolve().parent/"mios-agent-apps-storage-plan.py"))["prepare_storage_config"]
        storage_config=validate_storage(storage_config)
        env["CONTAINERS_STORAGE_CONF"] = str(storage_config)
    def pod(*args, **kwargs):
        return run("podman", "--remote=false", *args, env=env, **kwargs)
    rootless = pod("info", "--format", "{{.Host.Security.Rootless}}", capture_output=True, text=True)
    if rootless.stdout.strip() != "true":
        raise ValueError("selected Podman engine is not rootless")
    if pod("image", "exists", tag, check=False).returncode == 0:
        have = pod("image", "inspect", tag, "--format",
                   '{{.Id}} {{index .Labels "io.mios.agent-apps.recipe"}}', capture_output=True, text=True)
        image_id, _, label = have.stdout.strip().partition(" ")
        if label != recipe_id:
            raise ValueError(f"candidate tag already exists with another recipe: {tag}; no overwrite")
        return {"built": False, "candidate": tag, "image_id": image_id, "recipe": recipe_id,
                "reason": "this exact image is already built"}
    base = result["base"]
    new_apps = result["apps"]
    parent_members = []
    if parent_image:
        if not re.fullmatch(r"sha256:[0-9a-f]{64}", parent_image):
            raise ValueError("immutable parent image ID required")
        prior = PLAN(config, parent_selection, platform.machine())
        if prior["blocked"] or not prior["selected"]:
            raise ValueError("parent plan is not admitted")
        prior_recipes = {recipe_hash(config, prior), recipe_hash(config, prior, legacy=True)}
        prior_label = pod("image", "inspect", parent_image, "--format",
                          '{{index .Labels "io.mios.agent-apps.recipe"}}', capture_output=True, text=True)
        if prior_label.stdout.strip() not in prior_recipes:
            raise ValueError("parent image recipe label mismatch")
        wanted = {a["id"]: a for a in result["apps"]}
        if any(wanted.get(a["id"]) != a for a in prior["apps"]):
            raise ValueError("parent is not an exact package subset of requested candidate")
        parent_members = [a["id"] for a in prior["apps"]]
        for app in prior["apps"]:
            if app["format"] != "deb":
                raise ValueError("incremental parent AppImage validation not implemented")
            raw = pod("run", "--rm", "--pull=never", "--network=none", "--read-only",
                      "--cap-drop=all", "--security-opt=no-new-privileges", parent_image,
                      "dpkg-query", "-W", "-f=${Version}:${Architecture}", app["package"],
                      capture_output=True, text=True)
            if raw.stdout.strip() != app["version"] + ":" + app["architecture"]:
                raise ValueError(f"parent installed {app['id']} version/arch mismatch")
        new_apps = [a for a in result["apps"] if a["id"] not in parent_members]
        if not new_apps:
            raise ValueError("requested expansion has no new apps")
        base = parent_image
    if download:
        fetch(new_apps, artifacts)
    artifacts = artifacts.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="mios-agent-apps-", dir=artifacts.parent) as temp:
        context = Path(temp)
        packages = context / "packages"
        packages.mkdir(mode=0o700)
        for app in new_apps:
            asset = app["asset"]
            name = asset["filename"]
            local = artifacts / name
            algorithm = "sha512" if "sha512" in asset else "sha256"
            expected = asset[algorithm]
            # No fetch or trust-on-first-use here: artifacts must already be staged and verified.
            # Copy into private context only after exact byte admission.
            if local.is_symlink() or not local.is_file() or (asset.get("size") and local.stat().st_size != asset["size"]) or digest(local, algorithm) != expected:
                raise ValueError(f"{app['id']}: local package missing or checksum mismatch")
            dest = packages / name
            if dest.exists():
                raise ValueError("duplicate package filename")
            # Same-filesystem hard link avoids a second ~1 GB package copy; the
            # build rechecks bytes inside a read-only bind before installing.
            os.link(local, dest, follow_symlinks=False)
            if digest(dest, algorithm) != expected:
                raise ValueError(f"{app['id']}: package changed during staging")
            if app["format"] == "tar":
                validate_tar(dest, app["archive_root"])
        lines = [f"FROM {base}"]
        if parent_image:
            lines.append("USER 0:0")
        install_checks = []
        package_paths = policy_packages(config, result)
        appimage_extracts = []
        for app in new_apps:
            name = app["asset"]["filename"]
            if app["format"] == "tar":
                if app["id"] != "antigravity-ide" or app["archive_root"] != "Antigravity IDE":
                    raise ValueError("unsupported vendor tar adapter")
                path = f"/tmp/mios-agent-apps/{name}"
                install_checks.append(f"echo '{app['asset']['sha256']}  {path}' | sha256sum -c -")
                for dep in app["debian_dependencies"]:
                    if not re.fullmatch(r"[a-z0-9][a-z0-9+.-]*", dep):
                        raise ValueError("invalid Debian dependency")
                    if dep not in package_paths:
                        package_paths.append(dep)
                appimage_extracts.append("mkdir -p /opt/mios-agent-apps/antigravity-ide"
                    f" && tar --extract --gzip --file {path} --directory /opt/mios-agent-apps/antigravity-ide --no-same-owner --no-same-permissions"
                    " && test -d '/opt/mios-agent-apps/antigravity-ide/Antigravity IDE'"
                    " && chmod -R go-w /opt/mios-agent-apps/antigravity-ide")
                continue
            if app["format"] == "appimage":
                if app["id"] != "hermes" or app["entrypoint"] != "/opt/mios-agent-apps/hermes/squashfs-root/AppRun":
                    raise ValueError("unsupported AppImage extraction adapter")
                path = f"/tmp/mios-agent-apps/{name}"
                install_checks.append(f"echo '{app['asset']['sha512']}  {path}' | sha512sum -c -")
                for dep in app["debian_dependencies"]:
                    if not re.fullmatch(r"[a-z0-9][a-z0-9+.-]*", dep):
                        raise ValueError("invalid Debian dependency")
                    if dep not in package_paths:
                        package_paths.append(dep)
                # The standard AppImage extract-only entry never launches its app
                # or mounts FUSE; use an isolated build directory, root-owned results.
                appimage_extracts.append(
                    "mkdir -p /opt/mios-agent-apps/hermes"
                    f" && install -m 0555 {path} /tmp/hermes.AppImage"
                    " && cd /opt/mios-agent-apps/hermes"
                    " && /tmp/hermes.AppImage --appimage-extract"
                    " && rm /tmp/hermes.AppImage"
                    " && test -x /opt/mios-agent-apps/hermes/squashfs-root/AppRun"
                    " && chmod -R go-w /opt/mios-agent-apps/hermes")
                continue
            package, version, arch = app["package"], app["version"], app["architecture"]
            if not re.fullmatch(r"[a-z0-9][a-z0-9+.-]*", package) or not re.fullmatch(r"[A-Za-z0-9.+:~_-]+", version):
                raise ValueError("invalid package identity")
            path = f"/tmp/mios-agent-apps/{name}"
            package_paths.append(path)
            install_checks.append(f"echo '{app['asset']['sha256']}  {path}' | sha256sum -c -"
                         f" && test \"$(dpkg-deb -f {path} Package)\" = '{package}'"
                         f" && test \"$(dpkg-deb -f {path} Version)\" = '{version}'"
                         f" && test \"$(dpkg-deb -f {path} Architecture)\" = '{arch}'")
        lines += [
            "RUN --mount=type=bind,source=packages,target=/tmp/mios-agent-apps,ro "
            + " && ".join(install_checks)
            + " && printf '#!/bin/sh\\nexit 101\\n' > /usr/sbin/policy-rc.d && chmod 0755 /usr/sbin/policy-rc.d"
            + " && apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends "
            + " ".join(package_paths)
            + (" && " + " && ".join(appimage_extracts) if appimage_extracts else "")
            + " && rm -rf /var/lib/apt/lists/*",
            "RUN getent group app >/dev/null || groupadd --gid 1000 app",
            "RUN getent passwd app >/dev/null || useradd --uid 1000 --gid 1000 --create-home --shell /usr/sbin/nologin app",
            "RUN test \"$(id -u app):$(id -g app)\" = 1000:1000",
            f"RUN mkdir -p {workspace_root(config)}",
            "USER 1000:1000",
            "ENV HOME=/home/app",
            'CMD ["/usr/bin/false"]',
        ]
        (context / "Containerfile").write_text("\n".join(lines) + "\n")
        # Fetch only exact admitted platform digest, never latest. Avoid even
        # an unnecessary remote lookup if the verified base is already local.
        if not parent_image and pod("image", "exists", result["base"], check=False).returncode != 0:
            pod("pull", result["base"])
        pod("build", "--pull=never", "--memory=1g", "--cpu-quota=100000",
            "--label", "io.mios.agent-apps.distribution=local-private-only",
            "--label", f"io.mios.agent-apps.recipe={recipe_id}",
            "--label", "io.mios.agent-apps.members=" + ",".join(a["id"] for a in result["apps"]), "-t", tag,
            "-f", str(context / "Containerfile"), str(context))
        proof = pod("image", "inspect", tag, "--format", "{{.Id}}", capture_output=True, text=True)
    return {"built": True, "candidate": tag, "image_id": proof.stdout.strip(),
            "recipe": recipe_id, "activation": "not installed; just install-agent-apps"}


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--config", type=Path, required=True)
    p.add_argument("--select", default="all")
    p.add_argument("--artifacts", type=Path, default=Path("."))
    p.add_argument("--parent-image")
    p.add_argument("--parent-selection")
    p.add_argument("--storage-config", type=Path, help="caller-owned isolated graph/run storage configuration")
    p.add_argument("--fetch", action="store_true", help="download the pinned vendor files that are missing")
    p.add_argument("--apply", action="store_true", help="build exact admitted packages from local files")
    args = p.parse_args()
    try:
        with args.config.open("rb") as f:
            result = build(tomllib.load(f), args.select, args.artifacts, args.apply, args.storage_config, args.parent_image, args.parent_selection, args.fetch)
    except (ValueError, KeyError, OSError, subprocess.CalledProcessError) as exc:
        p.exit(3, f"agent-apps: {exc}\n")
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
