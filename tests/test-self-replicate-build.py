# AI-hint: Tests for task_910 & task_911: autonomous self-replication build trigger and digest verification.
# AI-functions: test_build_context_ignores_generated_artifacts, test_build_context_preserves_tracked_sources, test_source_stage_accepts_the_image_build_context, test_every_builder_gives_the_recipe_its_inputs, test_the_shipped_key_is_the_one_that_signs_the_packages, test_the_published_image_reuses_compiled_outputs, test_bound_images_hold_only_links, test_the_image_renders_the_harness_commands, test_bound_local_images_are_in_the_image, test_the_recipe_runs_only_programs_the_tree_ships, test_self_replication_build_and_digest

"""Tests for task_910 & task_911: autonomous self-replication build trigger and digest verification."""
import base64
import hashlib
import os
import re
import shutil
import sys
import subprocess
import tempfile
import tomllib
from pathlib import Path
sys.path.insert(0, "usr/libexec/mios/deploy")
from self_replicate import SelfReplicationDaemon

def test_build_context_ignores_generated_artifacts():
    """Nested build output and cache symlinks cannot become OCI payloads."""
    root = Path(__file__).resolve().parents[1]
    rules = set((root / ".containerignore").read_text().splitlines())
    for pattern in ("**/target", "**/target/**", "**/__pycache__", "**/__pycache__/**", "**/*.pyc"):
        assert pattern in rules, f"missing recursive container exclusion: {pattern}"
    assert (root / ".dockerignore").resolve() == root / ".containerignore", "container engines must share one ignore policy"

def test_self_replication_build_and_digest():
    """Verify self-replication builds OCI image and produces valid sha256 digest."""
    daemon = SelfReplicationDaemon()
    commit_sha = "41146deb8a7b9c1d2e3f4a5b6c7d8e9f01234567"

    res = daemon.trigger_self_build(commit_sha, dry_run=True)
    assert res.git_commit_sha == commit_sha
    assert res.staged_for_switch
    assert daemon.verify_image_signature(res)
    assert len(daemon.build_history) == 1

def test_build_context_preserves_tracked_sources():
    """Image gates see canonical artifact paths and omitted tracked consumers."""
    root = Path(__file__).resolve().parents[1]
    recipe = (root / "Containerfile").read_text()
    assert "/ctx/config/artifacts/" in recipe, "artifact recipes must retain their source path"
    assert "/ctx/bib-configs" not in recipe, "renamed artifacts invalidate source gates"
    restore = "git -C /tmp/build ls-files --deleted -z | git -C /tmp/build checkout-index -z --stdin"
    assert restore in recipe, "partial image context must restore omitted tracked consumers"
    assert recipe.index(restore) < recipe.index("mios-gen sync --root /tmp/build"), "restore sources before rendering projections"
    assert "drift-check" not in recipe, "ruling Q8: source-tree drift gates run in the CI gate job, never in the bake"
    runner = (root / "automation/build.sh").read_text()
    assert 'mios-gen render-manpages --root "$staging_root" --validate' in runner, "render pages in an isolated root before promoting them"
    assert runner.index('_render_manpages_to_image / "$staging_root"') < runner.index('rm -rf /usr/share/doc/*'), "render mios.7 before deleting its manual chapter source"
    completed = re.search(r'case " \$_name " in\n.*?\n    esac', runner, re.S)
    assert completed, "the phase runner must identify stages already completed by Containerfile"
    probe = 'for _name in 55-native-build.sh new-phase.sh; do\n' + completed.group() + '\nprintf "%s\\n" "$_name"\ndone\n'
    selected = subprocess.run(["bash", "-euc", probe], capture_output=True, text=True, check=True)
    assert selected.stdout.splitlines() == ["new-phase.sh"], "reuse native outputs while retaining later phases"
    assert "MIOS_NATIVE_INSTALL_ROOT=/out bash /build/automation/55-native-build.sh" in recipe, "native compilation must precede the image bake"
    with tempfile.TemporaryDirectory() as directory:
        fixture = Path(directory)
        subprocess.run(["git", "init", "--quiet", directory], check=True)
        omitted = fixture / "omitted consumer.sh"
        retained = fixture / "copied consumer.sh"
        omitted.write_text("tracked source")
        retained.write_text("original source")
        subprocess.run(["git", "-C", directory, "add", "--", omitted.name, retained.name], check=True)
        omitted.unlink()
        retained.write_text("copied operator edit")
        private = fixture / "private-cache"
        private.write_text("untracked cache")
        missing = subprocess.check_output(["git", "-C", directory, "ls-files", "--deleted", "-z"])
        subprocess.run(["git", "-C", directory, "checkout-index", "-z", "--stdin"], input=missing, check=True)
        assert omitted.read_text() == "tracked source"
        assert retained.read_text() == "copied operator edit", "restoration must retain copied edits"
        assert private.read_text() == "untracked cache", "restoration must not modify untracked files"

