#!/usr/bin/env bash
# AI-hint: Verifies font archive integrity and shared-base phase prerequisites, plus narrow signing-input exports, without building images or downloading assets.
# AI-related: automation/56-fonts.sh, usr/share/mios/base/Containerfile, tools/native/mios-resolver/src/emit.rs
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
mios_err() { echo "$*" >&2; }
# shellcheck source=/dev/null  # one function excerpted from automation/56-fonts.sh at run time
source <(sed -n '/^_install_geist_nerd_font() {/,/^}/p' "$ROOT/automation/56-fonts.sh")
readarray -t inputs < <(python3 - "$ROOT" <<'PY'
import pathlib, sys, tomllib
root = pathlib.Path(sys.argv[1])
config = tomllib.loads((root / 'usr/share/mios/mios.toml').read_text())
font = config['theme']['font']
phases = [p['name'] for p in config['build']['phases']['list']]
assert phases.index('native-build') < phases.index('bake-coderun-sandbox')
assert phases.index('fonts') < phases.index('bake-coderun-sandbox')
sys.path.insert(0, str(root / 'usr/lib/mios'))
import mios_toml
exports = mios_toml.emit_exports(config)
# cosign floats (the release is resolved at build time); only the release URL is an input.
assert exports['MIOS_SECURITY_SIGSTORE_COSIGN_RELEASE_URL'] == config['security']['sigstore']['cosign_release_url']
# The archive is tracked only inside a vendored bundle; the image unpacks it in 01-system-files-overlay.sh.
print(mios_toml.vendored_member(str(root), font['native_archive']))
print(font['native_sha256'])
PY
)
[[ ${#inputs[@]} == 2 ]]
_install_geist_nerd_font "${inputs[0]}" "${inputs[1]}" "$TMP/good"
[[ $(find "$TMP/good" \( -name '*.ttf' -o -name '*.otf' \) | wc -l) -gt 0 ]]
echo 'PASS actual SSOT font archive checksum and font extraction'
if _install_geist_nerd_font "${inputs[0]}" "$(printf '0%.0s' {1..64})" "$TMP/bad" > "$TMP/bad.log" 2>&1; then
    echo 'FAIL corrupted font checksum accepted' >&2; exit 1
fi
grep -q FAILED "$TMP/bad.log"
[[ ! -e "$TMP/bad" ]]
echo 'PASS checksum mismatch prevents font publication'
python3 - "$TMP/empty.zip" <<'PY'
import sys, zipfile
with zipfile.ZipFile(sys.argv[1], 'w') as archive:
    archive.writestr('README', 'no font payload')
PY
empty_sha="$(sha256sum "$TMP/empty.zip" | cut -d ' ' -f 1)"
if _install_geist_nerd_font "$TMP/empty.zip" "$empty_sha" "$TMP/empty" > "$TMP/empty.log" 2>&1; then
    echo 'FAIL fontless archive accepted' >&2; exit 1
fi
grep -q 'filename not matched' "$TMP/empty.log"
echo 'PASS correctly hashed archive without fonts is rejected'
echo 'PASS shared-base ordering and Python signing-input export checks executed'

# Exercise actual Sunshine SSOT input validation without starting Podman.
log() { printf '%s\n' "$*"; }
source <(sed -n '/^_sunshine_inputs() {/,/^}/p' "$ROOT/usr/libexec/mios/57-mios-sys-build.sh")
cat > "$TMP/toml-get" <<'SH'
#!/usr/bin/env bash
case "$2" in
  base) echo 'registry.example.invalid/sunshine:fixture' ;;
  image) echo 'localhost/mios-sunshine:fixture' ;;
  runtime_packages) printf '%s\n' "$MIOS_TEST_SUNSHINE_PACKAGES" ;;
  *) exit 2 ;;
esac
SH
chmod +x "$TMP/toml-get"
export MIOS_TOML_GET="$TMP/toml-get"
export MIOS_TEST_SUNSHINE_PACKAGES='pipewire curl libpipewire-0.3-common'
_sunshine_inputs
[[ "$_sunshine_image" == localhost/mios-sunshine:fixture ]]
[[ "$_sunshine_base" == registry.example.invalid/sunshine:fixture ]]
[[ "$_sunshine_packages" == "$MIOS_TEST_SUNSHINE_PACKAGES" ]]
for invalid in '' '--allow-unauthenticated' 'curl;touch /tmp/control'; do
    export MIOS_TEST_SUNSHINE_PACKAGES="$invalid"
    if _sunshine_inputs > "$TMP/sunshine-invalid.log" 2>&1; then
        echo 'FAIL unsafe Sunshine package selection accepted' >&2; exit 1
    fi
done
echo 'PASS Sunshine builder takes SSOT inputs and refuses empty/option/injection package arguments'

