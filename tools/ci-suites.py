#!/usr/bin/env python3
# AI-hint: Resolves the [ci] suite registry for the runners and fails when a tracked suite is neither registered in a tier nor exempted.
# AI-related: usr/share/mios/mios.toml, tests/run-suites.sh, automation/98-drift-checks.sh
import fnmatch
import json
from fractions import Fraction
import os
import re
import sys
from pathlib import Path

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from mios_tracked import tracked, GitUnavailable  # noqa: E402

try:
    import tomllib
except ModuleNotFoundError:  # pragma: no cover
    import tomli as tomllib  # type: ignore

# Scanned for coverage. Anything a runner could reasonably be expected to
# execute, so a dead suite has to be declared dead rather than merely ignored.
#
# The two fitness-function stages are named because leaving them out was not a
# gap, it was a hole: deleting "automation/98-drift-checks.sh" from
# [ci.tiers].gate raised no violation here, the gate tier stayed non-empty so
# run-suites.sh's zero-suite guard never fired either, and the entire drift gate
# stopped running while both reported green.
TRACKED = ("tests/test-*.sh", "tests/test-*.py", "tests/*.sh", "tests/**/*.sh",
           "automation/lint-*.sh", "automation/97-*.sh", "automation/98-*.sh")
# Known still outside TRACKED, so still able to fall out of CI unnoticed:
# automation/test_*.sh, automation/tests/*.sh, automation/lib/test_*.sh,
# usr/lib/mios/**, usr/libexec/mios/test_*.py and usr/share/mios/tests/*.sh --
# 19 tracked suites at last count. Widening to them is a registry change, not a
# reader change: each has to land in a tier or in [ci.exempt] first.

def _root() -> str:
    return os.environ.get("MIOS_DRIFT_ROOT") or os.environ.get("MIOS_ROOT") or os.getcwd()

def _load(root: str) -> dict:
    with open(os.path.join(root, "usr/share/mios/mios.toml"), "rb") as fh:
        return tomllib.load(fh).get("ci") or {}

def _load_packages(root: str) -> dict:
    with open(os.path.join(root, "usr/share/mios/mios.toml"), "rb") as fh:
        return tomllib.load(fh).get("packages") or {}


def _cpu_minimum(root: str) -> int:
    with open(Path(root, "usr/share/mios/mios.toml"), "rb") as source:
        data = tomllib.load(source)
    bootstrap = data.get("bootstrap")
    vm = bootstrap.get("dev_vm") if isinstance(bootstrap, dict) else None
    minimum = vm.get("minimum_cpus") if isinstance(vm, dict) else None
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


def dnf_options_violations(fed: dict, workflow: str) -> list:
    """An exclusion the provisioning step never passes to dnf protects nothing."""
    if not fed.get("repo_excludepkgs"):
        return []
    if re.search(r"--dnf-options\)\"\s*$", workflow, re.M) and \
            re.search(r"^\s*dnf install\b[^\n]*\$options\b[^\n]*\$packages\b", workflow, re.M):
        return []
    return ["[ci.fedora.repo_excludepkgs] is set but mios-ci.yml never applies"
            " ci-suites.py --dnf-options to the package transaction"]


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


def _tracked(root: str) -> list:
    """git-tracked, not os.walk: a runner executes what the repository ships.

    Raises GitUnavailable rather than returning an empty corpus.
    """
    return sorted(set(tracked(root, *TRACKED)))

# Any tracked file that is, by name, a test suite -- whatever directory it sits in.
# TRACKED above is what the runner can be expected to execute; this is what a
# person calls a test, so a file in a directory no glob reaches cannot hide.
_TEST_NAME = re.compile(
    r"(?:^|/)(?:test[-_][^/]*\.(?:py|sh|ps1|ts|js|cjs|mjs)"
    r"|[^/]*\.test\.(?:ts|js|cjs|mjs|py))$")

def _outside_scan(root: str, scanned: list) -> list:
    """Tracked test-named files that TRACKED does not cover (fixtures excluded)."""
    seen = set(scanned)
    return sorted(p for p in tracked(root)
                  if _TEST_NAME.search(p) and p not in seen
                  and not p.startswith("tests/fixtures/"))