def test_post_finalize_native_manpages_argv_order_and_failure_are_inert():
    """Exercise the real finalize hook with inert stubs; never run host cleanup."""
    root = Path(__file__).resolve().parents[1]
    runner = (root / "automation/build.sh").read_text()
    renderer_start = "_render_manpages_to_image() {"
    post_finalize_start = "_post_finalize() {"
    next_hook_start = "\n_finding() {"
    assert renderer_start in runner and post_finalize_start in runner, "the isolated finalize functions must remain available for the offline fixture"
    renderer = runner.split(renderer_start, 1)[1].split("\n" + post_finalize_start, 1)[0]
    hook = runner.split(post_finalize_start, 1)[1].split(next_hook_start, 1)[0]

    with tempfile.TemporaryDirectory() as directory:
        fixture = Path(directory)
        events = fixture / "events.log"
        staging_root = fixture / "staging-root"

        def run(renderer_exit):
            script = f"""set -euo pipefail
set -f
export EVENTS={events}
export STAGING_ROOT={staging_root}
export MIOS_GEN_EXIT={renderer_exit}
DNF_BIN=dnf5
DNF_SETOPT=()
MIOS_VERSION_MANIFEST=/not-used/version-manifest
record() {{ printf '%s:%s\\n' "$1" "$2" >> "$EVENTS"; }}
rm() {{ record rm "$*"; }}
find() {{ record find "$*"; }}
dnf5() {{ record dnf5 "$*"; }}
mkdir() {{ record mkdir "$*"; }}
cp() {{ record cp "$*"; }}
install() {{ record install "$*"; }}
mktemp() {{ record mktemp "$*"; printf '%s\\n' "$STAGING_ROOT"; }}
mios-gen() {{
    record mios-gen "$*"
    if [[ "$*" == *"--list"* ]]; then
        printf '%s\\n' usr/share/man/man1/mios-build.1 usr/share/man/man7/mios.7
        return 0
    fi
    return "$MIOS_GEN_EXIT"
}}
_row() {{ :; }}
PATH=/nonexistent
{renderer_start}{renderer}
{post_finalize_start}{hook}
_post_finalize
"""
            return subprocess.run(["bash", "-c", script], capture_output=True, text=True)

        success = run(0)
        assert success.returncode == 0, success.stderr
        events_after_success = events.read_text().splitlines()
        render_event = f"mios-gen:render-manpages --root {staging_root} --validate"
        list_event = f"mios-gen:render-manpages --root {staging_root} --list"
        install_build_event = f"install:-D -m 0644 {staging_root}/usr/share/man/man1/mios-build.1 /usr/share/man/man1/mios-build.1"
        install_concepts_event = f"install:-D -m 0644 {staging_root}/usr/share/man/man7/mios.7 /usr/share/man/man7/mios.7"
        docs_event = "rm:-rf /usr/share/doc/*"
        assert render_event in events_after_success, events_after_success
        assert list_event in events_after_success, events_after_success
        assert install_build_event in events_after_success, events_after_success
        assert install_concepts_event in events_after_success, events_after_success
        assert [event for event in events_after_success if event.startswith("install:")] == [
            install_build_event,
            install_concepts_event,
        ], events_after_success
        assert events_after_success.index(render_event) < events_after_success.index(install_build_event) < events_after_success.index(docs_event), events_after_success
        assert events_after_success.index(install_concepts_event) < events_after_success.index(docs_event), events_after_success
        assert any(event.startswith("cp:/usr/share/mios/mios.toml ") for event in events_after_success), "\n".join(events_after_success)
        assert any(event.startswith("cp:/usr/share/mios/VERSION ") for event in events_after_success), events_after_success
        assert any(event.startswith("cp:/usr/share/doc/mios/manual/ch01-introduction-and-core-concepts.md ") for event in events_after_success), events_after_success
        assert not any(event.startswith("rm:") and "/usr/share/man" in event for event in events_after_success), events_after_success
        assert any(event.startswith("find:") and "! -name mios* -delete" in event for event in events_after_success), events_after_success
        assert "tools/render-manpages.py" not in runner

        events.write_text("")
        failure = run(23)
        assert failure.returncode == 1, (failure.returncode, failure.stderr)
        assert "[FATAL] man page staging, rendering, validation, or promotion failed during image bake" in failure.stderr
        events_after_failure = events.read_text().splitlines()
        assert render_event in events_after_failure, events_after_failure
        assert not any(event.startswith("install:") for event in events_after_failure), events_after_failure
        assert docs_event not in events_after_failure, events_after_failure

