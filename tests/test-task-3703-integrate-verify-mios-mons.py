#!/usr/bin/env python3
# AI-hint: Installed-image acceptance for the native MiOS-Mons binary: SSOT category, static ELF, PTY launch, negatives.
# AI-related: usr/share/mios/mios.toml, tests/test-mios-mons-runtime.py, tools/native/mios-mons
"""Verify the installed MiOS-Mons executable against the [mons_install] SSOT table.

MIOS_MONS_BIN overrides the executable (default: install_dir/binary from the
SSOT). Everything runs with a scratch HOME in a private PTY.
"""
import fcntl, os, pty, select, shutil, struct, subprocess, tempfile, termios, time, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SSOT = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
CFG = SSOT.get("mons_install", {})
PT_INTERP, PT_DYNAMIC, DT_NEEDED = 3, 2, 1


def installed_path():
    env = os.environ.get("MIOS_MONS_BIN")
    if env:
        return Path(env)
    cat = SSOT["build"]["native"]["categories"][CFG["category"]]
    return Path(cat["install_dir"]) / CFG["binary"]


def check_static(path):
    """Raise ValueError unless path is a static ELF64 (no interpreter, no DT_NEEDED)."""
    path = Path(path)
    if not path.is_file() or not os.access(path, os.X_OK):
        raise ValueError(f"missing or non-executable: {path}")
    data = path.read_bytes()
    if data[:4] != b"\x7fELF" or data[4] != 2:
        raise ValueError("not an ELF64 executable")
    phoff, = struct.unpack_from("<Q", data, 32)
    phentsize, phnum = struct.unpack_from("<HH", data, 54)
    loads, dyn = [], None
    for i in range(phnum):
        t, _f, off, vaddr, _p, filesz, _m, _a = struct.unpack_from("<IIQQQQQQ", data, phoff + i * phentsize)
        if t == PT_INTERP:
            raise ValueError("dynamic linkage: PT_INTERP present")
        if t == 1:
            loads.append((vaddr, off, filesz))
        if t == PT_DYNAMIC:
            dyn = (off, filesz)
    if dyn:
        for pos in range(dyn[0], dyn[0] + dyn[1], 16):
            tag, _v = struct.unpack_from("<qQ", data, pos)
            if tag == DT_NEEDED:
                raise ValueError("dynamic linkage: DT_NEEDED present")
            if tag == 0:
                break


def check_viewport(cols, rows):
    if cols < CFG["min_cols"] or rows < CFG["min_rows"]:
        raise ValueError(f"viewport {cols}x{rows} below sprite floor {CFG['min_cols']}x{CFG['min_rows']}")


def launch(binary, cols, rows):
    """Run the app on a PTY; return (output, exit status after quit key)."""
    check_viewport(cols, rows)
    home = tempfile.mkdtemp(prefix="mios-mons-3703-")
    pid, fd = pty.fork()
    if pid == 0:
        os.environ.update(HOME=home, XDG_STATE_HOME=home + "/s", XDG_CONFIG_HOME=home + "/c", XDG_DATA_HOME=home + "/d")
        os.execv(str(binary), [str(binary), *CFG["launch_args"]])
    try:
        fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
        out, end = b"", time.time() + 2
        while time.time() < end:
            if select.select([fd], [], [], 0.2)[0]:
                try:
                    out += os.read(fd, 65536)
                except OSError:
                    break
        os.write(fd, CFG["quit_key"].encode())
        end = time.time() + CFG["launch_timeout_s"]
        while time.time() < end:
            done, status = os.waitpid(pid, os.WNOHANG)
            if done:
                return out, os.waitstatus_to_exitcode(status)
            if select.select([fd], [], [], 0.2)[0]:
                try:
                    out += os.read(fd, 65536)
                except OSError:
                    pass
        os.kill(pid, 9); os.waitpid(pid, 0)
        raise TimeoutError("app did not quit")
    finally:
        os.close(fd); shutil.rmtree(home, ignore_errors=True)


class TestMonsInstall(unittest.TestCase):
    def test_ssot_table_and_category(self):
        for key in ("category", "binary", "launch_args", "quit_key", "min_cols", "min_rows", "launch_cols", "launch_rows", "launch_timeout_s"):
            self.assertIn(key, CFG)
        native = SSOT["build"]["native"]
        self.assertIn(CFG["binary"], native["categories"][CFG["category"]]["binaries"])
        self.assertNotIn(CFG["binary"], native["windows_only"])
        pres = SSOT["mons"]["presentation"]
        self.assertGreaterEqual(CFG["min_cols"], pres["min_width"])
        self.assertGreaterEqual(CFG["min_rows"] * 2, pres["min_height"])
        self.assertLessEqual(CFG["min_cols"], CFG["launch_cols"])
        self.assertLessEqual(CFG["min_rows"], CFG["launch_rows"])

    def test_launcher_entry_points_at_installed_binary(self):
        cat = SSOT["build"]["native"]["categories"][CFG["category"]]
        argv = [t["argv"] for t in SSOT["terminal"]["tuis"] if t["id"] == "mios-mons"][0]
        self.assertEqual(argv[0], f"{cat['install_dir']}/{CFG['binary']}")

    def test_installed_binary_static_and_launches(self):
        path = installed_path()
        if not path.is_file():
            self.skipTest(f"{path} not installed here; run on an image/host with MiOS-Mons")
        check_static(path)
        out, code = launch(path, CFG["launch_cols"], CFG["launch_rows"])
        self.assertEqual(code, 0)
        self.assertGreater(len(out), 200)

    def test_no_tty_is_read_only_snapshot(self):
        path = installed_path()
        if not path.is_file():
            self.skipTest("not installed")
        r = subprocess.run([str(path), *CFG["launch_args"]], stdin=subprocess.DEVNULL, capture_output=True, timeout=20)
        self.assertEqual(r.returncode, 0)
        self.assertIn(b"Snapshot only", r.stdout)
        self.assertNotIn(b"\x1b[?1049h", r.stdout)

    def test_negative_dynamic_missing_small(self):
        dyn = shutil.which("ls")
        with self.assertRaisesRegex(ValueError, "dynamic linkage"):
            check_static(dyn)
        with self.assertRaisesRegex(ValueError, "missing"):
            check_static("/nonexistent/mios-mons")
        with tempfile.TemporaryDirectory() as d:
            script = Path(d) / "mios-mons"
            script.write_text("#!/bin/sh\n"); script.chmod(0o755)
            with self.assertRaisesRegex(ValueError, "not an ELF"):
                check_static(script)
        with self.assertRaisesRegex(ValueError, "below sprite floor"):
            check_viewport(CFG["min_cols"] - 1, CFG["launch_rows"])
        with self.assertRaisesRegex(ValueError, "below sprite floor"):
            launch("/bin/true", CFG["launch_cols"], CFG["min_rows"] - 1)
        check_viewport(CFG["min_cols"], CFG["min_rows"])


if __name__ == "__main__":
    unittest.main()
