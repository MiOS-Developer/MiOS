#!/usr/bin/env python3
# AI-hint: Verify Linux overlay refusal, apply plans and core installer routing with positive and negative controls.
# AI-doc: usr/share/doc/mios/manual/tests.md
"""Linux installer failure reporting and safe command-routing regression tests."""

from __future__ import annotations
import json
import os
import re
import pathlib
import shlex
import stat
import subprocess
import sys
import tempfile
import tomllib

_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.path.normpath(os.path.join(_HERE, ".."))
_INSTALL_FHS = os.path.join(_ROOT, "automation", "install-fhs.sh")

def test_empty_dir_failure():
    with tempfile.TemporaryDirectory(prefix="mios-test-fhs-") as tmpdir:
        # Create empty automation subdir inside tmpdir
        auto_dir = os.path.join(tmpdir, "automation")
        os.makedirs(auto_dir, exist_ok=True)
        script_copy = os.path.join(auto_dir, "install-fhs.sh")
        with open(_INSTALL_FHS, "r", encoding="utf-8") as src, open(script_copy, "w", encoding="utf-8") as dst:
            dst.write(src.read())
        os.chmod(script_copy, 0o755)

        # Run non-root check (should hit EUID check or empty dir fail if mocked)
        proc = subprocess.run(["bash", script_copy], capture_output=True, text=True)
        assert proc.returncode != 0, f"Expected non-zero exit code when run on empty dir/non-root, got 0\n{proc.stdout}"

def test_package_list_comes_from_the_toml_not_its_comments():
    """dnf got words like "browsers" and winget names, refused the list, and a new machine got no package."""
    source = pathlib.Path(_ROOT, "installation", "mios-install.sh").read_text()
    functions = "".join(_function(source, name) for name in
                        ("_packages_matching", "get_packages_from_toml", "get_all_packages_except"))
    with tempfile.TemporaryDirectory(prefix="mios-install-packages-") as tmp:
        host, vendor = pathlib.Path(tmp, "host.toml"), pathlib.Path(tmp, "vendor.toml")
        host.write_text('[packages.gaming]\nenable = false\n[packages.utils]\npkgs = ["jq", "fzf"]\n')
        vendor.write_text("""[packages]
sections = ["utils"]
[packages.repos]
pkgs = ["repo-release"]
[packages.windows]
pkgs = ["Git.Git"]
[packages.gaming]
pkgs = ["steam"]
[packages.utils]
pkgs = ["jq"]
[packages.build-toolchain]
pkgs = [
  "rust",  # stage 55, the native build, needs it
  "cargo",
]
""")
        for call, expected in (("get_all_packages_except", {"jq", "fzf", "rust", "cargo"}),
                               ("get_packages_from_toml repos", {"repo-release"}),
                               ("get_packages_from_toml absent", set())):
            result = subprocess.run(["bash", "-c", functions + call], capture_output=True, text=True,
                                    env=dict(os.environ, MIOS_TOML_LAYERS=f"{host}:{vendor}"))
            assert set(result.stdout.split()) == expected, (call, result)
            assert (result.returncode == 0) == bool(expected), (call, result)


def test_linux_core_dispatch():
    installer = pathlib.Path(_ROOT, "installation", "mios-install.sh")
    for mode in ("fhs", "bootc"):
        result = subprocess.run(
            ["bash", str(installer), "_install_core", "--type", mode, "--dry-run"],
            capture_output=True, text=True)
        assert result.returncode == 0, result.stderr
        assert f"do_install_core {mode}" in result.stdout
        assert f"INSTALL_MODE={mode}" in result.stdout
    rejected = subprocess.run(
        ["bash", str(installer), "_install_core", "--type", "invalid", "--dry-run"],
        capture_output=True, text=True)
    assert rejected.returncode != 0 and "must be fhs or bootc" in rejected.stderr

    # Exercise the real fedora -> internal re-entry -> function launch using a
    # fixture whose core writes a receipt, then fails. No host mutation occurs.
    with tempfile.TemporaryDirectory(prefix="mios-installer-dispatch-") as tmp:
        root = pathlib.Path(tmp)
        install_dir = root / "installation"
        install_dir.mkdir()
        common = installer.with_name("mios-common.sh").read_text()
        common = re.sub(r"mios_self_elevate\(\) \{.*?^}",
                        "mios_self_elevate() { return 0; }", common,
                        flags=re.M | re.S)
        (install_dir / "mios-common.sh").write_text(common)
        source = installer.read_text()
        fixture = re.sub(
            r"do_install_core\(\) \{.*?^}",
            'do_install_core() { printf "core=%s mode=%s\\n" "$1" "$INSTALL_MODE"; return 37; }',
            source, flags=re.M | re.S)
        assert fixture != source, "core fixture replacement must match"
        script = install_dir / "mios-install.sh"
        script.write_text(fixture)
        planned = subprocess.run(["bash", str(script), "fedora", "--dry-run"],
                                 capture_output=True, text=True)
        assert planned.returncode == 0, planned.stderr
        command_line = planned.stdout.split("Command:", 1)[1].strip()
        command = shlex.split(command_line)
        assert command[-2:] == ["_install_core", "fhs"], command
        result = subprocess.run(command, capture_output=True, text=True)
        assert result.returncode == 37, result
        assert "core=fhs mode=fhs" in result.stdout, result
        # Negative control: restore the undefined resolver call in the fixture.
        script.write_text(fixture.replace(
            '_install_core) resolve_install_core ',
            '_install_core) missing_install_core '))
        result = subprocess.run(command, capture_output=True, text=True)
        assert result.returncode == 127 and "missing_install_core" in result.stderr
        assert "core=fhs" not in result.stdout



def _function(source, name):
    match = re.search(r"^" + name + r"\(\) \{.*?^}", source, re.M | re.S)
    assert match, name
    return match.group(0) + "\n"


def _operator_write(source, home, password):
    """Only the production writer runs; NSS/sudo select a private synthetic account."""
    stub = r"""
set -euo pipefail
FIXTURE_HOME="$1"
log_ok() { printf '[ OK ] %s\n' "$*"; }
log_err() { printf '[FAIL] %s\n' "$*" >&2; }
getent() {
    [[ "$1" == passwd && "$2" == fixop ]] || return 90
    printf 'fixop:x:1000:1000::%s:/bin/bash\n' "$FIXTURE_HOME"
}
sudo() {
    [[ "$1" == -u && "$2" == fixop ]] || return 91
    shift 2
    for arg; do
        [[ -z "$USER_PASSWORD" || "$arg" != *"$USER_PASSWORD"* ]] || return 92
    done
    "$@"
}
IFS= read -r -d '' USER_PASSWORD || :
"""
    return subprocess.run(
        ["bash", "-c", stub + _function(source, "write_operator_credential")
         + '\nwrite_operator_credential fixop\n', "_", str(home)],
        input=password, capture_output=True, text=True, timeout=30)


def test_password_prompt_preserves_literal_values():
    source = pathlib.Path(_ROOT, "installation/mios-install.sh").read_text()
    prompt = _function(source, "prompt_password")
    common = 'set -euo pipefail\n_BOLD=""; _RESET=""\nlog_warn() { echo "$*" >&2; }\n'
    for password in ("-n", "-e", "-E", " -n ", "fixture\\literal"):
        for preselected in (True, False):
            setup = 'IFS= read -r -d "" MIOS_PASSWORD || :\n' if preselected else 'MIOS_PASSWORD=""\n'
            data = password if preselected else password + "\n" + password + "\n"
            result = subprocess.run(["bash", "-c", common + prompt + setup + 'prompt_password Password\n'], input=data, capture_output=True, text=True, timeout=10)
            assert result.returncode == 0 and result.stdout == password + "\n", result
            assert password not in result.stderr
    print("PASS password prompt preserves literal echo options, whitespace and backslashes")


def test_prepare_fedora_host():
    """A plain Fedora machine gets its login before any stage looks for it, and the MCP runtime the image build installs."""
    source = pathlib.Path(_ROOT, "installation/mios-install.sh").read_text()
    body = _function(source, "prepare_fedora_host")
    assert "mios-mcp-server --install-native" in pathlib.Path(_ROOT, "Containerfile").read_text()
    trigger = _function(source, "trigger_mios_install")
    assert trigger.index("prepare_fedora_host || return 1") < trigger.index("if ! systemd-sysusers")
    # Nothing is built when the installer names the login, so a bare copy of the shipped program must do it alone.
    tool = pathlib.Path("usr/libexec/mios/user/uid_enforce.py")
    shipped = pathlib.Path(_ROOT, tool)
    assert shipped.is_file() and not shipped.is_symlink() and os.access(shipped, os.X_OK), shipped
    with tempfile.TemporaryDirectory(prefix="mios-first-login-") as tmp:
        etc = pathlib.Path(tmp, "machine/etc")
        etc.mkdir(parents=True)
        (etc / "passwd").write_text("root:x:0:0::/root:/bin/bash\nanna:x:1000:1000::/home/anna:/bin/bash\n")
        (etc / "group").write_text("wheel:x:10:anna\nanna:x:1000:\n")
        alone = pathlib.Path(tmp, "checkout", tool)
        alone.parent.mkdir(parents=True)
        alone.write_bytes(shipped.read_bytes())
        alone.chmod(shipped.stat().st_mode)
        python = pathlib.Path(tmp, "bin/python3")
        python.parent.mkdir()
        python.symlink_to(sys.executable)
        # The installer's own call, with the test machine in place of this one.
        call = _function(source, "claim_login").replace('"${LINUX_USER}" &&', '"${LINUX_USER}" --root "$MACHINE" &&')
        assert '--root "$MACHINE"' in call, call
        result = subprocess.run(["/bin/bash", "-c", "set -euo pipefail\nlog_err() { echo \"$*\" >&2; }\n" + call + "\nclaim_login"],
                                capture_output=True, text=True,
                                env={"PATH": str(python.parent), "ROOT": f"{tmp}/checkout", "LINUX_USER": "person", "MACHINE": f"{tmp}/machine"})
        assert result.returncode == 0, result
        assert "person:x:1000:1000::/home/anna:/bin/bash" in (etc / "passwd").read_text().splitlines()
        assert (etc / "group").read_text() == "wheel:x:10:person\nperson:x:1000:\n"
    login, server, build = "usr/libexec/mios/user/uid_enforce.py", "usr/libexec/mios/mios-mcp-server", "automation/55-native-build.sh"
    assert os.access(os.path.join(_ROOT, login), os.X_OK) and os.path.isfile(os.path.join(_ROOT, build))
    stub = '#!/bin/bash\necho "%s"; [[ "$FAIL" != "${0##*/}" ]]\n'
    mcp = stub % "mcp $MIOS_IDENTITY_USERNAME $*"
    env = {k: v for k, v in os.environ.items() if k != "MIOS_IDENTITY_USERNAME"}
    # The runtime's installer is a native program: a source that has none yet builds it first.
    for built in (True, False):
        steps = ["identity person", "login person", "build", "mcp person --install-native --source-root /"]
        fails = ["identity", os.path.basename(login), os.path.basename(build), os.path.basename(server), ""]
        if built:
            del steps[2], fails[2]
        for count, failing in enumerate(fails, 1):
            with tempfile.TemporaryDirectory(prefix="mios-fedora-host-") as root:
                programs = {login: stub % "login $*", build: "#!/bin/bash\necho build\n"
                            f"printf '%s' {shlex.quote(mcp)} > {root}/{server}; chmod +x {root}/{server}\n"
                            f'[[ "$FAIL" != "${{0##*/}}" ]]\n'}
                if built:
                    programs[server] = mcp
                for path, text in programs.items():
                    program = pathlib.Path(root, path)
                    program.parent.mkdir(parents=True, exist_ok=True)
                    program.write_text(text)
                    program.chmod(0o755)
                # Every program is the fixture's: the real ones would rename the login of this machine.
                private = (_function(source, "claim_login") + body).replace("${ROOT}/", "/")
                private, count_moved = re.subn(r"(?<![\w}])/(?=usr/|automation/)", root + "/", private)
                assert count_moved == 4, private
                harness = ('set -euo pipefail\nlog_err() { echo "[FAIL] $*" >&2; }\nLINUX_USER=person\n'
                           'write_host_identity() { echo "identity $1"; [[ "$FAIL" != identity ]]; }\n'
                           + private + "\nprepare_fedora_host\n")
                result = subprocess.run(["bash", "-c", harness], capture_output=True, text=True, env=dict(env, FAIL=failing))
            assert (result.returncode == 0) == (failing == ""), (failing, result)
            assert result.stdout.splitlines() == steps[:count], (failing, result)
    print("PASS a Fedora host gets its login and the MCP runtime before the stages")


def _shipped_host_name() -> str:
    with open(os.path.join(_ROOT, "usr/share/mios/mios.toml"), "rb") as fh:
        return tomllib.load(fh)["identity"]["hostname"]


