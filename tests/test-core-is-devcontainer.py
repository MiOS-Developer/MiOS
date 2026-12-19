#!/usr/bin/env python3
# AI-hint: Proves the one-core-image shape from mios.toml alone: [profiles] puts every package section and phase in exactly one of the floor profile, [profiles.full.adds] (desktop, apps, users), the extras and the non-image sections, the full profile is the floor plus those additions and nothing else, and the devcontainer, every devcontainer.json and the Codespace take the core image reference with no literal of their own. `--plant NAME` applies one defect in memory and exits 1 naming it.
# AI-related: usr/share/mios/mios.toml, .devcontainer/Containerfile, .devcontainer/devcontainer.json, .devcontainer/codespaces/devcontainer.json, tools/ci-suites.py, src/mios-rs/mios-gate/src/profiles.rs
"""One core image (operator ruling 2026-12-19).

The devcontainer, the Codespace and the IDE run the core image; the full MiOS
image is that image plus the desktop, the apps and the users; extras and the
non-image sections are in neither. Every name below
is read from usr/share/mios/mios.toml: the floor profile, the default profile,
the kinds of addition, the image keys and the devcontainer surfaces.

    python3 tests/test-core-is-devcontainer.py            the tree, then every plant
    python3 tests/test-core-is-devcontainer.py --check    the tree only
    python3 tests/test-core-is-devcontainer.py --plant move-ai-section-to-full
"""
import argparse
import copy
import json
import os
import re
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SSOT = "usr/share/mios/mios.toml"
_MOVE = re.compile(r"^move-(.+)-(section|phase)-to-full$")


def at(data, dotted):
    """The value at a dotted SSOT key, or None."""
    node = data
    for part in str(dotted or "").split("."):
        node = node.get(part) if isinstance(node, dict) else None
    return node


def strings(value):
    return list(value) if isinstance(value, list) and all(isinstance(x, str) for x in value) else None


def load(root):
    """(ssot, files): the parsed SSOT and the text of every file the check reads."""
    root = Path(root)
    data = tomllib.loads((root / SSOT).read_text(encoding="utf-8"))
    dot = data.get("dotfiles") or {}
    built = [r for r in (dot.get("vscode") or {}).get("client_portable_surfaces") or []
             if os.path.basename(r) == "devcontainer.json"]
    images = strings((dot.get("devcontainer") or {}).get("image_surfaces")) or []
    recipe = at(data, "build.images.devcontainer.containerfile")
    files = {}
    for rel in built + images + ([recipe] if recipe else []):
        path = root / rel
        files[rel] = path.read_text(encoding="utf-8") if path.is_file() else None
    return data, files


def surfaces(data):
    """(built, image): the devcontainer.json files that build the recipe, and those that run an image."""
    dot = data.get("dotfiles") or {}
    built = [r for r in (dot.get("vscode") or {}).get("client_portable_surfaces") or []
             if os.path.basename(r) == "devcontainer.json"]
    return built, strings((dot.get("devcontainer") or {}).get("image_surfaces")) or []


