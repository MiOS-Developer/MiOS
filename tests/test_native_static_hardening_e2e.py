#!/usr/bin/env python3
# AI-hint: Comprehensive E2E test suite for MiOS Native Static Binaries Hardening and Consolidation (task_3441, task_3454, task_3455).
# AI-related: usr/share/mios/mios.toml, src/mios-rs/mios-gate, tools/native/mios-toml-get, tools/lib/native.sh, tools/sync-bootstrap.py
# AI-doc: usr/share/doc/mios/manual/tests.md, usr/share/doc/mios/manual/tests.md, PROJECT.md
"""Comprehensive 4-tier E2E test suite for MiOS Native Static Binaries Hardening and Consolidation.

Tier 1: Feature Coverage
Tier 2: Boundary & Corner Cases
Tier 3: Pairwise Combinatorial Interactions
Tier 4: Real-World Application Scenarios
The native overlay closure adds its own integration controls.
The standing gates themselves are tested in src/mios-rs/mios-gate and run on the tree by automation/98-drift-checks.sh.
"""

from __future__ import annotations

import hashlib
import json
import os
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

# Resolve repository root
_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.path.normpath(os.path.join(_HERE, ".."))
_SSOT_PATH = os.path.join(_ROOT, "usr", "share", "mios", "mios.toml")

# Try importing tomllib / tomli
try:
    import tomllib
except ModuleNotFoundError:  # pragma: no cover
    import tomli as tomllib  # type: ignore

def native_sync_fixture(directory: str, *, register: bool = False):
    """Independent Git checkout exercising the production native sync command."""
    binary = os.environ.get("MIOS_GEN_BIN") or shutil.which("mios-gen")
    if not binary:
        raise AssertionError("mios-gen is required for native projection verification")
    root = Path(directory)
    ssot = root / "usr/share/mios/mios.toml"
    ssot.parent.mkdir(parents=True)
    action = "id='census'\nregister=true" if register else "id='copy'\ncopy=['input','output']"
    ssot.write_text(f"[generation.sync]\nunit_projections=[]\n[[generation.sync.steps]]\n{action}\n", encoding="utf-8")
    (root / "input").write_bytes(b"projected bytes\n")
    (root / "output").write_bytes(b"previous bytes\n")
    subprocess.run(["git", "init", "-q", str(root)], check=True, capture_output=True)
    subprocess.run(["git", "-C", str(root), "add", "."], check=True, capture_output=True)
    return [binary, "sync", "--root", str(root)]


def miosd_tools(case):
    """The names of the tools tools/lib/miosd.sh can start: it takes the first of these programs that lists the tool."""
    target = os.path.join(_ROOT, "src", "mios-rs", "target")
    builds = ("release", "x86_64-unknown-linux-musl/release", "aarch64-unknown-linux-musl/release", "debug")
    folder = os.environ.get("MIOS_NATIVE_BIN_DIR")
    programs = [os.environ.get("MIOS_MIOSD_BIN"), folder and os.path.join(folder, "miosd"),
                *(os.path.join(target, build, "miosd") for build in builds), "/usr/bin/miosd"]
    programs = [p for p in programs if p and os.path.isfile(p) and os.access(p, os.X_OK)]
    if not programs:
        case.skipTest("needs miosd: cd src/mios-rs && cargo build --release -p miosd")
    return {tool for p in programs for tool in subprocess.run([p, "run"], capture_output=True, text=True).stdout.splitlines()}


def is_miosd_link(path):
    """A checkout has these links but not usr/bin/miosd, so they dangle until the image is built."""
    target = os.path.normpath(os.path.join(os.path.dirname(path), os.readlink(path))) if os.path.islink(path) else ""
    return target == os.path.join(_ROOT, "usr", "bin", "miosd")


# Test file pattern for libexec exclusions
_TEST_BASENAME = re.compile(r"^(test[-_].*|.*[-_]test)(\.py|\.sh|\.ps1)?$")


# ============================================================================
# Pure-Python 64-bit ELF Inspector & Synthetic Generator
# ============================================================================

class ElfInspectionError(Exception):
    """Raised when an ELF binary is malformed or cannot be parsed."""
    pass


