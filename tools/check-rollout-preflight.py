#!/usr/bin/env python3
# AI-hint: Read-only rollout receipt/preflight for the existing MiOS provisioning workflow. Maps install type to the build-generated manifest and refuses unsafe activation. Does not deploy, reboot, or change voters.
# AI-related: Justfile, usr/share/mios/mios.toml [preflight.rollout], tools/check-release-readiness.py, tests/test-rollout-preflight.py
"""Emit a dry-run rollout receipt. Never applies an image, overlay or reboot."""

from __future__ import annotations

import argparse
from datetime import datetime, timezone
import json
from pathlib import Path
import platform
import re
import shutil
import socket
import subprocess
import sys
import tomllib
from urllib.parse import urlparse


SHA = re.compile(r"[0-9a-f]{40}")
DIGEST = re.compile(r"sha256:[0-9a-f]{64}")
ARCH = {"amd64": "x86_64", "x86_64": "x86_64", "arm64": "aarch64", "aarch64": "aarch64"}
DEFAULT_KUBECONFIG = "/etc/rancher/k3s/k3s.yaml"


class Refused(Exception):
    pass


def load_ssot(root: Path) -> dict:
    return tomllib.loads((root / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))


def rollout_cfg(ssot: dict) -> dict:
    cfg = ssot["preflight"]["rollout"]
    for key in ("health_max_age_s", "required_voters", "expected_arch"):
        if key not in cfg:
            raise Refused(f"[preflight.rollout].{key} is missing")
    return cfg


def kubeconfig_path(ssot: dict) -> str:
    return str(rollout_cfg(ssot).get("kubeconfig") or DEFAULT_KUBECONFIG)


def manifest_for(install_type: str, ssot: dict) -> dict:
    image = ssot["image"]
    mapping = {
        "bootc-ps5": {
            "image_ref": ssot["ps5"]["image"],
            "version_manifest": "mios-build-versions.tsv",
            "sbom": "usr/share/mios/artifacts/sbom/binaries.tsv",
            "bound_images": "usr/share/mios/artifacts/sbom/bound-images.tsv",
        },
        "mutable-overlay": {
            "image_ref": "",
            "version_manifest": "mios-build-versions.tsv",
            "sbom": "usr/share/mios/artifacts/sbom/binaries.tsv",
            "source": "overlay",
        },
        "wsl-devcontainer": {
            "image_ref": image["dev_local_tag"],
            "core_ref": image["core_local_tag"],
            "version_manifest": "mios-build-versions.tsv",
            "sbom": "usr/share/mios/artifacts/sbom/binaries.tsv",
        },
        "optional-node": {
            "image_ref": image["core_ref"],
            "version_manifest": "mios-build-versions.tsv",
            "sbom": "usr/share/mios/artifacts/sbom/binaries.tsv",
        },
    }
    if install_type not in mapping:
        raise Refused(f"unknown install type {install_type}")
    return mapping[install_type]


def detect_install_type(facts: dict, ssot: dict) -> str:
    hostname = str(facts.get("hostname") or "")
    kernel = str(facts.get("kernel") or "")
    if facts.get("wsl") or "microsoft" in kernel.lower() or "wsl" in kernel.lower():
        return "wsl-devcontainer"
    if hostname == ssot["ps5"]["hostname"] or facts.get("ps5"):
        return "bootc-ps5"
    bootc = facts.get("bootc") or {}
    if bootc.get("booted") and facts.get("ostree"):
        return "bootc-ps5" if facts.get("ps5") else "optional-node"
    if facts.get("overlay_git") or facts.get("mutable"):
        return "mutable-overlay"
    return "optional-node"


def normalize_arch(value: str) -> str:
    return ARCH.get((value or "").strip(), (value or "").strip())


def count_voters(nodes: list[dict]) -> dict:
    voters = {"ready": 0, "count": 0, "names": []}
    for node in nodes:
        labels = (node.get("metadata") or {}).get("labels") or {}
        # etcd/control-plane membership is the quorum fact. A workload label
        # such as mios.dev/voter on X570 does not make that node a voter.
        if labels.get("node-role.kubernetes.io/etcd") != "true":
            continue
        voters["count"] += 1
        ready = any(c.get("type") == "Ready" and c.get("status") == "True"
                    for c in (node.get("status") or {}).get("conditions") or [])
        if ready:
            voters["ready"] += 1
            voters["names"].append(node["metadata"]["name"])
    return voters


