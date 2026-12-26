#!/usr/bin/env bash
# AI-hint: Headless Flatpak bake and default-browser tests: MiOS-Portal is the SSOT, resolver and freedesktop default for web content only (gio/xdg-mime over stubbed entries), mailto/PDF keep their handler, the tree ships its Exec, and each plant fails.
# AI-related: automation/61-flatpak-bake.sh, etc/xdg/mimeapps.list, usr/share/mios/mios.toml, usr/bin/mios-portal, tools/native/mios-browser/src/main.rs, usr/libexec/mios/mios-hermes-browser, usr/libexec/mios/mios-app-type, usr/libexec/mios/mios-launch, usr/libexec/mios/mios-open-url
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# These fixtures execute private helpers. MiOS permits that in its build directory.
if [[ -z ${TMPDIR:-} && -d ${MIOS_BUILD_DIR:-} && -w ${MIOS_BUILD_DIR:-} ]]; then
    export TMPDIR="$MIOS_BUILD_DIR"
fi
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
# Execute the real bridge tail in a private filesystem fixture. Retire only
# our exact legacy symlinks and preserve both native launchers and custom links.
python3 - "$ROOT" "$TMP" <<'PYBRIDGE'
from pathlib import Path
import os, subprocess, sys
root, scratch = map(Path, sys.argv[1:])
exports = scratch / "exports"
apps = scratch / "applications"
exports.mkdir(); apps.mkdir()
for name in ("org.example.App", "org.example.Native", "org.example.Custom", "org.example.web-url-handler"):
    (exports / (name + ".desktop")).write_text("[Desktop Entry]\nType=Application\nName=Example\nExec=true\n")
legacy = apps / "org.example.App_flatpak.desktop"
legacy.symlink_to(exports / "org.example.App.desktop")
native = apps / "org.example.Native.desktop"
native.write_text("native-owned")
custom = apps / "org.example.Custom.desktop"
custom.symlink_to(scratch / "operator-owned.desktop")
custom_legacy = apps / "org.example.Custom_flatpak.desktop"
custom_legacy.symlink_to(scratch / "operator-owned-legacy.desktop")
text = (root / "usr/libexec/mios/mios-flatpak-init").read_text()
bridge = text[text.index("FP_EXPORTS="):].replace("FP_EXPORTS=/var/lib/flatpak/exports/share/applications", f"FP_EXPORTS='{exports}'").replace("SYS_APPS=/usr/share/applications", f"SYS_APPS='{apps}'")
for _ in range(2):
    subprocess.run(["bash", "-eu", "-c", "_log() { :; }\n" + bridge], check=True)
assert not legacy.is_symlink()
assert (apps / "org.example.App.desktop").resolve() == exports / "org.example.App.desktop"
assert native.read_text() == "native-owned"
assert os.readlink(custom) == str(scratch / "operator-owned.desktop")
assert os.readlink(custom_legacy) == str(scratch / "operator-owned-legacy.desktop")
assert not (apps / "org.example.web-url-handler.desktop").exists()
print("PASS canonical Flatpak desktop IDs, exact legacy cleanup, host preservation and idempotence")
PYBRIDGE
mkdir -p "$TMP/automation/lib" "$TMP/bin" "$TMP/share/vendored"
cp "$ROOT/automation/61-flatpak-bake.sh" "$TMP/automation/"
cat > "$TMP/automation/lib/common.sh" <<'EOF'
mios_log() { echo "$*"; }
mios_ok() { echo "OK $*"; }
mios_warn() { echo "WARN $*"; }
mios_err() { echo "ERROR $*"; }
mios_skip() { echo "SKIP $*"; }
export MIOS_DESKTOP_FLATPAKS=org.example.ResolverDefault
EOF
# This fixture never applies extra data. Leave the host sysctl mounts untouched.
printf '#!/bin/sh\necho rw\n' > "$TMP/bin/findmnt"
chmod +x "$TMP/bin/findmnt"
cat > "$TMP/bin/flatpak" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >> "$MIOS_TEST_FLATPAK_LOG"
case "$1" in
    remote-list)
        if [[ "$*" == *'--columns=name,url'* ]]; then
            printf 'flathub\thttps://example.invalid/flathub\n'
            [[ -z "${MIOS_TEST_REMOTE:-}" || -f "$MIOS_TEST_REMOTE" ]] && printf 'fedora\toci+https://example.invalid/fedora\n'
        else
            echo flathub
            [[ -z "${MIOS_TEST_REMOTE:-}" || -f "$MIOS_TEST_REMOTE" ]] && echo fedora
        fi
        exit 0 ;;
    remote-modify)
        if [[ "$*" == *'-- fedora'* && -n "${MIOS_TEST_REMOTE:-}" ]]; then
            [[ -f "$MIOS_TEST_REMOTE" && "${MIOS_TEST_ENABLE_FAIL:-0}" == 0 ]] || exit 8
        fi ;;
    remote-add)
        if [[ -n "${MIOS_TEST_REMOTE:-}" ]]; then
            [[ "$*" == *'fedora oci+https://registry.fedoraproject.org'* ]] || exit 6
            touch "$MIOS_TEST_REMOTE"
        fi
        exit "${MIOS_TEST_REMOTE_RC:-0}" ;;
    remote-info)
        [[ -f "$MIOS_TEST_REMOTE" && "${MIOS_TEST_METADATA_FAIL:-0}" == 0 ]] || exit 9
        [[ "$*" == *'--show-runtime fedora org.gnome.'* ]] || exit 10
        printf 'org.fedoraproject.Platform/x86_64/%s\n' "$MIOS_TEST_BRANCH" ;;
    install)
        [[ "${*: -1}" != org.fedoraproject.Platform ]] || exit 11
        # The real daemon must answer without DISPLAY; a dummy address is insufficient.
        dbus-send --session --print-reply --dest=org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus.ListNames >/dev/null
        if [[ "$*" == *'fedora org.gnome.Epiphany'* ]] &&
            ! gdbus call --session --dest org.freedesktop.DBus --object-path /org/freedesktop/DBus \
                --method org.freedesktop.DBus.NameHasOwner org.flatpak.Authenticator.Oci | grep -q true; then
            echo 'OCI authenticator absent from private session bus'
            exit 1
        fi
        if [[ "$*" == *"${MIOS_TEST_FAILED_APP:-never-fail}"* ]]; then
            echo 'bsdtar: planted extraction diagnostic'
            echo 'Error: apply_extra script failed, exit status 256'
            exit 1
        fi
        printf 'Installing %s\n' "${@: -1}"
        ;;
    run) printf '%s\n' "$@" > "$MIOS_TEST_BROWSER_LOG" ;;
    *) exit 1 ;;