def _claims(root: str, ci: dict) -> dict:
    """path -> every tier-or-glob that claims it; exactly one is the contract."""
    claims = {}
    for tier, paths in (ci.get("tiers") or {}).items():
        for p in dict.fromkeys(paths):
            claims.setdefault(p, []).append(f"[ci.tiers].{tier}")
    for name, spec in (ci.get("globs") or {}).items():
        for p in _glob_members(root, spec):
            claims.setdefault(p, []).append(f"[ci.globs.{name}]")
    return claims

def _glob_members(root: str, spec: dict) -> list:
    d = spec.get("dir", "")
    pat = spec.get("glob", "*")
    skip = set(spec.get("skip") or ())
    full = os.path.join(root, d)
    if not os.path.isdir(full):
        return []
    # fnmatchcase, never fnmatch: the case-insensitive form resolves the
    # registry differently on Windows than it does on the runner.
    return [f"{d}/{fn}" for fn in sorted(os.listdir(full))
            if fnmatch.fnmatchcase(fn, pat) and fn not in skip]

def _registered(root: str, ci: dict) -> dict:
    """path -> tier, for every listed suite and every glob member."""
    reg = {}
    for tier, paths in (ci.get("tiers") or {}).items():
        for p in paths:
            reg[p] = tier
    for spec in (ci.get("globs") or {}).values():
        for p in _glob_members(root, spec):
            reg[p] = spec.get("tier", "unit")
    return reg

# `if:` values that switch a step off outright. An arbitrary expression is left
# alone -- guessing at one would be a worse lie than reading none.
_DISABLED = {"false", "'false'", '"false"', "${{ false }}", "${{false}}"}
_INVOKE = re.compile(r"run-suites\.sh\s+(\S+)")

def _live_run_commands(body: str) -> list:
    """The shell commands a workflow actually executes.

    Parity used to be `f"run-suites.sh {tier}" in body`: a raw substring over the
    whole file, comments and disabled steps included. A step commented out, or
    guarded `if: false`, kept satisfying the one check whose entire job is to
    notice that a publisher has quietly stopped running a tier. Only the value of
    a live `run:` key counts now.
    """
    steps, cur = [], None
    for raw in body.splitlines():
        if not raw.strip():
            continue
        ind = len(raw) - len(raw.lstrip())
        if raw.lstrip().startswith("-"):
            if cur:
                steps.append(cur)
            cur = [ind, [raw]]
        elif cur and ind > cur[0]:
            cur[1].append(raw)
        elif cur:
            steps.append(cur)
            cur = None
    if cur:
        steps.append(cur)

    cmds = []
    for _, chunk in steps:
        keys = [ln.strip()[2:].lstrip() if ln.strip().startswith("- ")
                else ln.strip() for ln in chunk]
        if any(k.startswith("if:") and k[3:].strip() in _DISABLED for k in keys):
            continue
        block = 0
        for raw, key in zip(chunk, keys):
            ind = len(raw) - len(raw.lstrip())
            if block:
                if ind >= block:
                    line = raw.strip()
                    if not line.startswith("#"):
                        cmds.append(line.split(" #", 1)[0].strip())
                    continue
                block = 0
            if key.startswith("#"):
                continue
            if key.startswith("run:"):
                val = key[4:].strip()
                if val.startswith(("|", ">")):
                    block = ind + 1
                else:
                    cmds.append(val.split(" #", 1)[0].strip())
    return cmds

def cmd_list(root: str, ci: dict, tier: str) -> int:
    reg = _registered(root, ci)
    if tier not in (ci.get("tiers") or {}) and tier not in {
            s.get("tier") for s in (ci.get("globs") or {}).values()}:
        print(f"unknown tier: {tier}", file=sys.stderr)
        return 2
    for path in sorted(p for p, t in reg.items() if t == tier):
        runner = "python3" if path.endswith(".py") else "bash"
        print(f"{runner}\t{path}")
    return 0

