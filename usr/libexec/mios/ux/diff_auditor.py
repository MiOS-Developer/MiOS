#!/usr/bin/env python3
# AI-hint: Interactive CLI and Quickshell diff auditor enabling operator inspection, approval, rejection, and bake staging.
# AI-related: usr/libexec/mios/mios-diff-audit, usr/share/mios/shell/components/DiffReview.qml, usr/libexec/mios/deploy/diff_accrual.py, usr/share/doc/mios/adr/0018-shutdown-diff-snapshotting-and-boot-cycle-accrual.md, usr/share/doc/mios/manual/ch63-diff-snapshotting-boot-accrual-and-hitl-rollin.md, tests/test-ux.py, tests/test-diff-audit.py
# AI-functions: DiffAuditorEngine, UnknownPathError, normalize_path, atomic_write_json, interactive_session, main
"""
WS-DIFFCYCLE (task_412, task_3213): Human-In-The-Loop Interactive Diff Auditor.
Provides terminal CLI ('mios diff audit') and Quickshell ('DiffReview.qml') back-end
for reviewing accrued boot-cycle diffs, approving safe/custom modifications,
rejecting suspicious mutations, and staging approved diffs for autonomous OCI image baking.

Nothing is approved implicitly: a diff the operator has not decided stays pending, a
high-risk diff needs a typed confirmation in the terminal session, and a path that is
not in the accrued ledger is refused instead of being staged or silently dropped.
"""

from __future__ import annotations

import argparse
import datetime
import importlib.util
import json
import os
import re
import subprocess
import sys
import time
from typing import Any, Callable, Dict, List, Optional, Set, TextIO

DEFAULT_LEDGER_PATH = "/var/run/mios/accrued-diffs.json"
DEFAULT_STAGED_PATH = "/var/run/mios/staged-bake-diffs.json"
DEFAULT_ROOT = "/"
PATCH_MAX_LINES = 400
PATCH_MAX_BYTES = 256 * 1024
PATCH_TIMEOUT_SECS = 5.0
RISK_ORDER = {"high-risk": 0, "review": 1, "safe": 2}

# Keyfile secrets (Wi-Fi profiles are a safe-tier path) that the accrual redactor's key names do not cover.
_KEYFILE_SECRET = re.compile(r"(?im)^([+\- ]?\s*(?:psk|wep-key\d?|private-key-password|pin)\s*=\s*)\S.*$")


class UnknownPathError(ValueError):
    """A decision names a path that is not in the accrued ledger."""

    def __init__(self, paths: List[str]) -> None:
        self.paths = sorted(paths)
        super().__init__("not in the accrued ledger: " + ", ".join(self.paths))


def normalize_path(path: str) -> str:
    """Reduce an operator-supplied path to the ledger's root-relative form."""
    norm = path.replace("\\", "/").strip()
    while norm.startswith("./"):
        norm = norm[2:]
    return norm.lstrip("/")


def _load_redactor() -> Optional[Callable[[str], str]]:
    """The accrual analyzer's secret redactor (one implementation for the pipeline)."""
    here = os.path.dirname(os.path.realpath(__file__))
    target = os.path.join(os.path.dirname(here), "deploy", "diff_accrual.py")
    try:
        spec = importlib.util.spec_from_file_location("mios_diff_accrual", target)
        if not spec or not spec.loader:
            return None
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        return module.redact_secrets
    except Exception:
        return None


def atomic_write_json(target_path: str, data: Any) -> None:
    """Write JSON data to disk using an atomic replace pattern to prevent corruption."""
    parent = os.path.dirname(os.path.abspath(target_path))
    if parent and not os.path.exists(parent):
        try:
            os.makedirs(parent, exist_ok=True)
        except OSError:
            pass

    tmp_file = f"{target_path}.tmp.{os.getpid()}.{int(time.time() * 1000)}"
    payload = json.dumps(data, indent=2, sort_keys=True)
    try:
        with open(tmp_file, "w", encoding="utf-8") as f:
            f.write(payload)
            f.flush()
            os.fsync(f.fileno())
        os.replace(tmp_file, target_path)
    finally:
        if os.path.exists(tmp_file):
            try:
                os.remove(tmp_file)
            except OSError:
                pass