def profile_findings(data):
    """Every way [profiles] stops being: core, plus the declared kinds of addition, is the full image."""
    out = []
    profiles = data.get("profiles") or {}
    tables = {k: v for k, v in profiles.items() if isinstance(v, dict)}
    floors = [k for k, v in tables.items() if v.get("floor") is True]
    default = profiles.get("default")
    if len(floors) != 1:
        return [f"[profiles] needs exactly one floor = true profile, found {floors}"]
    floor = floors[0]
    if default not in tables or default == floor:
        return [f"[profiles].default {default!r} must be a declared profile other than the floor {floor!r}"]
    core, full = tables[floor], tables[default]

    adds = full.get("adds") if isinstance(full.get("adds"), dict) else {}
    kinds = strings(adds.get("kinds")) or []
    if not kinds:
        out.append(f"[profiles.{default}.adds].kinds is missing or empty: the full image has no declared kind of addition")
    for name, table in adds.items():
        if isinstance(table, dict) and name not in kinds:
            out.append(f"[profiles.{default}.adds.{name}] is not a declared kind of addition "
                       f"([profiles.{default}.adds].kinds = {kinds}): the full image adds only those")

    # Groups outside both images, each one SSOT list: extras (off by default) and non-image sections.
    outside = {"section": [("extras_sections", "an extra"), ("non_image_sections", "a non-image section")],
               "phase": [("extras_phases", "an extra")]}
    registry = {
        "section": [k for k, v in (data.get("packages") or {}).items() if isinstance(v, dict)],
        "phase": [p.get("name") for p in at(data, "build.phases.list") or [] if isinstance(p, dict)],
    }
    keys = {"section": ("package_sections", "sections"), "phase": ("phases", "phases")}
    for what, (profile_key, adds_key) in keys.items():
        known = set(registry[what])
        owners = {}
        for name in strings(core.get(profile_key)) or []:
            owners.setdefault(name, []).append(f"[profiles.{floor}].{profile_key}")
        for kind in kinds:
            entry = adds.get(kind)
            listed = strings(entry.get(adds_key)) if isinstance(entry, dict) else None
            if listed is None:
                out.append(f"[profiles.{default}.adds.{kind}].{adds_key} is not a list of names")
                continue
            for name in listed:
                owners.setdefault(name, []).append(f"[profiles.{default}.adds.{kind}].{adds_key}")
        added = {n for n, where in owners.items() if any(".adds." in w for w in where)}
        for list_key, _label in outside[what]:
            listed = strings(profiles.get(list_key))
            if listed is None:
                out.append(f"[profiles].{list_key} is not a list of names")
                continue
            for name in listed:
                owners.setdefault(name, []).append(f"[profiles].{list_key}")
        # What the builder reads for the full image is its declared additions, no more and no less.
        selected = strings(full.get(profile_key)) or []
        for name in selected:
            if name not in added:
                out.append(f"{what} {name!r} is named by [profiles.{default}].{profile_key} itself: the full image "
                           f"adds only {kinds} ([profiles.{default}.adds]), and {name!r} is in none of them")
        for name in sorted(added - set(selected)):
            out.append(f"{what} {name!r} is a declared addition ({owners[name][0]}) that [profiles.{default}].{profile_key} "
                       f"does not select: the full image would be built without it")
        for name in sorted(owners):
            if name not in known:
                out.append(f"{what} {name!r} ({owners[name][0]}) is not a registered {what}")
            elif len(owners[name]) > 1:
                out.append(f"{what} {name!r} is claimed more than once: {', '.join(owners[name])}")
        for name in registry[what]:
            if name not in owners:
                out.append(f"{what} {name!r} is in no group: not in the core image ([profiles.{floor}].{profile_key}), not a "
                           f"declared addition of the full image ([profiles.{default}.adds]: {kinds}), not "
                           + " and not ".join(f"{label} ([profiles].{key})" for key, label in outside[what]))

    # A core section must not need a section only the full image has.
    core_sections = set(strings(core.get("package_sections")) or [])
    for name in sorted(core_sections):
        for dep in strings(at(data, f"packages.{name}.requires_sections")) or []:
            if dep not in core_sections:
                out.append(f"core section {name!r} requires section {dep!r}, which is outside the core image")

    for name, table in tables.items():
        if table.get("all"):
            out.append(f"[profiles.{name}].all selects every section and phase, the extras included: no image is everything")
    if strings(full.get("extends")) != [floor]:
        out.append(f"[profiles.{default}].extends {full.get('extends')!r} must be exactly [{floor!r}]: the full image is built on the core image")
    for name, table in tables.items():
        if name in (floor, default):
            continue
        own = [k for k in ("package_sections", "phases", "targets", "all") if table.get(k)]
        if strings(table.get("extends")) != [floor] or own:
            out.append(f"[profiles.{name}] must be an empty alias of {floor!r} (extends only it, no {', '.join(own) or 'selection'}): "
                       f"there is one core image")

    core_targets, full_targets = set(strings(core.get("targets")) or []), set(strings(full.get("targets")) or [])
    for kind in sorted(core_targets & full_targets):
        out.append(f"image kind {kind!r} is a target of both [profiles.{floor}] and [profiles.{default}]: one image serves it")
    for target in (at(data, "build.images") or {}):
        entry = at(data, f"build.images.{target}")
        if isinstance(entry, dict) and at(data, f"build.images.{target}.build_args.MIOS_IMAGE_REF") is not None \
                and target not in core_targets:
            out.append(f"image kind {target!r} ([build.images.{target}] layers on another image) is not a target of the "
                       f"core image [profiles.{floor}]")

    # Every list that names package sections names registered ones (a merged or renamed section leaves none behind).
    sections = set(registry["section"])
    naming = {"[bootstrap.linux].categories": at(data, "bootstrap.linux.categories"),
              "[ci.fedora].package_sets": at(data, "ci.fedora.package_sets")}
    for name in registry["section"]:
        for key in ("requires_sections", "sections"):
            listed = at(data, f"packages.{name}.{key}")
            if listed is not None:
                naming[f"[packages.{name}].{key}"] = listed
    for where, listed in naming.items():
        for name in strings(listed) or []:
            if name not in sections:
                out.append(f"{where} names section {name!r}, which is not a [packages] section")
    for name in (at(data, "testing.smoke_components.sections") or {}):
        if name not in sections:
            out.append(f"[testing.smoke_components.sections.{name}] names section {name!r}, which is not a [packages] section")

    # The login greeter belongs to the core image: the programs [desktop.greeter] names are core packages.
    core_packages = {pkg for name in core_sections for pkg in strings(at(data, f"packages.{name}.pkgs")) or []}
    for key in ("user", "compositor", "fallback"):
        program = at(data, f"desktop.greeter.{key}")
        if isinstance(program, str) and program and program not in core_packages:
            out.append(f"greeter program {program!r} ([desktop.greeter].{key}) is in no core section: the core image "
                       f"would have no login greeter")

    baked = strings(at(data, "build.bake.core")) or []
    for image in strings(core.get("bake_images")) or []:
        if image not in baked:
            out.append(f"[profiles.{floor}].bake_images names {image!r}, which [build.bake].core does not build or pull")

    carriers = at(data, "build.toolchain.profiles")
    if carriers != [floor]:
        out.append(f"[build.toolchain].profiles {carriers!r} must be [{floor!r}]: the core image carries the toolchain")
    for name in (at(data, "testing.smoke_components.profiles") or {}):
        if name not in tables:
            out.append(f"[testing.smoke_components.profiles.{name}] names no declared profile")
    return out