def test_source_stage_accepts_the_image_build_context():
    """source-stage runs last in the bake, on a read-only context: hours of build used to fail there."""
    root = Path(__file__).resolve().parents[1]
    context = (root / "Containerfile").read_text().split("FROM scratch AS ctx", 1)[1].split("\nFROM ", 1)[0]
    for path in re.findall(r"(?m)^COPY (\S+)", context):
        assert not (root / path).is_symlink(), f"COPY turns the tracked symlink {path} into a file, which source-stage refuses"
    stage = (root / "tools/native/mios-gen/src/source_stage.rs").read_text().split("\nfn stage_at(", 1)[1].split("\nfn ", 1)[0]
    commands = [re.findall(r'"([^"]*)"', call) for call in re.findall(r"text\(git\(&source\)\.args?\((.*?)\)\)\?", stage)]
    assert len(commands) >= 3, commands
    with tempfile.TemporaryDirectory() as directory:
        git = ["git", "-C", directory, "-c", "user.name=MiOS", "-c", "user.email=mios@example.invalid"]
        subprocess.run([*git, "init", "--quiet"], check=True)
        subprocess.run([*git, "commit", "--quiet", "--allow-empty", "-m", "fixture"], check=True)
        # As on the read-only mount, and also for root: the index lock cannot be taken.
        (Path(directory) / ".git/index.lock").touch()
        for command in commands:
            run = subprocess.run([*git, *command], capture_output=True, text=True)
            assert run.returncode == 0, f"git {command} needs a writable checkout: {run.stderr}"

def test_every_builder_gives_the_recipe_its_inputs():
    """The self-hosted workflow and `mios build` staged no Portal browser and passed no signing key."""
    root = Path(__file__).resolve().parents[1]
    for builder in (".github/workflows/mios-ci.yml", ".forgejo/workflows/build-mios.yml", "Justfile", "usr/libexec/mios/mios-build-driver"):
        text = (root / builder).read_text()
        assert re.search(r"tools/stage-portal\.sh|path: \.staged-portal", text), f"{builder} builds without the Portal browser"
        assert re.search(r"id=mios_rpm_signing_key,|_rpm_signing_mount", text), f"{builder} builds without the package signing key"
        assert "BASE_IMAGE=" in text, f"{builder} names no base image"

def test_the_shipped_key_is_the_one_that_signs_the_packages():
    """The source expected a key that signs none of the fleet's packages, so every build and check refused them."""
    root = Path(__file__).resolve().parents[1]
    rule = tomllib.loads((root / "usr/share/mios/mios.toml").read_text())["build"]["rpm_artifacts"]
    # `rpmkeys --checksig --verbose` for hyprland-0.57.2-1.mios3, the package the machines run.
    signature = "Header OpenPGP V4 RSA/SHA512 signature, key fingerprint: 844025365bf3724240dac2d623b0b6f5892063cf: OK"
    assert f"key fingerprint: {rule['fingerprint'].lower()}: OK" in signature, "another key signs the packages"
    armor = (root / rule["public_key"].lstrip("/")).read_text()
    assert armor.startswith("-----BEGIN PGP PUBLIC KEY BLOCK-----") and "PRIVATE" not in armor
    key = base64.b64decode(armor.split("\n\n", 1)[1].split("\n=", 1)[0])
    assert key[0] == 0x99, "the file must start with a public key"
    body = 3 + int.from_bytes(key[1:3], "big")      # RFC 4880, 12.2: a fingerprint covers the first packet
    assert hashlib.sha1(key[:body]).hexdigest().upper() == rule["fingerprint"], "the shipped key is not the expected one"
    assert int.from_bytes(key[4:8], "big") == rule["created_epoch"]
    life = rule["expires_epoch"] - rule["created_epoch"]
    assert b"\x05\x09" + life.to_bytes(4, "big") in key[body:], "the key's own expiry differs from expires_epoch"
    assert rule["authority"].encode() in key[body:], "authority must name the key's user"

