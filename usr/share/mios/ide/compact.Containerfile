# AI-hint: The compact base of the ONE IDE ([ide.compact]): Fedora with git, the GitHub CLI, the language toolchains and a podman client, for a machine whose disk cannot hold the full MiOS image. The IDE layer (usr/share/mios/ide/Containerfile) goes on top of it unchanged, so the editor, theme, login and mounts are the same; the MiOS tree comes from the host mount. Built by `miosd build-if-missing ide`.
# AI-related: /usr/share/mios/mios.toml, /usr/share/mios/ide/Containerfile, /src/mios-rs/miosd/src/main.rs, /usr/share/doc/mios/guides/ide.md

# miosd resolves every argument from mios.toml; none has a default here.
ARG MIOS_IDE_COMPACT_BASE
FROM ${MIOS_IDE_COMPACT_BASE}
ARG MIOS_IDE_COMPACT_PACKAGES
ARG MIOS_IDENTITY_USERNAME
ARG MIOS_IDE_TREE

# The same new-account files as the full image: prompt, aliases, git settings.
COPY --from=mios /etc/skel/ /etc/skel/
RUN set -eu; \
    dnf -y --setopt=install_weak_deps=False --setopt=tsflags=nodocs install ${MIOS_IDE_COMPACT_PACKAGES:?}; \
    dnf clean all; rm -rf /var/cache/libdnf5 /var/log/dnf5.log*; \
    command -v podman >/dev/null || ln -s podman-remote /usr/bin/podman; \
    user="${MIOS_IDENTITY_USERNAME:?}"; \
    useradd --create-home --uid 1000 "$user"; \
    install -d -o "$user" -g "$user" /workspaces; \
    printf '%s ALL=(ALL:ALL) NOPASSWD: ALL\n' "$user" > /etc/sudoers.d/90-mios-devcontainer; \
    chmod 0440 /etc/sudoers.d/90-mios-devcontainer; \
    visudo -cf /etc/sudoers.d/90-mios-devcontainer

# podman here talks to the operator's own podman on the host, through the mounted tree.
ENV LANG=C.UTF-8 \
    CONTAINER_HOST=unix://${MIOS_IDE_TREE}/run/user/1000/podman/podman.sock
USER ${MIOS_IDENTITY_USERNAME}
WORKDIR /workspaces