def base_findings(data, files):
    """Every way a devcontainer stops running the SSOT core image reference."""
    out = []
    ref_key, local_key = at(data, "ide.base_ref_key"), at(data, "ide.base_local_key")
    core_ref, core_local = at(data, ref_key), at(data, local_key)
    full_ref, name = at(data, "image.ref"), at(data, "image.name")
    if not core_ref or not core_local:
        return ["[ide].base_ref_key / base_local_key do not resolve: there is no core image reference"]
    if core_ref == full_ref:
        out.append(f"{ref_key} equals [image].ref ({full_ref!r}): the core image has no reference of its own")
    if not str(core_ref).startswith(f"{name}:"):
        out.append(f"{ref_key} {core_ref!r} is not a tag of [image].name {name!r}")
    image_key = at(data, "dotfiles.devcontainer.image_key")
    if image_key != ref_key:
        out.append(f"[dotfiles.devcontainer].image_key {image_key!r} is not the core image reference key {ref_key!r}")
    arg = at(data, "build.images.devcontainer.build_args.MIOS_IMAGE_REF")
    if arg != local_key:
        out.append(f"[build.images.devcontainer].build_args.MIOS_IMAGE_REF {arg!r} is not the local core build key {local_key!r}")

    recipe = at(data, "build.images.devcontainer.containerfile")
    text = files.get(recipe)
    if text is None:
        out.append(f"{recipe} is missing")
    else:
        lines = [ln.strip() for ln in text.splitlines() if ln.strip() and not ln.strip().startswith("#")]
        froms = [ln for ln in lines if ln.split()[0].upper() == "FROM"]
        if [ln.split()[1:] for ln in froms] != [["${MIOS_IMAGE_REF}"]]:
            out.append(f"{recipe} must have one stage, FROM ${{MIOS_IMAGE_REF}}; it has {froms}")
        declared = [ln for ln in lines if re.match(r"ARG\s+MIOS_IMAGE_REF(?:=|\s|$)", ln, re.I)]
        if not declared:
            out.append(f"{recipe} declares no ARG MIOS_IMAGE_REF")
        for ln in declared:
            if "=" in ln:
                default = ln.split("=", 1)[1].strip().strip("'\"")
                out.append(f"{recipe} base is not the core reference: ARG MIOS_IMAGE_REF carries the literal default "
                           f"{default!r}; the base is {ref_key} ({core_ref!r}), given by the caller")
        for ln in lines:
            if "@sha256:" in ln or (name and str(name) in ln):
                out.append(f"{recipe} carries a registry reference of its own: {ln[:80]!r}")

    built, image = surfaces(data)
    for rel, kind in [(r, "build") for r in built] + [(r, "image") for r in image]:
        body = files.get(rel)
        if body is None:
            out.append(f"{rel} is missing")
            continue
        try:
            doc = json.loads(body)
        except ValueError:
            out.append(f"{rel} is not JSON")
            continue
        if kind == "build":
            have, where = at(doc, "build.args.MIOS_IMAGE_REF"), "build.args.MIOS_IMAGE_REF"
            if "image" in doc:
                out.append(f"{rel} names an image beside its build: {doc['image']!r}")
        else:
            have, where = doc.get("image"), "image"
            if "build" in doc:
                out.append(f"{rel} is an image surface with a build object: it runs the core image unchanged")
        if have != core_ref:
            out.append(f"{rel} base is not the core reference: {where} is {have!r}, {ref_key} is {core_ref!r}")
    return out