def test_the_published_image_reuses_compiled_outputs():
    """From nothing, the stages alone take about six hours, GitHub's limit for a job."""
    workflow = (Path(__file__).resolve().parents[1] / ".github/workflows/mios-ci.yml").read_text()
    job = workflow.split("\n  build:\n", 1)[1].split("\n  build-core:\n", 1)[0]
    assert job.index("uses: actions/cache/restore@") < job.index("podman build") < job.index("steps.bake_cache.outputs.host }}:${{")

def test_bound_images_hold_only_links():
    """bootc cannot install or switch to an image with any other file in bound-images.d."""
    root = Path(__file__).resolve().parents[1]
    after = (root / "Containerfile").read_text().split("mios-gen source-stage", 1)[1]
    for path in subprocess.check_output(["git", "-C", str(root), "ls-files", "usr/lib/bootc/bound-images.d"], text=True).split():
        assert f"rm -f /{path};" in after, f"source-stage puts {path} back into the image"

def test_the_image_renders_the_harness_commands():
    """/.claude/commands is untracked, so source-stage never stages it; the bake renders every tracked workflow."""
    root = Path(__file__).resolve().parents[1]
    after = (root / "Containerfile").read_text().split("mios-gen source-stage", 1)[1]
    script, flag = re.search(r"bash /(\S+) (--render-shims);", after).groups()
    tracked = subprocess.check_output(["git", "-C", str(root), "ls-files", "--", ".agents/workflows/*.md"], text=True).split()
    assert tracked and not subprocess.check_output(["git", "-C", str(root), "ls-files", "--", ".claude/commands"], text=True)
    with tempfile.TemporaryDirectory() as image:
        (Path(image) / script).parent.mkdir(parents=True)
        shutil.copy2(root / script, Path(image) / script)
        shutil.copytree(root / ".agents/workflows", Path(image) / ".agents/workflows")
        subprocess.run(["bash", str(Path(image) / script), flag], check=True)
        rendered = Path(image) / ".claude/commands"
        assert sorted(p.name for p in rendered.iterdir()) == sorted(Path(t).name for t in tracked), "the image's /.claude/commands differs from the tracked workflows"
        for path in tracked:
            assert (rendered / Path(path).name).read_bytes() == (root / path).read_bytes(), path

def test_bound_local_images_are_in_the_image():
    """bootc stops an install while it cannot find a bound image, and no registry serves localhost/."""
    root = Path(__file__).resolve().parents[1]
    tokens = tomllib.loads((root / "usr/share/mios/mios.toml").read_text())["build"]["bake"]["firstboot_tokens"]
    # These groups are only pulled, so listing a localhost/ image there builds nothing.
    pulled = re.findall(r"mios-bake-group ([a-z]+)", (root / "Containerfile").read_text())
    assert pulled, "the Containerfile runs no mios-bake-group"
    baked = {line.split(":")[0] for plan in (root / "usr/lib/mios/bake/plan.d").glob("[0-9]*.list")
             if plan.stem.split("-", 1)[1] not in pulled for line in plan.read_text().split()}
    for quadlet in (root / "usr/share/containers/systemd").rglob("*.container"):
        image = re.search(r"(?m)^Image=(\S+)", quadlet.read_text()).group(1)
        assert (not image.startswith("localhost/") or any(token in image for token in tokens)
                or image.split(":")[0] in baked), f"{quadlet.name} is bound, but no build puts {image} into the image"

def test_the_recipe_runs_only_programs_the_tree_ships():
    """Turning on [compliance].enabled used to end the bake: the recipe ran a scanner that no longer exists."""
    root = Path(__file__).resolve().parents[1]
    native = {name for category in tomllib.loads((root / "usr/share/mios/mios.toml").read_text())
              ["build"]["native"]["categories"].values() for name in category["binaries"]}
    for name in re.findall(r"/usr/libexec/mios/([\w.-]+)", (root / "Containerfile").read_text()):
        assert name in native or (root / "usr/libexec/mios" / name).is_file(), f"the Containerfile runs {name}, which the tree lacks"