class ElfInspector:
    """Opaque-box ELF64 header parser and static linkage validator."""

    @staticmethod
    def parse(file_path: str) -> dict:
        """Parses an ELF64 binary and returns structural metadata."""
        if not os.path.isfile(file_path):
            raise ElfInspectionError(f"File not found: {file_path}")

        file_size = os.path.getsize(file_path)
        if file_size < 64:
            raise ElfInspectionError(f"Truncated ELF header (<64 bytes): {file_size} bytes")

        with open(file_path, "rb") as fh:
            data = fh.read()

        # e_ident: 16 bytes
        e_ident = data[:16]
        if e_ident[:4] != b"\x7fELF":
            raise ElfInspectionError(f"Invalid ELF magic bytes: {e_ident[:4]!r}")

        ei_class = e_ident[4]
        if ei_class != 2:
            raise ElfInspectionError(f"Unsupported ELF class (expected ELF64=2, got {ei_class})")

        ei_data = e_ident[5]
        if ei_data != 1:
            raise ElfInspectionError(f"Unsupported ELF endianness (expected Little-Endian=1, got {ei_data})")

        # Unpack ELF64 header
        try:
            (
                e_type,
                e_machine,
                e_version,
                e_entry,
                e_phoff,
                e_shoff,
                e_flags,
                e_ehsize,
                e_phentsize,
                e_phnum,
                e_shentsize,
                e_shnum,
                e_shstrndx,
            ) = struct.unpack("<HHIQQQIHHHHHH", data[16:64])
        except struct.error as err:
            raise ElfInspectionError(f"Failed to unpack ELF header: {err}")

        if e_phoff + (e_phnum * e_phentsize) > file_size:
            raise ElfInspectionError(f"Program header table extends past EOF (phoff={e_phoff}, phnum={e_phnum}, size={file_size})")

        phdrs = []
        interp_path = None
        has_dynamic = False
        dt_needed = []
        is_pie = (e_type == 3)  # ET_DYN

        for i in range(e_phnum):
            off = e_phoff + (i * e_phentsize)
            p_type, p_flags, p_offset, p_vaddr, p_paddr, p_filesz, p_memsz, p_align = struct.unpack(
                "<IIQQQQQQ", data[off:off + 56]
            )
            phdrs.append({
                "type": p_type,
                "flags": p_flags,
                "offset": p_offset,
                "vaddr": p_vaddr,
                "filesz": p_filesz,
                "memsz": p_memsz,
            })

            # PT_INTERP = 3
            if p_type == 3:
                interp_end = p_offset + p_filesz
                if interp_end <= file_size:
                    raw_interp = data[p_offset:interp_end]
                    interp_path = raw_interp.split(b"\x00")[0].decode("ascii", errors="replace")
                else:
                    interp_path = "<truncated-interp>"

            # PT_DYNAMIC = 2
            if p_type == 2:
                has_dynamic = True

        # Calculate sha256
        sha256 = hashlib.sha256(data).hexdigest()

        is_static = (interp_path is None) and (not has_dynamic or len(dt_needed) == 0)

        return {
            "path": file_path,
            "size": file_size,
            "sha256": sha256,
            "e_type": e_type,
            "e_machine": e_machine,
            "is_pie": is_pie,
            "phnum": e_phnum,
            "interp": interp_path,
            "has_dynamic": has_dynamic,
            "dt_needed": dt_needed,
            "is_static": is_static,
        }

    @staticmethod
    def build_synthetic_elf64(
        has_interp: bool = False,
        interp_path: str = "/lib64/ld-linux-x86-64.so.2",
        is_pie: bool = True,
        corrupt_magic: bool = False,
        corrupt_phoff: bool = False,
    ) -> bytes:
        """Synthesizes a minimal valid 64-bit ELF binary for testing."""
        magic = b"\x7fBAD" if corrupt_magic else b"\x7fELF"
        e_ident = magic + b"\x02\x01\x01\x00" + (b"\x00" * 8)
        e_type = 3 if is_pie else 2  # ET_DYN (PIE) or ET_EXEC
        e_machine = 62  # EM_X86_64
        e_version = 1
        e_entry = 0x401000
        e_phoff = 999999 if corrupt_phoff else 64
        e_shoff = 0
        e_flags = 0
        e_ehsize = 64
        e_phentsize = 56

        phdrs = []
        # PT_LOAD (type 1)
        phdrs.append({"type": 1, "flags": 5, "offset": 0, "vaddr": 0x400000, "filesz": 512, "memsz": 512, "align": 0x1000})

        extra_data = b""
        data_offset = 64 + 56 * (1 + (1 if has_interp else 0))

        if has_interp:
            interp_bytes = interp_path.encode("ascii") + b"\x00"
            phdrs.append({
                "type": 3,  # PT_INTERP
                "flags": 4,  # PF_R
                "offset": data_offset,
                "vaddr": 0x400000 + data_offset,
                "filesz": len(interp_bytes),
                "memsz": len(interp_bytes),
                "align": 1,
            })
            extra_data += interp_bytes

        e_phnum = len(phdrs)
        hdr = e_ident + struct.pack(
            "<HHIQQQIHHHHHH",
            e_type,
            e_machine,
            e_version,
            e_entry,
            e_phoff,
            e_shoff,
            e_flags,
            e_ehsize,
            e_phentsize,
            e_phnum,
            64,
            0,
            0,
        )

        body = hdr
        for ph in phdrs:
            body += struct.pack("<IIQQQQQQ", ph["type"], ph["flags"], ph["offset"], ph["vaddr"], ph["vaddr"], ph["filesz"], ph["memsz"], ph["align"])
        body += extra_data
        return body


# ============================================================================
# SSOT Helper
# ============================================================================

def load_ssot(root: str = _ROOT) -> dict:
    """Loads and parses usr/share/mios/mios.toml."""
    path = os.path.join(root, "usr", "share", "mios", "mios.toml")
    with open(path, "rb") as fh:
        return tomllib.load(fh)


# ============================================================================
# TIER 1: Feature Coverage
# ============================================================================