def matrix_violations(ci: dict) -> list:
    """Problems with [ci.tier_matrix] against [ci.tiers]."""
    tm = ci.get("tier_matrix") or {}
    order = tm.get("order")
    tmo = tm.get("timeout_minutes")
    tiers = set(ci.get("tiers") or {})
    if not isinstance(order, list) or not order:
        return ["[ci.tier_matrix].order is absent: no tier matrix"]
    out = []
    if len(set(order)) != len(order) or set(order) != tiers:
        out.append(f"[ci.tier_matrix].order {order} must name each [ci.tiers] tier {sorted(tiers)} once")
    tmo = tmo if isinstance(tmo, dict) else {}
    for t in order:
        v = tmo.get(t)
        if not isinstance(v, int) or isinstance(v, bool) or v <= 0:
            out.append(f"[ci.tier_matrix].timeout_minutes.{t} is not a positive integer: ci suite timeout")
    return out

def cmd_matrix(ci: dict) -> int:
    bad = matrix_violations(ci)
    if bad:
        print("\n".join(bad), file=sys.stderr)
        return 1
    tm = ci["tier_matrix"]
    inc = [{"tier": t, "timeout_minutes": tm["timeout_minutes"][t]} for t in tm["order"]]
    print(json.dumps({"include": inc}, separators=(",", ":")))
    return 0