def findings(data, files):
    return profile_findings(data) + base_findings(data, files)


def plant(name, data, files):
    """Apply one named defect to the in-memory tree. Returns what a detecting finding must contain."""
    profiles = data["profiles"]
    floor = next(k for k, v in profiles.items() if isinstance(v, dict) and v.get("floor") is True)
    default = profiles["default"]
    built, image = surfaces(data)
    full_ref = at(data, "image.ref")
    moved = _MOVE.match(name)
    if moved:
        what, key = moved.group(1), ("package_sections" if moved.group(2) == "section" else "phases")
        if what not in profiles[floor].get(key, []):
            raise SystemExit(f"plant {name}: {what!r} is not in [profiles.{floor}].{key}, nothing to move")
        profiles[floor][key].remove(what)
        profiles[default].setdefault(key, []).append(what)
        return [repr(what), f"[profiles.{default}].{key}"]
    if name == "devcontainer-base-full":
        doc = json.loads(files[built[0]])
        doc["build"]["args"]["MIOS_IMAGE_REF"] = full_ref
        files[built[0]] = json.dumps(doc)
        return [built[0], "base is not the core reference", repr(full_ref)]
    if name == "codespace-base-foreign":
        doc = json.loads(files[image[0]])
        doc["image"] = f"{at(data, 'image.name')}-base@sha256:{'0' * 64}"
        files[image[0]] = json.dumps(doc)
        return [image[0], "base is not the core reference"]
    if name == "containerfile-default-literal":
        recipe = at(data, "build.images.devcontainer.containerfile")
        files[recipe] = re.sub(r"(?m)^ARG MIOS_IMAGE_REF\s*$", f"ARG MIOS_IMAGE_REF={full_ref}", files[recipe])
        return [recipe, "base is not the core reference", repr(full_ref)]
    if name == "full-adds-other-kind":
        # A section of the core image handed to the full image under a kind the ruling does not allow.
        section = next(s for s in profiles[floor]["package_sections"]
                       if not at(data, f"packages.{s}.requires_sections"))
        profiles[floor]["package_sections"].remove(section)
        profiles[default]["adds"]["planted-kind"] = {"sections": [section], "phases": []}
        return ["[profiles.%s.adds.planted-kind]" % default, "is not a declared kind of addition"]
    if name == "section-in-no-group":
        gone = profiles[floor]["package_sections"].pop()
        return [repr(gone), "is in no group"]
    if name == "extra-in-the-full-image":
        extra = profiles["extras_sections"][0]
        profiles[default].setdefault("package_sections", []).append(extra)
        return [repr(extra), f"[profiles.{default}].package_sections itself"]
    if name == "full-selects-everything":
        profiles[default]["all"] = True
        return [f"[profiles.{default}].all", "no image is everything"]
    if name == "addition-not-selected":
        gone = profiles[default]["phases"].pop()
        return [repr(gone), "would be built without it"]
    if name == "list-names-merged-section":
        data["bootstrap"]["linux"]["categories"].append("planted-merged-section")
        return ["[bootstrap.linux].categories", "'planted-merged-section'", "is not a [packages] section"]
    if name == "greeter-leaves-core":
        program = at(data, "desktop.greeter.compositor")
        holder = next(s for s in profiles[floor]["package_sections"]
                      if program in (strings(at(data, f"packages.{s}.pkgs")) or []))
        data["packages"][holder]["pkgs"].remove(program)
        return [repr(program), "would have no login greeter"]
    if name == "core-bakes-unknown-image":
        profiles[floor].setdefault("bake_images", []).append("registry.invalid/planted:latest")
        return ["'registry.invalid/planted:latest'", "[build.bake].core does not build or pull"]
    if name == "dev-profile-selects":
        other = next((k for k, v in profiles.items() if isinstance(v, dict) and k not in (floor, default)), None)
        if other is None:
            profiles[other := "planted-alias"] = {"extends": [floor]}
        profiles[other]["package_sections"] = [profiles[floor]["package_sections"][0]]
        return [f"[profiles.{other}]", "must be an empty alias"]
    raise SystemExit(f"unknown plant {name!r}; known: {', '.join(PLANTS)}, move-<name>-section-to-full, move-<name>-phase-to-full")