def _baked_unit(root, name):
    """A tracked unit as the image installs it: the bake renderer
    (automation/34-render-quadlets.sh, also run by mios-pull) over a copy beside
    the vendor SSOT, in a private HOME so no user tier takes part."""
    catalog = os.environ.get("MIOS_NATIVE_BIN_DIR", "")
    candidates = (os.environ.get("MIOS_RENDER_QUADLETS_BIN", ""),
                  os.path.join(catalog, "mios-render-quadlets") if catalog else "",
                  str(root / "tools/native/target/release/mios-render-quadlets"),
                  str(root / "tools/native/target/debug/mios-render-quadlets"),
                  "/usr/libexec/mios/mios-render-quadlets",
                  shutil.which("mios-render-quadlets") or "")
    tool = next((c for c in candidates if c and os.access(c, os.X_OK)), None)
    assert tool, "the bake renderer mios-render-quadlets is required to render " + name
    with tempfile.TemporaryDirectory(prefix="mios-baked-unit-") as tmp:
        stage = Path(tmp)
        (stage / "usr/share/mios").mkdir(parents=True)
        shutil.copyfile(root / "usr/share/mios/mios.toml", stage / "usr/share/mios/mios.toml")
        if (root / "usr/lib/mios/mios.d").is_dir():
            shutil.copytree(root / "usr/lib/mios/mios.d", stage / "usr/lib/mios/mios.d")
        units = stage / "usr/lib/systemd/system"
        units.mkdir(parents=True)
        shutil.copyfile(root / "usr/lib/systemd/system" / name, units / name)
        result = subprocess.run([tool, "--root", tmp], capture_output=True, text=True,
                                env={"PATH": os.defpath, "HOME": tmp, "LANG": "C.UTF-8"})
        assert result.returncode == 0, f"{tool} failed on {name}: {result.stderr}"
        return (units / name).read_text()

def test_node_daemon_unit_command():
    """The installed unit runs the daemon, which resolves its identity and SSOT port at run time."""
    root = Path(__file__).resolve().parents[1]
    config = tomllib.loads((root / "usr/share/mios/mios.toml").read_text())
    service = config["units"]["mios-node.service"]["Service"]
    command = service["ExecStart"].split()
    assert command[:2] == ["/usr/bin/mios-node", "run"], "node unit must invoke the run subcommand"
    # 81f38fbf8: `run` resolves the node id ([node].id, MIOS_NODE_ID) and MIOS_PORTS_NODE
    # itself, so the unit passes neither; an argument it does pass must be a named option.
    assert all(arg.startswith("--") for arg in command[2::2]), "node unit must use named CLI arguments"
    assert "MIOS_PORTS_NODE=${MIOS_PORTS_NODE}" in service["Environment"], "node unit must supply its runtime port"
    assert not any(":-" in value for value in [service["ExecStart"], *service["Environment"]]), "node unit must carry no shell default expressions"
    unit = (root / "usr/lib/systemd/system/mios-node.service").read_text()
    assert f"ExecStart={service['ExecStart']}" in unit, "node unit must match SSOT"
    # The tracked unit keeps the bake placeholders as declared (5c3344d6e). systemd
    # expands ${VAR} only in Exec*= lines, so the installed render resolves [ports]
    # in the Environment= values.
    for value in service["Environment"]:
        assert f"Environment={value}" in unit, "tracked node environment must match SSOT"
    installed = _baked_unit(root, "mios-node.service")
    assert f"ExecStart={service['ExecStart']}" in installed, "the render must keep the node command"
    ports = config["ports"]
    offset = int(ports.get("stack_id", 0)) * 10000
    def resolved(value):
        return re.sub(r"\$\{MIOS_PORTS_([A-Z0-9_]+)\}",
                      lambda m: str(int(ports[m.group(1).lower()]) + offset), value)
    for value in service["Environment"]:
        assert "${" not in resolved(value), f"unresolvable SSOT port in {value}"
        assert f"Environment={resolved(value)}" in installed, "installed node environment must resolve the SSOT ports"


if __name__ == "__main__":
    test_node_daemon_unit_command()
    test_build_context_ignores_generated_artifacts()
    test_build_context_preserves_tracked_sources()
    test_source_stage_accepts_the_image_build_context()
    test_every_builder_gives_the_recipe_its_inputs()
    test_the_shipped_key_is_the_one_that_signs_the_packages()
    test_the_published_image_reuses_compiled_outputs()
    test_bound_images_hold_only_links()
    test_the_image_renders_the_harness_commands()
    test_bound_local_images_are_in_the_image()
    test_the_recipe_runs_only_programs_the_tree_ships()
    test_self_replication_build_and_digest()
    print("All task_910/task_911 tests passed.")
