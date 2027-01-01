# AI-hint: The Justfile defines the primary build, deployment, and lifecycle automation for MiOS, providing targets for preflight checks, overlay initialization, ISO creation, and OCI image building via podman.
# AI-related: ./tools/lib/userenv.sh, /usr/libexec/mios/flight-control.sh, /usr/share/mios/build-logs/latest-build.log, /etc/mios/install.env, /usr/libexec/mios/mios-credential, /usr/lib/mios/agent-pipe, /usr/lib/mios/agents/.venv/bin/python3, /usr/libexec/mios/user-setup.sh, mios-overlay, mios-qcow2-XXXXXX

_load_env := `bash -c 'source ./tools/lib/userenv.sh 2>/dev/null || true'`
_agreement_banner := `bash -c '
case "${MIOS_AGREEMENT_BANNER:-}" in
    quiet|silent|off|0|false|FALSE) ;;
    *)
        cat >&2 <<__EOF__
[mios] just build target invoked. AGREEMENTS.md acknowledged
       (Apache-2.0 + LICENSES.md + CREDITS.md). Research project
       (pronounced MyOS; generative, seed-script-derived).
__EOF__
        ;;
esac
true'`

IMAGE_NAME := env_var_or_default("MIOS_IMAGE_NAME", `MIOS_VENDOR_TOML="$PWD/usr/share/mios/mios.toml" python3 usr/libexec/mios/mios-toml-get image name`) # @verb:GET_IMAGE
MIOS_VAR_VERSION := "v0.3.0" # @verb:GET_VERSION
VERSION := `cat VERSION 2>/dev/null || echo {{MIOS_VAR_VERSION}}`
LOCAL := env_var_or_default("MIOS_LOCAL_TAG", "localhost/mios:latest") # @verb:SET_LOCAL
MIOS_IMG_BIB := "quay.io/centos-bootc/bootc-image-builder:latest" # @verb:GET_BIB
BIB := env_var_or_default("MIOS_BIB_IMAGE", MIOS_IMG_BIB)
# miosd by ABSOLUTE path, never `command -v` (task_962): this tree's build, else the installed one.
MIOSD := `for c in "${MIOS_MIOSD_BIN:-}" ./src/mios-rs/target/release/miosd ./src/mios-rs/target/debug/miosd /usr/libexec/mios/miosd; do [ -n "$c" ] && [ -x "$c" ] && { printf '%s' "$c"; exit 0; }; done; printf '%s' miosd-is-not-built`

# The RPM signing build secret's file: the same contract miosd image-build
# enforces natively (mios-build images::execution_args). A private, unlinked,
# bounded regular file owned by root or the build account, under directories no
# other account can rewrite, outside this source context. Prints the --secret value.
_rpm_signing_mount := '''
    _rpm_fail() { printf '[FAIL] RPM signing file: %s\n' "$1" >&2; exit 3; }
    f="${MIOS_RPM_SIGNING_KEY_FILE:-}"
    [ -n "$f" ] || _rpm_fail "set MIOS_RPM_SIGNING_KEY_FILE to the protected MiOS-DEV release key file"
    case "$f" in /*) ;; *) _rpm_fail "must be an absolute builder path" ;; esac
    { [ -f "$f" ] && [ ! -L "$f" ]; } || _rpm_fail "not a bounded regular file"
    read -r mode links owner size ident < <(stat -c '%a %h %u %s %d:%i' -- "$f") || _rpm_fail "unavailable"
    me="$(id -u)"
    { [ "$size" -gt 0 ] && [ "$size" -le 262144 ]; } || _rpm_fail "not a bounded regular file"
    { [ "$links" -eq 1 ] && [ $(( 8#$mode & 8#077 )) -eq 0 ]; } || _rpm_fail "must be private and unlinked"
    { [ "$owner" -eq 0 ] || [ "$owner" -eq "$me" ]; } || _rpm_fail "must belong to root or the build account"
    real="$(realpath -e -- "$f")" || _rpm_fail "cannot be resolved"
    ctx="$(realpath -e -- "${1:?source context}")" || _rpm_fail "source context cannot be resolved"
    case "$ctx" in /) _rpm_fail "must stay outside the source context" ;; esac
    case "$real/" in "$ctx"/*) _rpm_fail "must stay outside the source context" ;; esac
    [ "$(stat -c '%d:%i' -- "$real")" = "$ident" ] || _rpm_fail "changed while it was validated"
    dir="$real"
    while [ "$dir" != / ]; do
        dir="$(dirname -- "$dir")"
        read -r dmode downer < <(stat -c '%a %u' -- "$dir") || _rpm_fail "directory $dir is unavailable"
        shared=$(( (8#$dmode & 8#022) != 0 )); sticky_root=$(( (8#$dmode & 8#1000) != 0 && downer == 0 ))
        if [ ! -d "$dir" ] || [ -L "$dir" ] || { [ "$downer" -ne 0 ] && [ "$downer" -ne "$me" ]; } || [ $(( shared && !sticky_root )) -eq 1 ]; then
            _rpm_fail "directory $dir must be changeable only by root or the build account"
        fi
    done
    case "$real" in *,*|*[[:cntrl:]]*) _rpm_fail "path cannot be encoded as a secret mount" ;; esac
    printf 'id=mios_rpm_signing_key,src=%s\n' "$real"
'''

# The kernel-module signing build secret ([build.module_signing]): the same file contract,
# but optional. Unset MIOS_MODULE_SIGNING_KEY_FILE builds an image whose out-of-tree modules stay unsigned.
_module_signing_mount := replace(replace(replace(_rpm_signing_mount, "MIOS_RPM_SIGNING_KEY_FILE", "MIOS_MODULE_SIGNING_KEY_FILE"), "mios_rpm_signing_key", "mios_module_signing_key"), "RPM signing file", "module signing file")

