#!/usr/bin/env python3
# AI-hint: BOOT-02 OpenSCAP image compliance gate driven strictly by [compliance] in mios.toml, generating XCCDF 1.2 tailoring from oscap_skip_rules (no hardcoded rule IDs), supporting scan-only oscap and opt-in oscap-im remediation, XXE-safe ARF/XCCDF severity verdict (high/critical fail build), and graceful offline skip when SCAP content is absent.
# AI-related: Containerfile, automation/86-oscap-compliance.sh, usr/share/mios/mios.toml [compliance], src/mios-rs/miosd/src/compliance_gate.rs
"""BOOT-02 OpenSCAP / oscap-im image compliance build gate."""

from __future__ import annotations

import argparse
from dataclasses import dataclass
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
import xml.etree.ElementTree as ET
from xml.sax.saxutils import quoteattr

RULE_ID_RE = re.compile(r"^[A-Za-z0-9_.:-]+$")
PROFILE_PREFIX = "xccdf_org.ssgproject.content_profile_"
TAILORING_ID = "xccdf_org.mios.tailoring_boot02"
SEVERITY_RANK = {"low": 1, "medium": 2, "high": 3, "critical": 3}
ALLOWED_GATES = {"any", "low", "medium", "high", "critical"}
FORBIDDEN_XML_DECL_RE = re.compile(r"<!\s*(DOCTYPE|ENTITY)\b", re.IGNORECASE)


class GateError(Exception):
    """Configuration, scanner, or XML parse error (exit code 2)."""


@dataclass(frozen=True)
class ComplianceConfig:
    enabled: bool
    profile: str
    datastream: str
    severity_gate: str
    remediate: bool
    fetch_remote_resources: bool
    report_path: str
    oscap_skip_rules: tuple[str, ...]


def load_config(toml_path: Path) -> ComplianceConfig:
    try:
        doc = tomllib.loads(toml_path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, tomllib.TOMLDecodeError) as exc:
        raise GateError(f"cannot read SSOT {toml_path}: {exc}") from exc

    tbl = doc.get("compliance")
    if tbl is None:
        tbl = {}
    if not isinstance(tbl, dict):
        raise GateError("[compliance] must be a TOML table")

    enabled = tbl.get("enabled", False) is True
    profile = str(tbl.get("profile", "standard")).strip() or "standard"
    if not RULE_ID_RE.match(profile):
        raise GateError(f"invalid [compliance].profile: {profile!r}")
    datastream = str(tbl.get("datastream", "")).strip()
    raw_gate = str(tbl.get("severity_gate", "high")).strip().lower()
    if raw_gate not in ALLOWED_GATES:
        raise GateError(f"invalid [compliance].severity_gate: {raw_gate!r}")
    remediate = tbl.get("remediate", False) is True
    fetch_remote = tbl.get("fetch_remote_resources", False) is True
    report_path = str(tbl.get("report_path", "/usr/share/mios/compliance")).strip() or "/usr/share/mios/compliance"

    raw_skips = tbl.get("oscap_skip_rules", [])
    if not isinstance(raw_skips, list):
        raise GateError("[compliance].oscap_skip_rules must be an array of rule ID strings")
    skips: list[str] = []
    seen: set[str] = set()
    for item in raw_skips:
        if not isinstance(item, str) or not item.strip():
            raise GateError(f"invalid entry in [compliance].oscap_skip_rules: {item!r}")
        rid = item.strip()
        if not RULE_ID_RE.match(rid):
            raise GateError(f"unsafe rule ID in [compliance].oscap_skip_rules: {rid!r}")
        if rid not in seen:
            seen.add(rid)
            skips.append(rid)

    return ComplianceConfig(
        enabled=enabled,
        profile=profile,
        datastream=datastream,
        severity_gate=raw_gate,
        remediate=remediate,
        fetch_remote_resources=fetch_remote,
        report_path=report_path,
        oscap_skip_rules=tuple(skips),
    )


def full_profile_id(profile: str) -> str:
    return profile if profile.startswith("xccdf_") else f"{PROFILE_PREFIX}{profile}"


def tailored_profile_id(profile: str) -> str:
    return f"xccdf_org.mios.tailored_profile_{profile.replace(':', '_')}"