def parse_version_manifest(text: str) -> list[dict]:
    lines = [line for line in text.splitlines() if line.strip()]
    if not lines:
        return []
    header = lines[0].split("\t")
    if header[:2] != ["component", "version"]:
        raise Refused("version manifest header is not the build-generated TSV")
    rows = []
    for line in lines[1:]:
        cols = line.split("\t")
        if len(cols) < 2 or not cols[0] or not cols[1]:
            raise Refused("version manifest row is malformed")
        rows.append({"component": cols[0], "version": cols[1],
                     "resolved_to": cols[2] if len(cols) > 2 else ""})
    return rows


def _now(facts: dict) -> datetime:
    raw = facts.get("now")
    if raw:
        stamp = datetime.fromisoformat(raw)
        if stamp.tzinfo is None:
            raise Refused("facts.now must include a time zone")
        return stamp
    return datetime.now(timezone.utc)


def _age_s(stamp: str, now: datetime) -> float:
    checked = datetime.fromisoformat(stamp)
    if checked.tzinfo is None:
        raise Refused("health timestamp must include a time zone")
    return (now - checked).total_seconds()


def sha_or_empty(value: str) -> str:
    text = (value or "").strip()
    return text if SHA.fullmatch(text) else ""


def parse_bootc_status(raw: str) -> dict:
    text = (raw or "").strip()
    if not text.startswith("{"):
        return {}
    try:
        payload = json.loads(text)
    except json.JSONDecodeError:
        return {}
    if not isinstance(payload, dict):
        return {}
    status = payload.get("status")
    return status if isinstance(status, dict) else {}


def slot_image_digest(slot) -> str:
    if not isinstance(slot, dict):
        return ""
    image = slot.get("image")
    if not isinstance(image, dict):
        return ""
    digest = str(image.get("imageDigest") or "")
    return digest if DIGEST.fullmatch(digest) else ""


def bootc_image_digest(bootc: dict) -> str:
    return slot_image_digest(bootc.get("booted"))


def rollback_from_probe(bootc: dict, overlay_head: str, previous: str) -> dict:
    """Record a distinct previous slot/revision, never infer rollback from HEAD."""
    if bootc.get("booted"):
        rollback = bootc.get("rollback")
        return {"available": bool(slot_image_digest(rollback)), "bootc": rollback, "source": "bootc"}
    overlay = sha_or_empty(overlay_head)
    prev = sha_or_empty(previous)
    if overlay and prev and overlay != prev:
        return {"available": True, "bootc": None, "source": "overlay-git",
                "previous_revision": prev, "previous_revision_confirmed": True}
    return {"available": False, "bootc": bootc.get("rollback"), "source": "none"}