PLANTS = ["move-ai-section-to-full", "devcontainer-base-full", "codespace-base-foreign",
          "containerfile-default-literal", "full-adds-other-kind", "section-in-no-group",
          "extra-in-the-full-image", "full-selects-everything", "addition-not-selected", "core-bakes-unknown-image",
          "list-names-merged-section", "greeter-leaves-core",
          "dev-profile-selects"]


def run_plant(name, root):
    data, files = load(root)
    needles = plant(name, data, files)
    found = findings(data, files)
    hits = [f for f in found if all(n in f for n in needles)]
    return found, hits, needles


def main(argv):
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--root", default=str(ROOT))
    ap.add_argument("--check", action="store_true", help="check the tree only, without the plants")
    ap.add_argument("--plant", metavar="NAME", help="apply one defect in memory; exit 1 naming it")
    args = ap.parse_args(argv)

    if args.plant:
        found, _hits, _needles = run_plant(args.plant, args.root)
        for f in found:
            print(f"[core-is-devcontainer] FAIL ({args.plant}): {f}", file=sys.stderr)
        if not found:
            print(f"[core-is-devcontainer] plant {args.plant} was NOT detected", file=sys.stderr)
        return 1 if found else 0

    data, files = load(args.root)
    found = findings(copy.deepcopy(data), dict(files))
    for f in found:
        print(f"[core-is-devcontainer] FAIL: {f}", file=sys.stderr)
    if found:
        return 1
    floor = next(k for k, v in data["profiles"].items() if isinstance(v, dict) and v.get("floor") is True)
    default = data["profiles"]["default"]
    kinds = data["profiles"][default]["adds"]["kinds"]
    print(f"[core-is-devcontainer] {default} = {floor} + {kinds}; every devcontainer runs {at(data, at(data, 'ide.base_ref_key'))}")
    if args.check:
        return 0
    bad = 0
    for name in PLANTS:
        found, hits, needles = run_plant(name, args.root)
        if hits:
            print(f"[core-is-devcontainer] plant {name}: detected ({hits[0][:110]})")
        else:
            bad += 1
            print(f"[core-is-devcontainer] FAIL: plant {name} was not named (wanted {needles}); got {found}", file=sys.stderr)
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