def build_tailoring_xml(profile: str, skip_rules: tuple[str, ...]) -> str:
    """Emit XCCDF 1.2 Tailoring disabling only the rule IDs declared in SSOT."""
    base_id = full_profile_id(profile)
    tail_id = tailored_profile_id(profile)
    lines = [
        '<?xml version="1.0" encoding="UTF-8"?>',
        f'<xccdf:Tailoring xmlns:xccdf="http://checklists.nist.gov/xccdf/1.2" id={quoteattr(TAILORING_ID)}>',
        '  <xccdf:version time="2026-01-01T00:00:00">1</xccdf:version>',
        f'  <xccdf:Profile id={quoteattr(tail_id)} extends={quoteattr(base_id)}>',
        '    <xccdf:title xml:lang="en-US">MiOS SSOT Compliance Tailoring</xccdf:title>',
    ]
    for rid in skip_rules:
        if not RULE_ID_RE.match(rid):
            raise GateError(f"unsafe rule ID: {rid!r}")
        lines.append(f'    <xccdf:select idref={quoteattr(rid)} selected="false"/>')
    lines.extend([
        "  </xccdf:Profile>",
        "</xccdf:Tailoring>",
        "",
    ])
    return "\n".join(lines)


def _local(tag: str) -> str:
    return tag.split("}", 1)[-1].split(":", 1)[-1]


def evaluate_arf(xml_text: str, severity_gate: str, skip_rules: tuple[str, ...] = ()) -> tuple[int, int, int]:
    """Return (gating_fails, total_fails, skipped_fails). Rejects DOCTYPE/ENTITY and malformed XML."""
    gate = severity_gate.strip().lower()
    if gate not in ALLOWED_GATES:
        raise GateError(f"invalid severity gate: {gate!r}")
    if FORBIDDEN_XML_DECL_RE.search(xml_text):
        raise GateError("XML DOCTYPE/ENTITY declarations are forbidden")
    try:
        root = ET.fromstring(xml_text)
    except ET.ParseError as exc:
        raise GateError(f"malformed XML report: {exc}") from exc

    skip_set = set(skip_rules)
    rule_sev: dict[str, str] = {}
    fails: list[tuple[str, str]] = []

    for elem in root.iter():
        name = _local(elem.tag)
        if name == "Rule":
            rid = elem.attrib.get("id", "").strip()
            if rid:
                rule_sev[rid] = elem.attrib.get("severity", "").strip().lower()
        elif name == "rule-result":
            rid = elem.attrib.get("idref", "").strip()
            own_sev = elem.attrib.get("severity", "").strip().lower()
            result_val = ""
            for child in elem:
                if _local(child.tag) == "result":
                    result_val = (child.text or "").strip().lower()
                    break
            if result_val == "fail":
                fails.append((rid, own_sev))

    total_fails = len(fails)
    skipped_fails = 0
    gating_fails = 0
    threshold = SEVERITY_RANK.get(gate, 0)
    for rid, own_sev in fails:
        if rid in skip_set:
            skipped_fails += 1
            continue
        if gate == "any":
            gating_fails += 1
            continue
        sev = own_sev or rule_sev.get(rid, "")
        if SEVERITY_RANK.get(sev, 0) >= threshold:
            gating_fails += 1
    return gating_fails, total_fails, skipped_fails


def resolve_datastream(cfg: ComplianceConfig, root: Path) -> Path | None:
    if cfg.datastream:
        candidate = Path(cfg.datastream)
        if not candidate.is_absolute():
            candidate = root / candidate
        return candidate if candidate.is_file() else None
    os_release = root / "etc/os-release"
    if not os_release.is_file():
        os_release = root / "usr/lib/os-release"
    distro_ids: list[str] = []
    if os_release.is_file():
        primary = ""
        likes: list[str] = []
        for line in os_release.read_text(encoding="utf-8", errors="replace").splitlines():
            if line.startswith("ID="):
                primary = line.split("=", 1)[1].strip().strip('"')
            elif line.startswith("ID_LIKE="):
                raw_like = line.split("=", 1)[1].strip().strip('"')
                likes.extend(tok for tok in raw_like.split() if RULE_ID_RE.match(tok))
        if primary and RULE_ID_RE.match(primary):
            distro_ids.append(primary)
        for tok in likes:
            if tok not in distro_ids:
                distro_ids.append(tok)
    for distro_id in distro_ids:
        candidate = root / f"usr/share/xml/scap/ssg/content/ssg-{distro_id}-ds.xml"
        if candidate.is_file():
            return candidate
        if root != Path("/"):
            host_cand = Path(f"/usr/share/xml/scap/ssg/content/ssg-{distro_id}-ds.xml")
            if host_cand.is_file():
                return host_cand
    return None


def build_scan_cmd(
    cfg: ComplianceConfig,
    scanner_bin: str,
    datastream: Path,
    arf_path: Path,
    html_path: Path,
    tailoring_path: Path | None,
) -> list[str]:
    profile_arg = tailored_profile_id(cfg.profile) if tailoring_path else full_profile_id(cfg.profile)
    if cfg.remediate:
        cmd = [scanner_bin, "--profile", profile_arg, "--results-arf", str(arf_path), "--report", str(html_path)]
    else:
        cmd = [scanner_bin, "xccdf", "eval", "--profile", profile_arg, "--results-arf", str(arf_path), "--report", str(html_path)]
    if tailoring_path is not None:
        cmd.extend(["--tailoring-file", str(tailoring_path)])
    if cfg.fetch_remote_resources:
        cmd.append("--fetch-remote-resources")
    cmd.append(str(datastream))
    return cmd


