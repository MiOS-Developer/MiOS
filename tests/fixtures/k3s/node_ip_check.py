#!/usr/bin/env python3
"""Argument-driven native integration helper; writes only private SSOT roots."""
import argparse
import os
import pathlib
import subprocess
import tempfile

VENDOR = """[k3s]
node_ip = ""
[security.privileged_quadlets]
root = ["mios-k3s"]
[containers.mios-k3s.Container]
Exec = "k3s server --disable=traefik"
Image = "example.invalid/k3s:fixture"
User = "root"
Group = "root"
Environment = ["K3S_NODE_IP=198.51.100.7"]
"""


def generate(binary, override, vendor=VENDOR):
    with tempfile.TemporaryDirectory(prefix="mios-k3s-node-address-") as directory:
        root = pathlib.Path(directory)
        source = root / "vendor.toml"
        host = root / "host.toml"
        source.write_text(vendor)
        host.write_text(override)
        env = {key: os.environ[key] for key in ("PATH", "LANG") if key in os.environ}
        env.update({
            "MIOS_VENDOR_TOML": str(source), "MIOS_HOST_TOML": str(host),
            "MIOS_USER_TOML": str(root / "absent.toml"),
            "MIOS_VENDOR_TOML_D": str(root / "absent-vendor.d"),
            "MIOS_HOST_TOML_D": str(root / "absent-host.d"),
            "MIOS_USER_TOML_D": str(root / "absent-user.d"),
            # These must never override the resolved host setting or select
            # the builder's own address, even when pre-exported in its shell.
            "K3S_NODE_IP": "198.51.100.9", "MIOS_K3S_NODE_IP": "198.51.100.9",
        })
        result = subprocess.run([binary, "pod-quadlets", "--root", str(root)],
                                env=env, text=True, capture_output=True, timeout=30)
        output = root / "usr/share/containers/systemd/mios-k3s.container"
        return result, output.read_text() if output.exists() else ""


def positive(binary):
    result, unit = generate(binary, '[k3s]\nnode_ip = "198.51.100.8"\n')
    assert result.returncode == 0, result.stderr
    assert "Exec=k3s server --disable=traefik --node-ip=198.51.100.8\n" in unit, unit


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--generator", required=True)
    parser.add_argument("--negative-generator", help="Unpatched generator for the omitted-consumer control")
    args = parser.parse_args()
    positive(args.generator)
    result, unit = generate(args.generator, "")
    assert result.returncode == 0, result.stderr
    assert "Exec=k3s server --disable=traefik\n" in unit and "--node-ip" not in unit
    for override, vendor in [
        ('[k3s]\nnode_ip = "not-an-ip"\n', VENDOR),
        ('[k3s]\nnode_ip = "198.51.100.8"\n', VENDOR.replace(
            'Exec = "k3s server --disable=traefik"',
            'Exec = "k3s server --disable=traefik --node-ip=198.51.100.7"')),
    ]:
        result, _ = generate(args.generator, override, vendor)
        assert result.returncode != 0 and "[k3s].node_ip" in result.stderr, result.stderr
    if args.negative_generator:
        result, unit = generate(args.negative_generator, '[k3s]\nnode_ip = "198.51.100.8"\n')
        assert result.returncode == 0, result.stderr
        assert "Exec=k3s server --disable=traefik\n" in unit and "--node-ip" not in unit, unit
        print("PASS: functioning unpatched generator omits the required CLI flag")
    print("PASS: actual generated argv; host, empty, invalid, conflict and poisoned-env controls")


if __name__ == "__main__":
    main()