esac
EOF
# Own the real D-Bus name in a real child process; the install fixture checks
# presence, while the stage must wait for readiness and clean up its own child.
cat > "$TMP/bin/flatpak-oci-authenticator" <<'PYOCI'
#!/usr/bin/env python3
import ctypes
import os
from pathlib import Path
Path(os.environ["MIOS_TEST_OCI_PID"]).write_text(str(os.getpid()))
gio = ctypes.CDLL("libgio-2.0.so.0")
glib = ctypes.CDLL("libglib-2.0.so.0")
gio.g_bus_own_name.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int] + [ctypes.c_void_p] * 5
gio.g_bus_own_name.restype = ctypes.c_uint
glib.g_main_loop_new.argtypes = [ctypes.c_void_p, ctypes.c_int]
glib.g_main_loop_new.restype = ctypes.c_void_p
glib.g_main_loop_run.argtypes = [ctypes.c_void_p]
if not os.environ.get("MIOS_TEST_OCI_NO_NAME"):
    gio.g_bus_own_name(2, b"org.flatpak.Authenticator.Oci", 0, None, None, None, None, None)
glib.g_main_loop_run(glib.g_main_loop_new(None, 0))
PYOCI
chmod +x "$TMP/bin/flatpak" "$TMP/bin/flatpak-oci-authenticator"
python3 - "$TMP" <<'PYOCI'
from pathlib import Path
import sys
scratch = Path(sys.argv[1])
stage = scratch / "automation/61-flatpak-bake.sh"
stage.write_text(stage.read_text().replace("/usr/libexec/flatpak-oci-authenticator", str(scratch / "bin/flatpak-oci-authenticator")))
PYOCI
export MIOS_TEST_OCI_PID="$TMP/oci-pid"
export PATH="$TMP/bin:$PATH" MIOS_TEST_FLATPAK_LOG="$TMP/calls"
export MIOS_USR_DIR="$TMP/lib" MIOS_SHARE_DIR="$TMP/share"
export MIOS_DESKTOP_FLATPAKS='fedora:org.gnome.Epiphany,com.google.ChromeDev'
# Exercise application startup alone. An inherited preseed can already own
# the OCI bus name and mask the omitted-start negative control below.
export MIOS_DESKTOP_RUNTIME_PRESEED=''
unset DISPLAY WAYLAND_DISPLAY DBUS_SESSION_BUS_ADDRESS
bash "$TMP/automation/61-flatpak-bake.sh" > "$TMP/success" 2>&1 || {
    rc=$?
    cat "$TMP/success" >&2
    exit "$rc"
}
grep -q 'OK 2 refs installed, 0 failed' "$TMP/success"
grep -q 'MIOS_FLATPAK_BAKE_INSTALLED=2' "$TMP/lib/state/flatpak-bake.env"
! kill -0 "$(cat "$MIOS_TEST_OCI_PID")" 2>/dev/null
echo 'PASS headless Fedora and Chrome installs use a real session bus and reap the owned OCI helper'
# Omit the sibling start in an isolated source fixture. The same install check
# must fail on actual missing name ownership, rather than a source-string test.
cp "$TMP/automation/61-flatpak-bake.sh" "$TMP/automation/61-flatpak-mutated.sh"
sed -i 's/^            _start_oci_authenticator$/            :/' "$TMP/automation/61-flatpak-mutated.sh"
if bash "$TMP/automation/61-flatpak-mutated.sh" > "$TMP/oci-mutation" 2>&1; then
    echo 'FAIL missing OCI sibling returned success' >&2; exit 1
fi
grep -q 'OCI authenticator absent from private session bus' "$TMP/oci-mutation"
echo 'PASS omitted OCI sibling fails the actual bus-ownership install check'
chmod -x "$TMP/bin/flatpak-oci-authenticator"
if bash "$TMP/automation/61-flatpak-bake.sh" > "$TMP/oci-unavailable" 2>&1; then
    echo 'FAIL unavailable OCI helper returned success' >&2; exit 1
fi
grep -q 'OCI Flatpaks require flatpak-oci-authenticator and gdbus' "$TMP/oci-unavailable"
chmod +x "$TMP/bin/flatpak-oci-authenticator"
echo 'PASS unavailable OCI helper fails before any install'
if MIOS_TEST_OCI_NO_NAME=1 bash "$TMP/automation/61-flatpak-bake.sh" > "$TMP/oci-unready" 2>&1; then
    echo 'FAIL unregistered OCI helper returned success' >&2; exit 1
fi
grep -q 'OCI authenticator did not register on the private session bus' "$TMP/oci-unready"
! kill -0 "$(cat "$MIOS_TEST_OCI_PID")" 2>/dev/null
echo 'PASS failed OCI registration is bounded, nonzero and reaps the owned helper'

export DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent/planted-stale-bus
bash "$TMP/automation/61-flatpak-bake.sh" > "$TMP/stale" 2>&1
echo 'PASS inherited stale desktop bus is replaced'
MIOS_DESKTOP_FLATPAKS='' bash "$TMP/automation/61-flatpak-bake.sh" > "$TMP/empty" 2>&1
grep -q 'SKIP no Flatpaks selected' "$TMP/empty"
echo 'PASS explicit empty selection overrides resolver defaults'
if MIOS_TEST_FAILED_APP=com.google.ChromeDev bash "$TMP/automation/61-flatpak-bake.sh" > "$TMP/failure" 2>&1; then
    echo 'FAIL failed Chrome install returned success' >&2; exit 1
fi
grep -q 'bsdtar: planted extraction diagnostic' "$TMP/failure"
grep -q 'ERROR 1 refs installed, 1 failed' "$TMP/failure"
! grep -q '^OK ' "$TMP/failure"
grep -q 'MIOS_FLATPAK_BAKE_FAILED=1' "$TMP/lib/state/flatpak-bake.env"
! kill -0 "$(cat "$MIOS_TEST_OCI_PID")" 2>/dev/null
echo 'PASS Chrome extra-data failure is nonzero, retains stderr, has no success claim and reaps the OCI helper'
if MIOS_DESKTOP_FLATPAKS=gnome-nightly:org.gnome.Nautilus.Devel MIOS_TEST_REMOTE_RC=7 bash "$TMP/automation/61-flatpak-bake.sh" > "$TMP/remote" 2>&1; then
    echo 'FAIL remote setup error returned success' >&2; exit 1
