#!/usr/bin/env python3
# AI-hint: Opt-in gate: resolve every registry image of [build.bake].core to a digest, record them in the SBOM.
# AI-doc: ADR.md (ADR-0003: digests are resolved at build, never hand-pinned)
"""Prove the bake plan against a real registry resolution (task 2278).

generate-bake-plan --check proves each core image is referenced and resolves against the SSOT; this
proves the reference EXISTS: `skopeo inspect` yields a sha256 manifest digest for each registry image
(localhost/* is built locally and is reported, never resolved), and the pairs are written to the SBOM
table. Every knob is [build.bake.registry_proof] in mios.toml.

  not opted in           -> loud SKIPPED banner, exit 0 (exit 1 under MIOS_DRIFT_REQUIRE_TOOLS=1)
  skopeo / network gone  -> loud SKIPPED banner, exit 0 (exit 1 under MIOS_DRIFT_REQUIRE_TOOLS=1)
  an image has no digest -> FAIL, exit 1, always (the registry answered: it cannot be pulled)
"""
import argparse, os, re, shutil, subprocess, sys, tempfile, tomllib

DIGEST = re.compile(r"^sha256:[0-9a-f]{64}$")


def say(msg):
    sys.stderr.write(msg + "\n")


def load(root):
    with open(os.path.join(root, "usr/share/mios/mios.toml"), "rb") as fh:
        bake = tomllib.load(fh).get("build", {}).get("bake", {})
    return bake.get("core", []), bake.get("registry_proof", {})


def floating(cfg, img):
    """A :latest the registry never published resolves through the bound-image bake's own policy resolver."""
    res = cfg.get("resolver", "")
    if res and os.access(res, os.X_OK):
        p = subprocess.run([res, "latest-image", img], capture_output=True, text=True)
        if p.returncode == 0 and p.stdout.strip():
            return p.stdout.strip()
    return img


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--root", default=os.environ.get("MIOS_DRIFT_ROOT") or os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
    ap.add_argument("--sbom", help="override the SBOM table path (default: [build.bake.registry_proof].sbom)")
    a = ap.parse_args(argv)
    core, cfg = load(a.root)
    require = os.environ.get("MIOS_DRIFT_REQUIRE_TOOLS") == "1"
    optin_env = cfg["optin_env"]

    def unavailable(why):
        if require:
            say(f"FAIL: bake registry proof cannot run: {why} (MIOS_DRIFT_REQUIRE_TOOLS=1)")
            return 1
        say(f"SKIPPED: bake registry proof NOT RUN: {why}. This is not a pass; no image was resolved.")
        return 0

    if os.environ.get(optin_env) != "1":
        return unavailable(f"opt-in {optin_env}=1 is not set")
    skopeo = shutil.which("skopeo")
    if not skopeo:
        return unavailable("skopeo is not installed")

    rows, failed, unreachable = [], [], []
    net = re.compile(cfg["network_error_regex"], re.I)
    for img in core:
        if img.split("/", 1)[0] == "localhost":
            say(f"[local] {img}: built in this pipeline, no registry digest")
            continue
        ref = floating(cfg, img)
        try:
            p = subprocess.run([skopeo, "inspect", "--format", "{{.Digest}}", "docker://" + ref],
                               capture_output=True, text=True, timeout=cfg["timeout_s"])
            rc, out, err = p.returncode, p.stdout.strip(), p.stderr.strip()
        except subprocess.TimeoutExpired:
            rc, out, err = 1, "", "timeout"
        if rc == 0 and DIGEST.match(out):
            rows.append((ref, out))
            say(f"[ ok ] {ref} {out}")
        elif rc != 0 and net.search(err):
            unreachable.append(img)
        else:
            failed.append(img)
            say(f"[FAIL] {img}: no verified sha256 digest ({(err or out)[:160]})")
    if unreachable and not rows and not failed:
        return unavailable(f"registry unreachable for all {len(unreachable)} image(s) (network absent?)")
    if unreachable:
        failed += unreachable
        say(f"[FAIL] registry unreachable for: {' '.join(unreachable)}")

    path = a.sbom or os.path.join(a.root, cfg["sbom"])
    os.makedirs(os.path.dirname(path), exist_ok=True)
    fd, tmp = tempfile.mkstemp(dir=os.path.dirname(path))
    with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as fh:
        fh.write("image\tdigest\n" + "".join(f"{i}\t{d}\n" for i, d in rows))
    os.replace(tmp, path)
    say(f"bake registry proof: {len(rows)} resolved, {len(failed)} failed; SBOM {path}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
