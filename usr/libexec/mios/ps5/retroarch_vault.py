#!/usr/bin/env python3
# AI-hint: PS5 RetroArch launcher from existing Network Vault mount with XMB defaults, per-game aspect/framerate, native progressive/Vulkan, and non-stealing PiP ChatGPT rules (task_3861).
# AI-related: usr/share/mios/mios.toml [ps5.retroarch], tests/test-retroarch-vault-xmb-pip.py
from __future__ import annotations

import json
import math
import os
from pathlib import Path, PurePosixPath
import pwd
import re
import secrets
import stat
import sys
import tomllib
from typing import Any, Dict, List, Optional

ALLOWED_ASPECTS = {"4:3": "0", "16:9": "1", "16:10": "2", "1:1": "3", "core": "22"}
MIN_REFRESH_HZ = 24.0
MAX_REFRESH_HZ = 240.0
RETROARCH_EXECUTABLE = Path("/usr/bin/retroarch")
CORE_CATALOGUE_DIRS = (Path("/usr/lib64/libretro"), Path("/usr/lib/libretro"))
PLATFORM_RE = re.compile(r"^[a-z0-9_-]+$")
SERIAL_RE = re.compile(r"^[A-Z0-9][A-Z0-9._-]{2,63}$")
BACKEND_FSTYPES = {
    "smb": {"cifs"},
    "nfs": {"nfs", "nfs4"},
    "cephfs": {"ceph"},
}
URL_RE = re.compile(r"^[a-zA-Z][a-zA-Z0-9+.-]*://")
SHELL_META_RE = re.compile(r"[;&|`$<>\\]")


def load_ps5_retroarch_ssot(ssot_path: Path) -> Dict[str, Any]:
    with ssot_path.open("rb") as f:
        doc = tomllib.load(f)
    cfg = doc.get("ps5", {}).get("retroarch")
    if not isinstance(cfg, dict):
        raise ValueError("missing [ps5.retroarch] in mios.toml")
    return cfg


def load_trusted_core_policy(ssot_path: Path) -> tuple[Dict[str, str], Optional[str], Optional[str], Optional[str]]:
    """Load the sibling catalogue's trusted core and storage policy."""
    with ssot_path.open("rb") as f:
        doc = tomllib.load(f)
    policy = doc.get("gaming", {}).get("catalogue")
    if not isinstance(policy, dict):
        return {}, None, None, "missing [gaming.catalogue] in mios.toml"
    if policy.get("copy_per_device") is not False:
        return {}, None, None, "gaming.catalogue copy_per_device must be false"
    if policy.get("allow_external_acquisition") is not False:
        return {}, None, None, "gaming.catalogue allow_external_acquisition must be false"
    if policy.get("control_socket_public") is not False:
        return {}, None, None, "gaming.catalogue control_socket_public must be false"
    if policy.get("launcher_bin") != str(RETROARCH_EXECUTABLE):
        return {}, None, None, f"SSOT launcher_bin must be pinned to {RETROARCH_EXECUTABLE}"
    storage_backends = policy.get("storage_backends")
    default_backend = policy.get("default_storage_backend")
    if (
        not isinstance(storage_backends, list)
        or not storage_backends
        or not all(isinstance(item, str) for item in storage_backends)
        or len(set(storage_backends)) != len(storage_backends)
        or set(storage_backends) != set(BACKEND_FSTYPES)
        or default_backend not in storage_backends
    ):
        return {}, None, None, "gaming.catalogue storage_backends must declare smb, nfs, and cephfs exactly once"
    raw_cores = policy.get("trusted_cores")
    if not isinstance(raw_cores, dict) or not raw_cores:
        return {}, None, None, "missing [gaming.catalogue.trusted_cores] in mios.toml"
    trusted_cores: Dict[str, str] = {}
    for raw_platform, raw_core in raw_cores.items():
        if not isinstance(raw_platform, str) or raw_platform != raw_platform.strip().lower() or not PLATFORM_RE.fullmatch(raw_platform):
            return {}, None, None, f"invalid platform in trusted_cores: {raw_platform!r}"
        if not isinstance(raw_core, str):
            return {}, None, None, f"invalid trusted core path for platform {raw_platform!r}"
        try:
            trusted_cores[raw_platform] = validate_core_path(raw_core)
        except ValueError as exc:
            return {}, None, None, str(exc)
    return trusted_cores, default_backend, storage_backends, None