fi
echo 'PASS remote creation failure propagates'
# Regression: a fresh system lacks the Fedora OCI remote, and the provider
# advertises multiple branches. Preseed must add/enable first, use the actual
# selected application's runtime, and never turn optional failure into fake
# required-application success.
(
    p="$TMP"
    export MIOS_TEST_REMOTE="$TMP/fedora-added" MIOS_DESKTOP_RUNTIME_PRESEED=fedora:org.fedoraproject.Platform
    : > "$p/calls"
    export MIOS_DESKTOP_FLATPAKS=fedora:org.gnome.Epiphany,fedora:org.gnome.Other
    export MIOS_TEST_BRANCH=f45
    bash "$p/automation/61-flatpak-bake.sh" >"$p/success" 2>&1
    grep -Fq 'OK 2 refs installed, 0 failed' "$p/success"
    test "$(grep -Fc 'install --system --noninteractive --assumeyes --or-update fedora runtime/org.fedoraproject.Platform/x86_64/f45' "$p/calls")" = 1
    test "$(grep -n 'remote-add.*fedora' "$p/calls" | head -1 | cut -d: -f1)" -lt "$(grep -n 'remote-info.*fedora' "$p/calls" | head -1 | cut -d: -f1)"
    echo 'PASS fresh remote setup, exact declared runtime and deduplicated preseed'
    : > "$p/calls"
    MIOS_TEST_BRANCH=f46 bash "$p/automation/61-flatpak-bake.sh" >"$p/rolling" 2>&1
    grep -Fq 'fedora runtime/org.fedoraproject.Platform/x86_64/f46' "$p/calls"
    test 0 = "$(grep -Fc '/f45' "$p/calls")"
    echo 'PASS rolling provider branch is discovered rather than hard-coded'
    : > "$p/calls"
    MIOS_TEST_METADATA_FAIL=1 bash "$p/automation/61-flatpak-bake.sh" >"$p/metadata" 2>&1
    grep -Fq 'runtime metadata unavailable; application install will decide' "$p/metadata"
    test 0 = "$(grep -Fc 'install --system --noninteractive --assumeyes --or-update fedora runtime/' "$p/calls")"
    grep -Fq 'OK 2 refs installed, 0 failed' "$p/metadata"
    echo 'PASS unavailable runtime metadata defers to required application install'
    MIOS_TEST_FAILED_APP=runtime/ bash "$p/automation/61-flatpak-bake.sh" >"$p/runtime-fail" 2>&1
    grep -Fq 'install returned non-zero' "$p/runtime-fail"
    grep -Fq 'OK 2 refs installed, 0 failed' "$p/runtime-fail"
    echo 'PASS optional runtime install failure remains warning only'
    if MIOS_TEST_FAILED_APP=org.gnome. bash "$p/automation/61-flatpak-bake.sh" >"$p/app-fail" 2>&1; then
        echo 'FAIL required app returned success' >&2; exit 1
    fi
    grep -Fq 'ERROR 0 refs installed, 2 failed' "$p/app-fail"
    echo 'PASS required application failure still fails stage'
    if MIOS_TEST_ENABLE_FAIL=1 bash "$p/automation/61-flatpak-bake.sh" >"$p/enable-fail" 2>&1; then
        echo 'FAIL required remote enable failure returned success' >&2; exit 1
    fi
    grep -Fq 'remote setup failed; application install will decide' "$p/enable-fail"
    echo 'PASS remote enable failure never bypassed'
)
mkdir -p "$TMP/share/vendored directory"
export MIOS_SHARE_DIR="$TMP/share/vendored directory"
mkdir -p "$MIOS_SHARE_DIR/vendored"
touch "$MIOS_SHARE_DIR/vendored/com.google.ChromeDev.flatpak"
MIOS_DESKTOP_FLATPAKS=com.google.ChromeDev bash "$TMP/automation/61-flatpak-bake.sh" > "$TMP/local" 2>&1
echo 'PASS local bundle path with spaces installs through quoted argv'
export MIOS_TEST_BROWSER_LOG="$TMP/browser-argv"
export HERMES_BROWSER_PROFILE_DIR="$TMP/profile" HERMES_BROWSER_LOG="$TMP/browser.log"
unset HERMES_BROWSER_APP_ID MIOS_CHROME_FLATPAK_ID
# Capture the browser arguments at the wrapper boundary in the checkout.
sed 's|/usr/libexec/mios/mios-flatpak-run |flatpak run |' "$ROOT/usr/libexec/mios/mios-hermes-browser" > "$TMP/browser"
bash "$TMP/browser" start >/dev/null
grep -Fxq com.google.ChromeDev "$TMP/browser-argv"
grep -Fxq -- '--remote-debugging-address=127.0.0.1' "$TMP/browser-argv"
HERMES_BROWSER_APP_ID=org.chromium.Chromium bash "$TMP/browser" start >/dev/null
grep -Fxq org.chromium.Chromium "$TMP/browser-argv"
echo 'PASS Chrome Dev CDP default and explicit browser override'
# A clean checkout ships hand-written entries only. Render the build outputs
# in the fixture, leaving the source tree and the host desktop untouched.
FD_APPS="$ROOT/usr/share/applications"
if [[ ! -f "$FD_APPS/mios-portal.desktop" ]]; then
    mkdir -p "$TMP/desktop/usr/share"
    cp -R "$FD_APPS" "$TMP/desktop/usr/share/applications"
    MIOS_TOML="$ROOT/usr/share/mios/mios.toml" "${MIOS_GEN_BIN:-mios-gen}" render-desktop --root "$TMP/desktop"
    FD_APPS="$TMP/desktop/usr/share/applications"
fi
python3 - "$ROOT" "$FD_APPS" <<'PY'
import os, sys, tomllib
root = sys.argv[1]
with open(os.path.join(root, 'usr/share/mios/mios.toml'), 'rb') as source:
    config = tomllib.load(source)
apps = config['desktop']['flatpaks']
assert 'com.google.ChromeDev' in apps
assert 'org.chromium.Chromium' not in apps
assert next(p for p in config['build']['phases']['list'] if p['name'] == 'flatpak-bake')['fatal']
# MiOS-Portal, the native Gecko build with the MiOS desktop app, is the ONE default browser.
portal = config['desktop']['portal']['launcher']
assert portal == config['desktop']['portal']['gecko']['binary'] == 'mios-portal', portal
assert portal in config['desktop']['launchers'], portal
assert os.path.isfile(os.path.join(sys.argv[2], portal + '.desktop'))
assert config['aliases']['browser'] == portal, config['aliases']['browser']
assert config.get('browser', {}).get('default') in (None, portal), config['browser'].get('default')
assert config['mios-find']['aliases']['web'] == portal, config['mios-find']['aliases']['web']
typed = [t for t in config['desktop']['app_types'] if t.get('type') == 'browser']
assert typed and all((t.get('linux_default') or t.get('default')) == portal for t in typed), typed
assert portal in config['browser']['family']['firefox']
# It is not a Flatpak, so the flatpak list carries no browser default; the secondary browsers stay installed.
browsers = {a['id']: a for a in config['desktop']['apps'] if a.get('role') == 'browser'}
assert portal not in browsers and not any(f.split(':')[-1] == portal for f in apps)
assert [i for i, a in browsers.items() if a.get('default') is not False] == [], browsers
for app_id in ('org.gnome.Epiphany', 'com.google.ChromeDev'):
    assert app_id in browsers and any(f.split(':')[-1] == app_id for f in apps), app_id
