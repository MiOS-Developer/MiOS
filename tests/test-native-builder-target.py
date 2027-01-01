#!/usr/bin/env python3
# AI-hint: Exercise the image builder's Rust host selection without compiling or fetching anything.
# AI-related: Containerfile, automation/55-native-build.sh, usr/share/mios/mios.toml
from pathlib import Path
import re
import subprocess
import tomllib
import unittest


ROOT = Path(__file__).resolve().parents[1]


class NativeBuilderTarget(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        data = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
        cls.targets = data["build"]["native"]["linux"]["targets"]
        # Execute the real RUN through phase 55, excluding mounts and the SBOM write.
        recipe = (ROOT / "Containerfile").read_text().replace("\\\n", " ")
        [run] = [line for line in recipe.splitlines()
                 if line.startswith("RUN ") and "bash /build/automation/55-native-build.sh" in line]
        cls.prefix = re.sub(r"^RUN\s+(?:--mount=\S+\s+)*", "", run)
        cls.prefix, marker, _ = cls.prefix.partition("bash /build/automation/55-native-build.sh")
        if not marker:
            raise AssertionError("missing native bootstrap")
        cls.prefix += marker

    def probe(self, version, result=0):
        stubs = r"""
rustc() { [ "$1" = -vV ] || return 2; printf '%s\n' "$VERSION"; return "$STATUS"; }
rustup() { echo "rustup $*"; }
cargo() { echo "cargo $*"; }
bash() { echo "phase $* $MIOS_NATIVE_BOOTSTRAP_TARGET $MIOS_NATIVE_INSTALL_ROOT"; }
"""
        return subprocess.run(["/bin/sh", "-uc", stubs + self.prefix], capture_output=True,
                              text=True, timeout=5, env={"VERSION": version, "STATUS": str(result)})

    def test_native_hosts_use_one_ssot_musl_target(self):
        for arch in ("aarch64", "x86_64"):
            target = self.targets[arch]
            for libc in ("gnu", "musl"):
                host = f"{arch}-unknown-linux-{libc}"
                with self.subTest(host=host):
                    run = self.probe(f"rustc fixture\nhost: {host}\nrelease: fixture")
                    self.assertEqual(run.returncode, 0, run.stderr)
                    expected = [f"rustup target add {target}"]
                    for workspace in ("src/mios-rs", "tools/native"):
                        for graph in ("host-tuple", target):
                            expected.append(f"cargo fetch --locked --target {graph} "
                                            f"--manifest-path /build/{workspace}/Cargo.toml")
                    expected.extend(["cargo install --locked cargo-auditable",
                                     f"phase /build/automation/55-native-build.sh {target} /out"])
                    self.assertEqual(run.stdout.splitlines(), expected)

    def test_bad_compiler_or_host_fails_before_download(self):
        for version, rc in (("host: aarch64-unknown-linux-gnu", 1), ("no host", 0),
                            ("host: riscv64gc-unknown-linux-gnu", 0),
                            ("host: x86_64-pc-windows-msvc", 0),
                            ("host: aarch64-unknown-linux-gnu\nhost: x86_64-unknown-linux-gnu", 0)):
            with self.subTest(version=version, rc=rc):
                run = self.probe(version, rc)
                self.assertNotEqual(run.returncode, 0)
                self.assertEqual(run.stdout, "")


if __name__ == "__main__":
    unittest.main()