def resolve_vault_rom(vault_mount: Path, rom_rel: str, *, require_mountpoint: bool = False) -> Path:
    if not vault_mount.is_dir():
        raise ValueError(f"existing Network Vault mount not found: {vault_mount}")
    if require_mountpoint and not os.path.ismount(vault_mount):
        raise ValueError(f"Network Vault path is not an active mountpoint: {vault_mount}")
    rom_rel = validate_catalogue_rom_path(rom_rel)
    root = vault_mount.resolve()
    target = (root / Path(*PurePosixPath(rom_rel).parts)).resolve()
    try:
        target.relative_to(root)
    except ValueError:
        raise ValueError(f"ROM path escapes Network Vault mount: {rom_rel!r}") from None
    if not target.is_file():
        raise ValueError(f"ROM file not found in Network Vault: {target}")
    return target


def validate_catalogue_rom_path(rom_rel: str) -> str:
    """Match the sibling catalogue's relative-path contract without rewriting it."""
    if (
        not isinstance(rom_rel, str)
        or not rom_rel
        or rom_rel != rom_rel.strip()
        or "\x00" in rom_rel
        or URL_RE.match(rom_rel)
        or SHELL_META_RE.search(rom_rel)
    ):
        raise ValueError(f"invalid ROM relative path: {rom_rel!r}")
    rel = PurePosixPath(rom_rel)
    if rel.is_absolute() or ".." in rel.parts or rel.as_posix() != rom_rel:
        raise ValueError(f"absolute, traversing, or non-canonical ROM path refused: {rom_rel!r}")
    return rom_rel


def resolve_catalogue_selection(
    game_id: str,
    catalogue_entry: Dict[str, Any],
    selected_disc: int,
    trusted_cores: Dict[str, str],
) -> tuple[str, str]:
    """Require the selected disc and embedded core to agree with the trusted catalogue."""
    normalized_game_id, platform, serial = parse_game_id(game_id)
    if not isinstance(catalogue_entry, dict) or catalogue_entry.get("game_id") != normalized_game_id:
        raise ValueError("catalogue entry game_id does not match the requested platform:SERIAL")
    allowed_entry_fields = {"game_id", "title", "platform", "serial", "core", "discs"}
    required_entry_fields = {"game_id", "platform", "serial", "core", "discs"}
    if set(catalogue_entry) - allowed_entry_fields or not required_entry_fields.issubset(catalogue_entry):
        raise ValueError("catalogue entry fields do not match the verified title-result contract")
    if "title" in catalogue_entry and not isinstance(catalogue_entry["title"], str):
        raise ValueError("catalogue entry title must be text")
    if catalogue_entry.get("platform") != platform or catalogue_entry.get("serial") != serial:
        raise ValueError("catalogue entry platform/serial does not match game_id")
    expected_core = trusted_cores.get(platform)
    if not isinstance(expected_core, str) or not expected_core:
        raise ValueError(f"no trusted core configured for platform {platform!r}")
    expected_core = validate_core_path(expected_core)
    if catalogue_entry.get("core") != expected_core:
        raise ValueError("catalogue entry core does not match trusted_cores[platform]")
    forbidden = {"command", "exec", "executable", "launcher_bin", "argv", "core_path", "config_path", "download_url", "bios_url"}
    if forbidden.intersection(catalogue_entry):
        raise ValueError("metadata-driven launch or path field refused in catalogue entry")
    if isinstance(selected_disc, bool) or not isinstance(selected_disc, int) or selected_disc < 1:
        raise ValueError(f"selected disc must be a positive integer: {selected_disc!r}")
    discs = catalogue_entry.get("discs")
    if not isinstance(discs, list):
        raise ValueError("catalogue entry has no disc list")
    matches: List[Dict[str, Any]] = []
    for disc in discs:
        if not isinstance(disc, dict):
            raise ValueError("catalogue entry contains an invalid disc record")
        if set(disc) != {"disc", "rel_path"}:
            raise ValueError("disc record fields do not match the verified catalogue contract")
        disc_number = disc.get("disc")
        if isinstance(disc_number, bool) or not isinstance(disc_number, int) or disc_number < 1:
            raise ValueError(f"catalogue entry contains invalid disc number: {disc_number!r}")
        if disc_number == selected_disc:
            matches.append(disc)
    if len(matches) != 1:
        raise ValueError(f"selected disc {selected_disc} is missing or ambiguous for {normalized_game_id}")
    rel_path = validate_catalogue_rom_path(matches[0].get("rel_path"))
    return expected_core, rel_path


