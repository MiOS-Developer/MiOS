#!/usr/bin/env python3
# AI-hint: What CI and the container helpers read from mios.toml before any Rust program is built: packages, repositories, the builder image and the CPU admission. The suite registry itself is `mios-gate ci-suites.py`.
# AI-related: usr/share/mios/mios.toml, src/mios-rs/mios-gate/src/port/ci_suites.rs, tools/lib/ci-runtime.sh, .github/workflows/mios-ci.yml
from fractions import Fraction
import os
import re
import sys
from pathlib import Path

try:
    import tomllib
except ModuleNotFoundError:  # pragma: no cover
    import tomli as tomllib  # type: ignore

def _root() -> str:
    return os.environ.get("MIOS_DRIFT_ROOT") or os.environ.get("MIOS_ROOT") or os.getcwd()

def _manifest(root: str) -> dict:
    with Path(root, "usr/share/mios/mios.toml").open("rb") as fh:
        return tomllib.load(fh)

def _load(root: str) -> dict:
    return _manifest(root).get("ci") or {}

def _load_packages(root: str) -> dict:
    return _manifest(root).get("packages") or {}


def _cpu_minimum(root: str) -> int:
    minimum = _ssot_at(_manifest(root), "bootstrap.dev_vm.minimum_cpus")
    if type(minimum) is not int or minimum < 4:
        raise ValueError("bootstrap.dev_vm.minimum_cpus must be an integer of at least four")
    return minimum


def _quota_capacity(path: Path, unified: bool):
    """A missing quota file means this visible cgroup has no CPU controller limit."""
    try:
        if unified:
            fields = path.joinpath("cpu.max").read_text().split()
            if len(fields) != 2:
                raise ValueError("cpu.max must contain quota and period")
            quota, period = fields[0], int(fields[1])
            if period <= 0:
                raise ValueError("CPU period must be positive")
            if quota == "max":
                return None
            quota = int(quota)
        else:
            quota = int(path.joinpath("cpu.cfs_quota_us").read_text())
            try:
                period = int(path.joinpath("cpu.cfs_period_us").read_text())
            except FileNotFoundError as error:
                raise ValueError("CPU quota exists but its period is missing") from error
            if quota == -1 and period > 0:
                return None
        if quota <= 0 or period <= 0:
            raise ValueError("CPU quota and period must be positive")
        return Fraction(quota, period)
    except FileNotFoundError:
        return None
    except (OSError, ValueError) as error:
        raise ValueError(f"cannot establish CPU quota at {path}: {error}") from error


def _effective_cpu_capacity(*, affinity=None,
                            cgroup_file=Path("/proc/self/cgroup"),
                            mountinfo_file=Path("/proc/self/mountinfo")):
    """Kernel affinity plus all visible ancestor quotas, including fractional CPUs."""
    if affinity is None:
        try:
            affinity = os.sched_getaffinity(0)
        except AttributeError:
            count = os.cpu_count()
            if count is None:
                raise ValueError("cannot establish host CPU capacity") from None
            affinity = range(count)
    capacity = Fraction(len(affinity))
    if capacity <= 0:
        raise ValueError("host CPU affinity is empty")
    try:
        memberships = {}
        for line in cgroup_file.read_text().splitlines():
            _, controllers, membership = line.split(":", 2)
            for controller in controllers.split(","):
                memberships[controller] = membership
        mounts = mountinfo_file.read_text().splitlines()
    except (OSError, ValueError) as error:
        raise ValueError(f"cannot establish CPU cgroup membership: {error}") from error
    needs_quota_view = "" in memberships or "cpu" in memberships
    matched = False
    decode = lambda text: re.sub(r"\\([0-7]{3})", lambda m: chr(int(m[1], 8)), text)
    for line in mounts:
        before, separator, after = line.partition(" - ")
        if not separator:
            continue
        left, right = before.split(), after.split()
        if len(left) < 6 or len(right) < 3:
            continue
        unified = right[0] == "cgroup2"
        if not unified and not (right[0] == "cgroup" and "cpu" in right[2].split(",")):
            continue
        membership = memberships.get("" if unified else "cpu")
        if membership is None:
            continue
        mount_root, mountpoint = Path(decode(left[3])), Path(decode(left[4]))
        member = Path(membership)
        if not member.is_absolute() or ".." in member.parts:
            raise ValueError("CPU cgroup membership is not a rooted kernel path")
        try:
            relative = member.relative_to(mount_root)
        except ValueError:
            continue
        current = mountpoint / relative
        if not current.is_dir():
            raise ValueError(f"CPU cgroup directory is unavailable: {current}")
        matched = True
        while True:
            quota = _quota_capacity(current, unified)
            if quota is not None:
                capacity = min(capacity, quota)
            if current == mountpoint:
                break
            current = current.parent
    if needs_quota_view and not matched:
        raise ValueError("CPU cgroup limits are not visible; cannot verify the minimum allocation")
    return capacity


def cmd_require_cpus(root: str, requested=None) -> int:
    """Reject invalid allocation before a caller creates a container or VM."""
    try:
        minimum = _cpu_minimum(root)
        if requested is not None:
            if not re.fullmatch(r"[0-9]+(?:\.[0-9]+)?", requested):
                raise ValueError("CPU allocation must be a finite positive number")
            allocation = Fraction(requested)
            if allocation < minimum:
                raise ValueError(f"CPU allocation {requested} is below required minimum {minimum}")
        available = _effective_cpu_capacity()
        if available < minimum:
            raise ValueError(f"effective host CPU capacity {float(available):g} is below required minimum {minimum}")
    except (OSError, ValueError, TypeError) as error:
        print(f"CPU admission rejected: {error}", file=sys.stderr)
        return 1
    label = requested if requested is not None else "host-only"
    print(f"[ci-cpu] minimum={minimum} requested={label} effective_host={float(available):g}")
    return 0