def run_gate(args: argparse.Namespace) -> int:
    cfg = load_config(Path(args.toml))

    if args.arf:
        arf_path = Path(args.arf)
        if not arf_path.is_file():
            raise GateError(f"ARF report not found: {arf_path}")
        severity = args.severity or cfg.severity_gate
        gating, total, skipped = evaluate_arf(arf_path.read_text(encoding="utf-8"), severity, cfg.oscap_skip_rules)
        print(gating)
        print(
            f"[oscap-im-gate] {gating} gating fail(s) at/above '{severity}' "
            f"(total={total}, skipped_by_ssot={skipped}) in {arf_path}",
            file=sys.stderr,
        )
        return 1 if gating > 0 else 0

    if not cfg.enabled:
        print("[oscap-im-gate] [compliance].enabled != true -- BOOT-02 scan inert (exit 0)", file=sys.stderr)
        return 0

    scanner_name = args.scanner_bin or ("oscap-im" if cfg.remediate else "oscap")
    scanner_bin = shutil.which(scanner_name) if "/" not in scanner_name else (scanner_name if Path(scanner_name).is_file() else None)
    if not scanner_bin:
        msg = f"[oscap-im-gate] scanner '{scanner_name}' unavailable"
        if args.allow_missing_scap:
            print(f"{msg} -- offline build: BOOT-02 scan deferred", file=sys.stderr)
            return 0
        raise GateError(msg)

    root = Path(args.root)
    datastream = resolve_datastream(cfg, root)
    if datastream is None:
        msg = "[oscap-im-gate] SCAP datastream unavailable for configured [compliance] profile"
        if args.allow_missing_scap:
            print(f"{msg} -- offline build: BOOT-02 scan deferred", file=sys.stderr)
            return 0
        raise GateError(msg)

    report_dir = Path(args.report_dir) if args.report_dir else root / cfg.report_path.lstrip("/")
    report_dir.mkdir(parents=True, exist_ok=True)
    arf_path = report_dir / "oscap-arf.xml"
    html_path = report_dir / "oscap-report.html"

    with tempfile.TemporaryDirectory(prefix="mios-oscap-tailor-") as tmp:
        tailoring_path: Path | None = None
        if cfg.oscap_skip_rules:
            tailoring_path = Path(tmp) / "tailoring.xml"
            tailoring_path.write_text(build_tailoring_xml(cfg.profile, cfg.oscap_skip_rules), encoding="utf-8")
        cmd = build_scan_cmd(cfg, scanner_bin, datastream, arf_path, html_path, tailoring_path)
        proc = subprocess.run(cmd, check=False)
        if proc.returncode not in (0, 2):
            raise GateError(f"scanner failed with exit {proc.returncode}: {' '.join(cmd)}")
        if not arf_path.is_file():
            raise GateError(f"scanner produced no ARF at {arf_path}")
        gating, total, skipped = evaluate_arf(
            arf_path.read_text(encoding="utf-8"), cfg.severity_gate, cfg.oscap_skip_rules
        )
        print(gating)
        print(
            f"[oscap-im-gate] {gating} gating fail(s) at/above '{cfg.severity_gate}' "
            f"(total={total}, skipped_by_ssot={skipped})",
            file=sys.stderr,
        )
        return 1 if gating > 0 else 0


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    p = argparse.ArgumentParser(description="BOOT-02 OpenSCAP / oscap-im build compliance gate")
    p.add_argument("--toml", required=True, help="Path to usr/share/mios/mios.toml")
    p.add_argument("--root", default="/", help="Target rootfs to inspect for os-release/datastream/reports")
    p.add_argument("--arf", help="Verdict-only mode: evaluate an existing ARF/XCCDF XML file")
    p.add_argument("--severity", help="Override [compliance].severity_gate for --arf verdict-only mode")
    p.add_argument("--scanner-bin", help="Override scanner binary (default: oscap-im if remediate else oscap)")
    p.add_argument("--report-dir", help="Override output directory for oscap-arf.xml / oscap-report.html")
    p.add_argument(
        "--allow-missing-scap",
        action="store_true",
        help="Offline build escape hatch: exit 0 with warning only when scanner or SCAP content is absent",
    )
    return p.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    try:
        return run_gate(parse_args(argv))
    except GateError as exc:
        print(f"[oscap-im-gate] ERROR: {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