def mounted_backend(vault_mount: Path) -> Optional[str]:
    """Identify the exact mounted filesystem backend without following symlinked paths."""
    mount = Path(vault_mount)
    if not mount.is_absolute() or mount.is_symlink() or not os.path.ismount(mount):
        return None
    try:
        resolved_mount = str(mount.resolve(strict=True))
        lines = Path("/proc/self/mountinfo").read_text(encoding="utf-8").splitlines()
    except OSError:
        return None

    matching_fstypes: List[str] = []
    for line in lines:
        before, separator, after = line.partition(" - ")
        if not separator:
            continue
        left = before.split()
        right = after.split()
        if len(left) < 5 or len(right) < 2:
            continue
        mountpoint = re.sub(r"\\([0-7]{3})", lambda match: chr(int(match.group(1), 8)), left[4])
        if mountpoint == resolved_mount:
            matching_fstypes.append(right[0])

    if not matching_fstypes:
        return None
    matches = [backend for backend, fstype_set in BACKEND_FSTYPES.items() if all(fs in fstype_set for fs in matching_fstypes)]
    return matches[0] if len(matches) == 1 else None


def render_retroarch_cfg(
    ssot: Dict[str, Any],
    *,
    aspect: Optional[str] = None,
    refresh_hz: Optional[float] = None,
) -> str:
    menu = ssot.get("menu_driver", "xmb")
    video = str(ssot.get("video_driver", "vulkan"))
    progressive = ssot.get("progressive", True)
    if menu != "xmb":
        raise ValueError(f"native XMB menu preference required, got menu_driver={menu!r}")
    if video != "vulkan":
        raise ValueError(f"native Vulkan preference required, got video_driver={video!r}")
    if progressive is not True:
        raise ValueError("native progressive output required (progressive must be true)")
    asp = ssot.get("default_aspect", "4:3") if aspect is None else aspect
    if not isinstance(asp, str) or asp not in ALLOWED_ASPECTS:
        raise ValueError(f"unsupported per-game aspect ratio: {asp!r}")
    raw_hz = ssot.get("default_refresh_hz", 60.0) if refresh_hz is None else refresh_hz
    if isinstance(raw_hz, bool):
        raise ValueError(f"invalid per-game refresh_hz: {raw_hz!r}")
    try:
        hz = float(raw_hz)
    except (TypeError, ValueError):
        raise ValueError(f"invalid per-game refresh_hz: {raw_hz!r}") from None
    if not math.isfinite(hz) or not (MIN_REFRESH_HZ <= hz <= MAX_REFRESH_HZ):
        raise ValueError(f"per-game refresh_hz {hz} out of range [{MIN_REFRESH_HZ}, {MAX_REFRESH_HZ}]")
    return "\n".join([
        f'menu_driver = "{menu}"',
        f'video_driver = "{video}"',
        'video_interlace = "false"',
        'video_progressive = "true"',
        'video_vsync = "true"',
        f'aspect_ratio_index = "{ALLOWED_ASPECTS[asp]}"',
        f'video_refresh_rate = "{hz:.2f}"',
        'input_joypad_driver = "sdl2"',
        'input_autodetect_enable = "true"',
    ]) + "\n"