def test_conversion_defaults_come_from_the_checkout():
    """The prompts offer the login, host name and password of the repository's mios.toml."""
    source = pathlib.Path(_ROOT, "installation/mios-install.sh").read_text()
    functions = "\n".join(_function(source, name) for name in (
        "toml_get", "toml_get_array_csv", "resolve_profile_layers", "toml_get_layered", "pick_ai_model_by_ram", "load_profile_defaults"))
    functions = functions.replace("/usr/share/mios/mios.toml", "/nonexistent/vendor.toml")
    host = _shipped_host_name()
    with tempfile.TemporaryDirectory(prefix="mios-defaults-") as tmp:
        ssot = pathlib.Path(tmp, "mios.toml")
        ssot.write_text(f'[identity]\nusername = "person"\nhostname = "{host}"\ndefault_password = "first-login"\n')
        harness = ('set -euo pipefail\nlog_info() { :; }\nMIOS_REPO=; BOOTSTRAP_REPO=\n'
                   f'ROOT={tmp}; PROFILE_CARD={tmp}/absent\n' + functions
                   + '\nDEFAULT_PASSWORD=\nload_profile_defaults\necho "$DEFAULT_USER|$DEFAULT_HOST|$DEFAULT_PASSWORD"\n')
        result = subprocess.run(["bash", "-c", harness], capture_output=True, text=True)
        assert result.returncode == 0 and result.stdout.strip() == f"person|{host}|first-login", result
    print("PASS conversion defaults: the checkout's mios.toml")


def test_the_shipped_host_name_is_made_unique():
    """role-apply gives a machine its own name only when it still has a default one; a shipped
    [identity].hostname it does not know would leave every converted machine with the same name."""
    host = _shipped_host_name()
    known = re.findall(r'"\$CURRENT" == "([^"]+)"', pathlib.Path(_ROOT, "usr/libexec/mios/role-apply").read_text())
    assert known and host in known, f"[identity].hostname is {host!r}, but role-apply renames only {known}"
    print("PASS the shipped host name is replaced by the machine's own")


def test_password_prompt_default():
    """Enter, silence and a closed input take [identity].default_password; without one the prompt fails at once."""
    prompt = _function(pathlib.Path(_ROOT, "installation/mios-install.sh").read_text(), "prompt_password")
    common = 'set -euo pipefail\n_BOLD=""; _RESET=""; MIOS_PROMPT_TIMEOUT=1\nlog_warn() { echo "$*" >&2; }\n'

    def run(call, data):
        return subprocess.run(["bash", "-c", common + prompt + "\n" + call], input=data, capture_output=True, text=True, timeout=20)

    for data in ("\n", ""):
        result = run("prompt_password Password first-login", data)
        assert result.returncode == 0 and result.stdout == "first-login\n", (data, result)
        assert "first-login" not in result.stderr
    result = run("prompt_password Password first-login", "typed\ntyped\n")
    assert result.returncode == 0 and result.stdout == "typed\n", result
    result = run("prompt_password Password", "")
    assert result.returncode == 1 and not result.stdout, result
    print("PASS password prompt: the SSOT default, and no endless prompt on a closed input")


def test_installer_elevates_through_bash():
    """A checkout's mios-install.sh is not executable, so sudo has to start it through bash."""
    source = pathlib.Path(_ROOT, "installation/mios-install.sh").read_text()
    call = re.search(r'^    mios_self_elevate .*$', source, re.M).group(0)
    with tempfile.TemporaryDirectory(prefix="mios-elevate-") as tmp:
        script = pathlib.Path(tmp, "mios-install.sh")
        script.write_text('echo "root: $*"\n')
        script.chmod(0o644)
        result = subprocess.run(["bash", "-c", 'set -e\nmios_self_elevate() { "$@"; }\nORIG_ARGS=(fedora --unattended)\n' + call, str(script)],
                                capture_output=True, text=True)
        assert result.returncode == 0 and result.stdout == "root: fedora --unattended\n", result
    print("PASS the installer elevates itself from a checkout")


def test_login_groups_and_tailnet_key():
    """apply_user_profile on a Fedora bootc host: uid 1000, only the groups it has, and the key that joins the tailnet."""
    source = pathlib.Path(_ROOT, "installation/mios-install.sh").read_text()
    body = _function(source, "apply_user_profile").split('log_ok "Profile env written', 1)[0] + "\n}\n"
    harness = r"""
set -euo pipefail
log_phase() { :; }; log_info() { :; }; log_ok() { :; }; log_err() { echo "[FAIL] $*" >&2; }
hostnamectl() { :; }; chpasswd() { cat >/dev/null; }; date() { echo now; }
write_host_identity() { mkdir -p "$PROFILE_DIR/mios.d"; }
claim_login() { echo "claim $LINUX_USER"; }
getent() { [[ "$1" == group ]] && { [[ "$2" == wheel || "$2" == kvm ]]; return; }; echo "x:x:1000:1000::$PROFILE_DIR:/bin/bash"; }
id() { [[ -n "$EXISTS" ]]; }
useradd() { echo "useradd $*"; }; usermod() { echo "usermod $*"; }
PROFILE_FILE="$PROFILE_DIR/install.env"; PROFILE_CARD=/nonexistent; LINUX_USER=person; HOSTNAME_VAL=mios; USER_FULLNAME=Person
DEFAULT_USER_GROUPS=wheel,libvirt,kvm,docker; DEFAULT_USER_SHELL=/bin/bash; SSH_KEY_PATH=; GH_TOKEN=
INSTALL_MODE=bootc; IMAGE_TAG=; AI_MODEL_VAL=m; AI_EMBED_VAL=e; USER_PASSWORD=fixture
"""
    for exists, expected in (("", "useradd -u 1000 -m -G wheel,kvm -s /bin/bash -c Person person"), ("1", "usermod -aG wheel,kvm person")):
        with tempfile.TemporaryDirectory(prefix="mios-profile-") as tmp:
            result = subprocess.run(["bash", "-c", harness + _function(source, "write_tailscale_key") + body + "apply_user_profile\n"],
                                    env=dict(os.environ, PROFILE_DIR=tmp, EXISTS=exists, TAILSCALE_KEY="fixture-key"), capture_output=True, text=True)
            assert result.returncode == 0, result
            assert result.stdout.splitlines()[:2] == ["claim person", expected], result.stdout
            assert "fixture-key" not in result.stdout + result.stderr
            key = pathlib.Path(tmp, "tailscale-auth-key")
            assert key.read_text() == "fixture-key\n" and stat.S_IMODE(key.stat().st_mode) == 0o600
            card = tomllib.loads(pathlib.Path(tmp, "mios.d/11-tailscale-key.toml").read_text())
            assert card == {"tailscale": {"auth_key_file": str(key)}}
    # Nothing joins the tailnet while its daemon is off.
    preset = pathlib.Path(_ROOT, "usr/lib/systemd/system-preset/90-mios.preset").read_text().splitlines()
    assert "enable tailscaled.service" in preset and "disable tailscaled.service" not in preset
    print("PASS the login has uid 1000 and the groups the host has; the Tailscale key is private and configured")


def test_a_bootc_host_gets_its_profile():
    """A bootc host is switched by the installer core, which also sets up the login, not by a bare bootc switch."""
    with tempfile.TemporaryDirectory(prefix="mios-bootc-") as tmp:
        bootc = pathlib.Path(tmp, "bootc")
        bootc.write_text("#!/bin/bash\necho '{\"booted\": {}}'\n")
        bootc.chmod(0o755)
        result = subprocess.run(["bash", os.path.join(_ROOT, "installation/mios-install.sh"), "bootc", "--dry-run"],
                                env=dict(os.environ, PATH=f"{tmp}:{os.environ['PATH']}"), capture_output=True, text=True)
        assert result.returncode == 0 and "_install_core bootc" in result.stdout, result
    print("PASS a bootc host gets its profile")


def test_first_packages_exist_on_a_new_fedora():
    """[packages.repos] is installed before any other repository is set up, so Fedora itself has to offer its packages."""
    with open(os.path.join(_ROOT, "usr/share/mios/mios.toml"), "rb") as fh:
        packages = tomllib.load(fh)["packages"]["repos"]["pkgs"]
    assert packages and not [name for name in packages if name.startswith("rpmfusion")], packages
    print("PASS the first packages come from Fedora")


def test_invalid_password_refused_before_account_mutation():
    source = pathlib.Path(_ROOT, "installation/mios-install.sh").read_text()
    body = _function(source, "apply_user_profile")
    stub = r'''
set -euo pipefail
log_err() { printf '[FAIL] %s\n' "$*" >&2; }
log_phase() { echo VALIDATED-BOUNDARY; exit 88; }
IFS= read -r -d '' USER_PASSWORD || :
'''
    for password in ("", "fixture\nroot:fixture", "fixture\rcontrol", "fixture\tcontrol"):
        result = subprocess.run(["bash", "-c", stub + body + '\napply_user_profile\n'], input=password, capture_output=True, text=True, timeout=10)
        assert result.returncode == 1 and "before changing the Linux account" in result.stderr, result
        assert "VALIDATED-BOUNDARY" not in result.stdout
        assert not password or password not in result.stderr
    result = subprocess.run(["bash", "-c", stub + body + '\napply_user_profile\n'], input="-n", capture_output=True, text=True, timeout=10)
    assert result.returncode == 88 and "VALIDATED-BOUNDARY" in result.stdout, result
    print("PASS malformed credentials are refused before any Linux account/profile mutation")


def test_operator_credential_safe_toml_update():
    source = pathlib.Path(_ROOT, "installation/mios-install.sh").read_text()
    password = 'fixture "typed" \\ credential\' café 猫'
    cards = [
        "",
        "[ identity ] # keep header\nfullname = 'MiOS User'\n[theme]\nname = 'keep'\n",
        "[identity]\ndefault_password = 'old' # keep selected note\nfullname = 'MiOS User'\n[other]\nkeep = 17\n",
        '[identity]\nfullname="MiOS User"\n[notes]\ntext="""\n[identity]\ndefault_password="decoy"\n"""\n',
        '[notes]\ntext="""\n[identity]\ndefault_password="decoy"\n"""\n[identity]\nfullname="MiOS User"\n',
        '[identity]\ndefault_password="""old\nmultiline"""\n',
        '[ "identity" ]\n"default_password"="old" # keep selected note\n[other]\nkeep=3\n',
        "identity = { fullname='MiOS User', default_password=" + json.dumps(password) + " }\n",
        "identity.default_password=" + json.dumps(password) + "\n[other]\nkeep=9\n",
    ]
    for card in cards:
        with tempfile.TemporaryDirectory(prefix="mios-installer-credential-") as tmp:
            home = pathlib.Path(tmp)
            tier = home / ".config/mios/mios.toml"
            tier.parent.mkdir(parents=True)
            tier.write_text(card)
            before = tomllib.loads(card)
            result = _operator_write(source, home, password)
            assert result.returncode == 0, result.stderr
            expected = dict(before)
            expected["identity"] = {**before.get("identity", {}), "default_password": password}
            assert tomllib.loads(tier.read_text()) == expected
            assert stat.S_IMODE(tier.stat().st_mode) == 0o600
            assert password not in result.stdout + result.stderr
            if "# keep selected note" in card:
                assert "# keep selected note" in tier.read_text()
            first = tier.read_bytes()
            assert _operator_write(source, home, password).returncode == 0
            assert tier.read_bytes() == first
    print("PASS installer credential quoting, spaced headers and unrelated TOML preservation")


def test_operator_credential_refusal_preserves_tier():
    source = pathlib.Path(_ROOT, "installation/mios-install.sh").read_text()
    cases = [
        'identity = { default_password="old", fullname="MiOS User" }\n',
        'identity.default_password="old"\n[other]\nkeep=1\n',
        '[identity]\ndefault_password="unterminated\n',
    ]
    for card in cases:
        with tempfile.TemporaryDirectory(prefix="mios-installer-refusal-") as tmp:
            home = pathlib.Path(tmp)
            tier = home / ".config/mios/mios.toml"
            tier.parent.mkdir(parents=True)
            tier.write_text(card)
            before, mode = tier.read_bytes(), tier.stat().st_mode
            result = _operator_write(source, home, "fixture-new-credential")
            assert result.returncode != 0 and "NOT recorded" in result.stderr, result
            assert "Operator credential recorded:" not in result.stdout
            assert tier.read_bytes() == before and tier.stat().st_mode == mode
            assert sorted(p.name for p in tier.parent.iterdir()) == ["mios.toml"]
            assert "fixture-new-credential" not in result.stdout + result.stderr
    for password in ("", "fixture\nnewline", "fixture\x7fcontrol"):
        with tempfile.TemporaryDirectory(prefix="mios-installer-value-") as tmp:
            home = pathlib.Path(tmp)
            result = _operator_write(source, home, password)
            assert result.returncode != 0
            assert not (home / ".config/mios/mios.toml").exists()
    print("PASS installer refuses unsupported or invalid TOML without replacing it")


