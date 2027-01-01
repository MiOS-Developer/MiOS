#!/usr/bin/env python3
# AI-hint: Opt-in private graphical agent app image, canonical agent_cli.desktop_apps.
# AI-doc: usr/share/doc/mios/guides/agent-apps.md
"""Explicit, local-only optional graphical agent image admission (no eager start)."""
import argparse
import json
import platform
import re
import sys
import tomllib
from pathlib import Path

ARCH = {"x86_64": "amd64", "aarch64": "arm64", "amd64": "amd64", "arm64": "arm64"}
SHA = re.compile(r"[0-9a-f]{64}\Z")
SHA512 = re.compile(r"[0-9a-f]{128}\Z")
ID = re.compile(r"[a-z][a-z0-9-]*\Z")


def plan(cfg, selection, arch):
    catalog = cfg["agent_cli"]["desktop_apps"]
    apps = catalog["apps"]
    aliases = {}
    for app, spec in apps.items():
        if not ID.fullmatch(app):
            raise ValueError(f"invalid canonical app id: {app}")
        for name in [app, *spec.get("aliases", [])]:
            if not ID.fullmatch(name) or name in aliases:
                raise ValueError(f"invalid or duplicate app alias: {name}")
            aliases[name] = app
    if not selection or selection == "none":
        return {"selected": False, "apps": [], "blocked": [], "auto_start": False}
    if arch not in ARCH:
        raise ValueError(f"unsupported architecture: {arch}")
    arch = ARCH[arch]
    if selection == "all":
        requested = catalog["default_apps"]
    elif selection == "admitted":  # every app but the quarantined ones, for this machine's architecture
        requested = [a for a in catalog["default_apps"]
                     if not apps[a]["status"].startswith("quarantined-") and arch in apps[a]["architectures"]]
    else:
        requested = selection.split(",")
    if not requested or any(not x or x not in aliases for x in requested):
        rejected = [x for x in requested if x not in aliases]
        details = [f"{x}: {catalog.get('non_native', {}).get(x, 'unknown app')}" for x in rejected]
        raise ValueError("not a native app selection: " + "; ".join(details))
    canonical = list(dict.fromkeys(aliases[x] for x in requested))
    repo = catalog["base_repository"]
    digest = catalog["base_digests"].get(arch, "")
    base = f"{repo}@sha256:{digest}" if SHA.fullmatch(digest) else None
    blocked = [] if base else ["base: verified Debian trixie-slim digest missing"]
    entries = []
    for app in canonical:
        spec = apps[app]
        entry = {"id": app, "label": spec["label"], "format": spec["format"], "vendor": spec["vendor"]}
        if arch not in spec["architectures"]:
            blocked.append(f"{app}: unsupported architecture {arch}")
        else:
            asset = spec.get("assets", {}).get(arch, {})
            if (spec["status"] not in {"vendor-checksum-pinned", "vendor-signed-repository-pinned"} or
                    not (asset.get("version") or spec.get("version")) or not spec.get("license") or
                    not asset.get("url", "").startswith("https://") or
                    (spec["format"] == "deb" and (not spec.get("package") or
                        not SHA.fullmatch(asset.get("sha256", "")) or
                        not re.fullmatch(r"[A-Za-z0-9._-]+\.deb", asset.get("filename", "")))) or
                    (spec["format"] == "appimage" and (not spec.get("entrypoint") or
                        not SHA512.fullmatch(asset.get("sha512", "")) or
                        not isinstance(asset.get("size"), int) or asset["size"] <= 0 or
                        not re.fullmatch(r"[A-Za-z0-9._-]+\.AppImage", asset.get("filename", "")))) or
                    (spec["format"] == "tar" and (not spec.get("archive_root") or
                        not SHA.fullmatch(asset.get("sha256", "")) or
                        not re.fullmatch(r"[A-Za-z0-9._-]+\.tar\.gz", asset.get("filename","")))) or
                    spec["format"] not in {"deb", "appimage", "tar"}):
                blocked.append(f"{app}: {spec['status']}; package admission incomplete")
            elif spec["status"] == "vendor-signed-repository-pinned" and (
                    not re.fullmatch(r"[A-F0-9]{40}", asset.get("signing_fingerprint", "")) or
                    not SHA.fullmatch(asset.get("index_sha256", "")) or
                    asset.get("signature") not in {"InRelease", "detached"} or
                    not isinstance(asset.get("size"), int) or asset["size"] <= 0):
                blocked.append(f"{app}: signed repository receipt incomplete")
            else:
                entry.update(asset=asset, version=asset.get("version") or spec["version"],
                             license=spec["license"], architecture=arch)
                if spec["format"] == "deb":
                    entry["package"] = spec["package"]
                elif spec["format"] == "appimage":
                    entry["entrypoint"] = spec["entrypoint"]
                    entry["debian_dependencies"] = spec.get("debian_dependencies", [])
                else:
                    entry["archive_root"] = spec["archive_root"]
                    entry["debian_dependencies"] = spec.get("debian_dependencies", [])
        entries.append(entry)
    return {"selected": True, "architecture": arch, "base": base,
            "image": catalog["image"], "distribution": "local-private-only",
            "auto_start": False, "apps": entries, "blocked": blocked}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--config", type=Path, default=Path("/usr/share/mios/mios.toml"))
    parser.add_argument("--select", default="none", help="none, all, or comma-separated native app IDs/aliases")
    parser.add_argument("--arch", default=platform.machine())
    parser.add_argument("--require-ready", action="store_true",
                        help="fail if any selected package or base is not admitted")
    args = parser.parse_args()
    try:
        with args.config.open("rb") as f:
            result = plan(tomllib.load(f), args.select, args.arch)
    except (KeyError, TypeError, ValueError, OSError) as exc:
        parser.exit(2, f"agent-apps: {exc}\n")
    print(json.dumps(result, indent=2))
    return 3 if args.require_ready and result["blocked"] else 0


if __name__ == "__main__":
    sys.exit(main())