assert 'app.zen_browser.zen' not in browsers and all(f.split(':')[-1] != 'app.zen_browser.zen' for f in apps)
assert 'mios-zen' not in config['desktop']['launchers'] and not os.path.exists(os.path.join(sys.argv[2], 'mios-zen.desktop'))
print('PASS SSOT names MiOS-Portal the default browser, retains Epiphany and Chrome Dev, and excludes retired Zen')
PY
# The real resolvers, against the vendor SSOT of this tree only (no host or user layer).
NOLAYER="$TMP/no-layer"
OPEN_BIN="$TMP/open-bin"
mkdir -p "$OPEN_BIN"
export MIOS_TOML_ROOT="$ROOT" MIOS_HOST_TOML="$NOLAYER/host.toml" MIOS_HOST_TOML_D="$NOLAYER/host.d" \
    MIOS_USER_TOML="$NOLAYER/user.toml" MIOS_USER_TOML_D="$NOLAYER/user.d" MIOS_RESOLVER_NATIVE=0 MIOS_DB_AUTHORITATIVE=0
unset MIOS_BROWSER MIOS_VENDOR_TOML MIOS_VENDOR_TOML_D MIOS_TOML
[ "$(bash "$ROOT/usr/libexec/mios/mios-app-type" browser)" = mios-portal ]
sed -n "/^_alias_resolve() {/,/^PYEOF/p" "$ROOT/usr/libexec/mios/mios-launch" | sed '1,2d;$d' > "$TMP/launch-alias.py"
grep -q 'role_app' "$TMP/launch-alias.py"
for ask in browser browsers web; do
    [ "$(python3 "$TMP/launch-alias.py" "$ROOT/usr/lib/mios" "$ask")" = mios-portal ] || { echo "FAIL mios-launch '$ask' does not resolve to mios-portal" >&2; exit 1; }
done
[ "$(python3 "$TMP/launch-alias.py" "$ROOT/usr/lib/mios" 'zen browser')" = zen ]
awk '/<<.PYEOF. 2>\/dev\/null \|\| true$/{f=1;next} f&&/^PYEOF$/{exit} f' "$ROOT/usr/libexec/mios/mios-open-url" > "$TMP/open-flags.py"
grep -q 'fam_map' "$TMP/open-flags.py"
[ "$(python3 "$TMP/open-flags.py" "$ROOT/usr/lib/mios" mios-portal tab)" = --new-tab ]
[ "$(python3 "$TMP/open-flags.py" "$ROOT/usr/lib/mios" mios-portal private)" = --private-window ]
# Only the resolver under test is real; the GUI dispatcher, flag expander and Windows bridge are fixtures.
printf '#!/bin/sh\nexec bash "%s/usr/libexec/mios/mios-app-type" "$@"\n' "$ROOT" > "$OPEN_BIN/mios-app-type"
printf '#!/bin/sh\nprintf "Flags: --new-tab\\n"\n' > "$OPEN_BIN/mios-browser"
printf '#!/bin/sh\nprintf "%%s\\n" "$@" > "$MIOS_TEST_GUI_LOG"\nexit 0\n' > "$OPEN_BIN/mios-gui"
printf '#!/bin/sh\nexit 1\n' > "$OPEN_BIN/mios-windows"
chmod +x "$OPEN_BIN/mios-app-type" "$OPEN_BIN/mios-browser" "$OPEN_BIN/mios-gui" "$OPEN_BIN/mios-windows"
export MIOS_TEST_GUI_LOG="$TMP/gui-argv"
open_rc=0
PATH="$OPEN_BIN:$PATH" bash "$ROOT/usr/libexec/mios/mios-open-url" https://example.invalid/default-browser \
    > "$TMP/open.json" 2> "$TMP/open.err" || open_rc=$?
[ "$open_rc" = 3 ] || { echo "FAIL mios-open-url exited $open_rc" >&2; cat "$TMP/open.err" >&2; exit 1; }
[ "$(grep -m1 'trying browser:' "$TMP/open.err")" = '[mios-open-url] trying browser: mios-portal' ]
python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); assert d["target"] == "mios-portal" and d["navigation_verified"] is False, d' "$TMP/open.json"
[ "$(cat "$TMP/gui-argv")" = "$(printf 'mios-portal\n--new-tab\nhttps://example.invalid/default-browser')" ]
echo 'PASS mios-app-type, mios-launch and mios-open-url resolve the default browser to MiOS-Portal'

# The freedesktop layer: what xdg-open, gio open and the OpenURI portal pick. Every MiOS key above
# can name MiOS-Portal and a session still opens Zen, because exported Flatpaks declare their own
# http/https/html associations and Fedora ships mimeapps.list and gnome-mimeapps.list defaults.
# The default browser covers web content only; mailto, PDF, feeds and XML keep their earlier handler.
FD_ZEN_TYPES='text/html;text/xml;application/xhtml+xml;application/xml;application/rss+xml;application/rdf+xml;application/pdf;x-scheme-handler/http;x-scheme-handler/https;x-scheme-handler/mailto;'
python3 - "$ROOT" "$FD_ZEN_TYPES" <<'PY'
import copy, os, sys, tomllib
root, zen_before = sys.argv[1], {t for t in sys.argv[2].split(';') if t}
with open(os.path.join(root, 'usr/share/mios/mios.toml'), 'rb') as source:
    shipped = tomllib.load(source)['desktop']
BROWSER = {'text/html', 'application/xhtml+xml', 'x-scheme-handler/http', 'x-scheme-handler/https'}
def need(ok, reason, detail):
    if not ok:
        raise AssertionError(f'{reason}: {detail}')
def check(desktop):
    portal = desktop['portal']['launcher']
    launchers = desktop['launchers']
    types = lambda name: {t.strip() for t in launchers.get(name, {}).get('mime_type', '').split(';') if t.strip()}
    need(types(portal) == BROWSER, 'portal-not-web-only', sorted(types(portal) ^ BROWSER))
    need('%u' in launchers[portal]['exec_cmd'].split(), 'portal-no-url', launchers[portal]['exec_cmd'])
    named = desktop['default_applications']['launchers']
    need(named[:1] == [portal], 'portal-not-first', named)
    # render-desktop lists every type a named launcher declares, so the projection is web-only too.
    need(all(n in launchers and types(n) <= BROWSER for n in named), 'projection-not-web-only', {n: sorted(types(n) - BROWSER) for n in named})
    if 'mios-zen' in launchers:
        need(not types('mios-zen') & BROWSER, 'zen-web-type', sorted(types('mios-zen') & BROWSER))
        need(zen_before - BROWSER <= types('mios-zen'), 'zen-lost-type', sorted(zen_before - BROWSER - types('mios-zen')))
    rivals = {n: sorted(types(n) & types(portal)) for n in launchers if n != portal and types(n) & types(portal)}
    need(not rivals, 'rival-web-type', rivals)