def render_pip_chatgpt_rules(ssot: Dict[str, Any], window_class: str = "chatgpt-pip") -> Dict[str, Any]:
    if ssot.get("pip_nofocus") is not True:
        raise ValueError("PiP ChatGPT must enforce pip_nofocus=true (no window focus theft)")
    if ssot.get("pip_no_controller_grab") is not True:
        raise ValueError("PiP ChatGPT must enforce pip_no_controller_grab=true (no controller theft)")
    if not isinstance(window_class, str) or not re.fullmatch(r"[A-Za-z0-9_.-]{1,128}", window_class):
        raise ValueError(f"invalid PiP window class: {window_class!r}")
    rules = [
        f"windowrulev2 = float, class:^({window_class})$",
        f"windowrulev2 = pin, class:^({window_class})$",
        f"windowrulev2 = nofocus, class:^({window_class})$",
        f"windowrulev2 = noinitialfocus, class:^({window_class})$",
        f"windowrulev2 = suppressevent activate activatefocus, class:^({window_class})$",
    ]
    return {
        "window_class": window_class,
        "steals_focus": False,
        "steals_controller": False,
        "env": {"SDL_JOYSTICK_ALLOW_BACKGROUND_EVENTS": "0", "MIOS_PIP_NO_CONTROLLER_GRAB": "1"},
        "hyprland_rules": rules,
    }


def validate_core_path(core_path: str) -> str:
    if not isinstance(core_path, str) or not core_path or "\x00" in core_path:
        raise ValueError("core path must be a non-empty path without NUL bytes")
    core = Path(core_path)
    if not core.is_absolute() or ".." in core.parts or not core.name.endswith("_libretro.so"):
        raise ValueError(f"core path must be an absolute installed libretro .so path: {core_path!r}")
    if core != core.resolve(strict=False):
        raise ValueError(f"core path must not traverse a symlink: {core_path!r}")
    return core_path


def parse_game_id(game_id: str) -> tuple[str, str, str]:
    """Validate the sibling catalogue's canonical platform:SERIAL identifier."""
    if not isinstance(game_id, str) or not game_id or "\x00" in game_id or game_id != game_id.strip():
        raise ValueError(f"invalid game_id: {game_id!r}")
    pieces = game_id.split(":")
    if len(pieces) != 2:
        raise ValueError(f"game_id must use platform:SERIAL form: {game_id!r}")
    platform, serial = pieces
    if not PLATFORM_RE.fullmatch(platform):
        raise ValueError(f"invalid platform in game_id: {pieces[0]!r}")
    if not SERIAL_RE.fullmatch(serial):
        raise ValueError(f"unverified or malformed ROM serial: {pieces[1]!r}")
    return game_id, platform, serial


def _open_directory_chain(
    directory: Path,
    *,
    parent_uids: set[int],
    final_uid: int,
    private_final: bool,
    allow_root_sticky_parent: bool,
) -> tuple[int, Path]:
    """Open and validate every directory component without following symlinks."""
    directory = Path(directory)
    if not directory.is_absolute() or any(part == ".." for part in directory.parts):
        raise ValueError(f"directory must be an absolute path without parent traversal: {directory}")
    flags = os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW
    dir_fd = -1
    try:
        dir_fd = os.open(directory.anchor, flags)
        info = os.fstat(dir_fd)
        if not stat.S_ISDIR(info.st_mode) or info.st_uid != 0 or stat.S_IMODE(info.st_mode) & 0o022:
            raise ValueError(f"directory path has an untrusted root ancestor: {directory}")
        components = directory.parts[1:]
        for index, component in enumerate(components):
            next_fd = os.open(component, flags, dir_fd=dir_fd)
            old_fd = dir_fd
            dir_fd = next_fd
            os.close(old_fd)
            info = os.fstat(dir_fd)
            if not stat.S_ISDIR(info.st_mode):
                raise ValueError(f"path component is not a directory: {directory}")
            mode = stat.S_IMODE(info.st_mode)
            is_final = index == len(components) - 1
            if is_final:
                if info.st_uid != final_uid:
                    raise ValueError(f"directory has untrusted ownership: {directory}")
                if private_final:
                    if mode & 0o077 or mode & 0o700 != 0o700:
                        raise ValueError(f"directory must have private owner-only rwx permissions: {directory}")
                elif mode & 0o022:
                    raise ValueError(f"system directory is group/world-writable: {directory}")
            else:
                if info.st_uid not in parent_uids:
                    raise ValueError(f"path has an untrusted parent directory: {directory}")
                if mode & 0o022 and not (
                    allow_root_sticky_parent and info.st_uid == 0 and mode & stat.S_ISVTX
                ):
                    raise ValueError(f"path has a group/world-writable parent directory: {directory}")
        if not components and (info.st_uid != final_uid or private_final):
            raise ValueError(f"directory has untrusted ownership or permissions: {directory}")
        return dir_fd
    except OSError as exc:
        if dir_fd >= 0:
            os.close(dir_fd)
        raise ValueError(f"directory is missing, inaccessible, or traverses a symlink: {directory}: {exc}") from None
    except ValueError:
        if dir_fd >= 0:
            os.close(dir_fd)
        raise