def test_operator_credential_refuses_links_and_shadowing():
    source = pathlib.Path(_ROOT, "installation/mios-install.sh").read_text()
    for component in (".config", ".config/mios", ".config/mios/mios.toml", ".config/mios/mios.d"):
        with tempfile.TemporaryDirectory(prefix="mios-installer-link-") as tmp:
            base = pathlib.Path(tmp)
            home, outside = base / "home", base / "outside"
            home.mkdir()
            target = home / component
            target.parent.mkdir(parents=True, exist_ok=True)
            outside.mkdir()
            if component.endswith("mios.toml"):
                victim = outside / "victim.toml"
                victim.write_text('[identity]\ndefault_password="fixture-existing"\n')
                target.symlink_to(victim)
            else:
                victim = outside / "mios.toml"
                victim.write_text('[identity]\ndefault_password="fixture-existing"\n')
                target.symlink_to(outside, target_is_directory=True)
            before = victim.read_bytes()
            result = _operator_write(source, home, "fixture-new-credential")
            assert result.returncode != 0 and "NOT recorded" in result.stderr, result
            assert target.is_symlink() and victim.read_bytes() == before
            assert sorted(p.name for p in outside.iterdir()) == [victim.name]
    for fragment in ('[identity]\ndefault_password="fixture-shadow"\n', 'identity="scalar-shadow"\n', '[identity]\nbroken="unterminated\n'):
        with tempfile.TemporaryDirectory(prefix="mios-installer-fragment-") as tmp:
            home = pathlib.Path(tmp)
            tier = home / ".config/mios/mios.toml"
            fragments = tier.parent / "mios.d"
            fragments.mkdir(parents=True)
            tier.write_text('[identity]\nfullname="MiOS User"\ndefault_password="fixture-existing"\n')
            path = fragments / "90-operator.toml"
            path.write_text(fragment)
            before = tier.read_bytes()
            result = _operator_write(source, home, "fixture-new-credential")
            assert result.returncode != 0 and "90-operator.toml" in result.stderr, result
            assert tier.read_bytes() == before and path.read_text() == fragment
            assert "fixture-new-credential" not in result.stdout + result.stderr
    for kind in ("fifo", "hardlink", "directory"):
        with tempfile.TemporaryDirectory(prefix="mios-installer-file-type-") as tmp:
            home = pathlib.Path(tmp)
            tier = home / ".config/mios/mios.toml"
            tier.parent.mkdir(parents=True)
            victim = home / "victim.toml"
            victim.write_text('[identity]\ndefault_password="fixture-existing"\n')
            if kind == "fifo":
                os.mkfifo(tier)
            elif kind == "hardlink":
                os.link(victim, tier)
            else:
                tier.mkdir()
            before, mode = victim.read_bytes(), tier.lstat().st_mode
            result = _operator_write(source, home, "fixture-new-credential")
            assert result.returncode != 0 and "NOT recorded" in result.stderr, result
            assert victim.read_bytes() == before and tier.lstat().st_mode == mode
    for value in ("", "fixture-new-credential"):
        with tempfile.TemporaryDirectory(prefix="mios-installer-placeholder-") as tmp:
            home = pathlib.Path(tmp)
            tier = home / ".config/mios/mios.toml"
            fragment = tier.parent / "mios.d/90-operator.toml"
            fragment.parent.mkdir(parents=True)
            tier.write_text('[identity]\nfullname="MiOS User"\n')
            fragment.write_text('[identity]\ndefault_password=' + json.dumps(value) + '\n')
            original = fragment.read_bytes()
            result = _operator_write(source, home, "fixture-new-credential")
            assert result.returncode == 0, result.stderr
            assert tomllib.loads(tier.read_text())["identity"]["default_password"] == "fixture-new-credential"
            assert fragment.read_bytes() == original
    print("PASS installer rejects symlinks and effective fragment conflicts before replacement")


def test_operator_tier_survives_seeding_and_reports_failure():
    source = pathlib.Path(_ROOT, "installation/mios-install.sh").read_text()
    with tempfile.TemporaryDirectory(prefix="mios-installer-seed-") as tmp:
        root = pathlib.Path(tmp)
        home, skel = root / "home", root / "skel"
        tier = home / ".config/mios/mios.toml"
        tier.parent.mkdir(parents=True)
        config = home / ".config"
        config.chmod(0o700)
        tier.parent.chmod(0o700)
        fragment = tier.parent / "mios.d/90-operator.toml"
        fragment.parent.mkdir(mode=0o700)
        fragment.write_text('[identity]\nfullname="Private operator label"\n')
        fragment.chmod(0o644)
        private_before = (fragment.read_bytes(), fragment.stat().st_mode,
                          config.stat().st_mode, tier.parent.stat().st_mode,
                          config.stat().st_uid, tier.parent.stat().st_uid)
        skel.mkdir()
        tier.write_text('[identity]\ndefault_password="fixture-existing"\n[theme]\nname="custom"\n')
        (skel / "mios.toml").write_text('[identity]\nfullname="MiOS User"\n')
        passwd = root / "passwd"
        passwd.write_text(f'fixop:x:1000:1000::{home}:/bin/bash\n')
        before = tier.read_bytes()
        common = r"""
set -euo pipefail
FIXTURE_HOME="$1"
LINUX_USER=fixop
log_phase() { :; }
log_info() { :; }
log_warn() { printf '[WARN] %s\n' "$*" >&2; }
log_ok() { printf '[ OK ] %s\n' "$*"; }
log_err() { printf '[FAIL] %s\n' "$*" >&2; }
getent() { printf 'fixop:x:1000:1000::%s:/bin/bash\n' "$FIXTURE_HOME"; }
sudo() { shift 2; "$@"; }
install() {
    local args=()
    while (( $# )); do
        case "$1" in -o|-g) shift 2 ;; *) args+=("$1"); shift ;; esac
    done
    command install "${args[@]}"
}
write_operator_credential() { return 37; }
"""
        seeder = _function(source, "seed_user_skel_for_all_accounts")
        seeder = seeder.replace('/etc/skel/.config/${subdir}', str(root) + '/skel-${subdir}')
        seeder = seeder.replace('/etc/passwd', str(passwd))
        (root / "skel-mios").mkdir()
        (root / "skel-mios/mios.toml").write_text((skel / "mios.toml").read_text())
        stage = _function(source, "stage_user_profile_artifacts").replace('/etc/skel/.config/mios', str(skel))
        seeded = subprocess.run(["bash", "-c", common + seeder + '\nseed_user_skel_for_all_accounts\n', "_", str(home)], capture_output=True, text=True, timeout=30)
        assert seeded.returncode == 0 and tier.read_bytes() == before, seeded
        for _ in range(2):
            seeded = subprocess.run(["bash", "-c", common.replace('return 37;', 'return 0;') + seeder + stage + '\nstage_user_profile_artifacts\n', "_", str(home)], capture_output=True, text=True, timeout=30)
            assert seeded.returncode == 0 and tier.read_bytes() == before, seeded
            assert (fragment.read_bytes(), fragment.stat().st_mode,
                    config.stat().st_mode, tier.parent.stat().st_mode,
                    config.stat().st_uid, tier.parent.stat().st_uid) == private_before
        fresh = root / "fresh"
        fresh.mkdir()
        seeded = subprocess.run(["bash", "-c", common.replace('return 37;', 'return 0;') + seeder + stage + '\nstage_user_profile_artifacts\n', "_", str(fresh)], capture_output=True, text=True, timeout=30)
        assert seeded.returncode == 0, seeded
        assert (fresh / ".config/mios/mios.toml").read_bytes() == (skel / "mios.toml").read_bytes()
        assert stat.S_IMODE((fresh / ".config").stat().st_mode) == 0o700
        assert stat.S_IMODE((fresh / ".config/mios").stat().st_mode) == 0o700
        failed = subprocess.run(["bash", "-c", common + seeder + stage + '\nstage_user_profile_artifacts\n', "_", str(home)], capture_output=True, text=True, timeout=30)
        assert failed.returncode != 0 and "NOT recorded" in failed.stderr, failed
        assert "Linux login password was set" in failed.stderr and "mios.html" in failed.stderr
        assert tier.read_bytes() == before and "Operator credential recorded:" not in failed.stdout
        assert (fragment.read_bytes(), fragment.stat().st_mode,
                config.stat().st_mode, tier.parent.stat().st_mode,
                config.stat().st_uid, tier.parent.stat().st_uid) == private_before
        core = _function(source, "do_install_core")
        stub_core = r"""
initialize_dynamic_branding() { :; }
require_root() { :; }
detect_host_kind() { echo fixture; }
check_network() { :; }
install_prerequisites() { :; }
load_profile_defaults() { :; }
launch_configurator() { :; }
gather_user_choices() { :; }
print_summary() { :; }
trigger_mios_install() { :; }
deploy_system_prompt() { :; }
apply_user_profile() { echo LINUX-PASSWORD-SET; }
reboot_prompt() { echo INCORRECT-REBOOT; }
"""
        failed = subprocess.run(["bash", "-c", common + stub_core + seeder + stage + core + '\ndo_install_core fhs\n', "_", str(home)], capture_output=True, text=True, timeout=30)
        assert failed.returncode != 0 and "Installation incomplete: operator credential NOT recorded" in failed.stderr
        assert "LINUX-PASSWORD-SET" in failed.stdout and "INCORRECT-REBOOT" not in failed.stdout
    print("PASS caller seeding preserves operator tiers and credential failures stop the final install path")


def test_operator_skel_copy_remains_unprivileged_during_parent_swap():
    """A raced parent can redirect only the account's authority, never root's copy."""
    if os.geteuid() != 0:
        print("[SKIP] installer namespace boundary requires the private root fixture lane")
        return
    source = pathlib.Path(_ROOT, "installation/mios-install.sh").read_text()
    for selected in (False, True):
        for planted_root_copy in (False, True):
            # The container's /tmp is private. Its traversable parent allows a
            # real UID drop without changing the proof coordinator's TMPDIR.
            with tempfile.TemporaryDirectory(prefix="mios-installer-namespace-", dir="/tmp") as tmp:
                root = pathlib.Path(tmp)
                root.chmod(0o755)
                home, outside, skel = root / "home", root / "outside", root / "skel-mios"
                tier = home / ".config/mios"
                tier.mkdir(parents=True)
                for path in (home, home / ".config", tier):
                    os.chown(path, 1000, 1000)
                    path.chmod(0o700)
                outside.mkdir(mode=0o700)
                victim = outside / "system-prompt.md"
                victim.write_text("root-controlled fixture")
                victim.chmod(0o600)
                before = (victim.read_bytes(), victim.stat().st_uid, victim.stat().st_gid, victim.stat().st_mode)
                skel.mkdir(mode=0o755)
                (skel / victim.name).write_text("public default fixture")
                passwd = root / "passwd"
                passwd.write_text(f'fixop:x:1000:1000::{home}:/bin/bash\n')
                helper = root / "boundary.py"
                helper.write_text('''import os, sys
role, command = sys.argv[1], sys.argv[2:]
assert command[0] == "install"
if role == "user":
    os.setgroups([])
    os.setgid(1000)
    os.setuid(1000)
if "-d" not in command:
    os.rename(os.environ["FIXTURE_TIER"], os.environ["FIXTURE_TIER"] + ".before-swap")
    os.symlink(os.environ["FIXTURE_OUTSIDE"], os.environ["FIXTURE_TIER"])
os.execvp(command[0], command)
''')
                helper.chmod(0o644)
                common = r'''
set -euo pipefail
LINUX_USER=fixop
log_phase() { :; }
log_info() { :; }
log_warn() { :; }
log_ok() { :; }
log_err() { printf '[FAIL] %s\n' "$*" >&2; }
getent() { printf 'fixop:x:1000:1000::%s:/bin/bash\n' "$FIXTURE_HOME"; }
sudo() { [[ "$1" == -u && "$2" == fixop ]] || return 91; shift 2; "$FIXTURE_PYTHON" "$FIXTURE_HELPER" user "$@"; }
install() { "$FIXTURE_PYTHON" "$FIXTURE_HELPER" root install "$@"; }
write_operator_credential() { :; }
'''
                body = _function(source, "stage_user_profile_artifacts" if selected else "seed_user_skel_for_all_accounts")
                if selected:
                    body = body.replace('/etc/skel/.config/mios', str(skel))
                    body = 'seed_user_skel_for_all_accounts() { :; }\n' + body
                    call = 'stage_user_profile_artifacts'
                    prefix = 'sudo -u "${LINUX_USER}" install -m 0644'
                else:
                    body = body.replace('/etc/skel/.config/${subdir}', str(root) + '/skel-${subdir}').replace('/etc/passwd', str(passwd))
                    call = 'seed_user_skel_for_all_accounts'
                    prefix = 'sudo -u "$u" install -m 0644'
                assert prefix in body
                if planted_root_copy:
                    body = body.replace(prefix, 'install -o 1000 -g 1000 -m 0644')
                env = dict(os.environ, FIXTURE_HOME=str(home), FIXTURE_TIER=str(tier), FIXTURE_OUTSIDE=str(outside), FIXTURE_HELPER=str(helper), FIXTURE_PYTHON=sys.executable)
                result = subprocess.run(["bash", "-c", common + body + '\n' + call + '\n'], env=env, capture_output=True, text=True, timeout=30)
                assert tier.is_symlink(), "fixture must swap exactly at the copy boundary"
                after = (victim.read_bytes(), victim.stat().st_uid, victim.stat().st_gid, victim.stat().st_mode)
                if planted_root_copy:
                    assert result.returncode == 0 and after != before, result
                    assert victim.read_text() == "public default fixture" and victim.stat().st_uid == 1000
                else:
                    assert result.returncode != 0 and after == before, result
    print("PASS raced skel copies cannot replace/chown a root-owned target; planted root-copy control detects it")