def cmd_check(root: str, ci: dict) -> int:
    viol = list(matrix_violations(ci))
    reg = _registered(root, ci)
    exempt = ci.get("exempt") or {}

    for path, tier in sorted(reg.items()):
        if not os.path.isfile(os.path.join(root, path)):
            viol.append(f"[ci.tiers].{tier} lists {path}, which does not exist")

    listed = {}
    for tier, paths in (ci.get("tiers") or {}).items():
        for p in paths:
            if p in listed:
                viol.append(f"{p} is registered in both {listed[p]} and {tier}")
            listed[p] = tier

    for name, spec in sorted((ci.get("globs") or {}).items()):
        d, pat = spec.get("dir", ""), spec.get("glob", "*")
        if not os.path.isdir(os.path.join(root, d)):
            viol.append(f"[ci.globs.{name}] dir '{d}' is not a directory -- a"
                        " renamed dir registers zero suites and says nothing")
        elif not _glob_members(root, spec):
            viol.append(f"[ci.globs.{name}] '{d}/{pat}' matches no file -- an"
                        " empty glob removes every suite it used to supply"
                        " without moving a count anything watches")
        if spec.get("skip") and not str(spec.get("skip_reason") or "").strip():
            viol.append(f"[ci.globs.{name}] skips {len(spec['skip'])} suite(s)"
                        " with no skip_reason -- a skip is an exemption")
        for fn in spec.get("skip") or ():
            if not (fnmatch.fnmatchcase(fn, pat)
                    and os.path.isfile(os.path.join(root, d, fn))):
                viol.append(f"[ci.globs.{name}] skip '{fn}' names no {d}/{pat}"
                            " file -- a stale skip would silently exempt the"
                            " next suite given that name")

    # A runner is exempt from the tiers because it EXECUTES them. One that never
    # reads the registry is not a harness, it is a suite parked out of reach of
    # both the tiers and the exemption ratchet.
    runners = set(ci.get("runners") or ())
    for path in sorted(runners):
        full = os.path.join(root, path)
        if not os.path.isfile(full):
            viol.append(f"[ci].runners lists {path}, which does not exist")
        elif "ci-suites.py" not in Path(full).read_text(encoding="utf-8", errors="replace"):
            viol.append(f"[ci].runners {path} never reads the suite registry, so"
                        " it is not a harness -- a suite listed here runs nowhere"
                        " and never touches [ci].max_exempt_suites")

    # Helpers take arguments from a registered suite. Restrict their namespace
    # and require a live owner so this cannot become an exemption for new suites.
    helpers = ci.get("fixture_helpers") or {}
    for path, owner in sorted(helpers.items()):
        if (not path.startswith("tests/fixtures/") or ".." in Path(path).parts
                or Path(path).name.startswith(("test-", "test_"))):
            viol.append(f"[ci.fixture_helpers] {path} is not a fixture helper")
        if not os.path.isfile(os.path.join(root, path)):
            viol.append(f"[ci.fixture_helpers] {path} does not exist")
        if owner not in reg:
            viol.append(f"[ci.fixture_helpers] {path} owner {owner} runs in no tier")
        if path in reg or path in exempt or path in runners:
            viol.append(f"[ci.fixture_helpers] {path} has conflicting classifications")

    try:
        suites = _tracked(root)
    except GitUnavailable as exc:
        suites = []
        viol.append(f"cannot enumerate tracked suites: {exc}")
    for path in suites:
        if path in reg or path in exempt or path in runners or path in helpers:
            continue
        viol.append(f"{path} is tracked but runs in no tier and is not exempt")

    for path, who in sorted(_claims(root, ci).items()):
        if len(who) > 1:
            viol.append(f"{path} is claimed by {len(who)} tiers/globs"
                        f" ({', '.join(who)}) -- it must be claimed exactly once")
    unclaimed = ci.get("unclaimed") or {}
    try:
        outside = _outside_scan(root, suites)
    except GitUnavailable as exc:
        outside = []
        viol.append(f"cannot enumerate test files: {exc}")
    for path in outside:
        if path in reg or path in exempt or path in runners or path in helpers:
            if path in unclaimed:
                viol.append(f"[ci.unclaimed] {path} is now claimed; remove the entry")
        elif path not in unclaimed:
            viol.append(f"{path} is a tracked test file that no tier or glob claims"
                        " and is not in [ci.exempt] or [ci.unclaimed]")
    for path, reason in sorted(unclaimed.items()):
        if path not in outside:
            viol.append(f"[ci.unclaimed] {path} is not a tracked test file outside the scan; stale entry")
        if not str(reason).strip():
            viol.append(f"[ci.unclaimed] {path} carries no reason")
    cap = ci.get("max_unclaimed_suites")
    if cap is None:
        viol.append("[ci] has no max_unclaimed_suites -- an absent ceiling is a broken ratchet")
    elif len(unclaimed) > int(cap):
        viol.append(f"unclaimed test files {len(unclaimed)} > ceiling {cap}")

    for path, reason in sorted(exempt.items()):
        if not str(reason).strip():
            viol.append(f"[ci.exempt] {path} carries no reason")
        elif not re.search(r"\btask_\d+\b", str(reason)):
            viol.append(f"[ci.exempt] {path} names no owning task_NNNN -- an"
                        " exemption is temporary, so its reason must name the"
                        " task that returns it to a tier or retires it")
        if path in reg:
            viol.append(f"{path} is both exempt and registered in {reg[path]}")

    tiers = sorted(ci.get("tiers") or {})
    for wf in (".github/workflows/mios-ci.yml", ".forgejo/workflows/build-mios.yml"):
        full = os.path.join(root, wf)
        if not os.path.isfile(full):
            viol.append(f"{wf} is missing -- both publishers must run the tiers")
            continue
        body = Path(full).read_text(encoding="utf-8", errors="replace")
        cmds = _live_run_commands(body)
        if not cmds:
            viol.append(f"{wf} has no live 'run:' step at all -- parity is read"
                        " off executed commands, not off the file's text")
        ran = {m.group(1).strip("'\"") for c in cmds for m in _INVOKE.finditer(c)}
        for tier in tiers:
            if tier not in ran:
                viol.append(f"{wf} never runs the '{tier}' tier")

    skips = ci.get("tool_skips") or {}
    for path, reason in sorted(skips.items()):
        if path not in reg:
            viol.append(f"[ci.tool_skips] {path} runs in no tier -- only a registered suite may skip")
        if not str(reason).strip():
            viol.append(f"[ci.tool_skips] {path} names no missing tool")
    if len(skips) > int(ci.get("max_tool_skips") or 0):
        viol.append(f"tool-skipping suites {len(skips)} > ceiling {ci.get('max_tool_skips') or 0}")

    # Restore the provisioning and image contracts alongside suite coverage.
    # A registered tier cannot run when the runner's dependency exporter broke.
    for option in ("--dnf-repos", "--dnf-options", "--dnf-packages", "--fedora-image"):
        try:
            fedora_arguments(root, ci, option)
        except (OSError, ValueError, TypeError) as exc:
            viol.append(f"{option}: {exc}")
    fedora = ci.get("fedora")
    if isinstance(fedora, dict):
        wf = os.path.join(root, ".github/workflows/mios-ci.yml")
        body = Path(wf).read_text(encoding="utf-8") if os.path.isfile(wf) else ""
        viol.extend(dnf_options_violations(fedora, body))
    want = fedora.get("image") if isinstance(fedora, dict) else None
    if want:
        wf = os.path.join(root, ".github/workflows/mios-ci.yml")
        body = Path(wf).read_text(encoding="utf-8") if os.path.isfile(wf) else ""
        job = re.search(r"^  drift-gate:\n(.*?)(?=^  \S|\Z)", body, re.M | re.S)
        got = re.search(r"^    container:\s*\n\s+image:\s*(\S+)",
                        job.group(1), re.M) if job else None
        if not got or got.group(1).strip("'\"") != want:
            viol.append("drift-gate container differs from [ci.fedora].image")
    # main() reads [ci] from this same file, so on the real gate path it exists;
    # only a unit fixture handing cmd_check a bare [ci] dict lacks it.
    if os.path.isfile(os.path.join(root, "usr/share/mios/mios.toml")):
        viol.extend(devcontainer_check(root))

    if suite_timeout(ci) is None:
        viol.append("[ci].suite_timeout_s must be a positive integer -- without it"
                    " one hung suite wedges the whole tier")

    viol.extend(job_timeout_violations(root, ci))

    ceiling = ci.get("max_exempt_suites")
    if ceiling is None:
        viol.append("[ci] has no max_exempt_suites -- an absent ceiling is a broken"
                    " ratchet, not an open one")
    elif len(exempt) > int(ceiling):
        viol.append(f"exempt suites {len(exempt)} > ceiling {ceiling}")

    print("\n".join(viol))
    if not viol:
        print(f"[ci-suites] {len(reg)} suite(s) registered across "
              f"{len(set(reg.values()))} tier(s); {len(exempt)}/{ceiling} exempt",
              file=sys.stderr)
    return 1 if viol else 0