# Resolved by ABSOLUTE path, never `command -v` (task_962).
preflight:
    @bin=""; for c in "${MIOS_PROBE_BIN:-}" \
        ./src/mios-rs/target/release/mios-probe \
        ./src/mios-rs/target/debug/mios-probe \
        /usr/libexec/mios/mios-probe; do \
        [ -n "$c" ] && [ -x "$c" ] && { bin="$c"; break; }; \
    done; \
    if [ -z "$bin" ]; then \
        if command -v cargo >/dev/null 2>&1 && [ -f "./src/mios-rs/Cargo.toml" ]; then \
            echo "[preflight] mios-probe not found; attempting on-demand build via cargo..." >&2; \
            (cd ./src/mios-rs && cargo build --release -p mios-probe >&2) || \
            (cd ./src/mios-rs && cargo build -p mios-probe >&2) || true; \
            for c in ./src/mios-rs/target/release/mios-probe ./src/mios-rs/target/debug/mios-probe; do \
                [ -x "$c" ] && { bin="$c"; break; }; \
            done; \
        fi; \
    fi; \
    if [ -z "$bin" ]; then \
        if [ "${MIOS_BOOTSTRAP:-0}" = "1" ] || [ "${BOOTSTRAP:-0}" = "1" ] || [ "${MIOS_PREFLIGHT_FALLBACK:-0}" = "1" ] || [ -f "/etc/mios/install.env" ]; then \
            echo "[preflight] WARNING: mios-probe is not available; continuing in fallback mode" >&2; \
        else \
            echo "[preflight] mios-probe is not built -- run: cd src/mios-rs && cargo build --release -p mios-probe" >&2; \
            exit 2; \
        fi; \
    else \
        "$bin" build --root .; \
    fi

# Release-only admission; does not run the build or modify the checkout.
[positional-arguments]
release-prep evidence +hosts:
    @python3 ./tools/check-release-readiness.py "$@"

# Dry-run rollout receipt for the existing provisioning workflow. Never applies.
[positional-arguments]
rollout-preflight *args:
    @python3 ./tools/check-rollout-preflight.py "$@"

check-build-urls:
    @./tools/check-build-urls.sh

audit-provisioning:
    @python3 ./tools/audit-image-provisioning.py

flight-status:
    @bash ./usr/libexec/mios/flight-control.sh || true   # canonical path (was ./tools/, missing -> broke build/iso); status display is non-fatal

# Fresh checkout: render the per-CLI role shims (.claude/agents, .codex, .gemini, .opencode, .vibe) from the one source.
dev-setup:
    python3 tools/render-mios-workspace-agent.py

init:
    sudo ./tools/mios-overlay.sh

deploy:
    sudo ./tools/mios-overlay.sh

live-init:
    sudo ./tools/mios-overlay.sh

lint:
    podman run --rm --entrypoint /usr/bin/bootc {{LOCAL}} container lint

vet:
    @echo "[vet] cargo vet --locked in both Rust workspaces"
    cd tools/native && cargo vet --locked
    cd src/mios-rs && cargo vet --locked

# The sole golden-refresh path: insta accept + trycmd overwrite + goldenfile regeneration in one pass,
# then drop any leftover pending artifact. check_no_pending_snapshots fails on anything left behind.
test-accept:
    @echo "[test-accept] refreshing every golden in one pass"
    cd tools/native && INSTA_UPDATE=always TRYCMD=overwrite UPDATE_GOLDENFILES=1 cargo test --workspace --no-fail-fast
    cd tools/native && if cargo insta --version >/dev/null 2>&1; then cargo insta accept --workspace; fi
    git ls-files -z -co --exclude-standard -- '*.snap.new' '*.snap.pending' '*.pending-snap' '*.trycmd.new' '*.stdout.new' '*.stderr.new' | xargs -0 -r rm -f --
    @echo "[test-accept] done; review `git status` and commit the refreshed goldens"

lint-shell:
    @echo "[lint-shell] Running shellcheck"
    bash ./automation/lint-shell.sh

drift-parity:
    @echo "[drift-parity] Running differential parity harness"
    bash ./tests/drift-parity.sh

# Law 15: registry, templates and fixtures byte-identical in mios.git and the sibling mios-bootstrap.
verify-both-repos:
    python3 tools/check-cross-repo-equivalence.py

ps-gate:
    @echo "[ps-gate] Running PowerShell AST parse, PSScriptAnalyzer, Pester, and Signature gates"
    bash ./automation/lint-powershell.sh
    bash ./automation/lint-ps-analyzer.sh
    bash ./tests/powershell/run-pester.sh

# Regenerate every SSOT projection in dependency order. Run this before
# committing any change under automation/ or tools/ -- several drift gates
# compare a committed artefact against a fresh render, and the AI manifests
# embed file CONTENT, so a stale one turns the gate red for the wrong reason.
sync:
    mios-gen sync --root .

# Refresh [build.pins] (the release assets the bake proves with no GitHub REST
# call): the newest release or the one an SSOT ref names, every asset downloaded
# and hashed, checked against GitHub's digest when GH_TOKEN is set, the vendored
# copy rewritten. Network-bound, so it runs here and never at build time.
# `just refresh-pins --check` exits 1 when a pin trails upstream.
refresh-pins *args:
    MIOS_ROOT="{{justfile_directory()}}" mios-bake-plan refresh-pins {{args}}

# Run the CI/CD pipeline automation suite (01-ingest, 02-distill, 03-build, 04-deploy, 05-run-agy-pipeline-agent).
cicd:
    @echo "[cicd] Executing full MiOS CI/CD pipeline automation suite..."
    bash ./automation/cicd/01-ingest-daily-telemetry.sh
    python3 ./automation/cicd/02-distill-agent-weights.py
    bash ./automation/cicd/03-build-bootc-oci.sh
    bash ./automation/cicd/04-deploy-atomic-switch.sh
    bash ./automation/cicd/05-run-agy-pipeline-agent.sh

# Template toolchain in strangler-fig order (compile, scaffold, conformance, parity) with the
# no-delete-before-parity guard; stages and producers live in [template_gate] of mios.toml.
template-gate:
    bash ./tools/template-gate.sh