def test_linux_install_failure_propagation():
    source = pathlib.Path(_ROOT, "installation/mios-install.sh").read_text()
    trigger = _function(source, "trigger_mios_install")
    # Redirect file probes and mutation commands into an isolated fixture.
    for path in ("/usr/libexec/mios/system-sync-env.sh",
                 "/usr/libexec/mios/miosd", "/automation/mios-apply"):
        assert path in trigger, path
        trigger = trigger.replace(path, "$MIOS_TEST_ROOT" + path)
    harness = r"""
set -euo pipefail
log_info() { printf '[INFO] %s\n' "$*"; }
log_ok() { printf '[ OK ] %s\n' "$*"; }
log_err() { printf '[FAIL] %s\n' "$*" >&2; }
log_warn() { printf '[WARN] %s\n' "$*" >&2; }
log_phase() { :; }
spin_start() { :; }
spin_stop() { :; }
prepare_fedora_host() { :; }
git() {
    printf 'git %s\n' "$*" >> "$MIOS_TEST_TRACE"
    [[ "$*" != *ls-files* || "$MIOS_TEST_FAIL" != ssot-untracked ]]
}
mios_apply_unit_presets() {
    printf 'presets %s\n' "$*" >> "$MIOS_TEST_TRACE"
    [[ "$MIOS_TEST_FAIL" != presets ]] || return 50
}
mios_root_merge() {
    printf 'root-merge %s\n' "$*" >> "$MIOS_TEST_TRACE"
    [[ "$MIOS_TEST_FAIL" != merge ]] || return 49
}
cp() {
    printf 'copy %s\n' "$*" >> "$MIOS_TEST_TRACE"
    [[ "$MIOS_TEST_FAIL" != copy ]] || return 40
    command cp "$1" "$2" "$MIOS_TEST_ROOT$3"
}
dnf5() {
    printf 'dnf %s\n' "$*" >> "$MIOS_TEST_TRACE"
    case "$1 $*" in
        install*fixture-repo*) [[ "$MIOS_TEST_FAIL" != repos ]] || return 41 ;;
        install*fixture-system*) [[ "$MIOS_TEST_FAIL" != packages ]] || return 42 ;;
        makecache*) [[ "$MIOS_TEST_FAIL" != cache ]] || return 43 ;;
    esac
    printf 'Fixture transaction completed\n'
}
dnf() { dnf5 "$@"; }
rpm() { printf 'no package provides fixture-system\n'; return 1; }
systemd-sysusers() {
    printf 'sysusers\n' >> "$MIOS_TEST_TRACE"
    [[ "$MIOS_TEST_FAIL" != sysusers ]]
}
systemd-tmpfiles() {
    printf 'tmpfiles\n' >> "$MIOS_TEST_TRACE"
    [[ "$MIOS_TEST_FAIL" != tmpfiles ]]
}
systemctl() {
    printf 'systemctl %s\n' "$*" >> "$MIOS_TEST_TRACE"
    [[ "$1" != daemon-reload || "$MIOS_TEST_FAIL" != reload ]]
}
chmod() { printf 'CHMOD MUTATION\n' >> "$MIOS_TEST_TRACE"; return 45; }
find() { printf 'FIND MUTATION\n' >> "$MIOS_TEST_TRACE"; return 46; }
_resolve_mios_toml() { printf '%s/mios.toml\n' "$MIOS_TEST_ROOT"; }
get_packages_from_toml() {
    [[ "$MIOS_TEST_FAIL" != repos-resolve ]] || return 47
    printf 'fixture-repo\n'
}
get_all_packages_except() {
    [[ "$MIOS_TEST_FAIL" != packages-resolve ]] || return 48
    [[ "$MIOS_TEST_FAIL" != empty-packages ]] || return 0
    printf 'fixture-system\n'
}
INSTALL_MODE=fhs
MIOS_REPO=fixture-system-repository
BOOTSTRAP_REPO="$MIOS_TEST_ROOT/bootstrap"
DEFAULT_BRANCH=main
MIOS_FHS_TOTAL_ROOT_MERGE=1
"""
    failures = {
        "copy": "Failed to apply bootstrap overlay",
        "repos": "Repository package installation failed",
        "cache": "Repository metadata refresh failed",
        "packages": "System package installation failed",
        "repos-resolve": "Failed to resolve repository packages",
        "packages-resolve": "Failed to resolve system packages",
        "empty-packages": "No system packages resolved",
        "sysusers": "System user provisioning failed",
        "tmpfiles": "Persistent directory provisioning failed",
        "reload": "Systemd daemon reload failed",
        "environment": "Environment synchronization failed",
        "merge": "Failed to merge mios.git",
        "ssot-untracked": "does not track the SSOT",
        "stages": "Some MiOS stages failed",
        "stages-refused": "install stages could not be run",
        "runtime": "Native runtime catalog is incomplete",
        "presets": "MiOS unit enablement failed",
    }
    with tempfile.TemporaryDirectory(prefix="mios-install-failures-") as tmp:
        root = pathlib.Path(tmp)
        for directory in (".git", "bootstrap/etc", "bootstrap/usr/libexec/mios",
                          "etc", "usr/libexec/mios", "automation"):
            (root / directory).mkdir(parents=True)
        for name, mode in (("config.toml", 0o644), ("fixture-tool", 0o755)):
            artifact = root / "bootstrap/usr/libexec/mios" / name
            artifact.write_text("fixture\n")
            artifact.chmod(mode)
        for name, failure in (
            ("usr/libexec/mios/system-sync-env.sh", "environment"),
            ("usr/libexec/mios/miosd", "runtime"),
        ):
            script = root / name
            script.write_text('#!/bin/bash\necho "' + name + ' $*" >> "$MIOS_TEST_TRACE"\n'
                              '[[ "$MIOS_TEST_FAIL" != ' + failure + ' ]]\n')
            script.chmod(0o755)
        (root / "automation/mios-apply").write_text(
            'import os, sys\n'
            'open(os.environ["MIOS_TEST_TRACE"], "a").write("mios-apply " + " ".join(sys.argv[1:]) + "\\n")\n'
            'sys.exit({"stages": 3, "stages-refused": 1}.get(os.environ["MIOS_TEST_FAIL"], 0))\n')
        trace = root / "trace"
        for failure in ("", *failures):
            trace.write_text("")
            env = dict(os.environ, MIOS_TEST_ROOT=tmp,
                       MIOS_TEST_TRACE=str(trace), MIOS_TEST_FAIL=failure)
            result = subprocess.run(
                ["bash", "-c", harness + trigger + "\ntrigger_mios_install\n"],
                env=env, capture_output=True, text=True)
            recorded = trace.read_text()
            assert "MUTATION" not in recorded, recorded
            assert "dnf install -y fixture-repo" in recorded or "dnf install" not in recorded, recorded
            if failure:
                assert result.returncode != 0, (failure, result)
                assert failures[failure] in result.stderr, (failure, result)
                assert "FHS system init complete" not in result.stdout, result
                # A failed stage does not keep the installed units disabled.
                assert (result.returncode == 3) == (failure == "stages"), (failure, result)
                assert failure != "stages" or "presets /" in recorded, recorded
            else:
                assert result.returncode == 0, result
                assert "FHS system init complete" in result.stdout, result
                assert "dnf install -y --best --skip-unavailable fixture-system" in recorded
                assert "No repository offers: fixture-system" in result.stdout + result.stderr, result
                assert "sysusers" in recorded and "tmpfiles" in recorded
                assert "root-merge / fixture-system-repository main" in recorded
                order = [recorded.index(step) for step in (
                    "root-merge", "dnf install -y --best", "tmpfiles",
                    "mios-apply --apply",
                    "usr/libexec/mios/miosd native-runtime-check --root /",
                    "presets /")]
                assert order == sorted(order), recorded
                for name, mode in (("config.toml", 0o644), ("fixture-tool", 0o755)):
                    assert (root / "usr/libexec/mios" / name).stat().st_mode & 0o777 == mode
        print(f"PASS fixture merge/overlay/package/init/native path and {len(failures)} injected failures; modes preserved")


def _roster(scope):
    units = {}
    for preset in sorted(pathlib.Path(_ROOT, f"usr/lib/systemd/{scope}-preset").glob("*mios*.preset")):
        for line in preset.read_text().splitlines():
            words = line.split()
            if len(words) >= 2 and words[0] in ("enable", "disable"):
                units.setdefault(words[1], words[0])
    return units


def test_unit_presets_enable_the_roster():
    """mios-unit-presets enables the real preset roster in a hermetic root (real systemctl --root), once per unit."""
    tool = ["bash", os.path.join(_ROOT, "tools/lib/miosd.sh"), "mios-unit-presets"]
    ssot = os.path.join(_ROOT, "usr/share/mios/mios.toml")
    with open(ssot, "rb") as stream:
        hold = set(tomllib.load(stream)["security"]["preset_hold"]["units"])
    with tempfile.TemporaryDirectory(prefix="mios-unit-presets-") as tmp:
        root = pathlib.Path(tmp, "root")
        (root / "usr/lib/systemd").mkdir(parents=True)
        (root / "etc").mkdir()
        for sub in ("system", "user", "system-preset", "user-preset"):
            subprocess.run(["cp", "-a", os.path.join(_ROOT, "usr/lib/systemd", sub),
                            str(root / "usr/lib/systemd" / sub)], check=True)
        env = {k: v for k, v in os.environ.items()
               if not k.startswith("MIOS_") or k in ("MIOS_MIOSD_BIN", "MIOS_NATIVE_BIN_DIR")}
        env.update(MIOS_VENDOR_TOML=ssot, MIOS_HOST_TOML=os.path.join(tmp, "absent.toml"),
                   MIOS_HOST_TOML_D=os.path.join(tmp, "absent.d"))

        def apply(target=root, **extra):
            return subprocess.run([*tool, "--root", str(target)], capture_output=True, text=True,
                                  timeout=300, env=dict(env, **extra))

        def states(scope, units):
            flag = ["--global"] if scope == "user" else []
            out = subprocess.run(["systemctl", f"--root={root}", *flag, "is-enabled", "--", *units],
                                 capture_output=True, text=True).stdout.split()
            return dict(zip(units, out))

        def systemctl(*args):
            subprocess.run(["systemctl", f"--root={root}", *args], check=True, capture_output=True)

        probe = subprocess.run([*tool, "--help"], capture_output=True, text=True, env=env)
        if probe.returncode == 127:
            print(f"SKIP unit presets: {probe.stderr.strip()}")
            return
        assert probe.returncode == 0, probe

        checked = {}
        for scope in ("system", "user"):
            roster = _roster(scope)
            present = [u for u in roster if (root / f"usr/lib/systemd/{scope}" / u).exists()]
            before = states(scope, present)
            # A template without DefaultInstance= has nothing to enable.
            checked[scope] = [u for u in present if before[u] in ("enabled", "disabled")
                              and "@." not in u]
            # Pre-fix control: a merged root with no preset step leaves every
            # roster unit disabled (the observed "MiOS services remain disabled").
            assert any(roster[u] == "enable" for u in checked[scope]), (scope, checked)
            assert all(before[u] == "disabled" for u in checked[scope]), (scope, before)
        # A unit the presets turn off stays as its host has it: tailscaled.service may be the only way in.
        (root / "usr/lib/systemd/system/tailscaled.service").write_text(
            "[Service]\nExecStart=/usr/bin/true\n[Install]\nWantedBy=multi-user.target\n")
        systemctl("enable", "tailscaled.service")
        result = apply()
        assert result.returncode == 0, result
        assert hold <= set(_roster("system")), hold - set(_roster("system"))
        for scope in ("system", "user"):
            roster, after = _roster(scope), states(scope, checked[scope])
            wrong = {u: after[u] for u in checked[scope]
                     if after[u] != ("disabled" if u in hold else roster[u] + "d")}
            assert not wrong, (scope, wrong)
        held = [u for u in checked["system"] if u in hold]
        assert held and all(u in result.stdout for u in held), (held, result.stdout)
        assert states("system", ["tailscaled.service"]) == {"tailscaled.service": "enabled"}
        # Once per unit: the owner's later `disable` stays, and a unit an update adds is enabled.
        systemctl("disable", "mios-role.service")
        with open(root / "usr/lib/systemd/system-preset/90-mios.preset", "a") as stream:
            for name in ("new-in-update", "moved", "owner-off"):
                stream.write(f"enable mios-{name}.service\n")
                (root / f"usr/lib/systemd/system/mios-{name}.service").write_text(
                    "[Service]\nExecStart=/usr/bin/true\n[Install]\nWantedBy=getty-pre.target\n")
        # A preset of the owner is read first: the unit stays off, and is not taken for enabled.
        owner = root / "etc/systemd/system-preset/10-owner.preset"
        owner.parent.mkdir(parents=True, exist_ok=True)
        owner.write_text("disable mios-owner-off.service\n")
        systemctl("enable", "mios-moved.service")
        result = apply()
        assert result.returncode == 0, result
        assert "kept off by another preset on this host: mios-owner-off.service" in result.stdout, result
        assert states("system", ["mios-role.service", "mios-new-in-update.service", "mios-owner-off.service"]) == {
            "mios-role.service": "disabled", "mios-new-in-update.service": "enabled", "mios-owner-off.service": "disabled"}
        # An update moves units to another target: an enabled one follows, a disabled one stays off.
        owner.unlink()
        systemctl("disable", "mios-new-in-update.service")
        for name in ("new-in-update", "moved"):
            unit = root / f"usr/lib/systemd/system/mios-{name}.service"
            unit.write_text(unit.read_text().replace("getty-pre", "multi-user"))
        assert apply().returncode == 0
        wants = root / "etc/systemd/system/multi-user.target.wants"
        assert (wants / "mios-moved.service").is_symlink() and not (wants / "mios-new-in-update.service").is_symlink()
        assert states("system", ["mios-owner-off.service"]) == {"mios-owner-off.service": "enabled"}
        # Negative controls: an unreadable SSOT enables nothing, and a root without any
        # roster unit is an error rather than an empty success.
        broken = pathlib.Path(tmp, "broken.toml")
        broken.write_text("[security\n")
        assert apply(MIOS_VENDOR_TOML=str(broken)).returncode == 3
        empty = pathlib.Path(tmp, "empty")
        (empty / "usr/lib/systemd/system-preset").mkdir(parents=True)
        (empty / "usr/lib/systemd/system-preset/90-mios.preset").write_text("enable mios-absent.service\n")
        none = apply(empty)
        assert none.returncode == 1 and "no MiOS preset roster unit" in none.stderr, none
    installer = pathlib.Path(_ROOT, "installation/mios-install.sh").read_text()
    assert "/usr/libexec/mios/mios-unit-presets --root" in _function(installer, "mios_apply_unit_presets")
    # A host that is updated, not installed, gets them from the role engine.
    assert "/usr/libexec/mios/mios-unit-presets ||" in pathlib.Path(_ROOT, "usr/libexec/mios/role-apply").read_text()
    assert "/usr/libexec/mios/role-apply --no-start" in pathlib.Path(_ROOT, "usr/bin/mios-pull").read_text()
    # The role engine picks the role target: one the presets enable would conflict with it at every boot.
    roles = [u for u, what in _roster("system").items() if what == "enable" and u.endswith(".target")
             and "Conflicts=mios-" in (pathlib.Path(_ROOT, "usr/lib/systemd/system", u).read_text())]
    assert not roles, roles
    print(f"PASS unit presets: {len(checked['system'])} system + {len(checked['user'])} user roster units "
          f"disabled before, at their preset after, {len(held)} held; a later disable and the host's own units stay")