# The dev container IS the MiOS core image plus container wiring, so anything
# that would make it a different image is refused: a second stage, a FROM other
# than the ARG, an ARG default (the base is the SSOT's, given by the caller), a
# file brought in from the build context, or a RUN that installs a package,
# toolchain or payload. A component the devcontainer lacks belongs in the OS
# pipeline instead. Its base is the IDE's base ([ide].base_ref_key in every
# devcontainer.json, [ide].base_local_key in the local build): one core image.
DEV_CONTAINERFILE = ".devcontainer/Containerfile"
_DEV_INSTALL = re.compile(
    r"\b(?:dnf5?|microdnf|yum|apt-get|apt|apk|zypper|rpm-ostree|flatpak)\s+(?:-\S+\s+)*"
    r"(?:install|in|reinstall|upgrade|update|groupinstall|add)\b"
    r"|\brpm\s+-[A-Za-z]*[iUF]"
    r"|\bpip[0-9.]*\s+install\b|-m\s+pip\s+install\b|\b(?:pipx|uv\s+tool|uv\s+pip)\s+install\b"
    r"|\b(?:npm|pnpm|yarn|bun)\s+(?:install|i|ci|add)\b"
    r"|\brustup(?:-init)?\b|\bcargo\s+(?:install|build)\b"
    r"|\b(?:curl|wget)\b|\bgit\s+clone\b"
    r"|\bmios-mcp-server\b|\b[0-9]{2}-[a-z0-9-]+\.sh\b")