# Local twin of the CI rust-gate: fmt, clippy, test, deny, audit over both
# workspaces. Each step degrades open when cargo (or its subcommand) is absent,
# unless MIOS_DRIFT_REQUIRE_TOOLS=1.
gate-rust:
    @if ! command -v cargo >/dev/null 2>&1; then \
        if [ "${MIOS_DRIFT_REQUIRE_TOOLS:-0}" = "1" ]; then echo "[gate-rust] cargo absent and MIOS_DRIFT_REQUIRE_TOOLS=1" >&2; exit 1; fi; \
        echo "  SKIP: cargo absent -- the CI rust-gate will run these"; exit 0; \
    fi; \
    for ws in ./src/mios-rs ./tools/native; do \
        excl=""; [ "$ws" = "./tools/native" ] && excl="--exclude mios-wallpaperd"; \
        echo "[gate-rust] $ws cargo fmt --check"; \
        (cd "$ws" && cargo fmt --all --check) || exit 1; \
        echo "[gate-rust] $ws cargo clippy -- -D warnings"; \
        (cd "$ws" && cargo clippy --workspace $excl --all-targets --locked -- -D warnings) || exit 1; \
        echo "[gate-rust] $ws cargo test --workspace --locked"; \
        (cd "$ws" && cargo test --workspace $excl --locked) || exit 1; \
        for sub in deny audit; do \
            if cargo "$sub" --version >/dev/null 2>&1; then \
                echo "[gate-rust] $ws cargo $sub"; \
                if [ "$sub" = deny ]; then (cd "$ws" && cargo deny check) || exit 1; \
                else (cd "$ws" && cargo audit) || exit 1; fi; \
            elif [ "${MIOS_DRIFT_REQUIRE_TOOLS:-0}" = "1" ]; then \
                echo "[gate-rust] cargo-$sub absent and MIOS_DRIFT_REQUIRE_TOOLS=1" >&2; exit 1; \
            else echo "  SKIP: cargo-$sub absent"; fi; \
        done; \
    done

# agent-pipe gate: ruff lint + format drift (task_1782)
agent-pipe-check:
    ruff check --config pyproject.toml usr/lib/mios/agent-pipe
    ruff format --check --config pyproject.toml usr/lib/mios/agent-pipe

# task_2030: cargo deny + cargo audit per [rust.supply_chain].workspaces. Missing tools skip
# unless MIOS_DRIFT_REQUIRE_TOOLS=1 (then they fail).
supply-chain:
    @for ws in $(python3 -c 'import tomllib;print(" ".join(tomllib.load(open("usr/share/mios/mios.toml","rb"))["rust"]["supply_chain"]["workspaces"]))'); do \
        for tool in deny audit; do \
            if ! cargo "$tool" --version >/dev/null 2>&1; then \
                if [ "${MIOS_DRIFT_REQUIRE_TOOLS:-0}" = 1 ]; then echo "[supply-chain] cargo-$tool missing" >&2; exit 1; fi; \
                echo "[supply-chain] SKIP cargo-$tool (not installed) $ws"; continue; fi; \
            echo "[supply-chain] cargo $tool $ws"; \
            if [ "$tool" = deny ]; then (cd "$ws" && cargo deny check) || exit 1; else (cd "$ws" && cargo audit) || exit 1; fi; \
        done; \
    done

drift-gate: agent-pipe-check
    @echo "[drift-gate] gate-rust"
    @just gate-rust
    @echo "[drift-gate] 97-ssot-lint.sh"
    bash ./automation/97-ssot-lint.sh
    @echo "[drift-gate] lint-shell"
    bash ./automation/lint-shell.sh
    @echo "[drift-gate] supply-chain (cargo deny + cargo audit)"
    @just supply-chain
    @echo "[drift-gate] agent-pipe unit tests"
    @cd ./usr/lib/mios/agent-pipe && fails=0; \
        py_exec="python3"; [ -x /usr/lib/mios/agents/.venv/bin/python3 ] && py_exec="/usr/lib/mios/agents/.venv/bin/python3"; \
        for t in test_mios_*.py; do \
            if "$py_exec" "$t" >/dev/null 2>&1; then echo "  [ OK ] $t"; \
            else echo "  [FAIL] $t"; fails=$((fails + 1)); fi; \
        done; \
        if [ "$fails" -gt 0 ]; then echo "[drift-gate] $fails test script failed" >&2; exit 1; fi; \
        echo "[drift-gate] all agent-pipe unit tests passed"
    @echo "[drift-gate] libexec unit tests"
    @cd ./usr/libexec/mios && fails=0; \
        py_exec="python3"; [ -x /usr/lib/mios/agents/.venv/bin/python3 ] && py_exec="/usr/lib/mios/agents/.venv/bin/python3"; \
        for t in test_mios_*.py; do \
            if "$py_exec" "$t" >/dev/null 2>&1; then echo "  [ OK ] $t"; \
            else echo "  [FAIL] $t"; fails=$((fails + 1)); fi; \
        done; \
        if [ "$fails" -gt 0 ]; then echo "[drift-gate] $fails libexec test(s) failed" >&2; exit 1; fi
    @echo "[drift-gate] native golden-master (systemd unit snapshots)"
    @# A new unit file with no golden snapshot only failed in CI, six minutes in.
    @if command -v cargo >/dev/null 2>&1; then \
        cd ./tools/native && cargo test -p mios-unit-gen --test projection -q; \
    elif [ "${MIOS_DRIFT_REQUIRE_TOOLS:-0}" = "1" ]; then \
        echo "[drift-gate] cargo absent and MIOS_DRIFT_REQUIRE_TOOLS=1" >&2; exit 1; \
    else \
        echo "  SKIP: cargo absent -- a unit without a golden snapshot will only fail in CI"; \
    fi
    @echo "[drift-gate] tools/ sibling unit tests"
    @cd ./tools && fails=0; \
        py_exec="python3"; [ -x /usr/lib/mios/agents/.venv/bin/python3 ] && py_exec="/usr/lib/mios/agents/.venv/bin/python3"; \
        for t in test_*.py; do \
            if "$py_exec" "$t" >/dev/null 2>&1; then echo "  [ OK ] $t"; \
            else echo "  [FAIL] $t"; fails=$((fails + 1)); fi; \
        done; \
        if [ "$fails" -gt 0 ]; then echo "[drift-gate] $fails tools test(s) failed" >&2; exit 1; fi
    @echo "[drift-gate] 98-drift-checks.sh"
    bash ./automation/98-drift-checks.sh
    @echo "[drift-gate] tests/drift-gate-negatives.sh"
    bash ./tests/drift-gate-negatives.sh
    @echo "[drift-gate] tests/drift-gate-readonly.sh"
    bash ./tests/drift-gate-readonly.sh
    @echo "[drift-gate] tests/test-bake-group.sh"
    bash ./tests/test-bake-group.sh
    @echo "[drift-gate] tests/test-firstboot-prestage.sh"
    bash ./tests/test-firstboot-prestage.sh
    @echo "[drift-gate] tests/test-pgvector-major-upgrade.sh"
    bash ./tests/test-pgvector-major-upgrade.sh
    @echo "[drift-gate] tests/test-powershell-flatten.sh"
    bash ./tests/test-powershell-flatten.sh
    @echo "[drift-gate] tests/test-sandbox-seccomp.sh"
    bash ./tests/test-sandbox-seccomp.sh
    @echo "[drift-gate] usr/lib/mios/test_mios_comments.py"
    python3 ./usr/lib/mios/test_mios_comments.py
    @echo "[drift-gate] tests/test-mios-manual-harvest.sh"
    bash ./tests/test-mios-manual-harvest.sh
    @echo "[drift-gate] tests/doc-production-evidence.sh"
    bash ./tests/doc-production-evidence.sh
    @echo "[drift-gate] automation/lint-python.sh"
    bash ./automation/lint-python.sh
    @echo "[drift-gate] tests/test-lint-coverage.sh"
    bash ./tests/test-lint-coverage.sh
    @echo "[drift-gate] tests/test-theme-merge.py"
    @py_exec="python3"; [ -x /usr/lib/mios/agents/.venv/bin/python3 ] && py_exec="/usr/lib/mios/agents/.venv/bin/python3"; \
        "$py_exec" ./tests/test-theme-merge.py
    @echo "[drift-gate] tests/test-owui-pipe-endpoints.py"
    @py_exec="python3"; [ -x /usr/lib/mios/agents/.venv/bin/python3 ] && py_exec="/usr/lib/mios/agents/.venv/bin/python3"; \
        "$py_exec" ./tests/test-owui-pipe-endpoints.py