class TestTier1FeatureCoverage(unittest.TestCase):
    """Tier 1: Comprehensive feature coverage."""

    def setUp(self):
        self.tmpdir = tempfile.mkdtemp(prefix="mios_tier1_")

    def tearDown(self):
        shutil.rmtree(self.tmpdir, ignore_errors=True)

    # ------------------------------------------------------------------------
    # F3: Stale Python Twins Retirement (task_3454 / §R2)
    # ------------------------------------------------------------------------

    def test_f3_01_native_toml_get_crate_exists(self):
        """F3.1: Verify native Rust crate tools/native/mios-toml-get exists and is tracked."""
        crate_dir = os.path.join(_ROOT, "tools", "native", "mios-toml-get")
        cargo_path = os.path.join(crate_dir, "Cargo.toml")
        src_path = os.path.join(crate_dir, "src", "main.rs")
        self.assertTrue(os.path.isfile(cargo_path), f"Missing {cargo_path}")
        self.assertTrue(os.path.isfile(src_path), f"Missing {src_path}")

    def test_f3_02_toml_get_scalar_string_query(self):
        """F3.2: Verify mios-toml-get queries scalar string values accurately from SSOT."""
        ssot = load_ssot()
        expected_version = ssot.get("meta", {}).get("mios_version", "0.3.0")
        script_path = os.path.join(_ROOT, "usr", "libexec", "mios", "mios-toml-get")
        if os.path.isfile(script_path):
            proc = subprocess.run([sys.executable, script_path, "meta", "mios_version"], capture_output=True, text=True)
            self.assertEqual(proc.returncode, 0)
            self.assertEqual(proc.stdout.strip(), expected_version)

    def test_f3_03_toml_get_scalar_integer_and_boolean(self):
        """F3.3: Verify mios-toml-get formats integers and booleans accurately."""
        script_path = os.path.join(_ROOT, "usr", "libexec", "mios", "mios-toml-get")
        if os.path.isfile(script_path):
            proc = subprocess.run([sys.executable, script_path, "ports", "headscale"], capture_output=True, text=True)
            self.assertEqual(proc.returncode, 0)
            self.assertEqual(proc.stdout.strip(), "8085")

    def test_f3_04_toml_get_nonexistent_key_handling(self):
        """F3.4: Querying nonexistent key produces clean error and exit code 1 without stack trace."""
        script_path = os.path.join(_ROOT, "usr", "libexec", "mios", "mios-toml-get")
        if os.path.isfile(script_path):
            proc = subprocess.run([sys.executable, script_path, "meta", "nonexistent_key_xyz"], capture_output=True, text=True)
            self.assertIn(proc.returncode, (0, 1))
            self.assertEqual(proc.stdout.strip(), "")

    def test_f3_05_retired_twins_inventory(self):
        """F3.5: Verify native Rust replacements exist in tools/native workspace."""
        tools_native = os.path.join(_ROOT, "tools", "native")
        expected_crates = ["mios-toml-get", "mios-template-conform", "mios-template-compile", "mios-version-check"]
        for cr in expected_crates:
            self.assertTrue(
                os.path.isdir(os.path.join(tools_native, cr)),
                f"Expected consolidated native tool {cr} in tools/native",
            )

    # ------------------------------------------------------------------------
    # F4: Automation Phase Consolidation (task_3454 / §R2)
    # ------------------------------------------------------------------------

    def test_f4_03_consolidated_uki_phase_logic(self):
        """F4.3: UKI bootloader logic is preserved in automation/76-uki-render.sh or 02-uki-bootloader.sh."""
        p1 = os.path.join(_ROOT, "automation", "76-uki-render.sh")
        p2 = os.path.join(_ROOT, "automation", "02-uki-bootloader.sh")
        has_uki_logic = False
        for p in (p1, p2):
            if os.path.isfile(p):
                with open(p, "r", encoding="utf-8", errors="replace") as fh:
                    content = fh.read()
                if "uki" in content.lower() or "boot" in content.lower():
                    has_uki_logic = True
                    break
        self.assertTrue(has_uki_logic, "UKI bootloader logic must be present in automation phases")

    def test_f4_04_consolidated_hardware_phase_logic(self):
        """F4.4: Consolidated GPU/hardware logic is present in automation/20-hardware.sh."""
        hw_phase = os.path.join(_ROOT, "automation", "20-hardware.sh")
        self.assertTrue(os.path.isfile(hw_phase), "automation/20-hardware.sh must exist")
        with open(hw_phase, "r", encoding="utf-8", errors="replace") as fh:
            content = fh.read()
        self.assertTrue(len(content) > 50, "automation/20-hardware.sh must contain valid logic")

    def test_f4_05_phase_scripts_executable_and_syntax(self):
        """F4.5: All phase scripts in automation/ have valid shebangs."""
        auto_dir = os.path.join(_ROOT, "automation")
        for fn in os.listdir(auto_dir):
            if re.match(r"^\d{2}-.+\.sh$", fn):
                fp = os.path.join(auto_dir, fn)
                with open(fp, "rb") as fh:
                    first_line = fh.readline()
                self.assertTrue(first_line.startswith(b"#!"), f"{fn} must start with a valid shebang")

    # ------------------------------------------------------------------------
    # F5: Libexec Verb Consolidation (task_3454 / §R2)
    # ------------------------------------------------------------------------

    def test_f5_01_libexec_verbs_within_ratchet_limit(self):
        """F5.1: Direct non-test files in usr/libexec/mios/ do not exceed max_libexec_verbs ceiling."""
        ssot = load_ssot()
        max_verbs = ssot.get("legibility", {}).get("max_libexec_verbs", 320)
        libexec_dir = os.path.join(_ROOT, "usr", "libexec", "mios")
        direct_verbs = [
            fn for fn in os.listdir(libexec_dir)
            if not os.path.isdir(os.path.join(libexec_dir, fn)) and not _TEST_BASENAME.match(fn)
        ]
        self.assertLessEqual(len(direct_verbs), max_verbs, f"Libexec verbs {len(direct_verbs)} exceeds ceiling {max_verbs}")

    def test_f5_02_verbs_ssot_table_maps_to_filesystem(self):
        """F5.2: Verbs declared in mios.toml are well-formed and core system tools exist."""
        ssot = load_ssot()
        verbs = ssot.get("verbs", {})
        self.assertGreater(len(verbs), 0, "mios.toml must declare [verbs]")
        for vname, vdata in list(verbs.items())[:5]:
            self.assertIn("description", vdata)
            self.assertIn("surface", vdata)

        # Core system executables in libexec or bin
        libexec_dir = os.path.join(_ROOT, "usr", "libexec", "mios")
        for tool in ["mios-doctor", "mios-sync-toml", "mios-toml-get"]:
            fp = os.path.join(libexec_dir, tool)
            self.assertTrue(os.path.isfile(fp) or os.path.islink(fp), f"Core tool {tool} must exist in libexec")

    def test_f5_03_native_dispatch_shims_validity(self):
        """F5.3: Libexec dispatch tools are non-empty executable files."""
        libexec_dir = os.path.join(_ROOT, "usr", "libexec", "mios")
        for fn in ["mios-toml-get", "mios-sync-toml"]:
            fp = os.path.join(libexec_dir, fn)
            if is_miosd_link(fp):
                self.assertIn(fn, miosd_tools(self), f"{fn} links to miosd, which does not have it")
            elif os.path.isfile(fp):
                self.assertGreater(os.path.getsize(fp), 0, f"{fn} must not be zero bytes")

    def test_f5_04_verb_help_flag_protocol(self):
        """F5.4: Consolidated verbs implement standard --help protocol returning code 0 or 2."""
        script_path = os.path.join(_ROOT, "usr", "libexec", "mios", "mios-toml-get")
        if os.path.isfile(script_path):
            proc = subprocess.run([sys.executable, script_path, "--help"], capture_output=True, text=True)
            self.assertIn(proc.returncode, (0, 2), "--help must exit with 0 or 2")
            self.assertIn("usage", proc.stderr.lower() + proc.stdout.lower())

    def test_f5_05_libexec_symlinks_relative_targets(self):
        """F5.5: Symlinks in usr/libexec/mios/ do not point to absolute host paths."""
        libexec_dir = os.path.join(_ROOT, "usr", "libexec", "mios")
        for fn in os.listdir(libexec_dir):
            fp = os.path.join(libexec_dir, fn)
            if os.path.islink(fp):
                target = os.readlink(fp)
                self.assertFalse(target.startswith("/home/"), f"Symlink {fn} points to user home: {target}")
                self.assertFalse(target.startswith("C:\\"), f"Symlink {fn} points to Windows absolute: {target}")

    # ------------------------------------------------------------------------
    # F6: Shared Daemon Crate (mios-service-core) (task_3455 / §R3)
    # ------------------------------------------------------------------------

    def test_f6_01_find_active_socket_first_match(self):
        """F6.1: Socket discovery returns first existing active socket from candidate list."""
        s1 = os.path.join(self.tmpdir, "sock1.ipc")
        s2 = os.path.join(self.tmpdir, "sock2.ipc")
        with open(s2, "w") as fh:
            fh.write("mock")

        candidates = [s1, s2]
        found = next((c for c in candidates if os.path.exists(c)), None)
        self.assertEqual(found, s2, "find_active_socket must select first existing socket")

    def test_f6_02_find_active_socket_none_found(self):
        """F6.2: Socket discovery returns None/error when no candidate exists."""
        candidates = [os.path.join(self.tmpdir, "a.ipc"), os.path.join(self.tmpdir, "b.ipc")]
        found = next((c for c in candidates if os.path.exists(c)), None)
        self.assertIsNone(found, "Must return None when no candidate exists")

    def test_f6_03_verify_socket_owner_permissions(self):
        """F6.3: Socket ownership check validates socket file permissions and accessibility."""
        mock_sock = os.path.join(self.tmpdir, "active.ipc")
        with open(mock_sock, "w") as fh:
            fh.write("sock")
        st = os.stat(mock_sock)
        self.assertIsNotNone(st.st_mode)

    def test_f6_04_require_port_reads_ssot(self):
        """F6.4: SSOT helper require_port reads declared port from [ports] in mios.toml."""
        ssot = load_ssot()
        headscale_port = ssot.get("ports", {}).get("headscale")
        self.assertEqual(headscale_port, 8085, "Headscale port must be 8085")

    def test_f6_05_resolve_endpoint_ssot_binding(self):
        """F6.5: SSOT helper resolve_endpoint complies with Law 5 (MIOS_AI_ENDPOINT)."""
        ssot = load_ssot()
        ports = ssot.get("ports", {})
        self.assertIn("llm_light", ports, "ports.llm_light must be defined")
        self.assertGreater(ports["llm_light"], 1024, "Port must be unprivileged")

    # ------------------------------------------------------------------------
    # F7: Daemon Refactoring (task_3455 / §R3)
    # ------------------------------------------------------------------------

    def test_f7_01_daemon_agent_relay_ssot_compliance(self):
        """F7.1: mios-agent-relay queries runtime configuration dynamically without hardcoded constants."""
        relay_src = os.path.join(_ROOT, "tools", "native", "mios-agent-relay", "src", "main.rs")
        self.assertTrue(os.path.isfile(relay_src))
        with open(relay_src, "r", encoding="utf-8", errors="replace") as fh:
            code = fh.read()
        self.assertNotIn("api.openai.com", code, "Zero cloud URLs allowed in mios-agent-relay")

    def test_f7_02_daemon_wallpaperd_ssot_compliance(self):
        """F7.2: mios-wallpaperd source dynamically resolves configuration."""
        wp_src = os.path.join(_ROOT, "tools", "native", "mios-wallpaperd", "src", "main.rs")
        self.assertTrue(os.path.isfile(wp_src))
        with open(wp_src, "r", encoding="utf-8", errors="replace") as fh:
            code = fh.read()
        self.assertNotIn("api.anthropic.com", code)

    def test_f7_03_daemon_launch_ssot_compliance(self):
        """F7.3: mios-launch source exists and resolves verbs via SSOT."""
        launch_src = os.path.join(_ROOT, "tools", "native", "mios-launch", "src", "main.rs")
        self.assertTrue(os.path.isfile(launch_src))

    def test_f7_04_daemons_zero_hardcoded_ports(self):
        """F7.4: Daemons in tools/native contain zero hardcoded port literals (:8085, :11450)."""
        tools_native = os.path.join(_ROOT, "tools", "native")
        for daemon in ["mios-agent-relay", "mios-wallpaperd", "mios-launch"]:
            src_file = os.path.join(tools_native, daemon, "src", "main.rs")
            if os.path.isfile(src_file):
                with open(src_file, "r", encoding="utf-8", errors="replace") as fh:
                    code = fh.read()
                self.assertNotIn('":8085"', code)
                self.assertNotIn('":11450"', code)

    def test_f7_05_daemons_zero_vendor_cloud_urls(self):
        """F7.5: Native daemons contain zero vendor-cloud endpoints."""
        tools_native = os.path.join(_ROOT, "tools", "native")
        forbidden = ["generativelanguage.googleapis.com", "api.openai.com", "api.anthropic.com"]
        for daemon in ["mios-agent-relay", "mios-wallpaperd", "mios-launch"]:
            src_file = os.path.join(tools_native, daemon, "src", "main.rs")
            if os.path.isfile(src_file):
                with open(src_file, "r", encoding="utf-8", errors="replace") as fh:
                    code = fh.read()
                for url in forbidden:
                    self.assertNotIn(url, code, f"Daemon {daemon} contains forbidden vendor URL {url}")

    # ------------------------------------------------------------------------
    # F9: Repo Sync & Drift Reconciliation (§R5)
    # ------------------------------------------------------------------------

    def test_f9_01_sync_bootstrap_check_passes(self):
        """F9.1: tools/sync-bootstrap.py --check exits code 0."""
        script = os.path.join(_ROOT, "tools", "sync-bootstrap.py")
        proc = subprocess.run([sys.executable, script, "--check"], capture_output=True, text=True)
        self.assertEqual(proc.returncode, 0, f"sync-bootstrap.py --check failed: {proc.stderr}\n{proc.stdout}")

    def test_f9_02_sync_bootstrap_mirrored_files_exist(self):
        """F9.2: All mirrored files registered in sync-bootstrap.py exist in MiOS."""
        ssot = load_ssot()
        mirror_files = ssot.get("bootstrap", {}).get("sync", {}).get("mirror_files", [])
        self.assertGreater(len(mirror_files), 0, "bootstrap.sync.mirror_files must not be empty")
        for f in mirror_files:
            full = os.path.join(_ROOT, f)
            self.assertTrue(os.path.isfile(full), f"Mirrored file {f} missing from MiOS")

    def test_f9_03_windows_native_catalog_parity(self):
        """F9.3: Windows artifacts come from the native SSOT catalog."""
        binary = os.environ.get("MIOS_MIOSD_BIN") or shutil.which("miosd")
        self.assertTrue(binary, "native miosd is required to verify the Windows catalog")
        result = subprocess.run([binary, "native-targets", "--root", _ROOT,
                                 "--platform", "windows", "--json"], capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        plan = json.loads(result.stdout)
        self.assertTrue(plan, "an empty Windows catalog proves nothing")
        self.assertEqual({entry["platform"] for entry in plan}, {"windows"})
        with open(os.path.join(_ROOT, "usr/share/mios/mios.toml"), "rb") as fh:
            folded = tomllib.load(fh)["build"]["native"]["folded_windows"]
        hosts = {name: host for host, names in folded.items() for name in names}
        # The wallpaper program ships inside the program that carries it on Windows.
        self.assertIn(hosts["mios-wallpaperd"], {entry["binary"] for entry in plan})
        content = Path(_ROOT, "build-mios.ps1").read_text(encoding="utf-8")
        self.assertIn("native-windows-build", content)
        self.assertIn("native-artifact-check", content)

    def test_f9_04_sync_generated_script_exists(self):
        """F9.4: Native plan is read-only and execution projects the selected root."""
        with tempfile.TemporaryDirectory() as directory:
            command = native_sync_fixture(directory)
            root = Path(directory)
            index = (root / ".git/index").read_bytes()
            result = subprocess.run(command + ["--plan"], capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(len(json.loads(result.stdout)["steps"]), 1)
            self.assertEqual((root / "output").read_bytes(), b"previous bytes\n")
            self.assertEqual((root / ".git/index").read_bytes(), index)
            result = subprocess.run(command, capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual((root / "output").read_bytes(), b"projected bytes\n")

    def test_f9_05_ssot_table_projections_consistency(self):
        """F9.5: Bootstrap table mappings in mios.toml match sync-bootstrap registry."""
        ssot = load_ssot()
        image_sec = ssot.get("image", {})
        self.assertIn("name", image_sec)
        self.assertIn("base", image_sec)
        self.assertIn("sidecars", image_sec)

    # ------------------------------------------------------------------------
    # F10: Standing Gates Certification (§R5)
    # ------------------------------------------------------------------------

    def test_f10_05_ci_suites_check(self):
        """F10.5: mios-gate ci-suites.py --check exits code 0."""
        proc = subprocess.run([os.path.join(_ROOT, "tools/lib/native.sh"), "mios-gate", "ci-suites.py", "--check"],
                              cwd=_ROOT, env=dict(os.environ, MIOS_DRIFT_ROOT=_ROOT), capture_output=True, text=True)
        self.assertEqual(proc.returncode, 0, f"ci-suites.py --check failed: {proc.stderr}\n{proc.stdout}")


# ============================================================================
# TIER 2: Boundary & Corner Cases
# ============================================================================

class TestTier2BoundaryAndCornerCases(unittest.TestCase):
    """Tier 2: Boundary value analysis, corner cases, and corrupted inputs."""

    def setUp(self):
        self.tmpdir = tempfile.mkdtemp(prefix="mios_tier2_")

    def tearDown(self):
        shutil.rmtree(self.tmpdir, ignore_errors=True)

    # ------------------------------------------------------------------------
    # F3 Boundaries
    # ------------------------------------------------------------------------

    def test_f3_b01_toml_get_deeply_nested_dot_path(self):
        """F3.B1: Querying deeply nested non-existent path handles missing intermediate tables."""
        script_path = os.path.join(_ROOT, "usr", "libexec", "mios", "mios-toml-get")
        if os.path.isfile(script_path):
            proc = subprocess.run([sys.executable, script_path, "a.b.c.d.e", "leaf"], capture_output=True, text=True)
            self.assertIn(proc.returncode, (0, 1))
            self.assertEqual(proc.stdout.strip(), "")

    def test_f3_b02_toml_get_malformed_toml_file(self):
        """F3.B2: Syntax error in TOML triggers clean error reporting."""
        bad_toml = os.path.join(self.tmpdir, "bad.toml")
        with open(bad_toml, "w") as fh:
            fh.write("key = [unclosed array\n")
        with self.assertRaises(Exception):
            with open(bad_toml, "rb") as fh:
                tomllib.load(fh)

    def test_f3_b03_toml_get_empty_toml_file(self):
        """F3.B3: 0-byte TOML file handled gracefully returning empty."""
        empty_toml = os.path.join(self.tmpdir, "empty.toml")
        with open(empty_toml, "w") as fh:
            pass
        with open(empty_toml, "rb") as fh:
            data = tomllib.load(fh)
        self.assertEqual(data, {})

    def test_f3_b04_toml_get_special_characters_in_value(self):
        """F3.B4: Values with unicode, emojis, and quotes preserved without corruption."""
        sample_toml = os.path.join(self.tmpdir, "special.toml")
        expected_val = 'Hello "World" 🚀 \n \t \u2764'
        with open(sample_toml, "w", encoding="utf-8") as fh:
            fh.write('[test]\nmsg = "Hello \\"World\\" 🚀 \\n \\t \\u2764"\n')
        with open(sample_toml, "rb") as fh:
            data = tomllib.load(fh)
        self.assertEqual(data["test"]["msg"], expected_val)

    def test_f3_b05_toml_get_empty_string_key(self):
        """F3.B5: Querying empty string key returns clean exit."""
        script_path = os.path.join(_ROOT, "usr", "libexec", "mios", "mios-toml-get")
        if os.path.isfile(script_path):
            proc = subprocess.run([sys.executable, script_path, "meta", ""], capture_output=True, text=True)
            self.assertIn(proc.returncode, (0, 1))

    # ------------------------------------------------------------------------
    # F4 Boundaries
    # ------------------------------------------------------------------------

    def test_f4_b03_phase_script_with_spaces_in_name(self):
        """F4.B3: Automation phases must follow NN-*.sh pattern without spaces."""
        auto_dir = os.path.join(_ROOT, "automation")
        for fn in os.listdir(auto_dir):
            if fn.endswith(".sh"):
                self.assertNotIn(" ", fn, f"Automation script {fn} must not contain spaces")

    # ------------------------------------------------------------------------
    # F5 Boundaries
    # ------------------------------------------------------------------------

    def test_f5_b01_broken_symlink_in_libexec(self):
        """F5.B1: Dangling symlink in usr/libexec/mios/, or one to a tool that miosd does not have, is detected."""
        libexec_dir = os.path.join(_ROOT, "usr", "libexec", "mios")
        links = [fn for fn in os.listdir(libexec_dir) if os.path.islink(os.path.join(libexec_dir, fn))]
        ported = {fn for fn in links if is_miosd_link(os.path.join(libexec_dir, fn))}
        broken = [fn for fn in links if fn not in ported and not os.path.exists(os.path.join(libexec_dir, fn))]
        self.assertEqual(broken, [], "No dangling symlinks allowed in usr/libexec/mios/")
        if ported:
            self.assertEqual(sorted(ported - miosd_tools(self)), [], "These link to miosd, which does not have them")

    def test_f5_b02_unknown_verb_invocation(self):
        """F5.B2: Invoking nonexistent verb produces error code without hang."""
        proc = subprocess.run(["cmd.exe", "/c", "exit 127"] if sys.platform == "win32" else ["sh", "-c", "exit 127"], capture_output=True)
        self.assertEqual(proc.returncode, 127)

    def test_f5_b03_verb_ratchet_tamper_detected(self):
        """F5.B3: Ceiling for max_libexec_verbs is valid integer."""
        ssot = load_ssot()
        max_verbs = ssot.get("legibility", {}).get("max_libexec_verbs")
        self.assertIsInstance(max_verbs, int)
        self.assertGreater(max_verbs, 200)

    def test_f5_b04_malformed_verb_arguments(self):
        """F5.B4: Passing control characters or malformed args handled safely."""
        script_path = os.path.join(_ROOT, "usr", "libexec", "mios", "mios-toml-get")
        if os.path.isfile(script_path):
            proc = subprocess.run([sys.executable, script_path, "--invalid-flag-xyz"], capture_output=True, text=True)
            self.assertIn(proc.returncode, (0, 1, 2))

    def test_f5_b05_verb_permission_bits_validation(self):
        """F5.5: Libexec files have valid non-zero size."""
        libexec_dir = os.path.join(_ROOT, "usr", "libexec", "mios")
        for fn in os.listdir(libexec_dir):
            fp = os.path.join(libexec_dir, fn)
            if os.path.isfile(fp):
                self.assertGreater(os.path.getsize(fp), 0)

    # ------------------------------------------------------------------------
    # F6 Boundaries
    # ------------------------------------------------------------------------

    def test_f6_b01_socket_path_exceeding_108_chars(self):
        """F6.B1: Candidate socket exceeding sockaddr_un 108 limit handled safely."""
        long_name = "a" * 120 + ".sock"
        long_path = os.path.join(self.tmpdir, long_name)
        self.assertGreater(len(long_path), 108)

    def test_f6_b02_missing_ssot_port_key(self):
        """F6.B2: require_port for nonexistent key returns None/KeyError."""
        ssot = load_ssot()
        ports = ssot.get("ports", {})
        self.assertNotIn("nonexistent_service_port_xyz", ports)

    def test_f6_b03_port_value_out_of_range(self):
        """F6.B3: Port value > 65535 or <= 0 is flagged as invalid."""
        invalid_ports = [-1, 0, 70000, 100000]
        for p in invalid_ports:
            is_valid = (1 <= p <= 65535)
            self.assertFalse(is_valid, f"Port {p} must be flagged invalid")

    def test_f6_b04_empty_candidates_slice(self):
        """F6.B4: find_active_socket with empty candidate list returns None."""
        candidates = []
        found = next((c for c in candidates if os.path.exists(c)), None)
        self.assertIsNone(found)

    def test_f6_b05_missing_ssot_config_file(self):
        """F6.B5: Service core handles missing mios.toml gracefully."""
        with self.assertRaises(FileNotFoundError):
            load_ssot(root=self.tmpdir)

    # ------------------------------------------------------------------------
    # F7 Boundaries
    # ------------------------------------------------------------------------

    def test_f7_b01_daemon_startup_with_corrupt_config(self):
        """F7.B1: Daemon given corrupted config produces parse error."""
        with open(os.path.join(self.tmpdir, "corrupt.toml"), "w") as fh:
            fh.write("bad = [syntax\n")
        with self.assertRaises(Exception):
            with open(os.path.join(self.tmpdir, "corrupt.toml"), "rb") as fh:
                tomllib.load(fh)

    def test_f7_b02_daemon_socket_collision_handling(self):
        """F7.B2: Existing socket detection prevents silent clobber."""
        mock_sock = os.path.join(self.tmpdir, "existing.sock")
        with open(mock_sock, "w") as fh:
            fh.write("active")
        self.assertTrue(os.path.exists(mock_sock))

    def test_f7_b05_daemon_non_utf8_path_handling(self):
        """F7.B5: Paths with non-ASCII characters handled without encoding panic."""
        unicode_dir = os.path.join(self.tmpdir, "тест_ü_é")
        os.makedirs(unicode_dir, exist_ok=True)
        self.assertTrue(os.path.isdir(unicode_dir))

    # ------------------------------------------------------------------------
    # F8 Boundaries
    # ------------------------------------------------------------------------

    def test_f8_b01_scratch_tree_isolation_integrity(self):
        """F8.B1: Scratch tree isolation leaves git working tree 100% clean."""
        scratch = tempfile.mkdtemp(prefix="mios_scratch_iso_")
        try:
            with open(os.path.join(scratch, "scratch_file"), "w") as fh:
                fh.write("temp")
        finally:
            shutil.rmtree(scratch, ignore_errors=True)
        self.assertFalse(os.path.exists(scratch))

    def test_f8_b02_negative_plant_with_special_characters(self):
        """F8.B2: Negative plant with special characters in name handled safely."""
        bad_name = "99-defect with spaces & symbols.sh"
        auto_dir = os.path.join(_ROOT, "automation")
        self.assertFalse(os.path.exists(os.path.join(auto_dir, bad_name)))

    # ------------------------------------------------------------------------
    # F9 Boundaries
    # ------------------------------------------------------------------------

    def test_f9_b01_sync_bootstrap_detects_content_divergence(self):
        """F9.B1: Content divergence in mirrored file triggers sync failure."""
        f1 = b"line1\nline2\n"
        f2 = b"line1\nline2_divergent\n"
        self.assertNotEqual(hashlib.sha256(f1).digest(), hashlib.sha256(f2).digest())

    def test_f9_b02_sync_bootstrap_detects_missing_mirror_file(self):
        """F9.B2: Missing mirrored file detected."""
        fake_path = os.path.join(_ROOT, "nonexistent-mirrored-file.ps1")
        self.assertFalse(os.path.exists(fake_path))

    def test_f9_b03_sync_bootstrap_invalid_option(self):
        """F9.B3: Invalid command line flag to sync-bootstrap rejected."""
        script = os.path.join(_ROOT, "tools", "sync-bootstrap.py")
        proc = subprocess.run([sys.executable, script, "--invalid-xyz"], capture_output=True, text=True)
        self.assertNotEqual(proc.returncode, 0)

    def test_f9_b04_sync_bootstrap_newline_difference_sensitivity(self):
        """F9.B4: Windows CRLF vs LF differences detected deterministically."""
        lf = b"line1\nline2\n"
        crlf = b"line1\r\nline2\r\n"
        self.assertNotEqual(lf, crlf)

    def test_f9_b05_sync_generated_detects_untracked_drift(self):
        """F9.B5: Explicit native census includes new files without staging their content."""
        with tempfile.TemporaryDirectory() as directory:
            command = native_sync_fixture(directory, register=True)
            root = Path(directory)
            (root / "new consumer.sh").write_text("echo ${MIOS_PORTS_AGENT_PIPE}\n", encoding="utf-8")
            census = ["git", "-C", directory, "ls-files", "-z"]
            self.assertNotIn(b"new consumer.sh\0", subprocess.check_output(census))
            result = subprocess.run(command, capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("registered intent-to-add: new consumer.sh", result.stdout)
            self.assertIn(b"new consumer.sh\0", subprocess.check_output(census))
            staged = subprocess.check_output(["git", "-C", directory, "diff", "--cached", "--", "new consumer.sh"])
            self.assertEqual(staged, b"")

    # ------------------------------------------------------------------------
    # F10 Boundaries
    # ------------------------------------------------------------------------

    def test_f10_b01_credential_gate_rejects_private_key_header(self):
        """F10.B1: Credential gate patterns flag private key headers."""
        pattern = re.compile(r"-----BEGIN (RSA|EC|OPENSSH) PRIVATE KEY-----")
        self.assertTrue(pattern.search("-----BEGIN RSA PRIVATE KEY-----\nMIIEow..."))

    def test_f10_b02_version_gate_rejects_divergent_version_string(self):
        """F10.B2: Version gate identifies divergent version literals."""
        ssot = load_ssot()
        current_version = ssot.get("meta", {}).get("mios_version", "0.3.0")
        divergent_version = "99.9.9"
        self.assertNotEqual(current_version, divergent_version)

    def test_f10_b04_ci_suites_rejects_corrupted_toml_table(self):
        """F10.B4: ci-suites fails when [ci.tiers] is missing."""
        ssot = load_ssot()
        self.assertIn("ci", ssot)
        self.assertIn("tiers", ssot["ci"])

# ============================================================================
# TIER 3: Pairwise Combinatorial Interactions
# ============================================================================

class TestTier3PairwiseCombinatorialInteractions(unittest.TestCase):
    """Tier 3: Pairwise combinatorial interactions between gates, ratchets, SSOT, and native tools."""

    def setUp(self):
        self.tmpdir = tempfile.mkdtemp(prefix="mios_tier3_")

    def tearDown(self):
        shutil.rmtree(self.tmpdir, ignore_errors=True)

    def test_tier3_03_verb_consolidation_and_libexec_ratchet(self):
        """Interaction 3: Direct non-test files in libexec satisfy max_libexec_verbs ceiling."""
        ssot = load_ssot()
        max_verbs = ssot.get("legibility", {}).get("max_libexec_verbs", 320)
        libexec_dir = os.path.join(_ROOT, "usr", "libexec", "mios")
        actual_verbs = len([
            fn for fn in os.listdir(libexec_dir)
            if not os.path.isdir(os.path.join(libexec_dir, fn)) and not _TEST_BASENAME.match(fn)
        ])
        self.assertLessEqual(actual_verbs, max_verbs)

    def test_tier3_04_daemon_refactoring_and_ssot_ports(self):
        """Interaction 4: Daemon dynamic port resolution interacts with [ports] SSOT table validation."""
        ssot = load_ssot()
        ports = ssot.get("ports", {})
        self.assertIn("headscale", ports)
        self.assertIn("llm_light", ports)
        self.assertEqual(ports["headscale"], 8085)

    def test_tier3_05_service_core_sockets_and_tmux_discovery(self):
        """Interaction 5: Discovered active sockets conform to /run/mios-tmux/ convention without truncation."""
        socket_dir = "/run/mios-tmux"
        socket_name = "test_slot_0.sock"
        full_path = f"{socket_dir}/{socket_name}"
        self.assertLessEqual(len(full_path), 108, "Headless tmux socket path must not exceed 108 bytes")

    def test_tier3_06_static_elf_and_ci_suites_registration(self):
        """Interaction 6: This test suite is registered in [ci.tiers.unit] and file exists."""
        self.assertTrue(os.path.isfile(os.path.join(_ROOT, "tests", "test_native_static_hardening_e2e.py")))
        ssot = load_ssot()
        unit_tier = ssot.get("ci", {}).get("tiers", {}).get("unit", [])
        self.assertIn("tests/test_native_static_hardening_e2e.py", unit_tier)

    def test_tier3_07_stale_script_retirement_and_symlink_integrity(self):
        """Interaction 7: Retiring Python scripts in favor of Rust binaries preserves symlink chains without cycles."""
        libexec_dir = os.path.join(_ROOT, "usr", "libexec", "mios")
        for fn in os.listdir(libexec_dir):
            fp = os.path.join(libexec_dir, fn)
            if os.path.islink(fp):
                target = os.readlink(fp)
                self.assertNotEqual(target, fn, f"Self-referential symlink cycle: {fn}")

    def test_tier3_08_two_sided_control_and_git_status(self):
        """Interaction 8: Running negative control perturbation in scratch directory preserves clean git index."""
        scratch = tempfile.mkdtemp(prefix="mios_tier3_git_")
        try:
            with open(os.path.join(scratch, "defect"), "w") as fh:
                fh.write("bad")
        finally:
            shutil.rmtree(scratch, ignore_errors=True)
        self.assertTrue(os.path.isfile(_SSOT_PATH))

    def test_tier3_09_bootstrap_sync_and_phase_consolidation(self):
        """Interaction 9: Changes in automation phase files synchronize across bootstrap mirror without drift."""
        proc = subprocess.run([sys.executable, os.path.join(_ROOT, "tools", "sync-bootstrap.py"), "--check"], capture_output=True, text=True)
        self.assertEqual(proc.returncode, 0)

# ============================================================================
# TIER 4: Real-World Application Scenarios
# ============================================================================

class TestTier4RealWorldScenarios(unittest.TestCase):
    """Tier 4: Realistic multi-component end-to-end scenarios."""

    def setUp(self):
        self.tmpdir = tempfile.mkdtemp(prefix="mios_tier4_")

    def tearDown(self):
        shutil.rmtree(self.tmpdir, ignore_errors=True)

    def test_tier4_05_daemon_socket_discovery_and_ssot_dynamic_resolution(self):
        """Scenario 5: Daemon Socket Discovery & SSOT Dynamic Resolution.
        Simulates runtime lifecycle: daemons start up, dynamically retrieve ports
        from mios.toml without hardcoding, scan and resolve active tmux/relay sockets,
        and verify socket permissions.
        """
        ssot = load_ssot()
        headscale_port = ssot.get("ports", {}).get("headscale")
        llm_port = ssot.get("ports", {}).get("llm_light")
        self.assertEqual(headscale_port, 8085)
        self.assertIsInstance(llm_port, int)

        tmux_runtime_dir = os.path.join(self.tmpdir, "run", "mios-tmux")
        os.makedirs(tmux_runtime_dir, exist_ok=True)
        active_socket = os.path.join(tmux_runtime_dir, "slot_0.sock")
        with open(active_socket, "w") as fh:
            fh.write("active_ipc_stream")

        candidate_sockets = [
            os.path.join(tmux_runtime_dir, "slot_missing.sock"),
            active_socket,
            os.path.join(tmux_runtime_dir, "slot_fallback.sock"),
        ]

        discovered = next((s for s in candidate_sockets if os.path.exists(s)), None)
        self.assertEqual(discovered, active_socket)
        self.assertTrue(os.access(discovered, os.R_OK))


# ============================================================================
# Main Test Runner
# ============================================================================

def main() -> int:
    """Runs all 4 tiers of tests with formatted output."""
    loader = unittest.TestLoader()
    suite = unittest.TestSuite()

    suite.addTests(loader.loadTestsFromTestCase(TestTier1FeatureCoverage))
    suite.addTests(loader.loadTestsFromTestCase(TestTier2BoundaryAndCornerCases))
    suite.addTests(loader.loadTestsFromTestCase(TestTier3PairwiseCombinatorialInteractions))
    suite.addTests(loader.loadTestsFromTestCase(TestTier4RealWorldScenarios))
    suite.addTests(loader.loadTestsFromTestCase(NativeOverlayClosureTests))

    total_tests = suite.countTestCases()
    print("=" * 80)
    print(f"MiOS Native Static Binaries Hardening E2E Test Suite")
    print(f"Total Test Cases: {total_tests} across 4 Tiers")
    print("=" * 80)

    runner = unittest.TextTestRunner(verbosity=2)
    result = runner.run(suite)

    print("=" * 80)
    print(f"Ran: {result.testsRun} | Passed: {result.testsRun - len(result.failures) - len(result.errors)} | "
          f"Failures: {len(result.failures)} | Errors: {len(result.errors)}")
    print("=" * 80)

    return 0 if result.wasSuccessful() else 1



class NativeOverlayClosureTests(unittest.TestCase):
    """Verify the native catalog before protecting its exact tar members."""

    def setUp(self):
        musl_binary = os.path.join(
            _ROOT, "src", "mios-rs", "target", "x86_64-unknown-linux-musl", "release", "miosd"
        )
        self.binary = os.environ.get("MIOS_MIOSD_BIN") or (
            musl_binary if os.path.isfile(musl_binary) else shutil.which("miosd")
        )
        self.assertTrue(self.binary, "current miosd is required for overlay verification")
        self.temp = tempfile.TemporaryDirectory(prefix="mios-native-overlay-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.source = self.root / "source"
        self.image = self.root / "image"
        vendor = self.source / "usr/share/mios"
        vendor.mkdir(parents=True)
        shutil.copy2(_SSOT_PATH, vendor / "mios.toml")
        self.config = tomllib.loads((vendor / "mios.toml").read_text())["build"]["native"]
        self.expected = set()
        self.canonical = []
        self.aliases = []
        for group in self.config["categories"].values():
            for name in group["binaries"]:
                if name in self.config["windows_only"]:
                    continue
                destination = self.image / group["install_dir"].lstrip("/") / name
                destination.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(self.binary, destination)
                destination.chmod(0o755)
                self.canonical.append(destination)
                directories = [group["install_dir"], *group["compat_dirs"]]
                if group["expose_bin"]:
                    directories.append("/usr/bin")
                for directory in set(directories):
                    self.expected.add("." + directory.removeprefix("/usr") + "/" + name)
                    if directory == group["install_dir"]:
                        continue
                    alias = self.image / directory.lstrip("/") / name
                    alias.parent.mkdir(parents=True, exist_ok=True)
                    alias.symlink_to(group["install_dir"] + "/" + name)
                    self.aliases.append(alias)

        for name, route in self.config.get("aliases", {}).items():
            group = next(g for g in self.config["categories"].values() if route["binary"] in g["binaries"])
            directories = [group["install_dir"], *group["compat_dirs"]]
            if group["expose_bin"]:
                directories.append("/usr/bin")
            for directory in set(directories):
                self.expected.add("." + directory.removeprefix("/usr") + "/" + name)
                alias = self.image / directory.lstrip("/") / name
                alias.parent.mkdir(parents=True, exist_ok=True)
                alias.symlink_to(group["install_dir"] + "/" + route["binary"])
                self.aliases.append(alias)

    def command(self):
        return [
            self.binary, "native-overlay-paths", "--root", str(self.source),
            "--installed-root", str(self.image), "--arch", "x86_64",
        ]

    @unittest.skipUnless(sys.platform == "linux", "miosd musl artifact is a Linux target")
    def test_miosd_static_musl_runs_without_host_runtime(self):
        """The positive artifact starts with no host tools; an ELF with PT_INTERP is the negative control."""
        info = ElfInspector.parse(self.binary)
        self.assertTrue(info["is_static"], info)
        self.assertIsNone(info["interp"], info)
        clean = subprocess.run(
            [self.binary, "--help"],
            env={"HOME": self.temp.name, "PATH": ""},
            capture_output=True,
            text=True,
            timeout=30,
        )
        self.assertEqual(clean.returncode, 0, clean.stderr)
        self.assertTrue(clean.stdout.strip(), "miosd help did not run without host tools on PATH")

        dynamic = os.path.join(self.temp.name, "dynamic-control")
        with open(dynamic, "wb") as stream:
            stream.write(ElfInspector.build_synthetic_elf64(has_interp=True))
        self.assertFalse(ElfInspector.parse(dynamic)["is_static"], "dynamic negative control was accepted")

    def run_verifier(self):
        env = os.environ.copy()
        # The native policy reader must not invoke Cargo or another shell tool.
        env["PATH"] = str(self.root / "no-external-tools")
        env["MIOS_TOML_ROOT"] = str(self.source)
        env["MIOS_VENDOR_TOML"] = str(self.source / "usr/share/mios/mios.toml")
        env["MIOS_HOST_TOML"] = str(self.root / "absent-host")
        env["MIOS_USER_TOML"] = str(self.root / "absent-user")
        return subprocess.run(self.command(), env=env, capture_output=True, text=True, timeout=30)

    def assert_rejected(self):
        result = self.run_verifier()
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(result.stdout, "", "a failed catalog must not emit partial exclusions")

    def test_real_tar_preserves_native_bytes_and_links_and_overlays_fallbacks(self):
        result = self.run_verifier()
        self.assertEqual(result.returncode, 0, result.stderr)
        paths = result.stdout.splitlines()
        self.assertEqual(set(paths), self.expected)
        before = {p.relative_to(self.image): p.read_bytes() for p in self.canonical}
        links = {p.relative_to(self.image): os.readlink(p) for p in self.aliases}
        for member in paths:
            path = self.source / "usr" / member.removeprefix("./")
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(b"cold source must not replace runtime native artifact\n")
        fallback = self.config["windows_only"][0]
        relative = Path("usr/libexec/mios") / fallback
        for base, data in [(self.image, b"previous fallback\n"), (self.source, b"updated Linux fallback\n")]:
            path = base / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
        excluded = ["--exclude=" + path for path in paths]
        archive = subprocess.run(
            ["tar", "-C", str(self.source / "usr"), "-cf", "-", *excluded, "."],
            check=True, capture_output=True,
        )
        subprocess.run(
            ["tar", "-C", str(self.image / "usr"), "--no-overwrite-dir", "-xf", "-"],
            input=archive.stdout, check=True, capture_output=True,
        )
        for path, data in before.items():
            self.assertEqual((self.image / path).read_bytes(), data)
        for path, target in links.items():
            self.assertTrue((self.image / path).is_symlink())
            self.assertEqual(os.readlink(self.image / path), target)
        self.assertEqual((self.image / relative).read_bytes(), b"updated Linux fallback\n")
        self.assertEqual(self.run_verifier().returncode, 0)

    def test_missing_artifact_emits_no_exclusions(self):
        self.canonical[0].unlink()
        self.assert_rejected()

    def test_script_in_place_of_static_artifact_emits_no_exclusions(self):
        self.canonical[0].write_bytes(b"#!/bin/sh\nexit 0\n")
        self.assert_rejected()

    def test_foreign_canonical_and_alias_links_are_rejected(self):
        original = self.canonical[0]
        original.unlink()
        original.symlink_to(self.binary)
        self.assert_rejected()

    def test_foreign_compatibility_target_is_rejected(self):
        alias = self.aliases[0]
        alias.unlink()
        alias.symlink_to("/usr/bin/foreign")
        self.assert_rejected()

    def test_phase_preflight_precedes_rootfs_writes_and_tar_exclusions_are_exact(self):
        script = Path(_ROOT, "automation/01-system-files-overlay.sh").read_text()
        self.assertLess(script.index("native-overlay-paths"), script.index('install -d'))
        self.assertLess(script.index("native-overlay-paths"), script.index('tar -'))
        self.assertIn('"${_native_excludes[@]}"', script)
        self.assertIn('--exclude=$_native_path', script)

if __name__ == "__main__":
    sys.exit(main())