def evaluate(facts: dict, manifest: dict, ssot: dict, expect_revision: str) -> dict:
    cfg = rollout_cfg(ssot)
    refusals: list[str] = []
    install_type = facts.get("install_type") or detect_install_type(facts, ssot)
    expected_manifest = manifest_for(install_type, ssot)
    host_arch = normalize_arch(facts.get("architecture") or "")
    want_arch = normalize_arch(cfg["expected_arch"])
    if host_arch and host_arch != want_arch:
        refusals.append(f"wrong host architecture: {host_arch} != {want_arch}")
    man_arch = normalize_arch(manifest.get("architecture") or "")
    if man_arch and host_arch and man_arch != host_arch:
        refusals.append(f"artifact architecture {man_arch} does not match host {host_arch}")
    compatible = manifest.get("compatible_install_types") or []
    if compatible and install_type not in compatible:
        refusals.append(f"stale or incompatible artifact for {install_type}")
    source = manifest.get("source_revision") or ""
    running = facts.get("running_revision") or ""
    # Collect-only overlay/WSL receipts have no signed image manifest. Bind the
    # observed overlay revision so the receipt names the live source.
    if (not source and install_type in {"mutable-overlay", "wsl-devcontainer"}
            and SHA.fullmatch(running)):
        source = running
    if not SHA.fullmatch(expect_revision):
        refusals.append("expected source revision is not a full git SHA")
    elif source != expect_revision:
        refusals.append("stale or incompatible artifact: source revision mismatch")
    unverified = set(cfg.get("unverified_full_revisions") or [])
    if source in unverified or manifest.get("image_revision") in unverified:
        refusals.append("unverified Full candidate is not a signed release")
    digest = manifest.get("image_digest") or ""
    bootc = facts.get("bootc") or {}
    probed_live = bootc_image_digest(bootc)
    supplied_live = facts.get("live_image_digest") or ""
    if supplied_live and (not DIGEST.fullmatch(supplied_live) or (probed_live and supplied_live != probed_live)):
        refusals.append("inconsistent or malformed booted digest receipt")
    live_digest = probed_live or supplied_live
    staged_slot = bootc.get("staged")
    staged_digest = slot_image_digest(staged_slot)
    bootc_target = install_type == "bootc-ps5" or bool(bootc.get("booted"))
    phase = "staged-candidate" if bootc_target and staged_slot is not None else (
        "postboot-live" if live_digest else "unobserved")
    # Signature metadata is a declaration, not a cryptographic verification or
    # authority to deploy. This tool never verifies signing keys or activates.
    signed = manifest.get("signed") is True and bool(manifest.get("signature"))
    needs_image = install_type != "mutable-overlay" or bool(manifest.get("image_ref"))
    if needs_image:
        if not DIGEST.fullmatch(digest):
            refusals.append("missing signed digest")
        if not signed:
            refusals.append("missing signatures")
    if phase == "staged-candidate":
        if not live_digest or not DIGEST.fullmatch(live_digest):
            refusals.append("staged candidate: missing booted digest")
        if not staged_digest:
            refusals.append("staged candidate: missing or malformed staged digest")
        elif digest != staged_digest:
            refusals.append("stale or incompatible artifact: staged digest differs")
    elif digest and live_digest and digest != live_digest:
        refusals.append("stale or incompatible artifact: live digest differs")
    elif bootc_target and not live_digest:
        refusals.append("bootc image receipt: missing booted digest")
    components = manifest.get("components") or {}
    revisions = {row.get("source_revision") for row in components.values() if isinstance(row, dict)}
    revisions.discard(None)
    revisions.discard("")
    if len(revisions) > 1:
        refusals.append("mixed source hashes")
    if source and revisions and revisions != {source}:
        refusals.append("mixed source hashes")
    expected_hashes = manifest.get("component_hashes") or {}
    # Live component hashes must not be treated as staged candidate hashes.
    observed = facts.get("staged_component_hashes" if phase == "staged-candidate" else "component_hashes") or {}
    for name, digest_hex in expected_hashes.items():
        got = observed.get(name)
        if got and got != digest_hex:
            refusals.append(f"mixed source hashes: {name}")
    if running and source and running != source and facts.get("require_running_match"):
        refusals.append("stale or incompatible artifact: running revision differs")
    rollback = facts.get("rollback") or {}
    if install_type == "bootc-ps5":
        if not rollback.get("available"):
            refusals.append("deployment rollback is unavailable")
    elif install_type == "mutable-overlay":
        previous = sha_or_empty(rollback.get("previous_revision") or facts.get("previous_revision") or "")
        current = sha_or_empty(running)
        if (not rollback.get("available") or rollback.get("previous_revision_confirmed") is not True
                or not previous or not current or previous == current):
            refusals.append("deployment rollback is unavailable: distinct previous revision not confirmed")
    health = facts.get("health") or {}
    checked_at = health.get("checked_at")
    if not checked_at:
        refusals.append("stale health: missing probe timestamp")
    else:
        try:
            if _age_s(checked_at, _now(facts)) > int(cfg["health_max_age_s"]):
                refusals.append("stale health")
        except (TypeError, ValueError, Refused):
            refusals.append("stale health")
    if health.get("ready") is not True:
        refusals.append("stale health: runtime probe failed")
    if facts.get("active_game") is True:
        refusals.append("active game")
    elif facts.get("active_game") is None and facts.get("require_game_probe", True):
        refusals.append("active game: probe unavailable")
    voters = facts.get("voters") or {}
    ready = int(voters.get("ready") or 0)
    required = int(cfg["required_voters"])
    if ready < required:
        refusals.append(f"two-voter quorum: {ready} ready voters, need {required}")
    if voters.get("membership_change"):
        refusals.append("two-voter quorum: membership must not change")
    if int(voters.get("count") or ready) == 2 and facts.get("would_restart_voter"):
        refusals.append("two-voter quorum: voter restart is not eligible")
    receipt = {
        "schema": "mios.rollout-preflight.v1",
        "dry_run": True,
        "apply": False,
        "host": facts.get("hostname"),
        "install_type": install_type,
        "manifest_map": expected_manifest,
        "expected_revision": expect_revision,
        "source_revision": source,
        "running_revision": running,
        "image_digest": digest,
        "live_image_digest": live_digest,
        "staged_image_digest": staged_digest,
        "image_receipt_phase": phase,
        "signature_declared": signed,
        "release_authority_verified": False,
        "activation_authorized": False,
        "architecture": host_arch,
        "eligible": not refusals,
        "refusals": refusals,
        "activation": "deferred-to-coordination",
        "voters": voters,
        "rollback": rollback,
        "health": health,
    }
    return receipt