class DiffAuditorEngine:
    """Engine managing operator review and staging of accrued filesystem diffs."""

    def __init__(
        self,
        ledger_path: str = DEFAULT_LEDGER_PATH,
        staged_out: str = DEFAULT_STAGED_PATH,
        mock: bool = False,
        dry_run: bool = False,
        verbose: bool = False,
        root: str = DEFAULT_ROOT,
    ) -> None:
        self.ledger_path = ledger_path
        self.staged_out = staged_out
        self.mock = mock
        self.dry_run = dry_run
        self.verbose = verbose
        self.root = root
        self._ledger_cache: Optional[Dict[str, Any]] = None

    def _get_mock_ledger(self) -> Dict[str, Any]:
        """Return synthetic accrued diffs ledger for headless mock testing."""
        return {
            "schema_version": "1.0",
            "generated_at": datetime.datetime.now(datetime.timezone.utc).isoformat(),
            "total_diffs": 3,
            "total_accrued": 3,
            "safe_count": 1,
            "high_risk_count": 2,
            "review_count": 0,
            "safe_diffs": [
                {
                    "path": "var/lib/mios/ai/skills/custom-agent.md",
                    "status": "??",
                    "type": "untracked",
                    "size_bytes": 1024,
                    "risk": "safe",
                    "last_observed": "20260826T210000Z",
                }
            ],
            "high_risk_diffs": [
                {
                    "path": "etc/pam.d/system-auth",
                    "status": "M ",
                    "type": "modified",
                    "size_bytes": 512,
                    "risk": "high-risk",
                    "last_observed": "20260826T210000Z",
                },
                {
                    "path": "etc/mios/profile.toml",
                    "status": "M ",
                    "type": "modified",
                    "size_bytes": 2048,
                    "risk": "high-risk",
                    "last_observed": "20260826T210000Z",
                },
            ],
            "review_diffs": [],
            "entries": [
                {
                    "path": "var/lib/mios/ai/skills/custom-agent.md",
                    "status": "??",
                    "type": "untracked",
                    "size_bytes": 1024,
                    "risk": "safe",
                    "last_observed": "20260826T210000Z",
                },
                {
                    "path": "etc/pam.d/system-auth",
                    "status": "M ",
                    "type": "modified",
                    "size_bytes": 512,
                    "risk": "high-risk",
                    "last_observed": "20260826T210000Z",
                },
                {
                    "path": "etc/mios/profile.toml",
                    "status": "M ",
                    "type": "modified",
                    "size_bytes": 2048,
                    "risk": "high-risk",
                    "last_observed": "20260826T210000Z",
                },
            ],
            "status": "ready_for_review",
        }

    def load_ledger(self) -> Dict[str, Any]:
        """Load accrued diffs ledger from disk or synthetic mock."""
        if self._ledger_cache:
            return self._ledger_cache

        if self.mock and not os.path.isfile(self.ledger_path):
            self._ledger_cache = self._get_mock_ledger()
            return self._ledger_cache

        if os.path.isfile(self.ledger_path):
            try:
                with open(self.ledger_path, "r", encoding="utf-8") as f:
                    self._ledger_cache = json.load(f)
                    return self._ledger_cache
            except Exception as exc:
                if not self.mock:
                    # An unreadable ledger is not an empty one: "nothing to review" would be a false answer.
                    raise RuntimeError(f"accrued ledger {self.ledger_path} is unreadable: {exc}") from exc
                if self.verbose:
                    sys.stderr.write(f"[diff-auditor] Failed to parse ledger: {exc}\n")

        if self.mock:
            self._ledger_cache = self._get_mock_ledger()
            return self._ledger_cache

        empty_ledger = {
            "schema_version": "1.0",
            "generated_at": datetime.datetime.now(datetime.timezone.utc).isoformat(),
            "total_diffs": 0,
            "total_accrued": 0,
            "safe_count": 0,
            "high_risk_count": 0,
            "review_count": 0,
            "safe_diffs": [],
            "high_risk_diffs": [],
            "review_diffs": [],
            "entries": [],
            "status": "empty",
        }
        self._ledger_cache = empty_ledger
        return empty_ledger

    def list_entries(self) -> List[Dict[str, Any]]:
        """Return all accrued entries with risk classification."""
        ledger = self.load_ledger()
        return ledger.get("entries", [])

    def prior_decisions(self) -> Dict[str, str]:
        """Decisions already staged for entries that have not changed since they were made.

        A decision is carried over only while the entry's last observation is the one the
        operator looked at; a diff observed again after that is pending again.
        """
        try:
            with open(self.staged_out, "r", encoding="utf-8") as f:
                staged = json.load(f)
        except (OSError, ValueError):
            return {}
        if not isinstance(staged, dict):
            return {}
        observed = {e.get("path"): e.get("last_observed") for e in self.list_entries()}
        prior: Dict[str, str] = {}
        for key, state in (("approved_diffs", "approved"), ("rejected_diffs", "rejected")):
            for item in staged.get(key) or []:
                path = item.get("path") if isinstance(item, dict) else None
                if path in observed and observed[path] == item.get("last_observed"):
                    prior[path] = state
        return prior

    def review_entries(self) -> List[Dict[str, Any]]:
        """Entries in review order (high-risk first) with their current audit state."""
        prior = self.prior_decisions()
        entries = []
        for e in self.list_entries():
            item = dict(e)
            item["audit_state"] = prior.get(e.get("path"), "pending")
            entries.append(item)
        entries.sort(key=lambda e: (RISK_ORDER.get(e.get("risk"), 1), e.get("path") or ""))
        return entries

    def entry_patch(self, path: str) -> Dict[str, Any]:
        """The reviewable patch of one accrued entry, secrets redacted.

        Only ledger paths are read, so the viewer cannot be pointed at an arbitrary file.
        """
        norm = normalize_path(path)
        if norm not in {e.get("path") for e in self.list_entries()}:
            raise UnknownPathError([norm])
        if ".." in norm.split("/"):
            raise UnknownPathError([norm])

        redact = _load_redactor()
        if redact is None:
            return {"path": norm, "available": False, "patch": "", "truncated": False,
                    "reason": "secret redactor unavailable; patch withheld"}

        text = ""
        reason = ""
        try:
            proc = subprocess.run(
                ["git", "-C", self.root, "diff", "--no-color", "--no-ext-diff", "HEAD", "--", norm],
                capture_output=True, text=True, errors="replace", timeout=PATCH_TIMEOUT_SECS,
            )
            if proc.returncode == 0:
                text = proc.stdout
            else:
                reason = (proc.stderr.strip().splitlines() or ["git diff failed"])[-1]
        except (OSError, subprocess.SubprocessError) as exc:
            reason = str(exc)

        if not text:
            # Untracked (or no git root): the whole file is the change.
            target = os.path.join(self.root, norm)
            try:
                if os.path.isfile(target) and not os.path.islink(target):
                    with open(target, "rb") as f:
                        raw = f.read(PATCH_MAX_BYTES + 1)
                    if b"\0" in raw:
                        reason = "binary file"
                    else:
                        body = raw[:PATCH_MAX_BYTES].decode("utf-8", errors="replace")
                        text = f"--- /dev/null\n+++ b/{norm}\n" + "".join(
                            "+" + line + "\n" for line in body.splitlines()
                        )
                        reason = ""
                elif not reason:
                    reason = "no patch: the file is absent or unchanged against HEAD"
            except OSError as exc:
                reason = str(exc)

        if not text:
            return {"path": norm, "available": False, "patch": "", "truncated": False, "reason": reason}

        text = _KEYFILE_SECRET.sub(r"\1[REDACTED]", redact(text))
        lines = text.splitlines()
        truncated = len(lines) > PATCH_MAX_LINES
        return {
            "path": norm,
            "available": True,
            "patch": "\n".join(lines[:PATCH_MAX_LINES]),
            "truncated": truncated,
            "total_lines": len(lines),
            "reason": "",
        }

    def process_decisions(
        self,
        approve_safe: bool = False,
        approve_paths: Optional[List[str]] = None,
        reject_paths: Optional[List[str]] = None,
        approve_all: bool = False,
        keep_prior: bool = False,
    ) -> Dict[str, Any]:
        """Apply operator review decisions and generate staged bake manifest.

        Rejection wins over approval for the same path. With keep_prior, decisions already
        staged for unchanged entries stand unless this call decides the path again.
        """
        ledger = self.load_ledger()
        entries = ledger.get("entries", [])
        known = {e["path"] for e in entries}

        approved_set: Set[str] = set()
        rejected_set: Set[str] = {normalize_path(p) for p in (reject_paths or [])}
        named_approvals = {normalize_path(p) for p in (approve_paths or [])}

        unknown = (rejected_set | named_approvals) - known
        if unknown:
            raise UnknownPathError(sorted(unknown))

        if keep_prior:
            for path, state in self.prior_decisions().items():
                if path in rejected_set or path in named_approvals:
                    continue
                if state == "approved":
                    approved_set.add(path)
                else:
                    rejected_set.add(path)

        if approve_all:
            for e in entries:
                p = e["path"]
                if p not in rejected_set:
                    approved_set.add(p)
        else:
            if approve_safe:
                for e in entries:
                    if e.get("risk") == "safe" and e["path"] not in rejected_set:
                        approved_set.add(e["path"])

            approved_set |= named_approvals - rejected_set

        approved_diffs: List[Dict[str, Any]] = []
        rejected_diffs: List[Dict[str, Any]] = []
        pending_diffs: List[Dict[str, Any]] = []

        for e in entries:
            p = e["path"]
            item = dict(e)
            if p in rejected_set:
                item["audit_state"] = "rejected"
                rejected_diffs.append(item)
            elif p in approved_set:
                item["audit_state"] = "approved"
                approved_diffs.append(item)
            else:
                item["audit_state"] = "pending"
                pending_diffs.append(item)

        manifest = {
            "schema_version": "1.0",
            "staged_at": datetime.datetime.now(datetime.timezone.utc).isoformat(),
            "staged_by": "operator",
            "source_ledger": self.ledger_path,
            "total_accrued": len(entries),
            "total_approved": len(approved_diffs),
            "total_rejected": len(rejected_diffs),
            "total_pending": len(pending_diffs),
            "bake_ready": len(approved_diffs) > 0,
            "approved_diffs": approved_diffs,
            "rejected_diffs": rejected_diffs,
            "pending_diffs": pending_diffs,
            "status": "staged" if approved_diffs else "no_changes_staged",
        }

        # A rejection is a decision too: it is recorded so a later session does not ask again.
        if not self.dry_run and (approved_diffs or rejected_diffs):
            atomic_write_json(self.staged_out, manifest)
            manifest["staged_manifest_file"] = self.staged_out

        return manifest

    def reset(self) -> Dict[str, Any]:
        """Withdraw every staged decision: all accrued diffs are pending again."""
        removed = False
        if not self.dry_run and os.path.isfile(self.staged_out):
            os.remove(self.staged_out)
            removed = True
        return {"status": "reset", "staged_manifest_file": self.staged_out, "removed": removed}


