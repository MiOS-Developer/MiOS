#!/usr/bin/env python3
"""Validate the reviewed exact Fedora45 private candidate, not an HDR release."""
import hashlib
import json
from pathlib import Path
import sys

MANIFEST = Path(__file__).with_name("verified-receipt.json")
FILES = {
    "qt-nested-final.log", "qt-nested7-systemd-receipt.txt",
    "qt-abi-retry.log", "qt-hdr-stage/sha256",
    "qt-nested-proof/stock.log", "qt-nested-proof/candidate.log",
    "qt-nested-proof/linear-receipt.log", "qt-nested-proof/linear-exit-status",
    "qt-nested-proof/isolated-candidate/qt.conf",
}
BINARIES = {"lib/libQt6WaylandClient.so.6.12.1", "plugins/platforms/libqwayland.so"}


def checked(root, name, expected):
    path = root / name
    if path.resolve() != path or not path.is_file():
        raise ValueError(f"not an ordinary confined file: {name}")
    data = path.read_bytes()
    if hashlib.sha256(data).hexdigest() != expected:
        raise ValueError(f"SHA256 mismatch: {name}")
    return data


def require(data, *lines):
    actual = data.decode("utf-8").splitlines()
    for line in lines:
        if line not in actual:
            raise ValueError(f"missing exact receipt line: {line}")


def verify(receipts, stage, manifest=None):
    receipts, stage = receipts.resolve(), stage.resolve()
    if manifest is None:
        manifest = json.loads(MANIFEST.read_text())
    if (manifest.get("schema"), manifest.get("platform"), manifest.get("qt_evr"),
        manifest.get("scope"), manifest.get("linear")) != (
        1, "fedora-45-x86_64", "6.12.1-1.fc45",
        "private-sdr-abi-canary-only", "unsupported-fail-closed"):
        raise ValueError("unexpected canary scope or target")
    if set(manifest["files"]) != FILES or set(manifest["binaries"]) != BINARIES:
        raise ValueError("incomplete or unexpected evidence set")
    actual = {name: checked(receipts, name, sha)
              for name, sha in manifest["files"].items()}
    for name, sha in manifest["binaries"].items():
        checked(stage, name, sha)
        require(actual["qt-hdr-stage/sha256"],
                f"{sha}  /receipts/qt-hdr-stage/{name}")
    require(actual["qt-abi-retry.log"],
            "MIOS_QT_TARGET_ABI_RETRY_COMPLETE",
            "Removed dynamic-symbol ABI count: 0",
            "Added dynamic-symbol ABI count: 0")
    require(actual["qt-nested7-systemd-receipt.txt"],
            "ActiveState=inactive", "Result=success", "ExecMainStatus=0")
    require(actual["qt-nested-proof/stock.log"],
            "MIOS_QT_QPA_LOADED_PATH stock plugin=0 library=0",
            "MIOS_QT_NESTED_PLAIN_WAYLAND_PASS stock abi=0 no unsolicited HDR epoch")
    require(actual["qt-nested-proof/candidate.log"],
            "MIOS_QT_QPA_LOADED_PATH private plugin=1 library=1",
            "MIOS_QT_NESTED_PLAIN_WAYLAND_PASS candidate abi=1 no unsolicited HDR epoch")
    linear = actual["qt-nested-proof/linear-receipt.log"]
    require(linear, "MIOS_QT_QPA_LOADED_PATH private plugin=1 library=1",
            "MIOS_FP16_RHI actual=0 supported=0 premul=1",
            "MIOS_QT_LINEAR_CAPABILITY_UNPROVEN epoch=1 assigned=0 rhi=4")
    if b"MIOS_QT_REAL_ASSIGNMENT_RECEIPT" in linear or actual[
            "qt-nested-proof/linear-exit-status"] != b"21\n":
        raise ValueError("unexpected linear proof result")
    require(actual["qt-nested-proof/isolated-candidate/qt.conf"],
            "[Paths]", "Plugins=/receipts/qt-hdr-stage/plugins")
    require(actual["qt-nested-final.log"],
            "MIOS_QT_NESTED_WAYLAND_RECEIPT_ABI_SDR_ONLY_PASS",
            "MIOS_QT_NESTED_LINEAR_RESULT=21 (not a physical HDR claim)",
            "MIOS_QT_NESTED_ABI_PROOF_COMPLETE")
    if not actual["qt-nested-final.log"].endswith(
            b"MIOS_QT_NESTED_ABI_PROOF_COMPLETE\n"):
        raise ValueError("final nested run did not terminate successfully")


def main():
    if len(sys.argv) != 3:
        sys.exit("usage: verify-private-canary.py RECEIPTS STAGE")
    try:
        verify(Path(sys.argv[1]), Path(sys.argv[2]))
    except (OSError, UnicodeError, ValueError, KeyError, TypeError) as exc:
        sys.exit(f"private canary denied: {exc}")
    print("MIOS_QT_PRIVATE_SDR_ABI_PACKAGE_GATE_PASS_LINEAR_UNSUPPORTED")


if __name__ == "__main__":
    main()