# An image bakes no password (Kabu, 12 December): the owner's account is defined in source and made
# at runtime with a locked password; on the first join to the mesh it takes its password from the
# shared login database (mios-owner-password), as every other person does (mios-account-sync).
# A caller's GITHUB_TOKEN (or GH_TOKEN) reaches it the same way, as the optional mios_github_token
# secret that authenticates the bake's GitHub API calls; without one they stay anonymous.
build: preflight flight-status
    _MIOS_CRED="python3 ./usr/libexec/mios/mios-credential"; _MIOS_VENDOR="{{justfile_directory()}}/usr/share/mios/mios.toml"; \
    MIOS_IDENTITY_USERNAME="${MIOS_IDENTITY_USERNAME:-$(MIOS_VENDOR_TOML="$_MIOS_VENDOR" $_MIOS_CRED username)}" || { echo "[FAIL] SSOT [identity].username unresolved on the build host" >&2; exit 3; }; \
    [ -d .git ] || { echo "[FAIL] .git is not a directory (a linked git worktree?): the Containerfile copies .git into the build context, so build from a full clone" >&2; exit 3; }; \
    stage="${MIOS_IMAGE_STAGE:-full}"; \
    if [ "$stage" = core ]; then \
        if [ "${MIOS_BUILD_PORTAL:-required}" = skip ]; then mkdir .staged-portal || exit 3; else bash tools/stage-portal.sh || exit 3; fi; \
        trap 'rm -rf -- .staged-portal' EXIT; \
    elif [ "$stage" != full ] || [ "${MIOS_BUILD_RPM_SIGNING:-required}" = skip ]; then echo "[FAIL] Full requires RPM signing" >&2; exit 3; fi; \
    _gh_tok="${GITHUB_TOKEN:-${GH_TOKEN:-}}"; _gh_secret=""; \
    if [ -n "$_gh_tok" ]; then export GITHUB_TOKEN="$_gh_tok"; _gh_secret="--secret id=mios_github_token,env=GITHUB_TOKEN"; fi; unset _gh_tok; \
    MIOS_PEOPLE="$(python3 ./usr/lib/mios/mios_access.py image)"; export MIOS_PEOPLE; \
    [ -z "$MIOS_PEOPLE" ] || _gh_secret="$_gh_secret --secret id=mios_people,env=MIOS_PEOPLE"; \
    _rpm_secret=""; if [ "${MIOS_BUILD_RPM_SIGNING:-required}" != skip ] || [ -n "${MIOS_RPM_SIGNING_KEY_FILE:-}" ]; then \
        _rpm_secret="--secret $(bash -c {{quote(_rpm_signing_mount)}} mios-rpm-signing-mount {{quote(justfile_directory())}})" || exit 3; fi; \
    _mod_secret=""; if [ -n "${MIOS_MODULE_SIGNING_KEY_FILE:-}" ]; then _mod_secret="--secret $(bash -c {{quote(_module_signing_mount)}} mios-module-signing-mount {{quote(justfile_directory())}})" || exit 3; fi; \
    _splash_mode="${MIOS_SPLASH:-console}"; \
    case "$_splash_mode" in console|desktop) ;; *) echo "[FAIL] Expected MIOS_SPLASH=console or desktop" >&2; exit 3 ;; esac; \
    set --; if [ "$stage" = full ]; then set -- --build-arg "MIOS_SPLASH=$_splash_mode"; fi; \
    bash ./usr/libexec/mios/mios-build-driver --compose "$stage" podman "{{LOCAL}}" --retry 5 --retry-delay 3s --no-cache --network=host --build-arg SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-$(git log -1 --format=%ct)}" \
        --build-arg MIOS_VERSION="$(usr/libexec/mios/mios-toml-get meta mios_version)" --cap-add all --device /dev/fuse \
        $_gh_secret \
        $_rpm_secret $_mod_secret \
        "$@" \
        --build-arg MIOS_DESKTOP_FLATPAKS={{env_var_or_default("MIOS_DESKTOP_FLATPAKS", "")}} \
        --build-arg MIOS_IDENTITY_USERNAME="$MIOS_IDENTITY_USERNAME" \
        --build-arg MIOS_IDENTITY_HOSTNAME={{env_var_or_default("MIOS_IDENTITY_HOSTNAME", "")}} \
        --build-arg MIOS_BAKE_BOUND_IMAGES="${MIOS_BAKE_BOUND_IMAGES:-1}"
    @echo "[OK] Built: {{LOCAL}}"