def _run(args: list[str], timeout: int = 8) -> str:
    try:
        return subprocess.run(args, check=False, capture_output=True, text=True, timeout=timeout).stdout
    except (OSError, subprocess.SubprocessError):
        return ""


def probe_bootc() -> dict:
    if not shutil.which("bootc"):
        return {}
    for cmd in (["bootc", "status", "--format", "json"],
                ["sudo", "-n", "bootc", "status", "--format", "json"]):
        status = parse_bootc_status(_run(cmd, timeout=15))
        if status:
            return status
    return {}


def kubectl_commands(args: list[str], kubeconfig: str = DEFAULT_KUBECONFIG,
                     server: str = "") -> list[list[str]]:
    kube = ["sudo", "-n", "kubectl", "--kubeconfig", kubeconfig]
    if server:
        kube.extend(["--server", server])
    return [
        [*kube, *args],
        ["sudo", "-n", "k3s", "kubectl", *args],
    ]


def _server_from_grep(path: str) -> str:
    raw = _run(["sudo", "-n", "grep", "-E", r"^[[:space:]]*server:", path], timeout=4)
    for line in raw.splitlines():
        if "server:" in line:
            return line.split("server:", 1)[1].strip().strip('"').strip("'")
    return ""


def kubeconfig_server(kubeconfig: str) -> str:
    return _server_from_grep(kubeconfig)


def agent_api_server() -> str:
    # Workload nodes can keep a stale localhost kubeconfig while the agent
    # joins a voter API recorded in k3s config.yaml.
    return _server_from_grep("/etc/rancher/k3s/config.yaml")


def api_reachable(server: str, timeout: float = 1.5) -> bool:
    if not server:
        return False
    parsed = urlparse(server)
    host = parsed.hostname
    port = parsed.port or (443 if parsed.scheme == "https" else 80)
    if not host:
        return False
    try:
        with socket.create_connection((host, port), timeout=timeout):
            return True
    except OSError:
        return False


def probe_kubectl(args: list[str], kubeconfig: str = DEFAULT_KUBECONFIG, timeout: int = 8) -> str:
    server = kubeconfig_server(kubeconfig)
    commands: list[list[str]] = []
    if not server or api_reachable(server):
        commands.extend(kubectl_commands(args, kubeconfig))
    else:
        agent = agent_api_server()
        if agent and api_reachable(agent):
            commands.extend(kubectl_commands(args, kubeconfig, agent)[:1])
        commands.append(["sudo", "-n", "k3s", "kubectl", *args])
    for cmd in commands:
        raw = _run(cmd, timeout=timeout)
        if raw.strip():
            return raw
    return ""


def overlay_revision() -> tuple[str, str, bool]:
    head = sha_or_empty(_run(["git", "-C", "/", "rev-parse", "HEAD"]))
    previous = sha_or_empty(_run(["git", "-C", "/", "rev-parse", "HEAD~1"]))
    return head, previous, bool(head)