def test_pull_lets_fapolicyd_run_new_programs():
    """fapolicyd refuses a program that is not in its trust list, as every program an update adds."""
    pull = pathlib.Path(_ROOT, "usr/bin/mios-pull").read_text()
    assert pull.index("\n    trust_new_programs") < pull.index("/usr/libexec/mios/role-apply --no-start")
    function = _function(pull, "trust_new_programs")
    harness = """set -euo pipefail
trusted=0 NS=run
warn() { echo "WARN $*"; }
sleep() { trusted=$((trusted + 1)); }
run() {
    case "$*" in
        "systemctl -q is-active fapolicyd.service") [[ "$ACTIVE" == 1 ]] ;;
        */mios-unit-presets*) (( trusted > 2 )) && echo "presets can run" >&2 ;;
        *) echo "$*" >&2; [[ "$*" != "$FAILS"* ]] ;;
    esac
}
""" + function + "\ntrust_new_programs\necho done\n"
    steps = ["/usr/libexec/mios/miosd harden --refresh-trust-only", "fapolicyd-cli --update"]
    for active, fails, want in (("0", "none", []), ("1", "none", steps), ("1", "/usr", steps[:1])):
        result = subprocess.run(["bash", "-c", harness], capture_output=True, text=True, timeout=60,
                                env=dict(os.environ, ACTIVE=active, FAILS=fails))
        assert result.returncode == 0 and result.stdout.endswith("done\n"), result
        assert result.stderr.splitlines() == want, result
        assert ("WARN" in result.stdout) == (fails != "none"), result
    print("PASS mios-pull: fapolicyd learns the new programs before they run")


def test_native_runtime_check_rejects_dynamic_or_missing():
    """The installer's last native gate: miosd native-runtime-check over a disposable root.

    Every catalog path of the tree's SSOT points at one static miosd; then one
    entry becomes a dynamic ELF, then disappears. Both must fail the check.
    """
    import tomllib
    miosd = os.environ.get("MIOS_MIOSD_BIN") or "/usr/libexec/mios/miosd"
    assert os.access(miosd, os.X_OK), f"native miosd required ({miosd}); absence is not a skipped test"
    dynamic = next(p for p in ("/usr/bin/ls", "/bin/ls") if os.path.exists(p))
    ssot = pathlib.Path(_ROOT, "usr/share/mios/mios.toml")
    native = tomllib.loads(ssot.read_text())["build"]["native"]
    categories = native["categories"]
    env = {k: v for k, v in os.environ.items() if k not in ("MIOS_TOML", "MIOS_VENDOR_TOML")}
    with tempfile.TemporaryDirectory(prefix="mios-native-runtime-") as tmp:
        root = pathlib.Path(tmp)
        (root / "usr/share/mios").mkdir(parents=True)
        (root / "usr/share/mios/mios.toml").write_bytes(ssot.read_bytes())
        paths = []
        for category in categories.values():
            directory = root / category["install_dir"].lstrip("/")
            directory.mkdir(parents=True, exist_ok=True)
            for binary in category["binaries"]:
                (directory / binary).symlink_to(miosd)
                paths.append(directory / binary)
                # The production catalog also requires compatibility paths to
                # target the canonical FHS path, not the external fixture ELF.
                aliases = list(category.get("compat_dirs", []))
                if category.get("expose_bin", False):
                    aliases.append("/usr/bin")
                for alias in aliases:
                    if alias == category["install_dir"]:
                        continue
                    alias_directory = root / alias.lstrip("/")
                    alias_directory.mkdir(parents=True, exist_ok=True)
                    (alias_directory / binary).symlink_to(
                        pathlib.PurePosixPath(category["install_dir"]) / binary)

        for name, route in native.get("aliases", {}).items():
            category = next(group for group in categories.values() if route["binary"] in group["binaries"])
            directories = [category["install_dir"], *category.get("compat_dirs", [])]
            if category.get("expose_bin", False):
                directories.append("/usr/bin")
            for directory in set(directories):
                path = root / directory.lstrip("/") / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.symlink_to(pathlib.PurePosixPath(category["install_dir"]) / route["binary"])

        def check():
            return subprocess.run([miosd, "native-runtime-check", "--root", str(root)],
                                  env=env, capture_output=True, text=True, timeout=60)
        result = check()
        assert result.returncode == 0 and "native artifacts verified" in result.stdout, result
        alias = root / "usr/libexec/mios/mios-gen"
        expected = pathlib.PurePosixPath("/usr/bin/mios-gen")
        assert alias.readlink() == expected
        alias.unlink()
        alias.symlink_to("/usr/bin/not-the-canonical-generator")
        result = check()
        assert result.returncode == 1 and "native compatibility" in result.stderr, result
        alias.unlink()
        result = check()
        assert result.returncode == 1 and "native compatibility" in result.stderr, result
        alias.symlink_to(expected)
        assert check().returncode == 0
        victim = root / "usr/bin/mios-gen"
        assert victim in paths
        victim.unlink()
        victim.symlink_to(dynamic)
        result = check()
        assert result.returncode == 1 and "mios-gen" in result.stderr, result
        victim.unlink()
        result = check()
        assert result.returncode == 1 and "mios-gen" in result.stderr, result
    print(f"PASS native runtime check: {len(paths)} catalog paths verified; dynamic, missing and divergent compatibility artifacts fail")


def test_target_prerequisite_failures_stop_the_target():
    """A prerequisite dnf cannot install fails the dispatcher instead of being ignored."""
    source = pathlib.Path(_ROOT, "installation/mios-install.sh").read_text()
    prereqs = _function(source, "resolve_target_prereqs")
    harness = r"""
set -euo pipefail
log_info() { echo "[INFO] $*"; }
log_err() { echo "[FAIL] $*" >&2; }
die() { log_err "$*"; exit 1; }
rpm() { [[ "$2" != podman ]]; }
cargo() { :; }
sudo() { "$@"; }
dnf() { echo "dnf $*" >> "$MIOS_TEST_TRACE"; [[ "$MIOS_TEST_FAIL" != dnf ]]; }
"""
    with tempfile.TemporaryDirectory(prefix="mios-prereqs-") as tmp:
        trace = pathlib.Path(tmp, "trace")
        for failure in ("", "dnf"):
            trace.write_text("")
            result = subprocess.run(
                ["bash", "-c", harness + prereqs +
                 "\nresolve_target_prereqs fedora\necho TARGET-RAN\n"],
                env=dict(os.environ, MIOS_TEST_TRACE=str(trace), MIOS_TEST_FAIL=failure),
                capture_output=True, text=True)
            assert "dnf install -y podman" in trace.read_text(), result
            if failure:
                assert result.returncode == 1, result
                assert "Failed to install prerequisites for target 'fedora': podman" in result.stderr
                assert "TARGET-RAN" not in result.stdout, result
            else:
                assert result.returncode == 0 and "TARGET-RAN" in result.stdout, result
    print("PASS failed prerequisite install stops the target")


OS_RELEASE_FIXTURES = {
    "fedora": ('ID=fedora\nVERSION_ID=44\nPLATFORM_ID="platform:f44"\n', True),
    "fedora-without-platform": ('ID=fedora\nVERSION_ID=45\n', True),
    "mios-overlaid-fedora": ('ID=mios\nID_LIKE="fedora coreos"\nPLATFORM_ID="platform:f44"\n', True),
    "ubuntu": ('ID=ubuntu\nID_LIKE=debian\nVERSION_ID="24.04"\n', False),
    "rhel-family": ('ID="rhel"\nID_LIKE="fedora"\nPLATFORM_ID="platform:el9"\n', False),
    "fedora-substring": ('ID=notfedora\nPLATFORM_ID="platform:f44"\n', False),
    "no-platform": ('ID=fedora\n', False),
    "empty": ("", False),
    "missing": (None, False),
}


def test_unsupported_host_rejected_before_mutation():
    """do_install_core classifies os-release before any package manager or mutation runs."""
    source = pathlib.Path(_ROOT, "installation/mios-install.sh").read_text()
    functions = "\n".join(_function(source, name) for name in (
        "detect_host_kind", "mios_os_release_kind", "do_install_core"))
    assert functions.count("/etc/os-release") == 1, "one os-release reader"
    functions = functions.replace("/etc/os-release", '"$MIOS_TEST_OS_RELEASE"')
    steps = ("check_network", "install_prerequisites", "load_profile_defaults",
             "launch_configurator", "gather_user_choices", "print_summary",
             "trigger_mios_install", "deploy_system_prompt", "apply_user_profile",
             "stage_user_profile_artifacts", "reboot_prompt", "dnf", "dnf5", "git")
    harness = "set -euo pipefail\n" + "".join(
        f'{step}() {{ echo "MUTATION {step}"; exit 44; }}\n' for step in steps) + r"""
log_info() { echo "[INFO] $*"; }
log_err() { echo "[FAIL] $*" >&2; }
log_phase() { :; }
initialize_dynamic_branding() { :; }
require_root() { :; }
bootc() { return 1; }
"""
    with tempfile.TemporaryDirectory(prefix="mios-os-release-") as tmp:
        for name, (text, supported) in OS_RELEASE_FIXTURES.items():
            release = pathlib.Path(tmp, name)
            if text is not None:
                release.write_text(text)
            result = subprocess.run(
                ["bash", "-c", harness + functions + "\ndo_install_core fhs\n"],
                env=dict(os.environ, MIOS_TEST_OS_RELEASE=str(release)),
                capture_output=True, text=True)
            if supported:
                assert result.returncode == 44, (name, result)
                assert "Detected host: fhs-fedora" in result.stdout, (name, result)
                assert "MUTATION check_network" in result.stdout, (name, result)
            else:
                assert result.returncode == 1, (name, result)
                assert "Host is not Fedora" in result.stderr, (name, result)
                assert "MUTATION" not in result.stdout, (name, result)
    print(f"PASS os-release classification over {len(OS_RELEASE_FIXTURES)} fixtures; rejection precedes mutation")


def _bootstrap_root():
    """mios-bootstrap checkout (Law 15): MIOS_BOOTSTRAP_ROOT or the sibling directory."""
    for candidate in (os.environ.get("MIOS_BOOTSTRAP_ROOT"), os.path.join(_ROOT, "..", "mios-bootstrap")):
        if candidate and os.path.isfile(os.path.join(candidate, "field", "MiOS-Field.sh")):
            return pathlib.Path(candidate).resolve()
    return None