# The core image (the [profiles] floor) of the same pipeline, without bound images, tagged
# [image].core_local_tag: what CI publishes as [image].core_ref, and the base the local
# devcontainer ([build.images.devcontainer]) and the IDE ([ide].base_local_key) build FROM.
# It is everything but the desktop, the apps and the users ([profiles.full.adds]). The floor bakes no
# signed RPM ([build.rpm_artifacts] are signed only by phase bake-hyprland, outside core; CI's
# core job passes no RPM key either), so the release key is used when given, not required.
# Nor does the floor run the Portal phase ([desktop.portal.gecko].phase_script), the only reader
# of .staged-portal: it then stages an empty one instead of building the browser.
build-core:
    _get() { MIOS_VENDOR_TOML="{{justfile_directory()}}/usr/share/mios/mios.toml" usr/libexec/mios/mios-toml-get "$@"; }; \
    _profile="$(python3 -c 'import sys, tomllib; p = tomllib.load(open(sys.argv[1], "rb"))["profiles"]; print(next(k for k, v in p.items() if isinstance(v, dict) and v.get("floor") is True))' "{{justfile_directory()}}/usr/share/mios/mios.toml")" \
        || { echo "[FAIL] SSOT [profiles] has no floor profile" >&2; exit 3; }; \
    _tag="$(_get image core_local_tag)" || { echo "[FAIL] SSOT [image].core_local_tag unresolved" >&2; exit 3; }; \
    _portal="$(python3 -c 'import sys, tomllib; d = tomllib.load(open(sys.argv[1], "rb")); script = d["desktop"]["portal"]["gecko"]["phase_script"]; names = {p["name"] for p in d["build"]["phases"]["list"] if p.get("script") == script}; prof = d["profiles"][sys.argv[2]]; print("required" if prof.get("all") or names & set(prof.get("phases", [])) else "skip")' "{{justfile_directory()}}/usr/share/mios/mios.toml" "$_profile")" \
        || { echo "[FAIL] SSOT Portal phase ([desktop.portal.gecko].phase_script) unresolved" >&2; exit 3; }; \
    MIOS_IMAGE_STAGE=core MIOS_LOCAL_TAG="$_tag" MIOS_PROFILES_DEFAULT="$_profile" MIOS_BAKE_BOUND_IMAGES=0 MIOS_BUILD_RPM_SIGNING=skip MIOS_BUILD_PORTAL="$_portal" just build

# MiOS-PS5 (usr/share/doc/mios/ps5.md): Containerfile.ps5 layered over the image `build`
# just made, so the core pipeline stays untouched. Every input comes from SSOT [ps5].
ps5: build
    _get() { MIOS_VENDOR_TOML="{{justfile_directory()}}/usr/share/mios/mios.toml" usr/libexec/mios/mios-toml-get ps5 "$1"; }; \
    podman build --retry 5 --retry-delay 3s --network=host \
        --label org.opencontainers.image.revision="$(git rev-parse HEAD)" \
        --build-arg BASE_IMAGE={{LOCAL}} \
        --build-arg KERNEL_IMAGE="$(_get kernel_image)" \
        --build-arg STAGE1_BUILDER="$(_get stage1_builder)" \
        --build-arg PS5_ROOT_LABEL="$(_get root_label)" \
        --build-arg PS5_RESCUE_LABEL="$(_get rescue_label)" \
        --build-arg PS5_STAGE1_WAIT="$(_get stage1_wait)" \
        -f Containerfile.ps5 -t "$(_get image)" .; _rc=$?; exit $_rc
    @echo "[OK] Built MiOS-PS5 over {{LOCAL}}"

build-logged: artifact
    #!/usr/bin/env bash
    mkdir -p logs
    LOG_FILE="logs/build-$(date -u +%Y%m%dT%H%M%SZ).log"
    echo "" | tee -a "${LOG_FILE}"
    echo "[START] CHECKPOINT: Starting 'MiOS' build" | tee -a "${LOG_FILE}"
    echo "Unified log will be available at: ${LOG_FILE}" | tee -a "${LOG_FILE}"
    echo "" | tee -a "${LOG_FILE}"
    set -o pipefail
    just build 2>&1 | tee -a "$LOG_FILE" || exit "$?"
    echo "[OK] Build complete: $LOG_FILE"

build-verbose: artifact
    @just build

embed-log:
    #!/usr/bin/env bash
    set -euo pipefail
    echo "[START] Finding most recent build log"
    LOG_FILE="$(ls -t logs/build-*.log 2>/dev/null | head -n 1 || true)"
    if [ -z "${LOG_FILE}" ]; then
        echo "[FAIL] No build logs found in logs/. Run 'just build-logged' first"
        exit 1
    fi
    echo "  Found: ${LOG_FILE}"
    echo "[START] Creating temporary Containerfile to embed log"
    cf="$(mktemp -t mios-embed-log-XXXXXX)"
    trap 'rm -f "$cf"' EXIT
    printf 'FROM %s\nCOPY %s /usr/share/mios/build-logs/latest-build.log\n' "{{LOCAL}}" "${LOG_FILE}" > "$cf"
    echo "[START] Building image with embedded log"
    podman build --no-cache -f "$cf" -t localhost/mios:latest-with-log .
    echo ""
    echo "[OK] Success! New image created: localhost/mios:latest-with-log"
    echo "   Embedded log is at: /usr/share/mios/build-logs/latest-build.log"
    echo ""

artifact:
    ./automation/ai-bootstrap.sh
    @echo "[OK] Artifacts, UKB, and Wiki refreshed"

# MiOS-Portal Gecko build, off-image (Law 12): heavy.lock + systemd-run scope (MemoryMax, no swap)
# + podman caps, all from [desktop.portal.builder]. Output: <artifact_root>/<ts>/ with the
# tarball, manifest.json (resolved Firefox/Surfer/revision/toolchain), metrics.json and logs.
# Pass extra flags through, e.g. `just portal-build --lane full` or `--no-smoke`.
portal-build *ARGS:
    ./usr/libexec/mios/mios-portal-build build {{ARGS}}

# Install a MiOS-Portal artifact on THIS host exactly as the image does: phase 67 proves the run's
# stage equals the current src/mios-portal (verify-stage), lays the tarball and the run's own
# install-overlay into [desktop.portal.gecko].install_dir root-owned, and proves the result equals
# the artifact (verify-install --root-owned). `just portal-install <artifact_root>/<ts>`; no argument
# = the newest run (which must still pass every check).
portal-install RUN="":
    sudo env {{ if RUN != "" { "MIOS_PORTAL_ARTIFACT_DIR=" + RUN } else { "" } }} bash ./automation/67-bake-portal.sh