def devcontainer_violations(text: str) -> list:
    """Every way `text` (a dev Containerfile) stops being the caller's base plus wiring."""
    logical, buf = [], ""
    for raw in text.splitlines():
        line = raw.strip()
        if not buf and (not line or line.startswith("#")):
            continue
        if buf and line.startswith("#"):
            continue  # a comment inside a continued instruction
        if line.endswith("\\"):
            buf += line[:-1] + " "
            continue
        logical.append(buf + line)
        buf = ""
    if buf:
        logical.append(buf)
    viol = []
    froms = [i for i, ln in enumerate(logical) if ln.split(None, 1)[0].upper() == "FROM"]
    if len(froms) != 1:
        viol.append(f"devcontainer Containerfile has {len(froms)} FROM lines; it must be one stage, FROM ${{MIOS_IMAGE_REF}}")
    elif logical[froms[0]].split()[1:] != ["${MIOS_IMAGE_REF}"]:
        viol.append(f"devcontainer {logical[froms[0]]!r} is not FROM ${{MIOS_IMAGE_REF}}")
    first = froms[0] if froms else len(logical)
    args = [ln for ln in logical[:first] if re.match(r"ARG\s+MIOS_IMAGE_REF(?:=|\s|$)", ln, re.I)]
    if not args:
        viol.append("devcontainer declares no ARG MIOS_IMAGE_REF before FROM")
    for ln in args:
        if "=" in ln:
            default = ln.split("=", 1)[1].strip().strip("'\"")
            viol.append(f"devcontainer ARG MIOS_IMAGE_REF carries the default {default!r}; the base is"
                        f" [image].core_ref, given by the caller, never a literal in this file")
    for ln in logical:
        op = ln.split(None, 1)[0].upper()
        if op in ("COPY", "ADD"):
            viol.append(f"devcontainer brings files into the image ({ln[:60]!r}); it adds only wiring")
        elif op == "RUN":
            hit = _DEV_INSTALL.search(ln)
            if hit:
                viol.append(f"devcontainer RUN installs {hit.group(0)!r}; install it in the OS image pipeline")
    return viol


def _ssot_at(data: dict, dotted):
    """The value at a dotted SSOT key, or None."""
    node = data
    for part in str(dotted or "").split("."):
        node = node.get(part) if isinstance(node, dict) else None
    return node


def image_repository(ref: str) -> str:
    """The repository of an OCI reference: `ref` without its digest or tag."""
    name = ref.split("@", 1)[0]
    head, sep, tail = name.rpartition(":")
    return head if sep and "/" not in tail else name


def image_release_violations(image: dict, dev_default=None) -> list:
    """[image].ref, and the dev Containerfile's ARG default, must pull a released image.

    During a registry migration [image].name is the publication target and may
    not exist yet; a consumer pointed at it fails before any step runs (the dev
    container dies at FROM and opens in a recovery container). [image].released
    records which repositories are published and verified, so moving the
    consumer to a new owner is an explicit, reviewed SSOT edit.
    """
    released = image.get("released")
    if not isinstance(released, list) or not released or not all(isinstance(r, str) and r for r in released):
        return ["[image].released must list the published, verified repositories -- an absent"
                " release record is a broken gate, not an open one"]
    viol = []
    target = image.get("name")
    for label, ref in (("[image].ref", image.get("ref")),
                       (f"{DEV_CONTAINERFILE} MIOS_IMAGE_REF", dev_default)):
        if ref is None and label != "[image].ref":
            continue
        repo = image_repository(ref or "")
        if repo in released:
            continue
        why = (f"it is the publication target [image].name {target!r}, which is not yet released"
               if repo == target else "that repository is not in [image].released")
        viol.append(f"{label} {ref!r} does not pull a released image: {why}; consume a"
                    f" repository in [image].released {released!r} until the new image is"
                    f" published and verified")
    return viol


def devcontainer_arg_default(text: str):
    """The dev Containerfile's `ARG MIOS_IMAGE_REF=` default, or None."""
    for raw in text.splitlines():
        m = re.match(r"\s*ARG\s+MIOS_IMAGE_REF=(\S+)", raw, re.I)
        if m:
            return m.group(1).strip("'\"")
    return None