def test_bootstrap_launchers_reach_the_installer():
    """bootstrap.sh / install.sh reach installation/mios-install.sh, checked out or piped.

    A PATH shim bounds bash nesting so a launcher loop fails fast (exit 99)
    instead of recursing; a curl shim fails so no network is touched.
    """
    bootstrap = _bootstrap_root()
    if bootstrap is None:
        print("SKIP bootstrap launchers: no mios-bootstrap checkout (set MIOS_BOOTSTRAP_ROOT)")
        return
    with tempfile.TemporaryDirectory(prefix="mios-bootstrap-launch-") as tmp:
        tmp = pathlib.Path(tmp)
        tree, shims, elsewhere = tmp / "bootstrap", tmp / "shims", tmp / "elsewhere"
        subprocess.run(["git", "clone", "-q", str(bootstrap), str(tree)], check=True)
        for name in ("bootstrap.sh", "install.sh", "build-mios.sh", "field", "installation"):
            source = bootstrap / name
            if source.is_dir():
                subprocess.run(["cp", "-a", f"{source}/.", str(tree / name)], check=True)
            else:
                (tree / name).write_bytes(source.read_bytes())
        (tree / "installation/mios-install.sh").write_text(
            '#!/usr/bin/env bash\nprintf \'INSTALLER-REACHED target=%s\\n\' "$1"\nshift\nprintf \'ARG:%s\\n\' "$@"\nexit 37\n')
        for args in (["add", "-A"], ["-c", "user.name=MiOS", "-c", "user.email=mios@example.invalid",
                                     "commit", "-q", "-m", "fixture", "--allow-empty"]):
            subprocess.run(["git", "-C", str(tree), *args], check=True)
        shims.mkdir()
        elsewhere.mkdir()
        # Piped invocations must never adopt executable fragments from cwd.
        (elsewhere / "field").mkdir()
        for shadow in (elsewhere / "install.sh", elsewhere / "field/MiOS-Field.sh"):
            shadow.write_text('#!/usr/bin/bash\necho SHADOW-EXECUTED\nexit 88\n')
        (shims / "git").write_text(
            '#!/usr/bin/bash\ncase "$*" in *https://*|*ssh://*) exit 23;; esac\nexec /usr/bin/git "$@"\n')
        (shims / "bash").write_text(
            "#!/usr/bin/bash\nd=$(( ${MIOS_TEST_DEPTH:-0} + 1 )); export MIOS_TEST_DEPTH=$d\n"
            '[ "$d" -le 8 ] || { echo "RECURSION depth $d" >&2; exit 99; }\n'
            'exec /usr/bin/bash "$@"\n')
        (shims / "curl").write_text(
            '#!/usr/bin/bash\nif [[ -n "${MIOS_TEST_CURL_INSTALL_FILE:-}" && "$*" == *raw.githubusercontent.com/mios-dev/mios-bootstrap/main/install.sh* ]]; then\n'
            'cat "$MIOS_TEST_CURL_INSTALL_FILE"\nelse exit 22; fi\n')
        (shims / "bootc").write_text("#!/usr/bin/bash\nexit 1\n")
        for shim in shims.iterdir():
            shim.chmod(0o755)
        env = dict(os.environ, PATH=f"{shims}:{os.environ['PATH']}", MIOS_NO_COLOR="1")
        env.pop("INSTALL_MODE", None)
        for launcher in ("bootstrap.sh", "install.sh"):
            for mode, repo in (("checkout", None), ("piped", str(tree)),
                               ("piped-unreachable", str(tmp / "missing")),
                               ("piped-fetch-failed", "https://example.invalid/mios-bootstrap.git")):
                run_env = dict(env, MIOS_BOOTSTRAP_REPO=repo) if repo else env
                if mode == "checkout":
                    result = subprocess.run(["bash", str(tree / launcher)], cwd=elsewhere,
                                            env=run_env, capture_output=True, text=True, timeout=60)
                else:
                    result = subprocess.run(["bash"], input=(tree / launcher).read_text(), cwd=elsewhere,
                                            env=run_env, capture_output=True, text=True, timeout=60)
                label = (launcher, mode, result.returncode, result.stdout[-400:], result.stderr[-400:])
                assert "SHADOW-EXECUTED" not in result.stdout, label
                if mode in ("piped-unreachable", "piped-fetch-failed"):
                    assert result.returncode not in (0, 37, 99), label
                    assert "INSTALLER-REACHED" not in result.stdout, label
                else:
                    assert result.returncode == 37, label
                    assert "INSTALLER-REACHED target=fedora" in result.stdout, label
        # Exercise full-checkout acquisition/reuse offline with real Git. The
        # bootstrap alias receives its official install resolver through curl's
        # fixture transport; the selected repository remains the explicit URI.
        for launcher in ("bootstrap.sh", "install.sh"):
            clone = tmp / ("clone-" + launcher)
            clone_env = dict(env, MIOS_BOOTSTRAP_REPO=tree.as_uri(),
                             MIOS_BOOTSTRAP_ROOT=str(clone),
                             MIOS_TEST_CURL_INSTALL_FILE=str(tree / "install.sh"))
            for attempt in range(2):
                result = subprocess.run(["bash"], input=(tree / launcher).read_text(),
                                        cwd=elsewhere, env=clone_env, capture_output=True,
                                        text=True, timeout=60)
                assert result.returncode == 37, (launcher, attempt, result)
                assert "INSTALLER-REACHED target=fedora" in result.stdout, result
            subprocess.run(["git", "-C", str(clone), "config", "remote.origin.url",
                            "https://example.invalid/unrelated.git"], check=True)
            result = subprocess.run(["bash"], input=(tree / launcher).read_text(),
                                    cwd=elsewhere, env=clone_env, capture_output=True,
                                    text=True, timeout=60)
            assert result.returncode not in (0, 37, 99), result
            assert "INSTALLER-REACHED" not in result.stdout, result
        for launcher in ("bootstrap.sh", "install.sh"):
            result = subprocess.run(["bash", str(tree / launcher), "--fixture", "two words"],
                                    cwd=elsewhere, env=dict(env, INSTALL_MODE="bootc"),
                                    capture_output=True, text=True, timeout=60)
            assert result.returncode == 37, result
            assert "INSTALLER-REACHED target=bootc" in result.stdout, result
            assert "ARG:--fixture\nARG:two words\n" in result.stdout, result
        # The README's form: bash -c "$(curl ...)". There is no checkout, no input and no BASH_SOURCE.
        for launcher in ("install.sh", "build-mios.sh"):
            result = subprocess.run(["bash", "-c", (tree / launcher).read_text()], cwd=elsewhere, stdin=subprocess.DEVNULL,
                                    env=dict(env, MIOS_BOOTSTRAP_REPO=tree.as_uri(), MIOS_BOOTSTRAP_ROOT=str(tmp / ("c-" + launcher)),
                                             MIOS_TEST_CURL_INSTALL_FILE=str(tree / "install.sh")),
                                    capture_output=True, text=True, timeout=60)
            assert result.returncode == 37 and "INSTALLER-REACHED target=fedora" in result.stdout, (launcher, result)
        result = subprocess.run(["bash", str(tree / "build-mios.sh")], cwd=elsewhere, env=env, capture_output=True, text=True, timeout=60)
        assert result.returncode == 37 and "INSTALLER-REACHED target=fedora" in result.stdout, result
        # A clone an earlier run left is brought up to date first.
        (tree / "installation/mios-install.sh").write_text("#!/usr/bin/env bash\necho NEWER-INSTALLER\n")
        subprocess.run(["git", "-C", str(tree), "-c", "user.name=MiOS", "-c", "user.email=mios@example.invalid",
                        "commit", "-q", "-am", "newer"], check=True)
        result = subprocess.run(["bash", "-c", (tree / "install.sh").read_text()], cwd=elsewhere, stdin=subprocess.DEVNULL,
                                env=dict(env, MIOS_BOOTSTRAP_REPO=tree.as_uri(), MIOS_BOOTSTRAP_ROOT=str(tmp / "c-install.sh")),
                                capture_output=True, text=True, timeout=60)
        assert "NEWER-INSTALLER" in result.stdout, result
        # Standalone launcher files cannot borrow a sibling's backend.
        orphan = tmp / "orphan"
        orphan.mkdir()
        for launcher in ("bootstrap.sh", "install.sh"):
            entry = orphan / launcher
            entry.write_bytes((tree / launcher).read_bytes())
            result = subprocess.run(["bash", str(entry)], cwd=elsewhere, env=env,
                                    capture_output=True, text=True, timeout=60)
            assert result.returncode not in (0, 37, 99), result
            assert "SHADOW-EXECUTED" not in result.stdout, result
        installer = tree / "installation/mios-install.sh"
        installer.unlink()
        outside = tmp / "outside-installer"
        outside.write_text('#!/usr/bin/bash\necho SHADOW-EXECUTED\nexit 88\n')
        installer.symlink_to(outside)
        for entry in (tree / "bootstrap.sh", tree / "install.sh", tree / "field/MiOS-Field.sh"):
            args = ["install"] if entry.name == "MiOS-Field.sh" else []
            result = subprocess.run(["bash", str(entry), *args], cwd=elsewhere, env=env,
                                    capture_output=True, text=True, timeout=60)
            assert result.returncode not in (0, 37, 88, 99), result
            assert "SHADOW-EXECUTED" not in result.stdout, result
        installer.unlink()
        for launcher in ("bootstrap.sh", "install.sh"):
            result = subprocess.run(["bash", str(tree / launcher)], cwd=elsewhere, env=env,
                                    capture_output=True, text=True, timeout=60)
            assert result.returncode not in (0, 37, 99), result
    print("PASS bootstrap checkout/piped entries reach the installer; fetch/missing/escape/sibling/cwd-shadow controls fail closed")



def test_offline_upgrade_runtime_producer():
    """The real phase publishes the canonical executable and compatibility alias."""
    source = pathlib.Path(_ROOT, "automation/50-uupd-installer.sh")
    harness = r"""
set -euo pipefail
source "$MIOS_TEST_PRODUCER_SOURCE"
install_packages() { :; }
systemctl() { :; }
_stage_args() {
    _stage=()
    for item in "$@"; do
        case "$item" in /usr|/usr/*) item="$MIOS_TEST_STAGE$item";; esac
        _stage+=("$item")
    done
}
install() {
    [[ "$MIOS_TEST_FAIL" != directories ]] || return 61
    _stage_args "$@"; command install "${_stage[@]}"
}
cp() {
    [[ "$MIOS_TEST_FAIL" != copy ]] || return 62
    _stage_args "$@"; command cp "${_stage[@]}"
    if [[ "$MIOS_TEST_FAIL" == corrupt ]]; then printf '\ncorrupt\n' >> "${_stage[-1]}"; fi
}
chmod() {
    [[ "$MIOS_TEST_FAIL" != permissions ]] || return 63
    _stage_args "$@"; command chmod "${_stage[@]}"
}
ln() {
    [[ "$MIOS_TEST_FAIL" != link ]] || return 64
    local -a args=("$@")
    local last=$(("${#args[@]}" - 1))
    args[$last]="$MIOS_TEST_STAGE${args[$last]}"
    if [[ "$MIOS_TEST_FAIL" == wrong-link ]]; then
        command ln -sf /not-the-updater "${args[$last]}"
    else
        command ln "${args[@]}"
    fi
}
cmp() { _stage_args "$@"; command cmp "${_stage[@]}"; }
readlink() { _stage_args "$@"; command readlink "${_stage[@]}"; }
install_uupd_subsystem
"""
    with tempfile.TemporaryDirectory(prefix="mios-offline-producer-") as tmp:
        stage = pathlib.Path(tmp)
        for failure in ("", "directories", "copy", "permissions", "link", "corrupt", "wrong-link"):
            root = stage / (failure or "good")
            root.mkdir()
            env = dict(os.environ, MIOS_TEST_STAGE=str(root), MIOS_TEST_FAIL=failure,
                       MIOS_TEST_PRODUCER_SOURCE=str(source))
            result = subprocess.run(["bash", "-c", harness], env=env, capture_output=True,
                                    text=True, timeout=60)
            if failure:
                assert result.returncode != 0, (failure, result)
                assert "Installed /usr/bin/mios-offline-upgrade and" not in result.stdout, (failure, result)
                continue
            assert result.returncode == 0, result
            binary = root / "usr/bin/mios-offline-upgrade"
            alias = root / "usr/libexec/mios/mios-offline-upgrade"
            assert binary.read_bytes() == source.read_bytes()
            assert binary.stat().st_mode & 0o777 == 0o755
            assert alias.readlink() == pathlib.PurePosixPath("/usr/bin/mios-offline-upgrade")
            help_result = subprocess.run(["bash", str(binary), "--help"],
                                         capture_output=True, text=True, timeout=60)
            assert help_result.returncode == 0 and "mios-offline-upgrade" in help_result.stdout, help_result
            # Where the phase writes the uupd configuration, it comes from this tree's
            # [updates.uupd] (not the installed vendor file) and lands in the stage.
            if os.path.isdir("/usr/lib/uupd") or os.access("/usr/lib", os.W_OK):
                config_path = root / "usr/lib/uupd/config.json"
                config = json.loads(config_path.read_text())
                assert {"checks", "modules"} <= config.keys(), config
                assert config_path.stat().st_mode & 0o777 == 0o644
        unit = pathlib.Path(_ROOT, "usr/lib/systemd/system/mios-offline-upgrade.service").read_text()
        assert "ExecStart=/usr/bin/mios-offline-upgrade --reboot-mode auto" in unit
    print("PASS offline updater producer: exact canonical bytes/mode/link/help; six failed/corrupt publication controls reject success")