# `manual` is gone on purpose: tools/generate-manual.py OWNED the whole file, so
# running it dropped manual.md's H1, its table of contents and now the MIOS-GEN
# markers too. The manual is authored prose plus derived marker interiors --
# `mios-manual render` (below, and in drift-gate) is the only writer.
manual:
    @echo "[manual] retired -- run: python3 ./usr/libexec/mios/mios-manual render"
    @exit 1


cloud-build:
    @echo "Configure cloud-build with your cloud provider CLI"
    @echo "Example: podman build"
    @echo "[OK] Cloud Build target"

# Preserve the verified Core prefix. Retagging does not rewrite any diff ID.
rechunk: build
    podman tag {{LOCAL}} {{IMAGE_NAME}}:{{VERSION}}
    podman tag {{LOCAL}} {{IMAGE_NAME}}:latest

raw: build
    sudo -E {{MIOSD}} artifact-build raw --root . --image {{LOCAL}}
    @echo "[OK] RAW image in build/raw"

# iso, qcow2, vhdx: `miosd artifact-build <format>` renders the builder config
# from the SSOT and the credential [deploy.identity] names, and refuses without
# one. `sudo -E` keeps those variables for rootful podman.
iso: build
    sudo -E {{MIOSD}} artifact-build iso --root . --image {{LOCAL}}

qcow2: build
    sudo -E {{MIOSD}} artifact-build qcow2 --root . --image {{LOCAL}}

# Hyper-V: the builder's VHD converted to a dynamic VHDX, for the VM
# [deploy.formats.vhdx.vm] declares. Boot-test it with
# `miosd artifact-boot-test vhdx --disk build/vhdx/disk.vhdx --identity <key>`.
vhdx: build
    sudo -E {{MIOSD}} artifact-build vhdx --root . --image {{LOCAL}}

# Copy the completed Gen 2 disk to the mounted M: volume for Hyper-V deployment.
vhdx-m: vhdx
    @set -eu; mount="${MIOS_VHDX_MOUNT:-/mnt/m}"; \
    mountpoint -q "$mount" || { echo "[FAIL] M: must be mounted at $mount" >&2; exit 1; }; \
    dest="$mount/MiOS-images/mios-{{VERSION}}.vhdx"; mkdir -p "$mount/MiOS-images"; \
    cp --reflink=auto build/vhdx/disk.vhdx "${dest}.tmp"; mv -f "${dest}.tmp" "$dest"; \
    echo "[OK] $dest"; \
    echo "[NEXT] New-VM -Name MiOS -Generation 2 -VHDPath 'M:\MiOS-images\mios-{{VERSION}}.vhdx'"

wsl2: build
    @mkdir -p build/wsl2
    @echo "[wsl2] BIB has no"
    -sudo podman rm -f mios-wsl2-export 2>/dev/null
    sudo podman create --name mios-wsl2-export {{LOCAL}}
    sudo podman export mios-wsl2-export | gzip -c > build/wsl2/mios-rootfs.tar.gz
    sudo podman rm -f mios-wsl2-export
    @echo "[OK] WSL2 rootfs -> build/wsl2/mios-rootfs.tar.gz"
    @echo "     import: wsl"

oci-archive: build
    @mkdir -p build/oci-archive
    podman save --format oci-archive -o build/oci-archive/mios-{{VERSION}}.tar {{LOCAL}}
    @echo "[OK] OCI archive: build/oci-archive/mios-{{VERSION}}.tar"

all: build oci-archive raw iso usb-installer qcow2 vhdx wsl2
    @echo ""
    @echo "[OK] All MiOS deployable artifacts built. Output:"
    @ls -lah build/ 2>/dev/null || true
    @echo ""
    @echo "[NEXT] Run 'just verify-images' to confirm artifact integrity"