def _open_trusted_system_directory(directory: Path) -> Optional[int]:
    """Open a UID-0-owned, non-writable system directory without following symlinks."""
    try:
        dir_fd, _ = _open_directory_chain(
            directory,
            parent_uids={0},
            final_uid=0,
            private_final=False,
            allow_root_sticky_parent=False,
        )
        return dir_fd
    except ValueError:
        return None


def installed_retroarch_executable() -> Optional[Path]:
    parent_fd = _open_trusted_system_directory(RETROARCH_EXECUTABLE.parent)
    if parent_fd is None:
        return None
    try:
        fd = os.open(
            RETROARCH_EXECUTABLE.name,
            os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW,
            dir_fd=parent_fd,
        )
        try:
            info = os.fstat(fd)
            if (
                not stat.S_ISREG(info.st_mode)
                or info.st_uid != 0
                or stat.S_IMODE(info.st_mode) & 0o022
                or not (stat.S_IMODE(info.st_mode) & 0o111)
            ):
                return None
        finally:
            os.close(fd)
        return RETROARCH_EXECUTABLE
    except OSError:
        return None
    finally:
        os.close(parent_fd)


def installed_core_catalogue() -> List[Path]:
    """List root-owned, non-writable installed cores from the standard FHS locations."""
    cores: List[Path] = []
    for catalogue_dir in CORE_CATALOGUE_DIRS:
        dir_fd = _open_trusted_system_directory(catalogue_dir)
        if dir_fd is None:
            continue
        try:
            entries = sorted(os.listdir(dir_fd))
        except OSError:
            os.close(dir_fd)
            continue
        for candidate_name in entries:
            if not candidate_name.endswith("_libretro.so"):
                continue
            try:
                fd = os.open(candidate_name, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW, dir_fd=dir_fd)
            except OSError:
                continue
            try:
                info = os.fstat(fd)
                trusted = (
                    stat.S_ISREG(info.st_mode)
                    and info.st_uid == 0
                    and not (stat.S_IMODE(info.st_mode) & 0o022)
                )
            except OSError:
                trusted = False
            finally:
                os.close(fd)
            if trusted:
                cores.append(catalogue_dir / candidate_name)
        os.close(dir_fd)
    return sorted(set(cores))


def _open_private_config_dir(config_dir: Path) -> tuple[int, Path]:
    """Open an existing private directory without following any path symlink."""
    directory = Path(config_dir)
    try:
        current_uid = pwd.getpwuid(os.geteuid()).pw_uid
    except KeyError:
        raise ValueError("the current effective UID has no local account") from None
    dir_fd, path = _open_directory_chain(
        directory,
        parent_uids={0, current_uid},
        final_uid=current_uid,
        private_final=True,
        allow_root_sticky_parent=True,
    )
    return dir_fd, path