check(shipped)
print('PASS SSOT gives only the four web types and %u to MiOS-Portal and leaves non-web associations alone')
def zen_first(d): d['default_applications']['launchers'] = ['mios-zen'] + d['default_applications']['launchers']
def zen_listed_after(d): d['default_applications']['launchers'] = d['default_applications']['launchers'] + ['mios-zen']
def zen_mime(d): d['launchers']['mios-zen']['mime_type'] = 'x-scheme-handler/http;x-scheme-handler/https;'
def zen_drops_mailto(d):
    entry = d['launchers']['mios-zen']
    entry['mime_type'] = entry['mime_type'].replace('x-scheme-handler/mailto;', '')
def portal_no_url(d): d['launchers'][d['portal']['launcher']]['exec_cmd'] = '/usr/bin/mios-portal'
def portal_no_https(d):
    entry = d['launchers'][d['portal']['launcher']]
    entry['mime_type'] = entry['mime_type'].replace('x-scheme-handler/https;', '')
def portal_mailto(d): d['launchers'][d['portal']['launcher']]['mime_type'] += 'x-scheme-handler/mailto;'
def portal_pdf(d): d['launchers'][d['portal']['launcher']]['mime_type'] += 'application/pdf;'
def rival_html(d): d['launchers']['mios-terminal']['mime_type'] = 'text/html;'
for plant, expect in ((zen_first, 'portal-not-first'), (zen_listed_after, 'projection-not-web-only'),
                      (zen_mime, 'zen-web-type'), (zen_drops_mailto, 'zen-lost-type'),
                      (portal_no_url, 'portal-no-url'), (portal_no_https, 'portal-not-web-only'),
                      (portal_mailto, 'portal-not-web-only'), (portal_pdf, 'portal-not-web-only'),
                      (rival_html, 'rival-web-type')):
    planted = copy.deepcopy(shipped)
    # The legacy handler exists only in upgrade scenarios, never in the shipped SSOT.
    if plant in (zen_first, zen_listed_after, zen_mime, zen_drops_mailto):
        planted['launchers']['mios-zen'] = {'mime_type': ''.join(t + ';' for t in sorted(zen_before - BROWSER))}
    plant(planted)
    try:
        check(planted)
    except AssertionError as failed:
        if not str(failed).startswith(expect + ':'):
            raise SystemExit(f'FAIL planted SSOT {plant.__name__} failed for another reason: {failed}')
        print(f'PASS planted SSOT {plant.__name__} fails the check ({failed})')
    else:
        raise SystemExit(f'FAIL planted SSOT {plant.__name__} passed the check')
PY
for tool in gio xdg-mime update-desktop-database; do
    command -v "$tool" >/dev/null 2>&1 || { echo "FAIL $tool is not installed, so the freedesktop default cannot be resolved" >&2; exit 77; }
done
FD_PATH="$(dirname "$(command -v gio)"):$(dirname "$(command -v xdg-mime)"):/usr/bin:/bin"
FD_TYPES='x-scheme-handler/http x-scheme-handler/https text/html application/xhtml+xml'
# FD_NON_WEB: the types mios-zen.desktop declared before MiOS-Portal that are not web content.
FD_NON_WEB=''
for type in $(printf '%s' "$FD_ZEN_TYPES" | tr ';' ' '); do
    case " $FD_TYPES " in *" $type "*) ;; *) FD_NON_WEB="${FD_NON_WEB:+$FD_NON_WEB }$type" ;; esac
