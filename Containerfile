# AI-hint: Defines the multi-stage Docker build process for the MiOS image, incorporating system configurations, automation scripts, and AI model bake parameters into the final bootable container.
# AI-related: /tmp/build/automation/lib/packages.sh, automation/45-coderun-sandbox-build.sh, /usr/share/mios/mios.toml, /usr/share/mios/flatpak-list, /usr/libexec/mios/copy-build-log.sh, mios-bootstrap, mios-dev, mios-sysext-pack, mios-coderun-sandbox, mios-additionalimagestores-perms
# [image].base, resolved from the SSOT by every caller (Justfile, CI, build-mios);
# no literal default, so a caller that forgets it fails at FROM instead of
# silently building a base the SSOT does not name.
ARG BASE_IMAGE
# The Full stage accepts only a locally pinned, verified Core image ID.
ARG CORE_IMAGE=scratch
# Builder base from the SSOT ([image].rust_builder); the default only covers callers that pass no build-arg.
ARG RUST_BUILDER_IMAGE=docker.io/library/rust:slim

FROM scratch AS ctx
COPY automation/           /ctx/automation/
COPY usr/                  /ctx/usr/
COPY etc/                  /ctx/etc/
COPY VERSION               /ctx/VERSION
COPY config/artifacts/     /ctx/config/artifacts/
COPY tools/                /ctx/tools/
# Strict plugin postcondition runs immediately after phase 65 builds the image artifact.
COPY tests/test-hypr3d-crt.py /ctx/tests/test-hypr3d-crt.py
COPY src/                  /ctx/src/
COPY MiOS.md               /ctx/MiOS.md
COPY AGENTS.md             /ctx/AGENTS.md
COPY CLAUDE.md             /ctx/CLAUDE.md
COPY GEMINI.md             /ctx/GEMINI.md

COPY .dotfiles/             /ctx/.dotfiles/
COPY .git                  /ctx/.git/
COPY Justfile              /ctx/Justfile
COPY Containerfile         /ctx/Containerfile
# The real file: COPY follows the .dockerignore symlink, and source-stage refuses the regular file it leaves.
COPY .containerignore      /ctx/.containerignore

FROM ctx AS core-context
# Produced by mios-portal-tree stage-run after the off-image builder succeeds.
# Required by universal phase 67; never copy the whole /artifacts symlink store.
COPY .staged-portal/       /ctx/artifacts/portal/