def devcontainer_check(root: str) -> list:
    """The repo's dev Containerfile and every devcontainer.json against the SSOT core image."""
    with open(os.path.join(root, "usr/share/mios/mios.toml"), "rb") as fh:
        data = tomllib.load(fh)
    ide = data.get("ide") or {}
    ref_key, local_key = ide.get("base_ref_key"), ide.get("base_local_key")
    core_ref = _ssot_at(data, ref_key)
    if not core_ref or not _ssot_at(data, local_key):
        return ["[ide].base_ref_key / base_local_key do not resolve -- the dev container has no core image to be"]
    path = os.path.join(root, DEV_CONTAINERFILE)
    if not os.path.isfile(path):
        return [f"{DEV_CONTAINERFILE} is missing"]
    viol = devcontainer_violations(Path(path).read_text(encoding="utf-8"))
    viol.extend(image_release_violations(data.get("image") or {}, core_ref))
    images = (data.get("build") or {}).get("images") or {}
    dev_arg = ((images.get("devcontainer") or {}).get("build_args") or {}).get("MIOS_IMAGE_REF")
    if dev_arg != local_key:
        viol.append(f"[build.images.devcontainer].build_args.MIOS_IMAGE_REF {dev_arg!r} is not the local"
                    f" core build ([ide].base_local_key = {local_key!r}): a local dev build would not"
                    f" layer on the core image")
    dot = data.get("dotfiles") or {}
    dc = dot.get("devcontainer") or {}
    if dc.get("image_key") != ref_key:
        viol.append(f"[dotfiles.devcontainer].image_key {dc.get('image_key')!r} is not the core image"
                    f" reference ([ide].base_ref_key = {ref_key!r})")
    built = [r for r in (dot.get("vscode") or {}).get("client_portable_surfaces") or []
             if os.path.basename(r) == "devcontainer.json"]
    for rel, kind in [(r, "build") for r in built] + [(r, "image") for r in dc.get("image_surfaces") or []]:
        try:
            doc = json.loads(Path(root, rel).read_text(encoding="utf-8"))
        except (OSError, ValueError) as exc:
            viol.append(f"{rel} cannot be read as JSON ({type(exc).__name__})")
            continue
        have = (((doc.get("build") or {}).get("args") or {}).get("MIOS_IMAGE_REF")
                if kind == "build" else doc.get("image"))
        where = "build.args.MIOS_IMAGE_REF" if kind == "build" else "image"
        if have != core_ref:
            viol.append(f"{rel} {where} {have!r} is not the core image {core_ref!r} ({ref_key})")
    return viol


WORKFLOW_DIR = ".github/workflows"
_JOBS = re.compile(r"^jobs:[ \t]*(?:#.*)?$")
_JOB = re.compile(r"^  ([A-Za-z0-9_-]+):[ \t]*(?:#.*)?$")
_JOB_KEY = re.compile(r"^    ([A-Za-z0-9_-]+):[ \t]*(.*?)[ \t]*(?:#.*)?$")


def workflow_jobs(text: str) -> dict:
    """{job: {key: value}} for the direct keys of every job under `jobs:`.

    Line-based, so the gate needs no YAML library on the runner: a job is a
    two-space key under the column-0 `jobs:`, and its own keys sit at four
    spaces. A step-level `timeout-minutes` (deeper) never counts for the job.
    """
    jobs, current, inside = {}, None, False
    for line in text.splitlines():
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        if not line.startswith(" "):
            inside, current = bool(_JOBS.match(line)), None
            continue
        if not inside:
            continue
        m = _JOB.match(line)
        if m:
            current = jobs.setdefault(m.group(1), {})
            continue
        m = _JOB_KEY.match(line)
        if m and current is not None:
            current[m.group(1)] = m.group(2).strip("'\"")
    return jobs