def _format_entry(entry: Dict[str, Any]) -> str:
    risk_tag = f"[{str(entry.get('risk', 'review')).upper()}]"
    state = entry.get("audit_state")
    suffix = f"  <{state}>" if state and state != "pending" else ""
    return (
        f"{risk_tag:<12} {entry.get('status', ' ')}  {entry.get('path')} "
        f"({entry.get('size_bytes', 0)} bytes){suffix}"
    )


def interactive_session(
    engine: DiffAuditorEngine,
    input_fn: Callable[[str], str] = input,
    out: TextIO = sys.stdout,
) -> int:
    """Terminal review: one decision per accrued diff, then one confirmation to stage.

    Returns 0 when decisions were staged (or there was nothing to review), 1 when the
    operator left without staging. Nothing is written before the final confirmation.
    """

    def say(text: str = "") -> None:
        out.write(text + "\n")
        out.flush()

    def ask(prompt: str) -> Optional[str]:
        try:
            return input_fn(prompt).strip()
        except (EOFError, KeyboardInterrupt):
            return None

    entries = engine.review_entries()
    if not entries:
        say("[diff-auditor] No accrued diffs to review.")
        return 0

    decisions: Dict[str, str] = {
        e["path"]: e["audit_state"] for e in entries if e["audit_state"] != "pending"
    }
    had_prior = bool(decisions)
    counts = {risk: sum(1 for e in entries if e.get("risk") == risk) for risk in RISK_ORDER}
    say(
        f"[diff-auditor] {len(entries)} accrued diffs: {counts['high-risk']} high-risk, "
        f"{counts['review']} review, {counts['safe']} safe"
    )
    if decisions:
        say(f"[diff-auditor] {len(decisions)} carry a decision from an earlier session (shown in <>).")
    say("  a = approve   r = reject   s = skip (keeps its state)   u = undecide (pending again)")
    say("  d = show diff   q = quit without staging")
    say()

    for index, entry in enumerate(entries, 1):
        path = entry["path"]
        high_risk = entry.get("risk") == "high-risk"
        say(f"({index}/{len(entries)}) {_format_entry(entry)}")
        while True:
            answer = ask("  [a/r/s/u/d/q] > ")
            if answer is None or answer.lower() in ("q", "quit"):
                say("[diff-auditor] Left without staging; no decision was recorded.")
                return 1
            choice = answer.lower()
            if choice in ("d", "diff"):
                patch = engine.entry_patch(path)
                if patch["available"]:
                    say(patch["patch"])
                    if patch["truncated"]:
                        say(f"  ... {patch['total_lines'] - PATCH_MAX_LINES} more lines not shown")
                else:
                    say(f"  (no patch to show: {patch['reason']})")
                continue
            if choice in ("a", "approve"):
                if high_risk:
                    confirm = ask(f"  HIGH-RISK change to {path}. Type 'yes' to approve it > ")
                    if confirm is None:
                        say("[diff-auditor] Left without staging; no decision was recorded.")
                        return 1
                    if confirm.lower() != "yes":
                        say("  not approved")
                        continue
                decisions[path] = "approved"
                break
            if choice in ("r", "reject"):
                decisions[path] = "rejected"
                break
            if choice in ("s", "skip", ""):
                # A skip keeps whatever an earlier session decided; a new diff stays pending.
                break
            if choice in ("u", "undecide"):
                decisions.pop(path, None)
                break
            say("  a, r, s, u, d or q")

    approved = sorted(p for p, s in decisions.items() if s == "approved")
    rejected = sorted(p for p, s in decisions.items() if s == "rejected")
    pending = len(entries) - len(approved) - len(rejected)
    say()
    say(f"[diff-auditor] {len(approved)} approved, {len(rejected)} rejected, {pending} pending")
    for path in approved:
        say(f"  + {path}")
    for path in rejected:
        say(f"  - {path}")
    if not approved and not rejected and not had_prior:
        say("[diff-auditor] No decision made; nothing staged.")
        return 0

    question = (
        "Stage these decisions for the next image bake? [y/N] > "
        if approved or rejected
        else "Withdraw every staged decision? [y/N] > "
    )
    confirm = ask(question)
    if confirm is None or confirm.lower() not in ("y", "yes"):
        say("[diff-auditor] Not staged; no decision was recorded.")
        return 1

    if not approved and not rejected:
        engine.reset()
        say("[diff-auditor] Staged decisions withdrawn; every diff is pending.")
        return 0

    manifest = engine.process_decisions(approve_paths=approved, reject_paths=rejected)
    if "staged_manifest_file" in manifest:
        say(f"[diff-auditor] Manifest written to: {manifest['staged_manifest_file']}")
    elif engine.dry_run:
        say("[diff-auditor] Dry run: manifest not written.")
    return 0