def test_legacy_bootstrap_failures():
    """automation/install-bootstrap.sh starts the one installer, from its checkout or from a clone when it is piped."""
    entry = pathlib.Path(_ROOT, "automation/install-bootstrap.sh").read_text()
    with tempfile.TemporaryDirectory(prefix="mios-entry-") as tmp:
        repo, shims = pathlib.Path(tmp, "repo"), pathlib.Path(tmp, "shims")
        for directory in (repo / "automation", repo / "installation", shims):
            directory.mkdir(parents=True)
        (repo / "automation/install-bootstrap.sh").write_text(entry)
        # Both older entries were installers of their own: one cloned the wrong repository, one fetched a missing file.
        for older in ("build-mios.sh", "bootstrap.sh"):
            (repo / "automation" / older).write_text(pathlib.Path(_ROOT, "automation", older).read_text())
        (repo / "installation/mios-install.sh").write_text('echo "installer $*"\n')
        (shims / "git").write_text(f'#!/bin/bash\ncp -a {repo}/. "${{@: -1}}"\n')
        for booted, target in (("", "fedora"), ("booted", "bootc")):
            (shims / "bootc").write_text(f"#!/bin/bash\necho '{{\"{booted}\": {{}}}}'\n")
            for shim in shims.iterdir():
                shim.chmod(0o755)
            env = dict(os.environ, PATH=f"{shims}:{os.environ['PATH']}")
            for command, stdin in ((["bash", str(repo / "automation/install-bootstrap.sh"), "--unattended"], ""),
                                   (["bash", str(repo / "automation/build-mios.sh"), "--unattended"], ""),
                                   (["bash", str(repo / "automation/bootstrap.sh"), "--unattended"], ""),
                                   (["bash", "-s", "--", "--unattended"], entry)):
                result = subprocess.run(command, input=stdin, cwd=tmp, env=env, capture_output=True, text=True)
                assert result.returncode == 0 and result.stdout == f"installer {target} --unattended\n", result
    print("PASS install-bootstrap.sh and its older names start the one installer")


# The pre-fix writer, verbatim: the planted defect of the negative controls (line regexes
# rewrote the TOML, a symlinked file was replaced, mios.d fragments were never read).
_OLD_CREDENTIAL_WRITER = r'''write_operator_credential() {
    local user="$1" home esc
    home="$(getent passwd "$user" | cut -d: -f6)"
    [[ -n "$home" && -d "$home" ]] || { log_err "No home for '${user}': the operator credential was not recorded"; return 1; }
    if [[ -z "${USER_PASSWORD:-}" || "${USER_PASSWORD}" =~ [[:cntrl:]] ]]; then
        log_err "The password is empty or holds a control character: not recorded as the operator credential"; return 1
    fi
    esc="${USER_PASSWORD//\\/\\\\}"
    esc="${esc//\"/\\\"}"
    printf '%s\n' "$esc" | sudo -u "$user" bash -c '
        set -eu; umask 077; f="$1/.config/mios/mios.toml"; IFS= read -r esc
        mkdir -p "$1/.config/mios"; tmp="$(mktemp "$f.XXXXXX")"; in_id=0; put=0
        if [[ -f "$f" && ! -L "$f" ]]; then
            while IFS= read -r line || [[ -n "$line" ]]; do
                if [[ "$line" =~ ^[[:space:]]*\[ ]]; then
                    in_id=0; [[ "$line" =~ ^[[:space:]]*\[identity\][[:space:]]*(#.*)?$ ]] && in_id=1
                    printf "%s\n" "$line" >> "$tmp"
                    if (( in_id && ! put )); then printf "default_password = \"%s\"\n" "$esc" >> "$tmp"; put=1; fi
                elif ! (( in_id )) || [[ ! "$line" =~ ^[[:space:]]*default_password[[:space:]]*= ]]; then
                    printf "%s\n" "$line" >> "$tmp"
                fi
            done < "$f"
        fi
        (( put )) || printf "\n[identity]\ndefault_password = \"%s\"\n" "$esc" >> "$tmp"
        chmod 0600 "$tmp"; mv -f "$tmp" "$f"' _ "$home" || {
        log_err "The operator credential was not recorded in ${home}/.config/mios/mios.toml"
        return 1
    }
    log_ok "Operator credential recorded: ${home}/.config/mios/mios.toml ([identity].default_password, 0600)"
}'''

# Guard removals planted into the real writer, one per guard a case depends on.
_CRED_MUTANTS = {
    'mode-0644': [('os.fchmod(stream.fileno(), 0o600)', 'os.fchmod(stream.fileno(), 0o644)')],
    'rstrip': [('yield text + sep + "[identity]" + nl + line + nl', 'yield text.rstrip() + nl + nl + "[identity]" + nl + line + nl')],
    'no-verify': [('return ("table", tuple(sorted((k, canon(v)) for k, v in value.items())))', "return ('table',)")],
    'insert-not-replace': [('if isinstance(ident, dict) and "default_password" in ident:', 'if False:')],
    'no-noop': [('if original and candidate == raw and stat.S_IMODE(original[1][4]) == 0o600:', 'if False:')],
    'no-shadow-check': [('    if password_of(effective) != password:\n        raise Refusal(', '    if False:\n        raise Refusal(')],
    'empty-overrides': [("elif isinstance(value, str) and value == '' and left.get(key) not in (None, ''):", 'elif False:')],
    'all-fragments': [("if n.endswith('.toml') and not n.startswith('.')", 'if True')],
    'dir-follow': [('os.O_DIRECTORY | os.O_NOFOLLOW', 'os.O_DIRECTORY')],
    'no-ctrl-guard': [('if [[ -z "${USER_PASSWORD:-}" || "${USER_PASSWORD}" =~ [[:cntrl:]] ]]; then', 'if [[ -z "${USER_PASSWORD:-}" ]]; then'), ("if not password or len(password.encode('utf-8')) > limit or any(ord(c) < 32 or ord(c) == 127 for c in password):", 'if not password:')],
    'argv-leak': [('python3 -I -c "$code" "$home"; then', 'python3 -I -c "$code" "$home" "$USER_PASSWORD"; then')],
    'env-leak': [('    if ! printf \'%s\' "$USER_PASSWORD" | sudo', '    export MIOS_WRITER_FIXTURE="$USER_PASSWORD"\n    if ! printf \'%s\' "$USER_PASSWORD" | sudo')],
    'log-leak': [('log_ok "Operator credential recorded:', 'log_ok "Operator credential ${USER_PASSWORD} recorded:')],
    'nan-mismatch': [('if isinstance(value, float) and math.isnan(value):', 'if False:')],
    'no-size-guard': [('if len(candidate) > limit:', 'if False:')],
}

# A real account is not needed: getent names a temp home. The sudo stub records
# argv and only whether the synthetic secret reached its environment, then runs
# the command as the current uid; unrelated environment values are never logged.
_CRED_HARNESS = r'''
set -euo pipefail
log_ok() { printf '[ OK ] %s\n' "$*"; }
log_err() { printf '[ERR ] %s\n' "$*" >&2; }
log_warn() { printf '[WARN] %s\n' "$*" >&2; }
getent() {
    [[ "$1 $2" == "passwd operator" && -n "${MIOS_TEST_HOME:-}" ]] || return 2
    printf 'operator:x:%s:%s::%s:/bin/bash\n' "$(id -u)" "$(id -g)" "$MIOS_TEST_HOME"
}
sudo() {
    { printf 'ARGV'; printf ' %s' "$@"; printf '\nENV_SECRET='; python3 -I -c 'import os,pathlib; s=pathlib.Path(os.environ["MIOS_TEST_SECRET"]).read_text(); print(int(bool(s) and any(s in v for v in os.environ.values())))'; } >> "$MIOS_TEST_TRACE"
    [[ "$1" == -u && "$2" == operator ]] || return 97
    shift 2
    "$@"
}
USER_PASSWORD="$(cat "$MIOS_TEST_SECRET")"
'''

_CRED_SECRET = 'Fixture "pw" \\ \u00e9-7f3a'
_CRED_TARGET = "home/.config/mios/mios.toml"


def _toml_str(value):
    return '"' + value.replace("\\", "\\\\").replace('"', '\\"') + '"'


def _cred_cases():
    q = _toml_str(_CRED_SECRET)
    skel = pathlib.Path(_ROOT, "etc/skel/.config/mios/mios.toml").read_text()
    frag = "home/.config/mios/mios.d/"
    return [
        dict(name="no-file", files={}, expect="written", mutants=["mode-0644", "argv-leak", "env-leak", "log-leak"]),
        dict(name="no-identity", expect="written", prefix=True, mutants=["rstrip"],
             files={_CRED_TARGET: 'title = "x" # c\r\n[ai]\r\nmodel = "m"   '}),
        dict(name="spaced-header", expect="written", mutants=["old-writer"],
             files={_CRED_TARGET: '# operator\n[ identity ]\nusername = "op"\n\n[ai]\nmodel = "m"\n'}),
        dict(name="quoted-header", expect="written", mutants=["old-writer"],
             files={_CRED_TARGET: '[ "identity" ] # quoted\nusername = "op"\n'}),
        dict(name="replace", expect="written", mutants=["insert-not-replace"],
             files={_CRED_TARGET: '[identity]\nusername = "op"\ndefault_password = "old" # rotated\n\n[ai]\nmodel = "m"\n'}),
        dict(name="replace-multiline-value", expect="written", mutants=["old-writer"],
             files={_CRED_TARGET: '[identity]\ndefault_password = """old\n  value"""\nusername = "op"\n'}),
        dict(name="multiline-data", expect="written", mutants=["old-writer", "no-verify"],
             files={_CRED_TARGET: "[forge]\nnote = '''\n[identity]\ndefault_password = \"decoy\"\n'''\n\n"
                                  '[ identity ]\nusername = "op"\nmotd = """\ndefault_password = "decoy2"\n"""\n'
                                  'default_password = "old"\n'}),
        dict(name="skel-template", expect="written", mutants=["mode-0644"], files={_CRED_TARGET: skel}),
        dict(name="already-current", expect="unchanged", target_mode=0o600, mutants=["no-noop"],
             files={_CRED_TARGET: f"[identity]\ndefault_password = {q}\n"}),
        dict(name="inline-table", expect="refused", says=["not a plain header table"],
             mutants=["old-writer"], files={_CRED_TARGET: 'identity = { username = "op" }\n'}),
        dict(name="inline-table-equal", expect="unchanged", target_mode=0o600, mutants=["no-noop"],
             files={_CRED_TARGET: f'identity = {{ username = "op", default_password = {q} }}\n'}),
        dict(name="dotted-key", expect="refused", says=["not a plain header table"], mutants=["old-writer"],
             files={_CRED_TARGET: 'identity.username = "op"\n'}),
        dict(name="dotted-key-equal", expect="unchanged", target_mode=0o600, mutants=["no-noop"],
             files={_CRED_TARGET: f'identity.default_password = {q}\nidentity.username = "op"\n'}),
        dict(name="symlinked-file", expect="refused", says=["mios.toml", "symlink"], root_refuses=True,
             mutants=["old-writer"], files={"outside/real.toml": '[identity]\nusername = "op"\n',
                                            _CRED_TARGET: ("link", "../../../outside/real.toml")}),
        dict(name="symlinked-dir", expect="refused", says=["mios", "symlinked"],
             root_refuses=True, mutants=["old-writer", "dir-follow"],
             files={"outside/cfg/mios.toml": '[identity]\nusername = "op"\n',
                    "home/.config/mios": ("link", "../../outside/cfg")}),
        dict(name="hardlinked", expect="refused", says=["singly linked file"], root_refuses=True,
             mutants=["old-writer"], files={_CRED_TARGET: '[identity]\nusername = "op"\n',
                                            "outside/alias.toml": ("hardlink", _CRED_TARGET)}),
        dict(name="unparsable", expect="refused", says=["does not parse as TOML (at line"], root_refuses=True,
             mutants=["old-writer"], files={_CRED_TARGET: '[identity\nusername = "op"\n'}),
        dict(name="shadowing-fragment", expect="refused", shadow="other",
             says=["shadows identity.default_password", "mios.d/50-x.toml", "update that fragment"],
             mutants=["old-writer", "no-shadow-check"],
             files={_CRED_TARGET: '[identity]\nusername = "op"\ndefault_password = "older"\n',
                    frag + "50-x.toml": '[identity]\ndefault_password = "other"\n'}),
        dict(name="fragments-not-shadowing", expect="written", mutants=["empty-overrides", "all-fragments"],
             files={_CRED_TARGET: '[identity]\nusername = "op"\n',
                    frag + "10-a.toml": f"[identity]\ndefault_password = {q}\n",
                    frag + "20-b.toml": '[identity]\ndefault_password = ""\n',
                    frag + ".hidden.toml": '[identity]\ndefault_password = "hidden"\n',
                    frag + "x.conf": '[identity]\ndefault_password = "conf"\n'}),
        dict(name="unparsable-fragment", expect="refused", says=["mios.d/20-bad.toml", "does not parse as TOML"],
             root_refuses=True, mutants=["old-writer"],
             files={_CRED_TARGET: '[identity]\nusername = "op"\n', frag + "20-bad.toml": "[identity\n"}),
        dict(name="symlinked-fragment", expect="refused", says=["mios.d/30-link.toml", "symlink"],
             root_refuses=True, mutants=["old-writer"],
             files={_CRED_TARGET: '[identity]\nusername = "op"\n', "outside/frag.toml": "[ai]\n",
                    frag + "30-link.toml": ("link", "../../../../outside/frag.toml")}),
        dict(name="fifo-fragment", expect="refused", says=["mios.d/40-pipe.toml", "singly linked file"],
             root_refuses=True, mutants=["old-writer"],
             files={_CRED_TARGET: '[identity]\nusername = "op"\n', frag + "40-pipe.toml": ("fifo",)}),
        dict(name="current-loose-mode", expect="written", mutants=["mode-0644"],
             files={_CRED_TARGET: f"[identity]\ndefault_password = {q}\n"}),
        dict(name="nan-unrelated", expect="written", mutants=["nan-mismatch"],
             files={_CRED_TARGET: '[identity]\nusername="op"\n[other]\nnumber=nan\nnested=[nan, 1.0, true]\n'}),
        dict(name="oversize-result", expect="refused", says=["grow past"], mutants=["no-size-guard"],
             files={_CRED_TARGET: 'note="' + 'x' * ((1 << 20) - 20) + '"\n'}),
        dict(name="control-char", expect="refused", secret="tab\there-7f3a", says=["control character"],
             files={}, mutants=["no-ctrl-guard"]),
    ]