def collect_local(root: Path, ssot: dict) -> dict:
    kernel = Path("/proc/version").read_text(encoding="utf-8", errors="replace") if Path("/proc/version").exists() else ""
    bootc = probe_bootc()
    overlay, previous, overlay_git = overlay_revision()
    marker = Path(ssot["gaming"]["offload"]["active_marker"])
    game = marker.exists()
    if not game:
        procs = _run(["ps", "-eo", "comm="])
        game = any(name in procs.split() for name in ("steam", "forza", "gamescope"))
    kubeconfig = kubeconfig_path(ssot)
    api_server = kubeconfig_server(kubeconfig)
    if api_server and not api_reachable(api_server):
        agent = agent_api_server()
        if agent:
            api_server = agent
    nodes_raw = probe_kubectl(["get", "nodes", "-o", "json"], kubeconfig, timeout=12)
    voters = {"ready": 0, "count": 0, "names": []}
    if nodes_raw.strip().startswith("{"):
        try:
            items = json.loads(nodes_raw).get("items") or []
        except json.JSONDecodeError:
            items = []
        voters = count_voters(items)
    readyz = probe_kubectl(["get", "--raw", "/readyz"], kubeconfig, timeout=8).strip()
    now = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    hostname = platform.node()
    booted = bootc.get("booted")
    live_digest = bootc_image_digest(bootc)
    return {
        "hostname": hostname,
        "architecture": normalize_arch(platform.machine()),
        "kernel": kernel,
        "wsl": "microsoft" in kernel.lower(),
        "ps5": hostname == ssot["ps5"]["hostname"] or Path("/usr/lib/ps5-boot").exists(),
        "bootc": {"booted": booted, "rollback": bootc.get("rollback"),
                  "staged": bootc.get("staged"), "image_digest": live_digest},
        "ostree": Path("/ostree/repo").exists(),
        "overlay_git": overlay_git,
        "mutable": not bool(booted),
        "running_revision": overlay,
        "previous_revision": previous,
        "live_image_digest": live_digest,
        "rollback": rollback_from_probe(bootc, overlay, previous),
        "active_game": game,
        "voters": voters,
        "health": {"ready": readyz == "ok",
                   "checked_at": now, "readyz": readyz or "unavailable",
                   "kubeconfig": kubeconfig,
                   "api_server": api_server or "unread"},
        "component_hashes": {},
    }


def load_manifest(path: Path | None, root: Path) -> dict:
    if path is None:
        tsv = root / "usr/share/mios/artifacts/sbom/binaries.tsv"
        components = {}
        if tsv.is_file():
            for line in tsv.read_text(encoding="utf-8").splitlines():
                cols = line.split("\t")
                if len(cols) >= 3:
                    components[cols[0]] = {"sha256": cols[2], "version": cols[1]}
        return {"kind": "mios.build-manifest.v1", "components": components,
                "component_hashes": {k: v["sha256"] for k, v in components.items()},
                "signed": False, "signature": None, "image_digest": "",
                "source_revision": "", "architecture": ""}
    data = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(data, dict):
        raise Refused("manifest must be a JSON object")
    return data


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[1])
    parser.add_argument("--expect-revision", required=True)
    parser.add_argument("--manifest", type=Path)
    parser.add_argument("--facts", type=Path, help="optional collected facts JSON")
    parser.add_argument("--collect", action="store_true", help="read-only local probes")
    parser.add_argument("--apply", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args(argv)
    try:
        if args.apply:
            raise Refused("rollout preflight is dry-run only; activation stays with coordination")
        ssot = load_ssot(args.root)
        rollout_cfg(ssot)
        if args.facts:
            facts = json.loads(args.facts.read_text(encoding="utf-8"))
        elif args.collect:
            facts = collect_local(args.root, ssot)
        else:
            raise Refused("provide --facts or --collect")
        receipt = evaluate(facts, load_manifest(args.manifest, args.root), ssot, args.expect_revision)
    except Refused as exc:
        print(json.dumps({"schema": "mios.rollout-preflight.v1", "dry_run": True, "apply": False,
                          "eligible": False, "refusals": [str(exc)]}, indent=2))
        return 2
    except (OSError, ValueError, KeyError, TypeError) as exc:
        print(json.dumps({"schema": "mios.rollout-preflight.v1", "dry_run": True, "apply": False,
                          "eligible": False, "refusals": [f"unreadable input: {exc}"]}, indent=2))
        return 2
    print(json.dumps(receipt, indent=2, sort_keys=True))
    return 0 if receipt["eligible"] else 1


if __name__ == "__main__":
    sys.exit(main())