def main(argv: Optional[List[str]] = None) -> int:
    parser = argparse.ArgumentParser(
        prog="mios diff audit",
        description="MiOS WS-DIFFCYCLE Human-In-The-Loop Interactive Diff Auditor",
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=(
            "With no action on a terminal, an interactive review session starts.\n"
            "Desktop review: quickshell ipc --path /usr/share/mios/quickshell/Config.qml call diffreview open"
        ),
    )
    parser.add_argument(
        "--list",
        action="store_true",
        help="List all accrued diffs with risk classification and status",
    )
    parser.add_argument(
        "--show",
        metavar="PATH",
        dest="show_path",
        help="Print the secret-redacted patch of one accrued diff",
    )
    parser.add_argument(
        "--approve-safe",
        action="store_true",
        help="Batch approve all safe-tier modifications (dotfiles, skills, network connections)",
    )
    parser.add_argument(
        "--approve",
        nargs="+",
        dest="approve_paths",
        help="Approve specific file paths for image bake staging",
    )
    parser.add_argument(
        "--reject",
        nargs="+",
        dest="reject_paths",
        help="Reject/quarantine specific file paths from image bake staging",
    )
    parser.add_argument(
        "--approve-all",
        action="store_true",
        help="Approve all accrued modifications regardless of risk tier",
    )
    parser.add_argument(
        "--stage",
        action="store_true",
        help="Stage approved diffs into staged bake manifest",
    )
    parser.add_argument(
        "--keep-prior",
        action="store_true",
        help="Keep decisions already staged for unchanged diffs that this call does not decide again",
    )
    parser.add_argument(
        "--reset",
        action="store_true",
        help="Withdraw every staged decision (all accrued diffs become pending again)",
    )
    parser.add_argument(
        "--interactive",
        "-i",
        action="store_true",
        help="Run interactive terminal auditing session",
    )
    parser.add_argument(
        "--ledger",
        "--input",
        dest="ledger_path",
        default=DEFAULT_LEDGER_PATH,
        help=f"Path to accrued diffs ledger (default: {DEFAULT_LEDGER_PATH})",
    )
    parser.add_argument(
        "--staged-out",
        "--out",
        dest="staged_out",
        default=DEFAULT_STAGED_PATH,
        help=f"Path to output staged bake manifest (default: {DEFAULT_STAGED_PATH})",
    )
    parser.add_argument(
        "--root",
        default=DEFAULT_ROOT,
        help=f"System root the accrued paths are relative to (default: {DEFAULT_ROOT})",
    )
    parser.add_argument(
        "--mock",
        action="store_true",
        help="Run in deterministic mock mode without requiring live host state",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Process review decisions without writing staged manifest to disk",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="Output structured JSON envelope",
    )
    parser.add_argument(
        "--verbose",
        "-v",
        action="store_true",
        help="Enable verbose diagnostic logs",
    )

    args = parser.parse_args(argv)

    engine = DiffAuditorEngine(
        ledger_path=args.ledger_path,
        staged_out=args.staged_out,
        mock=args.mock,
        dry_run=args.dry_run,
        verbose=args.verbose,
        root=args.root,
    )

    def print_listing() -> None:
        entries = engine.review_entries()
        if args.json:
            print(json.dumps({"status": "ok", "total": len(entries), "entries": entries}, indent=2))
        else:
            print(f"[diff-auditor] Accrued Modifications ({len(entries)} items):")
            for e in entries:
                print(f"  {_format_entry(e)}")

    try:
        if args.list:
            print_listing()
            return 0

        if args.show_path:
            patch = engine.entry_patch(args.show_path)
            if args.json:
                print(json.dumps({"status": "ok", **patch}, indent=2))
            elif patch["available"]:
                print(patch["patch"])
                if patch["truncated"]:
                    print(f"... {patch['total_lines'] - PATCH_MAX_LINES} more lines not shown")
            else:
                print(f"[diff-auditor] No patch to show for {patch['path']}: {patch['reason']}")
            return 0

        if args.reset:
            if args.approve_safe or args.approve_paths or args.reject_paths or args.approve_all:
                raise ValueError("--reset cannot be combined with an approval or a rejection")
            result = engine.reset()
            if args.json:
                print(json.dumps({"status": "ok", "reset": result}, indent=2))
            else:
                print("[diff-auditor] Staged decisions withdrawn; every diff is pending.")
            return 0

        # Review / Staging execution
        should_process = (
            args.approve_safe
            or args.approve_paths
            or args.reject_paths
            or args.approve_all
            or args.stage
        )

        if args.interactive or (not should_process and not args.mock and not args.json
                                and sys.stdin.isatty() and sys.stdout.isatty()):
            if args.json:
                raise ValueError("--interactive cannot be combined with --json")
            return interactive_session(engine)

        if should_process or args.mock:
            manifest = engine.process_decisions(
                approve_safe=args.approve_safe,
                approve_paths=args.approve_paths,
                reject_paths=args.reject_paths,
                approve_all=args.approve_all,
                keep_prior=args.keep_prior,
            )
            if args.json:
                print(json.dumps({"status": "ok", "staged_manifest": manifest}, indent=2))
            else:
                print(
                    f"[diff-auditor] Staged {manifest['total_approved']} approved diffs "
                    f"({manifest['total_rejected']} rejected, {manifest['total_pending']} pending)"
                )
                if "staged_manifest_file" in manifest:
                    print(f"[diff-auditor] Manifest written to: {manifest['staged_manifest_file']}")
            return 0

        # Default fallback: list status
        print_listing()
        return 0

    except UnknownPathError as exc:
        if args.json:
            print(json.dumps({"status": "error", "error": str(exc), "unknown_paths": exc.paths}, indent=2))
        else:
            sys.stderr.write(f"[diff-auditor] Error: {exc}\n")
        return 2
    except Exception as exc:
        if args.json:
            print(json.dumps({"status": "error", "error": str(exc)}, indent=2))
        else:
            sys.stderr.write(f"[diff-auditor] Error: {exc}\n")
        return 1

if __name__ == "__main__":
    sys.exit(main())