done
[ -n "$FD_NON_WEB" ] || { echo 'FAIL no non-web type is left to check' >&2; exit 1; }
# fd_ships_portal <tree>: the session tier below runs MiOS-Portal's entry against a stub, so the
# program it Execs is checked here, in the tree: shipped, as an executable file, at the absolute path
# the [Desktop Entry] Exec names. Prints that path, or the finding.
fd_ships_portal() {
    local entry="${2:-$1/usr/share/applications}/mios-portal.desktop" prog
    [ -f "$entry" ] || { echo "ships: mios-portal.desktop is not shipped"; return 1; }
    prog="$(awk '/^\[/ { main = ($0 == "[Desktop Entry]"); next } main && /^Exec=/ { sub(/^Exec=/, ""); sub(/[ \t].*/, ""); print; exit }' "$entry")"
    case "$prog" in /*) ;; *) echo "ships: mios-portal.desktop Execs '$prog', not an absolute path"; return 1 ;; esac
    if [ ! -f "$1$prog" ] || [ ! -x "$1$prog" ]; then
        echo "ships: mios-portal.desktop Execs $prog, which the tree does not ship as an executable file"; return 1
    fi
    printf '%s\n' "$prog"
}
PORTAL_PROG="$(fd_ships_portal "$ROOT" "$FD_APPS")" || { echo "FAIL $PORTAL_PROG" >&2; exit 1; }
echo "PASS the tree ships $PORTAL_PROG, the program mios-portal.desktop Execs, as an executable file"
# ships_plant <name> <expected finding>: ships_<name> mutates a minimal copy of the tree that passes first.
ships_plant() {
    local name="$1" expect="$2" t="$TMP/ships/$1" out
    mkdir -p "$t/usr/share/applications" "$t${PORTAL_PROG%/*}"
    cp "$FD_APPS/mios-portal.desktop" "$t/usr/share/applications/"
    cp -p "$ROOT$PORTAL_PROG" "$t$PORTAL_PROG"
    out="$(fd_ships_portal "$t")" || { echo "FAIL the unplanted copy for $name fails the shipped-program check: $out" >&2; exit 1; }
    "ships_$name" "$t"
    if out="$(fd_ships_portal "$t")"; then
        echo "FAIL planted $name still passed the shipped-program check ($out)" >&2; exit 1
    fi
    case "$out" in *"$expect"*) ;; *) echo "FAIL planted $name failed for another reason: $out" >&2; exit 1 ;; esac
    echo "PASS planted $name fails the shipped-program check ($out)"
}
ships_program_missing() { rm -f "${1:?}$PORTAL_PROG"; }
ships_program_not_executable() { chmod a-x "$1$PORTAL_PROG"; }
ships_program_bare_name() { sed -i -E 's|^Exec=/[^ ]*/|Exec=|' "$1/usr/share/applications/mios-portal.desktop"; }
ships_plant program_missing "Execs $PORTAL_PROG, which the tree does not ship as an executable file"
ships_plant program_not_executable "Execs $PORTAL_PROG, which the tree does not ship as an executable file"
ships_plant program_bare_name "Execs '${PORTAL_PROG##*/}', not an absolute path"
# fd_stub <entries dir> <session dir> <fixture>: GLib skips an entry whose Exec/TryExec program is not
# executable, so each copy runs a stub (absolute P: <fixture>/stub/P; PATH name N: <fixture>/stub-path/N)
# and the host's installed programs never decide the result. No other byte changes.
fd_stub() {
    local src="$1" dst="$2" stub="$3/stub" bare="$3/stub-path" f prog
    mkdir -p "$dst"
    rm -f "${dst:?}"/*.desktop "${dst:?}/mimeinfo.cache"
    for f in "$src"/*.desktop; do
        sed -E -e "s|^((Try)?Exec=)/|\1$stub/|" -e t -e "s|^((Try)?Exec=)([^/\" ])|\1$bare/\3|" "$f" > "$dst/${f##*/}"
    done
    # Every Exec and TryExec GLib would read now names a stub...
    if grep -HE '^[[:space:]]*(Try)?Exec[[:space:]]*=' "$dst"/*.desktop | grep -vE "^[^:]*:(Try)?Exec=($stub|$bare)/"; then
        echo "guard: the session entries above would still run a host program"; return 1
    fi
    # ...which is an executable file here...
    while IFS= read -r prog; do
        if ! { mkdir -p "${prog%/*}" && printf '#!/bin/sh\nexit 0\n' > "$prog" && chmod 0755 "$prog"; }; then
            echo "guard: cannot create the stub $prog"; return 1
        fi
    done < <(sed -n -E 's/^(Try)?Exec=([^ ]*).*/\2/p' "$dst"/*.desktop | sort -u)
    # ...and each copy is the source entry byte for byte once the stub prefix is taken off again.
    for f in "$src"/*.desktop; do
        sed -E -e "s|^((Try)?Exec=)$bare/|\1|" -e "s|^((Try)?Exec=)$stub/|\1/|" "$dst/${f##*/}" | cmp -s - "$f" \
            || { echo "guard: the session copy of ${f##*/} differs from it beyond the program path"; return 1; }
    done
    update-desktop-database -q "$dst"
}
# fd_session <fixture>: rebuild the session's applications dirs from <fixture>/shipped and <fixture>/exports.
fd_session() {
    rm -rf "${1:?}/stub" "${1:?}/stub-path"
    fd_stub "$1/shipped/applications" "$1/usr/share/applications" "$1" \
        && fd_stub "$1/exports" "$1/flatpak/share/applications" "$1"
}
# fd_fixture <dir> <applications dir> [etc/xdg dir]: a session's XDG dirs. <dir>/shipped keeps the tree's
# entries byte for byte (plants and the static checks use it); <dir>/exports holds Flatpak's Zen, Epiphany
# and Firefox exports. Data dirs follow Fedora's flatpak order, and /usr/share holds its two vendor lists.
fd_fixture() {
    local r="$1" app type
    case "$r" in *[!A-Za-z0-9/._-]*) echo "FAIL fixture path $r would need Exec quoting; use a plain TMPDIR" >&2; exit 1 ;; esac
    mkdir -p "$r/home" "$r/config" "$r/data" "$r/etc-xdg" "$r/shipped/applications" "$r/exports" \
        "$r/user-flatpak/share/applications" "$r/flatpak/share/applications" "$r/usr/share/applications"
    cp "$2"/*.desktop "$r/shipped/applications/"
    [ -z "${3:-}" ] || cp -R "$3/." "$r/etc-xdg/"
    # Model an existing non-web handler on upgraded systems independently
    # of the current image's launchers.
    printf '[Desktop Entry]\nType=Application\nName=Legacy Zen\nExec=/usr/bin/zen %%u\nMimeType=%s;\n' \
        "${FD_NON_WEB// /;}" > "$r/exports/mios-zen.desktop"
    for app in app.zen_browser.zen org.gnome.Epiphany org.mozilla.firefox; do
        printf '[Desktop Entry]\nType=Application\nName=%s\nExec=/usr/bin/flatpak run %s @@u %%u @@\nMimeType=text/html;application/xhtml+xml;x-scheme-handler/http;x-scheme-handler/https;\nX-Flatpak=%s\n' \
            "$app" "$app" "$app" > "$r/exports/$app.desktop"
    done
    printf '[Default Applications]\n' > "$r/usr/share/applications/mimeapps.list"
    printf '[Default Applications]\n' > "$r/usr/share/applications/gnome-mimeapps.list"
    for type in $FD_TYPES; do
        printf '%s=org.mozilla.firefox.desktop\n' "$type" >> "$r/usr/share/applications/mimeapps.list"
        printf '%s=org.gnome.Epiphany.desktop\n' "$type" >> "$r/usr/share/applications/gnome-mimeapps.list"
    done
}
# fd_default <dir> <XDG_CURRENT_DESKTOP or ""> <gio|xdg-mime> <type>: the desktop ID that tool picks.
fd_default() {
    local r="$1" line
    local -a session=(HOME="$r/home" PATH="$FD_PATH" LANG=C.UTF-8 XDG_CONFIG_HOME="$r/config"
        XDG_DATA_HOME="$r/data" XDG_CONFIG_DIRS="$r/etc-xdg"
        XDG_DATA_DIRS="$r/user-flatpak/share:$r/flatpak/share:$r/usr/share")
    [ -z "$2" ] || session+=(XDG_CURRENT_DESKTOP="$2")
    if [ "$3" = gio ]; then
        line="$(env -i "${session[@]}" gio mime "$4" 2>/dev/null | head -n 1)"
        case "$line" in "Default application for "*": "*) printf '%s\n' "${line##*: }" ;; esac
    else
        env -i "${session[@]}" xdg-mime query default "$4" 2>/dev/null || true
    fi
}
# fd_guard <dir>: 0 only when the shipped entries and lists make MiOS-Portal the default everywhere.
fd_guard() {
    local r="$1" apps="$1/shipped/applications" entry list de tool type got
    fd_session "$r" || return 1
    entry="$apps/mios-portal.desktop"
    [ -f "$entry" ] || { echo "guard: mios-portal.desktop is not shipped"; return 1; }
    grep -Eq '^Exec=[^ ]+( .*)? %u( |$)' "$entry" || { echo "guard: mios-portal.desktop Exec has no %u"; return 1; }
    for type in $FD_TYPES; do
        grep -E '^MimeType=' "$entry" | tr ';=' '\n\n' | grep -Fxq "$type" \
            || { echo "guard: mios-portal.desktop does not declare $type"; return 1; }
        if grep -E '^MimeType=' "$r/exports/mios-zen.desktop" | tr ';=' '\n\n' | grep -Fxq "$type"; then
            echo "guard: mios-zen.desktop declares $type"; return 1
        fi
    done
    # Web content only: the portal declares no mailto, PDF, feed, XML or other type.
    for type in $(grep -E '^MimeType=' "$entry" | cut -d= -f2- | tr ';' ' '); do
        case " $FD_TYPES " in *" $type "*) ;; *) echo "guard: mios-portal.desktop declares $type, which is not web content"; return 1 ;; esac
    done
    # GLib still resolves a hidden entry as the default, but mios-gui hands it to mios-browser, which refuses it.
    if awk '/^\[/ { main = ($0 == "[Desktop Entry]"); next } main && /^Hidden[ \t]*=[ \t]*true[ \t]*$/ { hidden = 1 } END { exit !hidden }' "$entry"; then
        echo "guard: mios-portal.desktop is Hidden=true, which mios-browser refuses to launch"; return 1
    fi
    [ -f "$r/etc-xdg/mimeapps.list" ] || { echo "guard: etc/xdg/mimeapps.list is not shipped"; return 1; }
    # GLib still returns a [Default Applications] entry its list disowns under [Removed Associations] (the
    # removal only drops it from the registered and recommended apps), so gio alone cannot catch this.
    for list in "$r"/etc-xdg/*mimeapps.list; do
        if awk '/^\[/ { removed = ($0 ~ /^\[Removed Associations\][ \t]*$/); next }
                removed && /=/ { sub(/^[^=]*=/, ""); n = split($0, ids, ";")
                    for (i = 1; i <= n; i++) { gsub(/^[ \t]+|[ \t]+$/, "", ids[i]); if (ids[i] == "mios-portal.desktop") found = 1 } }
                END { exit !found }' "$list"; then
            echo "guard: ${list##*/} lists mios-portal.desktop under [Removed Associations]"; return 1
        fi
        # No shipped list sets a default for a non-web type, or adds the portal for one.
        got="$(awk -v web=" $FD_TYPES " '/^[ \t]*#/ { next } /^\[/ { group = $0; next }
            /=/ { type = $0; sub(/[ \t]*=.*/, "", type); ids = ";" $0; sub(/^;[^=]*=/, ";", ids); gsub(/[ \t]/, "", ids)
                  if (index(web, " " type " ")) next
                  if (group ~ /^\[Default Applications\]/ || (group ~ /^\[Added Associations\]/ && ids ~ /;mios-portal\.desktop(;|$)/)) {
                      print type " under " group; exit } }' "$list")"
        [ -z "$got" ] || { echo "guard: ${list##*/} claims $got, which is not web content"; return 1; }
    done
    for de in '' GNOME Hyprland; do
        for tool in gio xdg-mime; do
            for type in $FD_TYPES; do
                got="$(fd_default "$r" "$de" "$tool" "$type")"
                [ "$got" = mios-portal.desktop ] \
                    || { echo "guard: $tool picks '${got:-nothing}' for $type (XDG_CURRENT_DESKTOP='$de')"; return 1; }
            done
        done
    done
    fd_non_web "$r"
}
# fd_non_web <dir>: every non-web type keeps the handler it has in $FD_BEFORE, the pre-portal layer.
fd_non_web() {
    local r="$1" de tool type got before
    for de in '' GNOME Hyprland; do
        for tool in gio xdg-mime; do
            for type in $FD_NON_WEB; do
                before="$(fd_default "$FD_BEFORE" "$de" "$tool" "$type")"
                [ -n "$before" ] && [ "$before" != mios-portal.desktop ] \
                    || { echo "guard: the pre-portal layer gives $type to '${before:-nothing}' ($tool, XDG_CURRENT_DESKTOP='$de')"; return 1; }
                got="$(fd_default "$r" "$de" "$tool" "$type")"
                [ "$got" = "$before" ] \
                    || { echo "guard: $tool picks '${got:-nothing}' for $type (XDG_CURRENT_DESKTOP='$de'), not its pre-portal handler '$before'"; return 1; }
            done
        done
    done
}
fd_stray_list() {
    local type
    printf '[Default Applications]\n' > "$1"
    for type in $FD_TYPES; do printf '%s=app.zen_browser.zen.desktop;\n' "$type" >> "$1"; done
}
plant_zen_flatpak_default() { sed -i -E 's|^(x-scheme-handler/https?)=.*|\1=app.zen_browser.zen.desktop;|' "$1/etc-xdg/mimeapps.list"; }
plant_zen_listed_first() { sed -i -E 's#^(x-scheme-handler/https?|text/html|application/xhtml\+xml)=#\1=app.zen_browser.zen.desktop;#' "$1/etc-xdg/mimeapps.list"; }
plant_zen_launcher_default() { sed -i 's|^text/html=.*|text/html=mios-zen.desktop;|' "$1/etc-xdg/mimeapps.list"; }
plant_no_default_list() { rm -f "$1/etc-xdg/mimeapps.list"; }
plant_stray_gnome_list() { fd_stray_list "$1/etc-xdg/gnome-mimeapps.list"; }
plant_stray_hyprland_list() { fd_stray_list "$1/etc-xdg/hyprland-mimeapps.list"; }
plant_zen_launcher_mime() {
    local f="$1/exports/mios-zen.desktop"
    if grep -q '^MimeType=' "$f"; then
        sed -i 's|^MimeType=|&text/html;x-scheme-handler/http;x-scheme-handler/https;|' "$f"
    else
        sed -i 's|^\[Desktop Entry\]$|&\nMimeType=text/html;x-scheme-handler/http;x-scheme-handler/https;|' "$f"
    fi
}
plant_zen_drops_non_web() { sed -i '/^MimeType=/d' "$1/exports/mios-zen.desktop"; }
plant_portal_without_url() { sed -i 's|^Exec=\(.*\) %u$|Exec=\1|' "$1/shipped/applications/mios-portal.desktop"; }
plant_portal_without_mime() { sed -i '/^MimeType=/d' "$1/shipped/applications/mios-portal.desktop"; }
plant_portal_claims_mailto() { sed -i 's|^MimeType=.*|&x-scheme-handler/mailto;|' "$1/shipped/applications/mios-portal.desktop"; }
plant_portal_claims_pdf() { sed -i 's|^MimeType=.*|&application/pdf;|' "$1/shipped/applications/mios-portal.desktop"; }
plant_list_claims_mailto() { printf 'x-scheme-handler/mailto=mios-portal.desktop;\n' >> "$1/etc-xdg/mimeapps.list"; }
plant_list_adds_pdf() { printf '\n[Added Associations]\napplication/pdf=mios-portal.desktop;\n' >> "$1/etc-xdg/mimeapps.list"; }
plant_portal_hidden() { sed -i 's|^\[Desktop Entry\]$|&\nHidden=true|' "$1/shipped/applications/mios-portal.desktop"; }
plant_portal_removed_association() { printf '\n[Removed Associations]\nx-scheme-handler/https=mios-portal.desktop;\n' >> "$1/etc-xdg/mimeapps.list"; }
# The layer before MiOS-Portal took the browser types: mios-zen.desktop declared them, the portal's
# Exec took no URL and it declared none, and no list shipped.
plant_pre_portal_layer() {
    sed -i -e '/^MimeType=/d' -e "s|^\[Desktop Entry\]\$|&\nMimeType=$FD_ZEN_TYPES|" "$1/exports/mios-zen.desktop"
    plant_portal_without_url "$1"; plant_portal_without_mime "$1"; plant_no_default_list "$1"
}
# The layer before the web-only scope: the portal declared and was the listed default for every type
# mios-zen.desktop had declared, mailto and PDF included, and mios-zen.desktop declared none.
plant_pre_web_only_layer() {
    local type
    sed -i '/^MimeType=/d' "$1/exports/mios-zen.desktop"
    sed -i "s|^MimeType=.*|MimeType=$FD_ZEN_TYPES|" "$1/shipped/applications/mios-portal.desktop"
    for type in $FD_NON_WEB; do printf '%s=mios-portal.desktop;\n' "$type" >> "$1/etc-xdg/mimeapps.list"; done
}
FDT="$TMP/freedesktop"
FD_BEFORE="$FDT/before"
fd_fixture "$FD_BEFORE" "$FD_APPS" "$ROOT/etc/xdg"
plant_pre_portal_layer "$FD_BEFORE"
out="$(fd_session "$FD_BEFORE")" || { echo "FAIL the pre-portal reference layer: $out" >&2; exit 1; }
fd_fixture "$FDT/shipped" "$FD_APPS" "$ROOT/etc/xdg"
fd_guard "$FDT/shipped" || { echo 'FAIL the shipped freedesktop layer does not make MiOS-Portal the default browser for web content only' >&2; exit 1; }
echo 'PASS gio and xdg-mime resolve http, https and html to mios-portal.desktop over exported Flatpaks and the Fedora lists (GNOME, Hyprland, none), with every Exec program a fixture stub'
for type in $FD_NON_WEB; do
    echo "PASS gio and xdg-mime keep $type on '$(fd_default "$FDT/shipped" '' gio "$type")', its pre-portal handler, not mios-portal.desktop (GNOME, Hyprland, none)"