def materialize_retroarch_cfg(config_text: str, config_dir: Path) -> Path:
    """Write one private, collision-resistant config file in an existing directory."""
    if not isinstance(config_text, str) or not config_text:
        raise ValueError("RetroArch config must be non-empty text")
    if "\x00" in config_text:
        raise ValueError("RetroArch config must not contain NUL bytes")
    dir_fd, directory = _open_private_config_dir(config_dir)
    try:
        for _ in range(32):
            token = secrets.token_hex(16)
            temp_name = f".mios-retroarch-{token}.tmp"
            final_name = f"mios-retroarch-{token}.cfg"
            flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_CLOEXEC | os.O_NOFOLLOW
            try:
                fd = os.open(temp_name, flags, 0o600, dir_fd=dir_fd)
            except FileExistsError:
                continue
            config_path = directory / final_name
            published = False
            keep_final = False
            try:
                os.fchmod(fd, 0o600)
                info = os.fstat(fd)
                if not stat.S_ISREG(info.st_mode) or info.st_uid != pwd.getpwuid(os.geteuid()).pw_uid:
                    raise ValueError(f"temporary config file failed ownership/type validation: {directory / temp_name}")
                with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as config_file:
                    fd = -1
                    config_file.write(config_text)
                    config_file.flush()
                    os.fsync(config_file.fileno())
                try:
                    os.link(
                        temp_name,
                        final_name,
                        src_dir_fd=dir_fd,
                        dst_dir_fd=dir_fd,
                        follow_symlinks=False,
                    )
                except FileExistsError:
                    os.unlink(temp_name, dir_fd=dir_fd)
                    continue
                published = True
                final_info = os.stat(final_name, dir_fd=dir_fd, follow_symlinks=False)
                if (
                    not stat.S_ISREG(final_info.st_mode)
                    or final_info.st_uid != pwd.getpwuid(os.geteuid()).pw_uid
                    or stat.S_IMODE(final_info.st_mode) != 0o600
                ):
                    raise ValueError(f"published config file failed ownership/type validation: {config_path}")
                os.fsync(dir_fd)
                os.unlink(temp_name, dir_fd=dir_fd)
                os.fsync(dir_fd)
                keep_final = True
                return config_path
            except (OSError, ValueError) as exc:
                if fd >= 0:
                    os.close(fd)
                cleanup_errors: List[str] = []
                for cleanup_name in (temp_name, final_name if published and not keep_final else None):
                    if cleanup_name is None:
                        continue
                    try:
                        os.unlink(cleanup_name, dir_fd=dir_fd)
                    except FileNotFoundError:
                        pass
                    except OSError as cleanup_exc:
                        cleanup_errors.append(f"{cleanup_name}: {cleanup_exc}")
                if cleanup_errors:
                    raise ValueError(f"RetroArch config cleanup failed: {'; '.join(cleanup_errors)}") from None
                if isinstance(exc, ValueError):
                    raise
                raise ValueError(f"could not materialize RetroArch config in {directory}: {exc}") from None
        raise ValueError(f"could not allocate a unique RetroArch config path in {directory}")
    finally:
        os.close(dir_fd)