usb-installer: iso
    @mkdir -p build/usb-installer
    @isos=$(ls build/iso/*.iso build/iso/bootiso/*.iso build/*.iso build/bootiso/*.iso 2>/dev/null); \
    if [ -n "$isos" ]; then \
        for src in $isos; do \
            [ -f "$src" ] || continue; \
            base=$(basename "$src" .iso); \
            dst="build/usb-installer/${base}-usb.iso"; \
            [ -f "$dst" ] || cp -p "$src" "$dst"; \
            sz=$(stat -c%s "$dst" 2>/dev/null || stat -f%z "$dst"); \
            echo "[OK] USB installer: $dst"; \
        done; \
    else \
        echo "[FAIL] no .iso in build/ or build/bootiso/ — run 'just iso' first"; exit 1; \
    fi
    @echo ""
    @echo "Flash to USB:"
    @echo "  Linux:    sudo dd if=build/usb-installer/*.iso of=/dev/sdX bs=4M status=progress conv=fdatasync"
    @echo "  macOS:    sudo dd if=build/usb-installer/*.iso of=/dev/rdiskN bs=4m"
    @echo "  Windows:  use Rufus or balenaEtcher"
    @echo ""
    @echo "WARNING: dd will destroy ALL data on the target device — verify the device first"

verify-images:
    @python3 ./tools/verify-images.py

publish: all verify-images
    @echo "[publish] Pushing OCI image"
    podman push {{LOCAL}} {{IMAGE_NAME}}:{{VERSION}}
    podman push {{LOCAL}} {{IMAGE_NAME}}:latest
    @echo "[publish] OCI image pushed: {{IMAGE_NAME}}:{{VERSION}}"
    @echo ""
    @echo "[publish] Disk images stay in build/"
    @echo "[publish] upload is operator-driven via 'gh release create' or the"
    @echo "[publish] Forgejo web UI"
    @ls -1 build/ 2>/dev/null


log-bootstrap:
    @echo "[START] Logging artifacts to MiOS-bootstrap repository"
    ./tools/log-to-bootstrap.sh
    @echo "[OK] Artifacts logged to bootstrap repository"

build-and-log: build-logged
    @echo "[START] Running bootstrap artifact logging"
    ./tools/log-to-bootstrap.sh
    @echo "[OK] Build complete with artifacts logged to bootstrap"

all-bootstrap: build rechunk log-bootstrap
    @echo "[OK] Full pipeline complete"

sbom:
    @echo "[START] Generating SBOM for {{LOCAL}}"
    @mkdir -p artifacts/sbom
    @if [ "${MIOS_BAKE_REGISTRY_PROOF:-0}" = 1 ]; then MIOS_DRIFT_REQUIRE_TOOLS=1 python3 ./tools/check-bake-registry.py --root "{{justfile_directory()}}" --sbom artifacts/sbom/bake-registry-digests.tsv; fi
    podman run --rm \
        -v ./artifacts/sbom:/out \
        -v /var/lib/containers/storage:/var/lib/containers/storage \
        anchore/syft:latest scan {{LOCAL}} -o cyclonedx-json > artifacts/sbom/mios-sbom.json
    @echo "[OK] SBOM generated: artifacts/sbom/mios-sbom.json"


init-user-space:
    @./usr/libexec/mios/user-setup.sh

reinit-user-space:
    @./usr/libexec/mios/user-setup.sh --force

show-user-space:
    @echo "'MiOS' User-Space Directories:"
    @echo "  Config:  ${XDG_CONFIG_HOME:-$HOME/.config}/mios/"
    @echo "  Data:    ${XDG_DATA_HOME:-$HOME/.local/share}/mios/"
    @echo "  Cache:   ${XDG_CACHE_HOME:-$HOME/.cache}/mios/"
    @echo "  State:   ${XDG_STATE_HOME:-$HOME/.local/state}/mios/"
    @echo "  Runtime: ${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/mios/"
    @echo ""
    @echo "Configuration:"
    @if [ -f "${XDG_CONFIG_HOME:-$HOME/.config}/mios/mios.toml" ]; then \
        echo "  [OK] mios.toml"; \
    else \
        echo "  [FAIL] mios.toml"; \
    fi
    @for f in env.toml images.toml build.toml flatpaks.list; do \
        if [ -f "${XDG_CONFIG_HOME:-$HOME/.config}/mios/$f" ]; then \
            echo "  [legacy] $f"; \
        fi; \
    done

show-env:
    @echo "'MiOS' Environment Variables:"
    @source ./tools/lib/userenv.sh && env | grep '^MIOS_' | sort | sed 's/^/  /'

edit:
    @CFG="${XDG_CONFIG_HOME:-$HOME/.config}/mios/mios.toml"; \
        if [ ! -f "$CFG" ]; then \
            echo "[FAIL] $CFG not found. Run: just init"; exit 1; \
        fi; \
        ${EDITOR:-vim} "$CFG"

forge:
    @echo "'MiOS' Forge"
    @if systemctl is-active --quiet mios-forge.service 2>/dev/null; then \
        echo "  Service:        active"; \
    else \
        echo "  Service:        inactive"; \
    fi
    @if systemctl is-active --quiet mios-forge-firstboot.service 2>/dev/null \
        || [ -f /var/lib/mios/forge/.firstboot-done ]; then \
        echo "  First-boot:     [ok] admin user created"; \
    else \
        echo "  First-boot:     pending"; \
    fi
    @echo "  Web UI:         http://localhost:${MIOS_PORTS_FORGE_HTTP:-3000}/"
    @echo "  git+ssh:        ssh://git@localhost:${MIOS_PORTS_FORGE_SSH:-2222}/<user>/<repo>.git"
    @echo "  Admin user:     $(/usr/libexec/mios/mios-credential identity username 2>/dev/null || echo '([identity].username in mios.toml)')"
    @echo "  Admin email:    $(/usr/libexec/mios/mios-credential identity email 2>/dev/null || echo '([identity].email in mios.toml)')"
    @echo "  Password:       the operator credential saved in mios.html (sudo mios-credential apply --check forge)"
    @echo "  Local push:     git remote add origin http://localhost:${MIOS_PORTS_FORGE_HTTP:-3000}/<user>/<repo>.git && git push origin main"

rechunk-conv: rechunk


new type name:
    python3 usr/libexec/mios/mios-new {{type}} {{name}}

vendored-size:
    @echo "[vendored-size] Reporting total size of usr/share/mios/vendored/"
    @du -sh usr/share/mios/vendored/* 2>/dev/null || du -sh usr/share/mios/vendored 2>/dev/null || echo "Vendored dir clean"

clean:
    rm -rf .staged-portal


# Build and verify both Rust workspaces without changing their lockfiles.
native-build:
    cargo build --manifest-path tools/native/Cargo.toml --workspace --locked
    cargo build --manifest-path src/mios-rs/Cargo.toml --workspace --locked

native-test:
    cargo test --manifest-path tools/native/Cargo.toml --workspace --locked
    cargo test --manifest-path src/mios-rs/Cargo.toml --workspace --locked

native-fmt:
    cargo fmt --manifest-path tools/native/Cargo.toml --all -- --check
    cargo fmt --manifest-path src/mios-rs/Cargo.toml --all -- --check

native-clippy:
    cargo clippy --manifest-path tools/native/Cargo.toml --workspace --all-targets --locked -- -D warnings
    cargo clippy --manifest-path src/mios-rs/Cargo.toml --workspace --all-targets --locked -- -D warnings

native-lint: native-fmt native-clippy

# Line-coverage ratchet for miosd + mios-resolver (task_2198). Floors live in
# usr/share/mios/mios.toml [testing.rust_coverage]; `just gate-rust-coverage ratchet`
# raises them, never lowers. Needs cargo-llvm-cov (rustup llvm-tools-preview).
gate-rust-coverage mode="check":
    #!/usr/bin/env python3
    import json, re, subprocess, sys, tomllib
    mode = "{{mode}}"
    path = "usr/share/mios/mios.toml"
    text = open(path).read()
    crates = tomllib.loads(text)["testing"]["rust_coverage"]["crates"]
    bad = 0
    for name, c in crates.items():
        r = subprocess.run(["cargo", "llvm-cov", "--summary-only", "--json", "-p", c["package"]],
                           cwd=c["workspace"], capture_output=True, text=True)
        if r.returncode:
            sys.exit(f"gate-rust: cargo llvm-cov failed for {name}:\n{r.stderr[-800:]}")
        got = json.loads(r.stdout)["data"][0]["totals"]["lines"]["percent"]
        floor = float(c["floor"])
        print(f"gate-rust: {name} lines {got:.1f}% (floor {floor:.1f}%)")
        if got + 1e-9 < floor:
            print(f"gate-rust: FAIL {name} fell below its floor"); bad = 1
        elif mode == "ratchet" and int(got * 10) / 10 > floor:
            new = int(got * 10) / 10
            text = re.sub(r'(\[testing\.rust_coverage\.crates\.%s\][^\[]*?floor\s*=\s*)[0-9.]+' % re.escape(name),
                          lambda m: f"{m.group(1)}{new:.1f}", text, count=1)
    if mode == "ratchet" and not bad:
        open(path, "w").write(text)
    sys.exit(bad)

# Optional native agent apps sidecar. No ordinary build depends on this recipe.
# Default explicitly selects all native applications and fails closed until all
# chosen payloads and the immutable Debian base have passed admission.
agent-apps-plan selection="all":
    python3 tools/mios-agent-apps-plan.py --config usr/share/mios/mios.toml --select {{quote(selection)}}

build-agent-apps selection="all" artifacts=".":
    python3 tools/mios-agent-apps-build.py --config usr/share/mios/mios.toml --select {{quote(selection)}} --artifacts {{quote(artifacts)}} --apply

# Compile the SVG scanline and phosphor repeat tiles to an analytic area filter.
# No XML parser, raster texture, or extra compositor pass at runtime.
shaderglass-scanlines $mode="check":
    #!/usr/bin/env python3
    import os, pathlib, sys, xml.etree.ElementTree as ET
    mode = os.environ["mode"]
    path = pathlib.Path("usr/share/mios/shaderglass/crt/crt-geom.frag")
    shader = path.read_text()
    xml = shader.split("/* MIOS_SCANLINE_SVG\n",1)[1].split("\n*/",1)[0]
    svg = ET.fromstring(xml)
    ns = "{http://www.w3.org/2000/svg}"
    rect, = svg
    period = int(svg.attrib["height"])
    stripe = int(rect.attrib["height"])
    if (svg.tag != ns+"svg" or rect.tag != ns+"rect" or len(rect) or
        svg.attrib != dict(width="1",height=str(period),viewBox=f"0 0 1 {period}") or
        rect.attrib != dict(width="1",height=str(stripe),fill="black") or
        not 1 <= stripe < period <= 64):
        sys.exit("Expected one black full-width stripe in a transparent 1px-wide SVG tile")
    prefix, tail = shader.split("// MIOS_SCANLINE_CONSTANTS\n")
    _, suffix = tail.split("\n",1)
    code = f"const float miosPeriod = {period}.0, miosStripe = {stripe}.0;"
    result = prefix+"// MIOS_SCANLINE_CONSTANTS\n"+code+"\n"+suffix
    # Compile axis-aligned SVG tiles into exact projected pixel coverage.
    atlas = shader.split("/* MIOS_MASK_SVG\n",1)[1].split("\n*/",1)[0]
    root = ET.fromstring(atlas)
    output = []
    if root.tag != ns+"svg" or len(root)!=26:
        sys.exit("Incomplete CRT mask atlas")
    for idx,tile in enumerate(root):
        w,h = int(tile.attrib["width"]),int(tile.attrib["height"])
        if tile.tag!=ns+"svg" or tile.attrib!={"id":f"mask-{idx}","width":str(w),"height":str(h),"y":str(6*idx)} or not (1<=w<=16 and 1<=h<=6):
            sys.exit("Invalid SVG mask geometry")
        cells = {}
        total = 0
        for r in tile:
            x,y = int(r.attrib["x"]),int(r.attrib["y"])
            color = r.attrib["fill"]
            if (r.tag!=ns+"rect" or len(r) or not (0<=x<w and 0<=y<h) or (x,y) in cells or
                r.attrib!=dict(x=str(x),y=str(y),width="1",height="1",fill=color) or
                len(color)!=4 or color[0]!="#" or set(color[1:])-set("0f")):
                sys.exit("Mask requires opaque unit RGB cells")
            cells[x,y] = color
            total += color.count("f")
        if len(cells)!=w*h or not total: sys.exit("Incomplete or black tile")
        output.append(f"    if (layoutId == {idx}) "+chr(123))
        output.append(f"        bright = {total}.0 / {3*w*h}.0;")
        for axis,count in (("x",w),("y",h)):
            for i in range(count):
                value="1.0" if count==1 else f"miosSVGArea(cell.{axis}, footprint.{axis}, {count}.0, {i}.0)"
                output.append(f"        float {axis}{i} = {value};")
        output.append("        vec3 mask = vec3(0.0);")
        for color in sorted(set(cells.values())-{"#000"}):
            rgb = ", ".join("1.0" if v=="f" else "0.0" for v in color[1:])
            terms = " + ".join(f"x{x}*y{y}" for (x,y),v in sorted(cells.items()) if v==color)
            output.append(f"        mask += vec3({rgb}) * ({terms});")
        output.extend(["        return clamp(mask, 0.0, 1.0);","    }"])
    left, right = result.split("// MIOS_MASK_BEGIN\n")
    result = left+"// MIOS_MASK_BEGIN\n"+"\n".join(output)+"\n    // MIOS_MASK_END"+right.split("// MIOS_MASK_END",1)[1]
    if mode == "masks": print(atlas)
    elif mode == "svg": print(xml)
    elif mode == "write": path.write_text(result)
    elif mode != "check" or result != shader: sys.exit("Run just shaderglass-scanlines write")

# Build the container from the pinned vendor files (downloaded when missing) and put it in the system's image store,
# where mios-agent-apps.service opens it to every account. Run it as the operator; sudo asks once.
install-agent-apps selection="admitted" artifacts=(home_directory() / ".cache/mios/agent-apps/files"):
    #!/usr/bin/env bash
    set -euo pipefail
    image=$(python3 tools/mios-agent-apps-build.py --config usr/share/mios/mios.toml --select {{quote(selection)}} \
        --artifacts {{quote(artifacts)}} --fetch --apply | tee /dev/stderr | sed -n 's/^  "candidate": "\(.*\)",\?$/\1/p' | tail -1)
    [[ -n "$image" ]]
    podman save "$image" | sudo podman load
    sudo podman tag "$image" "${image%%:*}:installed"
    sudo systemctl enable mios-agent-apps.service
    sudo systemctl restart mios-agent-apps.service