done
# Planted: each one alone must make the guard fail.
# fd_plant <name> <expected guard finding>: plant_<name> mutates a copy of the shipped layer.
fd_plant() {
    local name="$1" expect="$2" out
    rm -rf "${FDT:?}/${name:?}"
    fd_fixture "$FDT/$name" "$FD_APPS" "$ROOT/etc/xdg"
    "plant_$name" "$FDT/$name"
    if out="$(fd_guard "$FDT/$name")"; then
        echo "FAIL planted $name still passed the freedesktop guard" >&2; exit 1
    fi
    case "$out" in *"$expect"*) ;; *) echo "FAIL planted $name failed for another reason: $out" >&2; exit 1 ;; esac
    echo "PASS planted $name fails the freedesktop guard ($out)"
}
fd_plant zen_flatpak_default "gio picks 'app.zen_browser.zen.desktop' for x-scheme-handler/http (XDG_CURRENT_DESKTOP='')"
fd_plant zen_listed_first "gio picks 'app.zen_browser.zen.desktop' for x-scheme-handler/http (XDG_CURRENT_DESKTOP='')"
fd_plant zen_launcher_default "gio picks 'mios-zen.desktop' for text/html (XDG_CURRENT_DESKTOP='')"
fd_plant no_default_list 'etc/xdg/mimeapps.list is not shipped'
fd_plant stray_gnome_list "gio picks 'app.zen_browser.zen.desktop' for x-scheme-handler/http (XDG_CURRENT_DESKTOP='GNOME')"
fd_plant stray_hyprland_list "gio picks 'app.zen_browser.zen.desktop' for x-scheme-handler/http (XDG_CURRENT_DESKTOP='Hyprland')"
fd_plant zen_launcher_mime 'mios-zen.desktop declares x-scheme-handler/http'
fd_plant zen_drops_non_web "gio picks 'nothing' for text/xml (XDG_CURRENT_DESKTOP=''), not its pre-portal handler 'mios-zen.desktop'"
fd_plant portal_without_url 'mios-portal.desktop Exec has no %u'
fd_plant portal_without_mime 'mios-portal.desktop does not declare x-scheme-handler/http'
fd_plant portal_claims_mailto 'mios-portal.desktop declares x-scheme-handler/mailto, which is not web content'
fd_plant portal_claims_pdf 'mios-portal.desktop declares application/pdf, which is not web content'
fd_plant list_claims_mailto 'mimeapps.list claims x-scheme-handler/mailto under [Default Applications], which is not web content'
fd_plant list_adds_pdf 'mimeapps.list claims application/pdf under [Added Associations], which is not web content'
fd_plant portal_hidden 'mios-portal.desktop is Hidden=true'
fd_plant portal_removed_association 'mimeapps.list lists mios-portal.desktop under [Removed Associations]'
fd_plant pre_portal_layer 'mios-portal.desktop Exec has no %u'
fd_plant pre_web_only_layer 'mios-portal.desktop declares text/xml, which is not web content'
# Without the projected list a session opens an exported Flatpak, never MiOS-Portal; so did the layer before it.
for layer in no_default_list pre_portal_layer; do
    for de in '' GNOME Hyprland; do
        got="$(fd_default "$FDT/$layer" "$de" gio x-scheme-handler/https)"
        [ -n "$got" ] && [ "$got" != mios-portal.desktop ] || { echo "FAIL planted $layer: gio picked '${got:-nothing}' (XDG_CURRENT_DESKTOP='$de')" >&2; exit 1; }
        echo "PASS planted $layer: gio picks $got for https (XDG_CURRENT_DESKTOP='$de'), which is why the list ships"
    done
done
# The static checks above fire first; the live tier alone must also see the portal take the non-web types.
for layer in pre_web_only_layer list_claims_mailto; do
    if out="$(fd_non_web "$FDT/$layer")"; then
        echo "FAIL planted $layer: gio and xdg-mime keep every non-web type off the portal" >&2; exit 1
    fi
    case "$out" in *"picks 'mios-portal.desktop' for "*) ;; *) echo "FAIL planted $layer failed the live non-web check for another reason: $out" >&2; exit 1 ;; esac
    echo "PASS planted $layer fails the live non-web check ($out)"
done