def job_timeout_violations(root: str, ci: dict) -> list:
    """Every workflow job carries timeout-minutes equal to [ci.job_timeout_minutes].

    Without a job-level limit a hung job holds its runner for GitHub's six-hour
    default. A job that calls a reusable workflow (`uses:`) cannot take the key;
    the called workflow's own jobs carry it instead.
    """
    viol = []
    table = ci.get("job_timeout_minutes")
    if not isinstance(table, dict) or not table:
        return ["[ci.job_timeout_minutes] is missing -- every workflow job needs"
                " a timeout from the SSOT, not GitHub's 360-minute default"]
    for job, value in sorted(table.items()):
        if not isinstance(value, int) or isinstance(value, bool) or value <= 0:
            viol.append(f"[ci.job_timeout_minutes].{job} must be a positive integer")
    smoke = (ci.get("smoke") or {}).get("build_timeout_minutes")
    if isinstance(smoke, int) and isinstance(table.get("smoke-test"), int) \
            and table["smoke-test"] <= smoke:
        viol.append("[ci.job_timeout_minutes].smoke-test must exceed"
                    f" [ci.smoke].build_timeout_minutes ({smoke}) so the cache"
                    " store steps still run after the build step stops")
    seen = set()
    wdir = os.path.join(root, WORKFLOW_DIR)
    files = sorted(f for f in os.listdir(wdir) if f.endswith((".yml", ".yaml"))) \
        if os.path.isdir(wdir) else []
    for fn in files:
        wf = f"{WORKFLOW_DIR}/{fn}"
        jobs = workflow_jobs(Path(wdir, fn).read_text(encoding="utf-8", errors="replace"))
        if not jobs:
            viol.append(f"{wf} declares no job the timeout gate can read")
        for job, keys in sorted(jobs.items()):
            if "uses" in keys:
                if "timeout-minutes" in keys:
                    viol.append(f"{wf} job '{job}' calls a reusable workflow and"
                                " cannot take timeout-minutes")
                continue
            seen.add(job)
            got = keys.get("timeout-minutes")
            want = table.get(job)
            if got is None:
                viol.append(f"{wf} job '{job}' has no timeout-minutes -- a hung"
                            " job burns GitHub's 360-minute default")
            if want is None:
                viol.append(f"{wf} job '{job}' is not in [ci.job_timeout_minutes]")
            elif got is not None and got != str(want):
                viol.append(f"{wf} job '{job}' timeout-minutes {got} differs from"
                            f" [ci.job_timeout_minutes].{job} = {want}")
    for job in sorted(set(table) - seen):
        viol.append(f"[ci.job_timeout_minutes].{job} names no workflow job")
    return viol


def suite_timeout(ci: dict):
    """[ci].suite_timeout_s as a positive int, else None (bool is not a count)."""
    v = ci.get("suite_timeout_s")
    return v if isinstance(v, int) and not isinstance(v, bool) and v > 0 else None

def cmd_tag_plan(root: str, date: str = "") -> int:
    """Print the image tags CI publishes, from [image.streams]; fail if a stream is missing."""
    import datetime
    with open(os.path.join(root, "usr/share/mios/mios.toml"), "rb") as fh:
        st = ((tomllib.load(fh).get("image") or {}).get("streams")) or {}
    missing = [k for k in ("testing", "stable", "dated") if not isinstance(st.get(k), dict) or not st[k].get("tag")]
    if missing:
        print(f"[image.streams] lacks {', '.join(missing)}: the tag plan needs testing, stable and dated streams", file=sys.stderr)
        return 1
    day = date or datetime.datetime.now(datetime.timezone.utc).strftime(st.get("dated_format") or "%Y%m%d")
    for k in ("testing", "stable", "dated"):
        print(st[k]["tag"].replace("{date}", day))
    return 0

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
    if "--matrix" in argv:
        return cmd_matrix(ci)
    if "--tag-plan" in argv:
        rest = [a for a in argv if a != "--tag-plan"]
        return cmd_tag_plan(root, rest[0] if rest else "")
    if "--check" in argv:
        return cmd_check(root, ci)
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
    if "--suite-timeout" in argv:
        t = suite_timeout(ci)
        if t is None:
            print("[ci].suite_timeout_s is absent or not a positive integer", file=sys.stderr)
            return 1
        print(t)
        return 0
    if "--tool-skips" in argv:
        print("\n".join(sorted(ci.get("tool_skips") or {})))
        return 0
    for i, a in enumerate(argv):
        if a == "--tier" and i + 1 < len(argv):
            return cmd_list(root, ci, argv[i + 1])
        if a.startswith("--tier="):
            return cmd_list(root, ci, a.split("=", 1)[1])
    print("usage: ci-suites.py --tier <name> | --matrix | --check | --python-packages | --dnf-repos | --dnf-options | --dnf-packages | --fedora-image | --tag-plan [YYYYMMDD] | --tool-skips | --suite-timeout | --require-cpus <allocation> | --require-host-cpus",
          file=sys.stderr)
    return 2

if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