# Execute the image's actual secret-loading and default-resolution shell
# fragments with synthetic values; no installed credential source is read.
python3 - "$ROOT" "$TMP" <<'PY'
import os, pathlib, shlex, subprocess, sys
root, tmp = map(pathlib.Path, sys.argv[1:])
source = (root / "Containerfile").read_text()
start = source.index("    set +x; set -e;")
end = source.index("    install -d -m 0755 /tmp/build;", start)
# No image bakes a password: the bake's first statements drop one a caller exports, with tracing
# off. Negative control: without the unset, the inherited value survives into the bake.
snippet = source[start:end].replace("\\\n", "")
assert snippet.lstrip().startswith("set +x;"), "the bake no longer starts with tracing off"
env = {"PATH": "/usr/bin:/bin", "MIOS_USER_PASSWORD_HASH": "synthetic-not-a-credential"}
for broken in (False, True):
    body = snippet.replace("unset MIOS_USER_PASSWORD_HASH MIOS_PASSWORD_HASH;", "") if broken else snippet
    result = subprocess.run(["bash", "-c", body + "\ntest -z \"${MIOS_USER_PASSWORD_HASH:-}\""],
                            env=env, text=True, capture_output=True)
    assert (result.returncode == 0) != broken, "an inherited password hash was not dropped before the bake"
print("PASS the bake drops an inherited password hash with tracing off; negative control keeps it")

sys.path.insert(0, str(root / "usr/lib/mios"))
import mios_toml
exports = mios_toml.emit_exports({
    "identity": {"username": "fixture-user", "hostname": "fixture-host"},
    "ai": {"model": "fixture-model", "embed_model": "fixture-embed"},
})
stubdir = tmp / "resolver-bin"
stubdir.mkdir()
stub = stubdir / "mios-resolver"
emitted = "\n".join("export " + key + "=" + shlex.quote(value) for key, value in exports.items())
stub.write_text("#!/bin/sh\nprintf '%s\\n' " + shlex.quote(emitted) + "\n")
stub.chmod(0o700)
start = source.index('    _res="$(command -v mios-resolver')
end = source.index("    export MIOS_IDENTITY_USERNAME", start)
snippet = source[start:end].replace("\\\n", "")
probe = '\nprintf "%s\\n" "$MIOS_IDENTITY_USERNAME" "$MIOS_IDENTITY_HOSTNAME" "$MIOS_AI_MODEL" "$MIOS_AI_EMBED_MODEL"\n'
for explicit in (False, True):
    env = {"PATH": str(stubdir) + ":/usr/bin:/bin"}
    if explicit:
        env.update(MIOS_IDENTITY_USERNAME="selected-user", MIOS_IDENTITY_HOSTNAME="selected-host")
    result = subprocess.run(["bash", "-eu", "-c", snippet + probe], env=env,
                            text=True, capture_output=True)
    assert result.returncode == 0, result.stderr
    expected = ["selected-user", "selected-host"] if explicit else ["fixture-user", "fixture-host"]
    assert result.stdout.splitlines()[-4:] == expected + ["fixture-model", "fixture-embed"]
broken = snippet.replace("IDENTITY_USERNAME|IDENTITY_HOSTNAME|AI_MODEL", "USER|HOSTNAME|AI_MODEL")
result = subprocess.run(["bash", "-eu", "-c", broken + probe],
                        env={"PATH": str(stubdir) + ":/usr/bin:/bin"}, capture_output=True)
assert result.returncode != 0, "legacy identity names unexpectedly satisfied the canonical default contract"
print("PASS image defaults consume actual canonical resolver exports and preserve explicit identity; old-name control fails")
PY

# The native node is built locally; a remote/unresolved output must never turn
# into another deferred registry pull or an option passed to Podman.
source <(sed -n '/^_node_inputs() {/,/^}/p' "$ROOT/usr/libexec/mios/57-mios-sys-build.sh")
cat > "$TMP/node-toml-get" <<'SH'
#!/usr/bin/env bash
[[ "$1" == services.node && "$2" == image ]] || exit 2
printf '%s\n' "$MIOS_TEST_NODE_IMAGE"
SH
chmod +x "$TMP/node-toml-get"
export MIOS_TOML_GET="$TMP/node-toml-get"
export MIOS_TEST_NODE_IMAGE=localhost/mios-node:fixture
_node_inputs
[[ "$_node_image" == localhost/mios-node:fixture ]]
for invalid in '' 'ghcr.io/private/node:latest' 'localhost/--node bad' 'localhost/' '--build-arg'; do
    export MIOS_TEST_NODE_IMAGE="$invalid"
    if _node_inputs > "$TMP/node-invalid.log" 2>&1; then
        echo 'FAIL unresolved or nonlocal node build target accepted' >&2; exit 1
    fi
done
echo 'PASS edge node build uses a validated local SSOT target'