def _cred_snapshot(root):
    state = {}
    for base, dirs, files in os.walk(root):
        for name in dirs + files:
            path = os.path.join(base, name)
            st = os.lstat(path)
            if stat.S_ISLNK(st.st_mode):
                entry = ("link", os.readlink(path))
            elif stat.S_ISREG(st.st_mode):
                entry = ("file", pathlib.Path(path).read_bytes(), st.st_mode & 0o777, st.st_ino)
            else:
                entry = (stat.S_IFMT(st.st_mode), st.st_mode & 0o777)
            state[os.path.relpath(path, root)] = entry
    return state


def _cred_build(tree, files):
    (tree / "home").mkdir(parents=True)
    for rel, content in sorted(files.items(), key=lambda kv: isinstance(kv[1], tuple)):
        path = tree / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        if isinstance(content, str):
            path.write_bytes(content.encode())
            path.chmod(0o644)
        elif content[0] == "link":
            path.symlink_to(content[1])
        elif content[0] == "hardlink":
            os.link(tree / content[1], path)
        else:
            os.mkfifo(path)


def _cred_run(function, tmp, case):
    tree = tmp / "tree"
    _cred_build(tree, case["files"])
    if case.get("target_mode") is not None:
        (tree / _CRED_TARGET).chmod(case["target_mode"])
    secret = case.get("secret", _CRED_SECRET)
    (tmp / "secret").write_bytes(secret.encode())
    (tmp / "trace").write_text("")
    before = _cred_snapshot(tree)
    result = subprocess.run(
        ["bash", "-c", _CRED_HARNESS + function + "\nwrite_operator_credential operator\n"],
        env=dict(os.environ, MIOS_TEST_HOME=str(tree / "home"), MIOS_TEST_TRACE=str(tmp / "trace"),
                 MIOS_TEST_SECRET=str(tmp / "secret")),
        capture_output=True, text=True, timeout=60)
    return tree, secret, before, _cred_snapshot(tree), result, (tmp / "trace").read_text()


def _cred_problems(case, tree, secret, before, after, result, trace):
    """Every way the run broke the case's contract, each prefixed with the case name."""
    import tomllib
    sys.path.insert(0, os.path.join(_ROOT, "usr/lib/mios"))
    import mios_toml
    name, expect, problems = case["name"], case["expect"], []
    bad = lambda why: problems.append(f"{name}: {why}")  # noqa: E731
    if secret in trace or "ENV_SECRET=1" in trace:
        bad("password on argv or in the environment of the writer")
    if secret in result.stdout + result.stderr:
        bad("password in log output")
    target = tree / _CRED_TARGET
    if expect == "refused":
        if result.returncode == 0:
            bad("refused case exited 0")
        if "NOT recorded" not in result.stderr and "not recorded" not in result.stderr:
            bad("no NOT recorded error")
        if "[ OK ]" in result.stdout:
            bad("a success line was printed")
        for needle in case.get("says", []):
            if needle not in result.stderr:
                bad(f"error does not say {needle!r}")
        if after != before:
            bad("the tree changed: " + ", ".join(sorted(k for k in set(before) | set(after)
                                                          if before.get(k) != after.get(k))))
        if case.get("root_refuses"):
            try:
                mios_toml.load_operator_strict(str(target), os.getuid())
                bad("root's load_operator_strict accepts what the writer refused")
            except mios_toml.LayerError:
                pass
        if case.get("shadow"):
            got = mios_toml.load_operator_strict(str(target), os.getuid())["identity"]["default_password"]
            if got != case["shadow"]:
                bad("root's loader does not let the fragment win over mios.toml")
        return problems
    if result.returncode != 0 or "[ OK ] Operator credential" not in result.stdout:
        bad(f"not recorded (exit {result.returncode}): {result.stderr.strip()[-300:]}")
        return problems
    old_raw = before.get(_CRED_TARGET, ("file", b""))[1]
    want = tomllib.loads(old_raw.decode())
    want.setdefault("identity", {})["default_password"] = secret
    try:
        got = tomllib.loads(target.read_text())
    except (OSError, tomllib.TOMLDecodeError) as exc:
        bad(f"result does not parse ({type(exc).__name__})")
        return problems
    serial = lambda value: json.dumps(value, sort_keys=True, default=lambda v: (type(v).__name__, str(v)))
    if serial(got) != serial(want):
        bad("result is not exactly the old data plus [identity].default_password")
    if expect == "unchanged" and after != before:
        bad("an already-current credential was rewritten")
    if expect == "written":
        if target.is_symlink() or target.stat().st_mode & 0o777 != 0o600:
            bad("result is not a 0600 regular file")
        if case.get("prefix") and not target.read_bytes().startswith(old_raw):
            bad("the old bytes were not kept as an exact prefix")
        allowed = {_CRED_TARGET, "home/.config", "home/.config/mios"}
        changed = {k for k in set(before) | set(after) if before.get(k) != after.get(k)}
        if changed - allowed:
            bad("unrelated paths changed: " + ", ".join(sorted(changed - allowed)))
    try:
        seen = mios_toml.load_operator_strict(str(target), os.getuid())
        if seen.get("identity", {}).get("default_password") != secret:
            bad("root's load_operator_strict does not see the recorded credential")
    except mios_toml.LayerError as exc:
        bad(f"root's load_operator_strict refuses the result ({exc})")
    return problems


def test_operator_credential_writer():
    """write_operator_credential over temp homes: each case passes on the real function and
    fails, naming the case, with its planted defect (the old regex writer or a removed guard)."""
    source = pathlib.Path(_ROOT, "installation/mios-install.sh").read_text()
    function = _function(source, "write_operator_credential")
    bootstrap = _bootstrap_root()
    if bootstrap is not None:
        twin = _function((bootstrap / "installation/mios-install.sh").read_text(), "write_operator_credential")
        assert twin == function, "mios-bootstrap's write_operator_credential diverged from mios.git's"
    for mutant, edits in _CRED_MUTANTS.items():
        for old, _new in edits:
            assert function.count(old) == 1, f"mutant {mutant} must match each guard exactly once"
    cases, controls = _cred_cases(), 0
    for case in cases:
        with tempfile.TemporaryDirectory(prefix="mios-cred-") as tmp:
            problems = _cred_problems(case, *_cred_run(function, pathlib.Path(tmp), case))
        assert not problems, problems
        for mutant in case["mutants"]:
            if mutant == "old-writer":
                planted = _OLD_CREDENTIAL_WRITER
            else:
                planted = function
                for old, new in _CRED_MUTANTS[mutant]:
                    planted = planted.replace(old, new)
            with tempfile.TemporaryDirectory(prefix="mios-cred-neg-") as tmp:
                problems = _cred_problems(case, *_cred_run(planted, pathlib.Path(tmp), case))
            assert problems, f"{case['name']}: planted {mutant} was not detected"
            assert all(p.startswith(case["name"] + ": ") for p in problems), problems
            controls += 1
    used = {m for case in cases for m in case["mutants"]} - {"old-writer"}
    assert used == set(_CRED_MUTANTS), f"unused mutants: {set(_CRED_MUTANTS) - used}"
    print(f"PASS operator credential writer: {len(cases)} cases; {controls} planted defects "
          "(old regex writer, removed guards, argv/log leaks) each caught by name")


def test_operator_credential_failure_propagates():
    """Both a refused and a never-run recording stop before any reboot prompt."""
    source = pathlib.Path(_ROOT, "installation/mios-install.sh").read_text()
    names = ("write_operator_credential", "stage_user_profile_artifacts", "reboot_prompt", "do_install_core")
    functions = "\n".join(_function(source, name) for name in names) + "\n"
    harness = _CRED_HARNESS + r'''
log_info() { printf '[INFO] %s\n' "$*"; }
log_phase() { printf '== %s ==\n' "$*"; }
for step in initialize_dynamic_branding require_root check_network install_prerequisites \
    load_profile_defaults launch_configurator gather_user_choices print_summary \
    trigger_mios_install deploy_system_prompt apply_user_profile seed_user_skel_for_all_accounts; do
    eval "$step() { :; }"
done
detect_host_kind() { echo fhs-fedora; }
install() { :; }
prompt_yesno() { printf 'PROMPT default=%s\n' "$2"; [[ "$2" == y ]]; }
systemctl() { printf 'SYSTEMCTL %s\n' "$*"; }
sleep() { :; }
LINUX_USER=operator
'''
    caller = re.search(r'^    if ! write_operator_credential "\$\{LINUX_USER\}"; then\n.*?^    fi\n', functions, re.M | re.S)
    outcome = re.search(r'^    if ! stage_user_profile_artifacts; then\n.*?^    fi\n', functions, re.M | re.S)
    assert caller and outcome, "recording and final outcome boundaries must remain explicit"
    planted = {
        "old-caller": functions.replace(caller[0], '    write_operator_credential "${LINUX_USER}" || log_warn "ignored recording failure"\n'),
        "caller-ignores-failure": functions.replace('if ! write_operator_credential "${LINUX_USER}"; then',
                                                   'if ! { write_operator_credential "${LINUX_USER}" || true; }; then'),
        "outcome-unchecked": functions.replace(outcome[0], outcome[0].replace('        return 1\n', '        :\n')),
    }
    assert all(value != functions for value in planted.values())

    def run(text, tmp, scenario):
        tree = tmp / "tree"
        files = {} if scenario != "refused" else {
            "home/.config/mios/mios.d/50-x.toml": '[identity]\ndefault_password="other"\n'}
        _cred_build(tree, files)
        (tmp / "secret").write_bytes(_CRED_SECRET.encode())
        env = dict(os.environ, MIOS_TEST_TRACE=str(tmp / "trace"), MIOS_TEST_SECRET=str(tmp / "secret"),
                   MIOS_TEST_HOME=str(tree / ("absent" if scenario == "no-home" else "home")))
        return subprocess.run(["bash", "-c", harness + text + "\ndo_install_core fhs\n"], env=env,
                              stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=60)

    def problems(scenario, result):
        out, found = result.stdout, []
        if _CRED_SECRET in out:
            found.append("password in log output")
        if scenario == "ok":
            for needle in ("[ OK ] Operator credential recorded", "PROMPT default=y", "SYSTEMCTL reboot"):
                if needle not in out:
                    found.append(f"missing {needle!r}")
            if result.returncode != 0 or "NOT recorded" in out:
                found.append("recording success was reported as a failure")
            return found
        if result.returncode == 0:
            found.append("the install exited 0")
        for needle in ("Installation incomplete: operator credential NOT recorded", "mios.html"):
            if needle not in out:
                found.append(f"missing {needle!r}")
        if "[ OK ] Operator credential" in out or "SYSTEMCTL reboot" in out or "PROMPT" in out:
            found.append("success or a reboot prompt followed failed authentication setup")
        return found

    for scenario in ("ok", "refused", "no-home"):
        with tempfile.TemporaryDirectory(prefix="mios-cred-flow-") as tmp:
            result = run(functions, pathlib.Path(tmp), scenario)
        assert not problems(scenario, result), (scenario, problems(scenario, result), result.stdout[-1500:])
    for label, text in planted.items():
        with tempfile.TemporaryDirectory(prefix="mios-cred-flow-neg-") as tmp:
            result = run(text, pathlib.Path(tmp), "refused")
        assert problems("refused", result), f"planted {label} was not detected"
    print("PASS operator credential outcome: refused/never-run writes stop before any reboot prompt; 3 planted callers caught")


def main() -> int:
    print("[test-install-fhs] Running install-fhs verification...")
    test_empty_dir_failure()
    test_package_list_comes_from_the_toml_not_its_comments()
    test_linux_core_dispatch()
    test_password_prompt_preserves_literal_values()
    test_prepare_fedora_host()
    test_conversion_defaults_come_from_the_checkout()
    test_password_prompt_default()
    test_installer_elevates_through_bash()
    test_first_packages_exist_on_a_new_fedora()
    test_login_groups_and_tailnet_key()
    test_a_bootc_host_gets_its_profile()
    test_invalid_password_refused_before_account_mutation()
    test_operator_credential_safe_toml_update()
    test_operator_credential_refusal_preserves_tier()
    test_operator_credential_refuses_links_and_shadowing()
    test_operator_tier_survives_seeding_and_reports_failure()
    test_operator_skel_copy_remains_unprivileged_during_parent_swap()
    test_linux_install_failure_propagation()
    test_unsupported_host_rejected_before_mutation()
    test_unit_presets_enable_the_roster()
    test_pull_lets_fapolicyd_run_new_programs()
    test_native_runtime_check_rejects_dynamic_or_missing()
    test_target_prerequisite_failures_stop_the_target()
    test_bootstrap_launchers_reach_the_installer()
    test_offline_upgrade_runtime_producer()
    test_legacy_bootstrap_failures()
    test_operator_credential_writer()
    test_operator_credential_failure_propagates()
    test_the_shipped_host_name_is_made_unique()
    print("[test-install-fhs] PASS: overlay refusal, Linux core dispatch, failure propagation and host rejection.")
    return 0

if __name__ == "__main__":
    sys.exit(main())