FROM ${RUST_BUILDER_IMAGE} AS rust-builder
WORKDIR /build
# mios-node's wasmtime sandbox compiles a C helper for the musl target; cc finds
# musl-gcc on PATH, and the slim Rust image carries only the glibc compiler.
RUN command -v musl-gcc >/dev/null || { \
        apt-get update -q && \
        DEBIAN_FRONTEND=noninteractive apt-get install -y -q --no-install-recommends musl-tools && \
        rm -rf /var/lib/apt/lists/*; }
ENV CARGO_TARGET_DIR=/build/tools/native/target
COPY src/mios-rs /build/src/mios-rs
COPY tools/native /build/tools/native
COPY usr/share/mios/mios.toml /build/usr/share/mios/mios.toml
COPY usr/share/mios/templates/k3s-manifest /build/usr/share/mios/templates/k3s-manifest
COPY usr/share/mios/pki/mios-local-fleet-rpm.asc /build/usr/share/mios/pki/mios-local-fleet-rpm.asc
# mios-ssot-walk embeds the legacy alias table at compile time.
COPY usr/share/mios/reference/alias-derivation.tsv /build/usr/share/mios/reference/alias-derivation.tsv
COPY automation/55-native-build.sh /build/automation/55-native-build.sh
# Phase 55 runs its bootstrap miosd here. Use the builder compiler's native
# architecture for both locked musl graphs, even when the builder is emulated.
# The installed catalog is resolved separately from [build.native.linux].
# This stage has no .git, so the native build takes its commit time from the build.
ARG SOURCE_DATE_EPOCH
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,id=mios-rustup-downloads,target=/usr/local/rustup/downloads \
    --mount=type=cache,id=mios-native-target-03827297436c-isolated-v1,target=/build/tools/native/target,sharing=locked \
    rustc_info="$(rustc -vV)" && \
    host="$(printf '%s\n' "$rustc_info" | sed -n 's/^host: //p')" && \
    case "$host" in \
        x86_64-unknown-linux-gnu|aarch64-unknown-linux-gnu) target="${host%-gnu}-musl" ;; \
        x86_64-unknown-linux-musl|aarch64-unknown-linux-musl) target="$host" ;; \
        *) echo "Unsupported Rust builder host: $host" >&2; exit 1 ;; \
    esac && \
    rustup target add "$target" && \
    cargo fetch --locked --target host-tuple --manifest-path /build/src/mios-rs/Cargo.toml && \
    cargo fetch --locked --target "$target" --manifest-path /build/src/mios-rs/Cargo.toml && \
    cargo fetch --locked --target host-tuple --manifest-path /build/tools/native/Cargo.toml && \
    cargo fetch --locked --target "$target" --manifest-path /build/tools/native/Cargo.toml && \
    cargo install --locked cargo-auditable && \
    MIOS_NATIVE_BOOTSTRAP_TARGET="$target" MIOS_NATIVE_INSTALL_ROOT=/out bash /build/automation/55-native-build.sh && \
    test -x /out/usr/bin/mios-ssot-lint && test -L /out/usr/libexec/mios/mios-ssot-lint && \
    test "$(readlink /out/usr/libexec/mios/mios-ssot-lint)" = /usr/bin/mios-ssot-lint && \
    install -d /out/usr/share/mios/artifacts/sbom && \
    printf '%s\t%s\t%s\n' "native-binaries" "cargo-auditable" "$(sha256sum /build/src/mios-rs/Cargo.lock | cut -d' ' -f1)" >> /out/usr/share/mios/artifacts/sbom/binaries.tsv

FROM ${BASE_IMAGE} AS core
ARG BASE_IMAGE

# MIOS_VERSION: parameterized from the canonical repo-root VERSION file
ARG MIOS_VERSION=0.3.0
# ARG only: RUN steps see it when the build passes it and see it unset when not.
# An ENV would bake an empty value into the image, and troff refuses one (man fails).
ARG SOURCE_DATE_EPOCH

LABEL org.opencontainers.image.title="MiOS"
LABEL org.opencontainers.image.description="MiOS is a user defined, customisable Linux distro based on Fedora/uBlue/uCore"
LABEL org.opencontainers.image.licenses="Apache-2.0"
LABEL org.opencontainers.image.source="https://github.com/mios-dev/MiOS"
LABEL org.opencontainers.image.version="v${MIOS_VERSION}"
# The MiOS source commit (Justfile: git rev-parse HEAD). Unset, the label is empty rather than the
# base image's own revision, which would otherwise be inherited and misread as MiOS's.
ARG MIOS_SOURCE_REVISION=
LABEL org.opencontainers.image.revision="${MIOS_SOURCE_REVISION}"
LABEL containers.bootc="1"
LABEL ostree.bootable="1"

COPY --from=rust-builder /out/usr/ /usr/

# Explicit overrides only. Unset or empty, each resolves from the six-tier
# SSOT inside the build ([identity].username/hostname, [ai].model/embed_model).
ARG MIOS_IDENTITY_USERNAME
ARG MIOS_IDENTITY_HOSTNAME
# No password is baked: the owner account is locked in the image and takes its password from the
# shared login database on the first join (mios-owner-password), never from a secret or an ARG.
# GitHub API token for the bake (optional): --secret id=mios_github_token; scurl
# reads /run/secrets/mios_github_token. Absent, API calls run unauthenticated.
ARG MIOS_DESKTOP_FLATPAKS=
ARG MIOS_AI_MODEL
ARG MIOS_AI_EMBED_MODEL
# Core is the only stage allowed to bootstrap from the upstream base.
ARG MIOS_PROFILES_DEFAULT=core
LABEL io.mios.profile="${MIOS_PROFILES_DEFAULT}"
# MIOS_BAKE_BOUND_IMAGES=0 skips every bound-image bake (PR / CI-validation
# builds; sidecars resolve at bootc deploy time instead of being pre-baked).
# Ruling Q1: only the full image bakes them. Declared before the main RUN so
# build.sh and its phases see it too: declared after it, 54's nested
# localhost/mios-base build never saw the 0 and baked anyway.
ARG MIOS_BAKE_BOUND_IMAGES=0

# Every SSOT projection the image ships is rendered inside this RUN from the
# build's own mios.toml by tools/sync-generated.sh, the entry point CI's
# generated-artifacts step runs. A derived surface edited by hand fails that CI
# gate (Law 8); ruling Q8 keeps source-tree gates out of the bake, so no drift
# check runs here. The renderers read tracked inputs this copy omits (tests, CI):
# restore omitted index entries after provisioning; retain copied edits and exclude caches.
# [packages.self-build] is installed first: every profile carries it, and
# 55-native-build.sh in toolchain mode builds with it.
# Full compares the vendor TOML byte for byte. Validate the copied index's
# size budget before sync can regenerate it, then check both the projection
# and the installed copy against the read-only context.
# source-stage restores every tracked file this build removed; bootc refuses any
# bound-images.d entry that is not a symlink, so its .gitkeep goes again.
# /.claude/commands is untracked; the devcontainer render (--render-shims) copies it from /.agents/workflows.
# The SSOT Rust toolchain (channel, components, musl target, rust-lld) follows it
# into [build.toolchain].rustup_home, so every image can rebuild its own catalog.
RUN --mount=type=bind,from=core-context,source=/ctx,target=/ctx,ro \
    --mount=type=cache,dst=/var/cache/libdnf5,sharing=locked \
    --mount=type=cache,dst=/var/cache/dnf5,sharing=locked \
    --mount=type=cache,dst=/var/cache/dnf,sharing=locked \
    --mount=type=cache,target=/var/tmp/mios-bakescratch \
    --mount=type=cache,target=/var/tmp/mios-bake-cache \
    --mount=type=secret,id=mios_github_token,required=false \
    --mount=type=secret,id=mios_people,required=false \
    --mount=type=secret,id=mios_rpm_signing_key,mode=0400,required=false \
    --mount=type=secret,id=mios_module_signing_key,mode=0400,required=false \
    set +x; set -e; \
    test "$MIOS_PROFILES_DEFAULT" = core && test "$MIOS_BAKE_BOUND_IMAGES" = 0 || exit 1; \
    unset MIOS_USER_PASSWORD_HASH MIOS_PASSWORD_HASH; \
    install -d -m 0755 /tmp/build; \
    cp -a /ctx/automation /ctx/usr /ctx/etc /ctx/VERSION /ctx/config /ctx/tests /ctx/tools /ctx/Justfile /ctx/.dotfiles /ctx/src /ctx/artifacts /tmp/build/; \
    if [ -d /ctx/.git ]; then \
        cp -a /ctx/.git /tmp/build/.git 2>/dev/null && echo "[ctx] .git -> /tmp/build" \
            || echo "[ctx] WARN: .git copy failed"; \
    else \
        echo "[ctx] WARN: /ctx/.git absent"; \
    fi; \
    cp -f /ctx/MiOS.md /ctx/AGENTS.md /ctx/CLAUDE.md /ctx/GEMINI.md /; \
    chmod 0644 /MiOS.md /AGENTS.md /CLAUDE.md /GEMINI.md; \
    find /tmp/build -type f \
        \( -name "*.sh" -o -name "*.toml" -o -name "*.conf" \
           -o -name "*.yaml" -o -name "*.yml" -o -name "*.json" \
           -o -name "*.md"  -o -name "*.service" -o -name "*.socket" \
           -o -name "*.timer" -o -name "*.target" -o -name "*.preset" \
           -o -name "*.container" -o -name "*.image" -o -name "*.kube" \
           -o -name "*.volume" -o -name "*.repo" -o -name "*.policy" \
           -o -name "*.rules" \) \
        -exec sed -i 's/\r$//' {} +; \
    export MIOS_TOML=/tmp/build/usr/share/mios/mios.toml; \
    export MIOS_VENDOR_TOML=/tmp/build/usr/share/mios/mios.toml; \
    bash /tmp/build/automation/lib/packages.sh >/dev/null 2>&1 || true; \
    source /tmp/build/automation/lib/packages.sh; \
    ${DNF_BIN:-dnf5} clean metadata 2>/dev/null || ${DNF_BIN:-dnf} clean metadata 2>/dev/null || true; \
    install_packages_strict base; \
    install_packages_strict self-build; \
    cmp /ctx/usr/share/mios/mios.toml /tmp/build/usr/share/mios/mios.toml; \
    mios-size-ceiling --root /tmp/build --check; \
    _portal_plan="$(mktemp)"; \
    if [ -n "${MIOS_PROFILES_DEFAULT:-}" ]; then \
        MIOS_ROOT=/ctx /usr/bin/miosd build --list --profile "$MIOS_PROFILES_DEFAULT" >"$_portal_plan"; \
    else \
        MIOS_ROOT=/ctx /usr/bin/miosd build --list >"$_portal_plan"; \
    fi; \
    MIOS_THEME_ROOT=/ctx MIOS_TOML_ROOT=/ctx MIOS_TOML=/ctx/usr/share/mios/mios.toml \
        MIOS_VENDOR_TOML=/ctx/usr/share/mios/mios.toml \
        MIOS_HOST_TOML=/nonexistent MIOS_USER_TOML=/nonexistent \
        python3 -I /ctx/usr/libexec/mios/mios-portal-tree verify-image-context \
            --phase-list "$_portal_plan" --run /ctx/artifacts/portal; \
    rm -f "$_portal_plan"; \
    bash /tmp/build/automation/55-native-build.sh --toolchain; \
    git -C /tmp/build ls-files --deleted -z | git -C /tmp/build checkout-index -z --stdin; \
    if [[ -n "${MIOS_DESKTOP_FLATPAKS}" ]]; then \
        echo "${MIOS_DESKTOP_FLATPAKS}" | tr "," "\n" > /tmp/build/usr/share/mios/flatpak-list; \
    fi; \
    _res="$(command -v mios-resolver || echo /usr/libexec/mios/mios-resolver)"; \
    eval "$("$_res" --root /tmp/build --emit=shell \
        | grep -E '^export MIOS_(IDENTITY_USERNAME|IDENTITY_HOSTNAME|AI_MODEL|AI_EMBED_MODEL)=' | sed 's/^export /_ssot_/')"; \
    for _v in MIOS_IDENTITY_USERNAME MIOS_IDENTITY_HOSTNAME MIOS_AI_MODEL MIOS_AI_EMBED_MODEL; do \
        _s="_ssot_${_v}"; \
        [ -n "${!_v:-}" ] || { [ -n "${!_s:-}" ] || { echo "[build] ERROR: ${_v} is not resolved by the SSOT" >&2; exit 1; }; printf -v "$_v" '%s' "${!_s}"; }; \
        echo "[build] ${_v}=${!_v}"; \
    done; \
    export MIOS_IDENTITY_USERNAME MIOS_IDENTITY_HOSTNAME MIOS_AI_MODEL MIOS_AI_EMBED_MODEL MIOS_PROFILES_DEFAULT MIOS_BAKE_BOUND_IMAGES; \
    echo "[build] MIOS_BAKE_BOUND_IMAGES=${MIOS_BAKE_BOUND_IMAGES}"; \
    mios-gen sync --root /tmp/build; \
    cmp /ctx/usr/share/mios/mios.toml /tmp/build/usr/share/mios/mios.toml; \
    CTX=/tmp/build bash /tmp/build/automation/01-system-files-overlay.sh; \
    install_packages_strict mcp; \
    python3.13 /tmp/build/usr/libexec/mios/mios-mcp-server --install-native --source-root /tmp/build; \
    chmod +x /tmp/build/automation/build.sh /tmp/build/automation/*.sh 2>/dev/null || true; \
    chmod +x /usr/libexec/mios/copy-build-log.sh 2>/dev/null || true; \
    CTX=/tmp/build MIOS_QUADLET_DEPLOY_ROOT=/ /tmp/build/automation/build.sh; \
    /usr/bin/mios-gen source-stage --source /ctx --root / --projection /tmp/build; \
    cmp /usr/share/mios/mios.toml /ctx/usr/share/mios/mios.toml; \
    /usr/bin/miosd workspace --root /tmp/build code-workspace; \
    rm -f /usr/lib/bootc/bound-images.d/.gitkeep; \
    bash /.devcontainer/setup-devcontainer.sh --render-shims; \
    /usr/bin/miosd harden --refresh-trust; \
    git -c safe.directory=/ctx -C /ctx rev-parse --verify 'HEAD^{commit}' > /usr/share/mios/source-revision; \
    if git -c safe.directory=/ctx -C /ctx diff --quiet --no-ext-diff HEAD -- \
        automation/ usr/ etc/ config/artifacts/ tools/ tests/test-hypr3d-crt.py src/ VERSION .dotfiles/ \
        Justfile Containerfile .containerignore MiOS.md AGENTS.md CLAUDE.md GEMINI.md; then \
        printf '%s\n' clean > /usr/share/mios/source-state; \
    else \
        _source_status=$?; [ "$_source_status" -eq 1 ] || exit "$_source_status"; \
        printf '%s\n' dirty > /usr/share/mios/source-state; \
    fi; \
    chmod 0644 /usr/share/mios/source-revision /usr/share/mios/source-state; \
    dnf clean all; \
    rm -rf /tmp/build; \
    find /tmp -mindepth 1 -maxdepth 1 -exec rm -rf {} +; \
    find /var -mindepth 1 -maxdepth 1 ! -name tmp ! -name cache -exec rm -rf {} +; \
    find /run -mindepth 1 -maxdepth 1 ! -name "secrets" -exec rm -rf {} + 2>/dev/null || true

RUN bootc completion bash > /etc/bash_completion.d/bootc
CMD ["/sbin/init"]
RUN set -eu; \
    skips="$(python3 -c 'import tomllib;t=tomllib.load(open("/usr/share/mios/mios.toml","rb"));print(" ".join("--skip "+n for n in t.get("build",{}).get("lint",{}).get("skip",[])))')"; \
    bootc container lint --fatal-warnings ${skips}

# CORE-01: no bootstrap COPY, overlay, compiler install or inherited phase replay.
# The driver passes the inspected local ID with pulls disabled. The rootfs
# records must independently bind that parent to this exact clean source.
FROM ${CORE_IMAGE} AS full
ARG CORE_IMAGE
ARG CORE_MANIFEST_DIGEST
ARG MIOS_SOURCE_REVISION
ARG SOURCE_DATE_EPOCH
ARG MIOS_PROFILES_DEFAULT=full
ARG MIOS_BAKE_BOUND_IMAGES=1
ARG MIOS_DESKTOP_FLATPAKS=
ARG MIOS_SPLASH=console
ARG MIOS_COMPLIANCE_OFFLINE=1
LABEL io.mios.profile="${MIOS_PROFILES_DEFAULT}" io.mios.core.id="sha256:${CORE_IMAGE}" io.mios.core.manifest="${CORE_MANIFEST_DIGEST}"
RUN --mount=type=bind,from=ctx,source=/ctx,target=/ctx,ro \
    --mount=type=cache,dst=/var/cache/libdnf5,sharing=locked \
    --mount=type=cache,dst=/var/cache/dnf5,sharing=locked \
    --mount=type=cache,dst=/var/cache/dnf,sharing=locked \
    --mount=type=cache,target=/var/tmp/mios-bakescratch \
    --mount=type=cache,target=/var/tmp/mios-bake-cache \
    --mount=type=secret,id=mios_github_token,required=false \
    --mount=type=secret,id=mios_people,required=false \
    --mount=type=secret,id=mios_rpm_signing_key,mode=0400,required=false \
    --mount=type=secret,id=mios_module_signing_key,mode=0400,required=false \
    set +x; set -e; \
    test -n "$MIOS_SOURCE_REVISION"; \
    test "$MIOS_PROFILES_DEFAULT" = full; \
    test "${#CORE_IMAGE}" -eq 64; \
    test "$(cat /usr/share/mios/source-state)" = clean; \
    test "$(cat /usr/share/mios/source-revision)" = "$MIOS_SOURCE_REVISION"; \
    test "$(git -c safe.directory=/ctx -C /ctx rev-parse HEAD)" = "$MIOS_SOURCE_REVISION"; \
    git -c safe.directory=/ctx -C /ctx diff --quiet --no-ext-diff HEAD -- automation/ usr/ etc/ src/ tools/ Containerfile Justfile; \
    grep -Fxq MIOS_PROFILES_DEFAULT=core /usr/lib/mios/version; \
    grep -Fxq MIOS_PROFILES_DEFAULT=core /usr/lib/os-release; \
    cmp /usr/share/mios/mios.toml /ctx/usr/share/mios/mios.toml; \
    install -d -m 0755 /tmp/build; \
    cp -a /ctx/. /tmp/build/; \
    export MIOS_TOML=/tmp/build/usr/share/mios/mios.toml MIOS_VENDOR_TOML=/tmp/build/usr/share/mios/mios.toml; \
    if [ -n "$MIOS_DESKTOP_FLATPAKS" ]; then \
        printf '%s\n' "$MIOS_DESKTOP_FLATPAKS" | tr ',' '\n' > /tmp/build/usr/share/mios/flatpak-list; \
    fi; \
    export MIOS_PROFILES_DEFAULT MIOS_BAKE_BOUND_IMAGES; \
    CTX=/tmp/build MIOS_QUADLET_DEPLOY_ROOT=/ MIOS_DELTA_FROM=core BASE_IMAGE="$CORE_IMAGE" \
        bash /tmp/build/automation/build.sh; \
    bash /tmp/build/automation/lib/plymouth-image.sh "$MIOS_SPLASH"; \
    /usr/bin/miosd harden --refresh-trust; \
    dnf clean all; \
    rm -rf /tmp/build; \
    find /tmp -mindepth 1 -maxdepth 1 -exec rm -rf {} +; \
    find /var -mindepth 1 -maxdepth 1 ! -name tmp ! -name cache -exec rm -rf {} +; \
    find /run -mindepth 1 -maxdepth 1 ! -name secrets -exec rm -rf {} + 2>/dev/null || true

# Only Full carries the bound sidecars. These layers never replace Core layers.
RUN --network=host --mount=type=cache,target=/var/tmp/mios-bakescratch \
    MIOS_BAKE_BOUND_IMAGES="${MIOS_BAKE_BOUND_IMAGES}" bash /usr/libexec/mios/57-mios-sys-build.sh
RUN --network=host --mount=type=cache,target=/var/tmp/mios-bakescratch \
    MIOS_BAKE_BOUND_IMAGES="${MIOS_BAKE_BOUND_IMAGES}" bash /usr/libexec/mios/mios-bake-group heavy
RUN --network=host --mount=type=cache,target=/var/tmp/mios-bakescratch \
    MIOS_BAKE_BOUND_IMAGES="${MIOS_BAKE_BOUND_IMAGES}" bash /usr/libexec/mios/mios-bake-group extra
# Rootless units read this store. Touch only what is closed to them: a chmod, even to the same
# mode, copies the file into this layer, so -R would store every baked image a second time.
RUN find /usr/lib/containers/storage \( -type d ! -perm -055 -o -type f ! -perm -044 \) -exec chmod a+rX {} +

CMD ["/sbin/init"]

# No `ostree container commit`: the base is now rechunked (chunkah) without /sysroot/ostree/repo,
# so that deprecated command fails ("Not in an ostree-based container environment"). Its own
# notice names its replacement, the lint below.
# Fatal on warnings; lint names to skip come from [build.lint].skip in the image's own SSOT.
RUN set -eu; \
    skips="$(python3 -c 'import tomllib;t=tomllib.load(open("/usr/share/mios/mios.toml","rb"));print(" ".join("--skip "+n for n in t.get("build",{}).get("lint",{}).get("skip",[])))')"; \
    bootc container lint --fatal-warnings ${skips}

# BOOT-02: OpenSCAP / oscap-im compliance gate driven solely by [compliance] in mios.toml.
# Skip rules live exclusively in [compliance].oscap_skip_rules (never hardcoded here).
# Offline builds without SCAP content defer gracefully when MIOS_COMPLIANCE_OFFLINE=1.
RUN --mount=type=bind,from=ctx,source=/ctx,target=/ctx,ro \
    set -eu; \
    offline_flag=""; \
    if [ "${MIOS_COMPLIANCE_OFFLINE}" = "1" ]; then offline_flag="--allow-missing-scap"; fi; \
    python3 /ctx/automation/lib/oscap-im-gate.py --toml /usr/share/mios/mios.toml --root / ${offline_flag}
