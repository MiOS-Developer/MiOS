# AI-hint: Shared declarative MiOS peer eligibility for AI lane discovery; never grants access or proves human ownership.
# AI-related: usr/libexec/mios/mios-mesh-lanes, usr/share/mios/mios.toml [remote.sessions.roles] [tailscale.services]
# AI-functions: approved_tags, eligible_peer, load_policy
"""Tagged candidates follow the existing declared MiOS role relationship, not tag overlap or UserID0.

Membership reads only protected canonical vendor/host policy. No operator tier, database,
environment path redirect, ACL update, enrollment, peer probe or credential lookup occurs here.
"""
import os
from pathlib import Path
import re
import stat
import tomllib

_OWNER_UID = 0
_MAX_POLICY_BYTES = 16 * 1024 * 1024


def approved_tags(config):
    services = config["tailscale"]["services"]
    owners, hosted = services["tag_owners"], services["host_tags"]
    roles = config["remote"]["sessions"]["roles"]
    if not all(isinstance(items, list) and all(isinstance(v, str) for v in items) for items in (owners, hosted)) or not isinstance(roles, list):
        raise ValueError("invalid trusted fleet policy")
    if set(owners) != {"autogroup:owner"}:
        return frozenset()  # a broader declaration does not silently widen the eligible role set
    declared = set()
    for role in roles:
        if not isinstance(role, dict):
            raise ValueError("invalid trusted fleet role")
        if role.get("id") not in ("blade", "dev"):
            continue
        tags = [role["tailscale_tag"]] if role.get("tailscale_tag") else []
        aliases = role.get("tailscale_tags", [])
        if not isinstance(aliases, list):
            raise ValueError("invalid trusted fleet role tags")
        tags += aliases
        if any(not isinstance(tag, str) or not re.fullmatch(r"tag:[a-zA-Z0-9_-]+", tag) for tag in tags):
            raise ValueError("invalid trusted fleet role tags")
        declared.update(tags)
    return frozenset(declared.intersection(hosted))


def _tags(node):
    if not isinstance(node, dict):
        return None
    tags = node.get("Tags")
    tags = [] if tags is None else tags
    if not isinstance(tags, list) or any(not isinstance(t, str) for t in tags):
        return None
    return set(tags)


def _owner(value):
    if type(value) is int and 0 < value < 2 ** 64:
        return value
    if isinstance(value, str) and re.fullmatch(r"[1-9][0-9]{0,19}", value):
        number = int(value)
        return number if number < 2 ** 64 else None
    return None


def eligible_peer(own, peer, trusted_tags):
    own_tags, peer_tags = _tags(own), _tags(peer)
    if own_tags is None or peer_tags is None:
        return False
    if own_tags or peer_tags:
        # Tagged profiles can have different positive UserIDs: those are not proof of human
        # ownership. Both ends need a declared role. This selects a candidate only: actual
        # control-plane ACLs, SSH credentials and command/device authorization still gate use.
        return bool(own_tags.intersection(trusted_tags) and peer_tags.intersection(trusted_tags))
    own_id, peer_id = _owner(own.get("UserID")), _owner(peer.get("UserID"))
    return own_id is not None and own_id == peer_id


def _protected(info, directory=False):
    # Installed trees can be root:root 775: writable by the group root, which is root itself.
    others = 0o002 if info.st_gid == 0 else 0o022
    if (not (stat.S_ISDIR(info.st_mode) if directory else stat.S_ISREG(info.st_mode))
            or info.st_uid not in (0, _OWNER_UID) or info.st_mode & others
            or not directory and info.st_nlink != 1):
        raise ValueError("fleet policy is not protected")


def _directory(root, relative):
    fd = os.open(root, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        _protected(os.fstat(fd), directory=True)
        for part in Path(relative).parts:
            new = os.open(part, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=fd)
            os.close(fd)
            fd = new
            _protected(os.fstat(fd), directory=True)
        return fd
    except BaseException:
        os.close(fd)
        raise


def _layer(root, relative):
    parent = _directory(root, Path(relative).parent)
    try:
        fd = os.open(Path(relative).name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)
    finally:
        os.close(parent)
    try:
        before = os.fstat(fd)
        _protected(before)
        data = bytearray()
        while chunk := os.read(fd, 65536):
            data.extend(chunk)
            if len(data) > _MAX_POLICY_BYTES:
                raise ValueError("fleet policy exceeds its limit")
        after = os.fstat(fd)
        if (before.st_size, before.st_mtime_ns, before.st_ctime_ns) != (after.st_size, after.st_mtime_ns, after.st_ctime_ns):
            raise ValueError("fleet policy changed during read")
        return tomllib.loads(data.decode())
    finally:
        os.close(fd)


def load_policy(root=Path("/")):
    """Canonical protected tier paths only. `root` is a library input for synthetic unit fixtures, never a CLI/env switch."""
    config = {"tailscale": {"services": {}}, "remote": {"sessions": {}}}
    found = False
    for monolith, fragments in (("usr/share/mios/mios.toml", "usr/lib/mios/mios.d"),
                                 ("etc/mios/mios.toml", "etc/mios/mios.d")):
        paths = [monolith]
        try:
            fd = _directory(root, fragments)
        except FileNotFoundError:
            pass
        else:
            try:
                paths += [fragments + "/" + name for name in sorted(os.listdir(fd)) if name.endswith(".toml")]
            finally:
                os.close(fd)
        for path in paths:
            try:
                layer = _layer(root, path)
            except FileNotFoundError:
                continue
            found = True
            tailscale, remote = layer.get("tailscale", {}), layer.get("remote", {})
            if not isinstance(tailscale, dict) or not isinstance(remote, dict):
                raise ValueError("invalid trusted fleet policy tables")
            services, sessions = tailscale.get("services", {}), remote.get("sessions", {})
            if not isinstance(services, dict) or not isinstance(sessions, dict):
                raise ValueError("invalid trusted fleet policy tables")
            for name in ("host_tags", "tag_owners"):
                if name in services:
                    config["tailscale"]["services"][name] = services[name]
            if "roles" in sessions:
                config["remote"]["sessions"]["roles"] = sessions["roles"]
    if not found:
        raise ValueError("trusted fleet policy is unavailable")
    return approved_tags(config)
