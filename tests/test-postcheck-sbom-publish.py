# AI-hint: Positive and negative controls for the publish-only SBOM gate; bake-time generation stays degrade-open.
# AI-related: automation/90-generate-sbom.sh, automation/99-postcheck.sh, .github/workflows/mios-ci.yml
# AI-functions: test_bake_sbom_generation_failure_remains_degrade_open, test_ci_gates_each_publish_push, test_nonpublish_gate_degrades_open, test_publish_gate_accepts_complete_outputs, test_publish_gate_rejects_missing_and_empty_outputs
"""Two-sided tests for the SBOM publish gate without building or publishing an image."""

from pathlib import Path
import os
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
POSTCHECK = ROOT / "automation/99-postcheck.sh"
GENERATOR = ROOT / "automation/90-generate-sbom.sh"


def write_publish_artifacts(root: Path) -> tuple[Path, dict[str, str]]:
    directory = root / "usr/share/mios/artifacts/sbom"
    directory.mkdir(parents=True, exist_ok=True)
    contents = {
        "mios-sbom-fixture.cyclonedx.json": '{"bomFormat":"CycloneDX"}\n',
        "mios-sbom-fixture.spdx.txt": "SPDXVersion: SPDX-2.3\n",
        "binaries.tsv": "name\tversion\tdigest\nfixture\t1\tsha256:abc\n",
        "bound-images.tsv": "image\tdigest\tgroup\nlocalhost/fixture:1\tsha256:abc\tlocal\n",
        "models.tsv": "name\tcommit\tsha256\nfixture\tmain\tsha256:abc\n",
    }
    for name, content in contents.items():
        (directory / name).write_text(content, encoding="utf-8")
    return directory, contents


def run_publish_gate(root: Path, publish: str | None) -> subprocess.CompletedProcess[str]:
    environment = dict(os.environ)
    if publish is None:
        environment.pop("PUBLISH", None)
    else:
        environment["PUBLISH"] = publish
    return subprocess.run(
        ["bash", "-c", 'source "$1"; mios_postcheck_sbom_publish "$2"',
         "sbom-gate-test", str(POSTCHECK), str(root)],
        capture_output=True, text=True, env=environment, timeout=30)


class TestSbomPublishGate(unittest.TestCase):
    def test_publish_gate_accepts_complete_outputs(self):
        with tempfile.TemporaryDirectory() as temporary:
            write_publish_artifacts(Path(temporary))
            result = run_publish_gate(Path(temporary), "true")
            self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
            self.assertIn("non-empty CycloneDX, SPDX and three TSVs", result.stdout)

    def test_publish_gate_rejects_missing_artifact_directory(self):
        with tempfile.TemporaryDirectory() as temporary:
            result = run_publish_gate(Path(temporary), "true")
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("artifact directory missing", result.stdout + result.stderr)

    def test_publish_gate_rejects_missing_and_empty_outputs(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            directory, _ = write_publish_artifacts(root)
            environment = dict(os.environ, PUBLISH="true")
            script = r'''
source "$1"
root="$2"
dir="$root/usr/share/mios/artifacts/sbom"
failures=0
for name in mios-sbom-fixture.cyclonedx.json mios-sbom-fixture.spdx.txt binaries.tsv bound-images.tsv models.tsv; do
    file="$dir/$name"
    saved="$file.saved"
    case "$name" in
        *.cyclonedx.json) detail="CycloneDX" ;;
        *.spdx.txt) detail="SPDX" ;;
        *) detail="$name" ;;
    esac
    mv "$file" "$saved"
    if output="$(mios_postcheck_sbom_publish "$root" 2>&1)"; then
        echo "FAIL: publish gate accepted missing $name"
        failures=1
    elif [[ "$output" != *"$detail"* ]]; then
        echo "FAIL: missing $name produced an unclear diagnostic: $output"
        failures=1
    else
        echo "PASS: missing $name rejected"
    fi
    mv "$saved" "$file"

    cp "$file" "$saved"
    : > "$file"
    if output="$(mios_postcheck_sbom_publish "$root" 2>&1)"; then
        echo "FAIL: publish gate accepted empty $name"
        failures=1
    elif [[ "$output" != *"$detail"* ]]; then
        echo "FAIL: empty $name produced an unclear diagnostic: $output"
        failures=1
    else
        echo "PASS: empty $name rejected"
    fi
    mv "$saved" "$file"
done
exit "$failures"
'''
            result = subprocess.run(
                ["bash", "-c", script, "sbom-negative-test", str(POSTCHECK), str(root)],
                capture_output=True, text=True, env=environment, timeout=10)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertEqual(result.stdout.count("PASS:"), 10, result.stdout)

    def test_nonpublish_gate_degrades_open_on_missing_outputs(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            for publish in (None, "false"):
                with self.subTest(publish=publish):
                    result = run_publish_gate(root, publish)
                    self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
                    self.assertIn("SBOM publish gate", result.stdout)

    def test_bake_sbom_generation_failure_remains_degrade_open(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            fake_bin = root / "bin"
            fake_bin.mkdir()
            fake_syft = fake_bin / "syft"
            fake_syft.write_text("#!/bin/sh\nexit 1\n", encoding="utf-8")
            fake_syft.chmod(0o755)
            command = (
                'MIOS_USR_DIR="$1"; PATH="$2:$PATH"; export PATH; source "$3"')
            result = subprocess.run(
                ["bash", "-c", command, "sbom-bake-test", str(root / "usr"),
                 str(fake_bin), str(GENERATOR)],
                capture_output=True, text=True, timeout=10)
            self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
            self.assertIn("SBOM generation failed", result.stdout + result.stderr)

    def test_ci_gates_both_publish_pushes_and_skips_pull_requests(self):
        workflow = (ROOT / ".github/workflows/mios-ci.yml").read_text(encoding="utf-8")
        condition = "if: env.PUBLISH == 'true' && github.event_name != 'pull_request'"
        for label, push_label in (
            ("Verify SBOM artifacts before publishing the image", "Push the image"),
            ("Verify SBOM artifacts before publishing the core image", "Push the core image"),
        ):
            gate = workflow.index(f"- name: {label}")
            push = workflow.index(f"- name: {push_label}", gate)
            self.assertLess(gate, push, f"{label} must precede {push_label}")
            step = workflow[gate:push]
            self.assertIn(condition, step)
            self.assertIn("mios_postcheck_sbom_publish", step)


if __name__ == "__main__":
    unittest.main()