def build_launch_plan(
    ssot: Dict[str, Any],
    game_id: str,
    rom_rel: Optional[str],
    *,
    vault_mount: Optional[Path] = None,
    aspect: Optional[str] = None,
    refresh_hz: Optional[float] = None,
    require_mountpoint: bool = False,
    config_dir: Optional[Path] = None,
    trusted_cores: Optional[Dict[str, str]] = None,
    backend: Optional[str] = None,
    storage_backends: Optional[List[str]] = None,
    catalogue_error: Optional[str] = None,
    catalogue_entry: Optional[Dict[str, Any]] = None,
    selected_disc: int = 1,
) -> Dict[str, Any]:
    mount_value = ssot.get("vault_mount") if vault_mount is None else str(vault_mount)
    if not isinstance(mount_value, str) or not mount_value or "\x00" in mount_value:
        raise ValueError("ps5.retroarch.vault_mount must be a non-empty absolute path")
    mount = Path(mount_value)
    if not mount.is_absolute() or ".." in mount.parts:
        raise ValueError(f"ps5.retroarch.vault_mount must be absolute and non-traversing: {mount_value!r}")
    cfg_text = render_retroarch_cfg(ssot, aspect=aspect, refresh_hz=refresh_hz)
    pip = render_pip_chatgpt_rules(ssot)
    normalized_game_id: Optional[str] = None
    platform: Optional[str] = None
    serial: Optional[str] = None
    core_path: Optional[str] = None
    if trusted_cores:
        normalized_game_id, platform, serial = parse_game_id(game_id)
        configured_core = trusted_cores.get(platform)
        if configured_core is None:
            raise ValueError(f"no trusted core configured for platform {platform!r}")
        core_path = validate_core_path(configured_core)
    else:
        try:
            normalized_game_id, platform, serial = parse_game_id(game_id)
        except ValueError:
            normalized_game_id = None
            platform = None
            serial = None
        if config_dir is not None:
            raise ValueError(catalogue_error or "trusted platform-to-core catalogue is unavailable")
    if catalogue_entry is None:
        raise ValueError("a verified catalogue entry and selected disc are required for a launch plan")
    if not trusted_cores:
        raise ValueError(catalogue_error or "trusted platform-to-core catalogue is unavailable")
    selected_core, selected_rom_rel = resolve_catalogue_selection(
        game_id,
        catalogue_entry,
        selected_disc,
        trusted_cores,
    )
    if core_path != selected_core:
        raise ValueError("selected core does not match the validated catalogue entry")
    if rom_rel is not None and rom_rel != selected_rom_rel:
        raise ValueError("requested ROM path does not match the selected catalogue disc")
    normalized_game_id, platform, serial = parse_game_id(game_id)
    core_path = selected_core
    resolved_rom_rel = selected_rom_rel
    selection_verified = True
    if resolved_rom_rel is None:
        raise ValueError("ROM path is unavailable for launch preview")
    rom = resolve_vault_rom(mount, resolved_rom_rel, require_mountpoint=require_mountpoint)
    backend_valid = isinstance(backend, str) and storage_backends is not None and backend in storage_backends
    mount_backend = mounted_backend(mount)
    backend_matches_mount = backend_valid and mount_backend == backend
    if config_dir is not None and not backend_valid:
        raise ValueError(catalogue_error or f"untrusted storage backend: {backend!r}")
    core_catalogue = installed_core_catalogue()
    core_available = core_path is not None and Path(core_path) in core_catalogue
    retroarch_executable = installed_retroarch_executable()
    account_uid: Optional[int] = None
    if config_dir is not None:
        try:
            account_uid = pwd.getpwuid(os.geteuid()).pw_uid
        except KeyError:
            raise ValueError("the current effective UID has no local account") from None
    vault_active = os.path.ismount(mount)
    if config_dir is not None and not backend_matches_mount:
        raise ValueError(f"Network Vault mount backend {mount_backend!r} does not match requested backend {backend!r}")
    if config_dir is not None and not core_available:
        raise ValueError(f"SSOT core for game {normalized_game_id!r} is not in the trusted installed core catalogue")
    if config_dir is not None and retroarch_executable is None:
        raise ValueError(f"trusted RetroArch executable is not installed: {RETROARCH_EXECUTABLE}")
    config_path = materialize_retroarch_cfg(cfg_text, config_dir) if config_dir is not None else None
    execution_allowed = (
        config_path is not None
        and core_available
        and retroarch_executable is not None
        and vault_active
        and backend_matches_mount
        and selection_verified
        and account_uid is not None
    )
    launch_argv = (
        [str(RETROARCH_EXECUTABLE), "--config", str(config_path), "-L", core_path, str(rom)]
        if execution_allowed and core_path is not None
        else None
    )
    native_consumer_payload = (
        {
            "game_id": normalized_game_id,
            "selected_disc": selected_disc,
            "backend": backend,
            "profile_source": "ps5.retroarch",
            "account_uid": account_uid,
            "argv": launch_argv,
        }
        if normalized_game_id is not None and backend_valid and selection_verified
        else None
    )
    return {
        "rom": str(rom),
        "game_id": normalized_game_id,
        "platform": platform,
        "serial": serial,
        "selected_disc": selected_disc if selection_verified else None,
        "backend": backend if backend_valid else None,
        "mount_backend": mount_backend,
        "backend_matches_mount": backend_matches_mount,
        "core": core_path,
        "core_available": core_available,
        "installed_core_catalogue": [str(core) for core in core_catalogue],
        "retroarch_executable": str(retroarch_executable) if retroarch_executable is not None else None,
        "config_path": str(config_path) if config_path is not None else None,
        "argv": launch_argv,
        "launch_ready": execution_allowed,
        "execution_allowed": execution_allowed,
        "native_consumer_payload": native_consumer_payload,
        "retroarch_cfg": cfg_text,
        "pip_chatgpt": pip,
        "pip_client_env": pip["env"],
        "pip_client_payload": {
            "window_class": pip["window_class"],
            "env": pip["env"],
            "hyprland_rules": pip["hyprland_rules"],
        },
        "remounted_vault": False,
    }