def _tokens(value, name: str) -> list:
    if not isinstance(value, list) or any(
            not isinstance(v, str) or not v or v.startswith("-")
            or any(c.isspace() for c in v) for v in value):
        raise ValueError(f"{name} must be a list of non-empty argument tokens")
    return value


_REPO_ID = re.compile(r"[A-Za-z0-9][A-Za-z0-9._:-]*\Z")


def dnf_exclude_options(fed: dict) -> list:
    """[ci.fedora.repo_excludepkgs] as dnf --setopt=<repo id>.excludepkgs= options.

    A repository added only for one package (Microsoft's, for powershell) must
    not also win the resolution of packages Fedora ships; the exclusion is
    scoped to that repo id, so the same names still resolve from Fedora.
    """
    table = fed.get("repo_excludepkgs", {})
    if not isinstance(table, dict):
        raise ValueError("[ci.fedora.repo_excludepkgs] must be a table")
    out = []
    for repo, patterns in sorted(table.items()):
        if not isinstance(repo, str) or not _REPO_ID.match(repo):
            raise ValueError(f"[ci.fedora.repo_excludepkgs] has invalid repo id {repo!r}")
        name = f"[ci.fedora.repo_excludepkgs].{repo}"
        patterns = _tokens(patterns, name)
        if not patterns or any("," in p or "=" in p for p in patterns):
            raise ValueError(f"{name} must list comma-free package patterns")
        out.append(f"--setopt={repo}.excludepkgs=" + ",".join(dict.fromkeys(patterns)))
    return out


def fedora_arguments(root: str, ci: dict, option: str) -> list:
    """Resolve CI provisioning from the vendor package dependency closure."""
    fed = ci.get("fedora")
    if not isinstance(fed, dict):
        raise ValueError("mios.toml has no [ci.fedora] table")
    if option == "--fedora-image":
        image = fed.get("image")
        return _tokens([image], "[ci.fedora].image")
    if option == "--dnf-repos":
        return list(dict.fromkeys(_tokens(fed.get("repos"), "[ci.fedora].repos")))
    if option == "--dnf-options":
        return dnf_exclude_options(fed)
    packages = _load_packages(root)
    result, visited = [], set()

    def visit(name: str, trail: tuple = ()) -> None:
        if name in trail:
            raise ValueError("cyclic package section dependency: " + " -> ".join((*trail, name)))
        if name in visited:
            return
        section = packages.get(name)
        if not isinstance(section, dict):
            raise ValueError(f"[ci.fedora] names missing [packages.{name}]")
        if section.get("enable", True) is not True:
            raise ValueError(f"[ci.fedora] requires disabled [packages.{name}]")
        pkgs = _tokens(section.get("pkgs"), f"[packages.{name}].pkgs")
        if not pkgs:
            raise ValueError(f"[packages.{name}].pkgs is empty")
        for dep in _tokens(section.get("requires_sections", []),
                           f"[packages.{name}].requires_sections"):
            visit(dep, (*trail, name))
        result.extend(pkgs)
        visited.add(name)

    for name in _tokens(fed.get("package_sets"), "[ci.fedora].package_sets"):
        visit(name)
    result.extend(_tokens(fed.get("packages"), "[ci.fedora].packages"))
    if not result:
        raise ValueError("[ci.fedora] resolves no DNF packages")
    return list(dict.fromkeys(result))


def _ssot_at(data: dict, dotted):
    """The value at a dotted SSOT key, or None."""
    node = data
    for part in str(dotted or "").split("."):
        node = node.get(part) if isinstance(node, dict) else None
    return node


def main(argv: list) -> int:
    root = _root()
    if "--require-host-cpus" in argv:
        if argv != ["--require-host-cpus"]:
            print("usage: ci-suites.py --require-host-cpus", file=sys.stderr)
            return 2
        return cmd_require_cpus(root)
    if "--require-cpus" in argv:
        if len(argv) != 2 or argv[0] != "--require-cpus":
            print("usage: ci-suites.py --require-cpus <allocation>", file=sys.stderr)
            return 2
        return cmd_require_cpus(root, argv[1])
    try:
        ci = _load(root)
    except (OSError, ValueError) as exc:
        print(f"mios.toml unreadable: {exc}", file=sys.stderr)
        return 1
    if not ci:
        print("mios.toml has no [ci] table -- the suite registry is the only"
              " thing that keeps the publishers running the same set")
        return 1
    if "--python-packages" in argv:
        py = ci.get("python") or {}
        args = []
        for req in (py.get("requirements") or ()):
            args += ["-r", req]
        args += list(py.get("packages") or ())
        print(" ".join(args))
        return 0
    for option in ("--dnf-repos", "--dnf-options", "--dnf-packages", "--fedora-image"):
        if option in argv:
            try:
                args = fedora_arguments(root, ci, option)
            except (OSError, ValueError, TypeError) as exc:
                print(f"{option}: {exc}", file=sys.stderr)
                return 1
            print(" ".join(args))
            return 0
    print("usage: ci-suites.py --python-packages | --dnf-repos | --dnf-options | --dnf-packages | --fedora-image | --require-cpus <allocation> | --require-host-cpus",
          file=sys.stderr)
    return 2

if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