def main(argv: List[str] | None = None) -> int:
    args = list(sys.argv[1:] if argv is None else argv)
    if not args or args[0] not in ("launch-plan", "pip-rules"):
        print("usage: retroarch_vault.py <launch-plan|pip-rules> [args]", file=sys.stderr)
        return 2
    ssot_path = Path(__file__).resolve().parents[3] / "share/mios/mios.toml"
    ssot = load_ps5_retroarch_ssot(ssot_path)
    trusted_cores, backend, storage_backends, catalogue_error = load_trusted_core_policy(ssot_path)
    if args[0] == "pip-rules":
        print(json.dumps(render_pip_chatgpt_rules(ssot), indent=2))
        return 0
    catalogue_entry: Optional[Dict[str, Any]] = None
    if len(args) >= 3 and args[1] == "--entry-json":
        try:
            raw_entry = json.loads(args[2])
        except json.JSONDecodeError as exc:
            print(f"retroarch_vault: invalid verified title JSON: {exc}", file=sys.stderr)
            return 1
        if not isinstance(raw_entry, dict) or not isinstance(raw_entry.get("game_id"), str):
            print("retroarch_vault: --entry-json must contain one catalogue title result", file=sys.stderr)
            return 1
        catalogue_entry = raw_entry
        game_id = raw_entry["game_id"]
        rom_rel: Optional[str] = None
        option_index = 3
    else:
        print("usage: retroarch_vault.py launch-plan --entry-json <mios-game-catalogue-title-json> [--disc <number>] [--backend <smb|nfs|cephfs>] [--aspect <ratio>] [--refresh-hz <hz>] [--config-dir <existing-private-absolute-directory>]", file=sys.stderr)
        return 2
    config_dir: Optional[Path] = None
    aspect: Optional[str] = None
    refresh_hz: Optional[float] = None
    selected_disc = 1
    selected_backend = backend
    seen: set[str] = set()
    while option_index < len(args):
        option = args[option_index]
        if option not in {"--config-dir", "--aspect", "--refresh-hz", "--backend", "--disc"} or option in seen or option_index + 1 >= len(args):
            print("usage: retroarch_vault.py launch-plan --entry-json <mios-game-catalogue-title-json> [--disc <number>] [--backend <smb|nfs|cephfs>] [--aspect <ratio>] [--refresh-hz <hz>] [--config-dir <existing-private-absolute-directory>]", file=sys.stderr)
            return 2
        seen.add(option)
        value = args[option_index + 1]
        if option == "--config-dir":
            config_dir = Path(value)
        elif option == "--aspect":
            aspect = value
        elif option == "--backend":
            selected_backend = value
        elif option == "--disc":
            try:
                selected_disc = int(value)
            except ValueError:
                print(f"retroarch_vault: invalid selected disc: {value!r}", file=sys.stderr)
                return 1
        else:
            try:
                refresh_hz = float(value)
            except ValueError:
                print(f"retroarch_vault: invalid per-game refresh_hz: {value!r}", file=sys.stderr)
                return 1
        option_index += 2
    try:
        plan = build_launch_plan(
            ssot,
            game_id,
            rom_rel,
            require_mountpoint=True,
            config_dir=config_dir,
            aspect=aspect,
            refresh_hz=refresh_hz,
            trusted_cores=trusted_cores,
            backend=selected_backend,
            storage_backends=storage_backends,
            catalogue_error=catalogue_error,
            catalogue_entry=catalogue_entry,
            selected_disc=selected_disc,
        )
    except ValueError as e:
        print(f"retroarch_vault: {e}", file=sys.stderr)
        return 1
    print(json.dumps(plan, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
