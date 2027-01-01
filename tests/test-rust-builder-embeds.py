#!/usr/bin/env python3
# AI-hint: Gate that every file a shipped Rust binary embeds at compile time (include_str!/include_bytes!) is copied into the Containerfile rust-builder stage, so the image build cannot fail on a file that only the repo has.
# AI-related: Containerfile, tools/native, src/mios-rs, automation/55-native-build.sh
"""The rust-builder stage sees only what its COPY lines bring in.

A non-test include_str!/include_bytes! of a repo file outside those COPY sources
compiles in the repo and fails in the image build ("couldn't read ... No such
file"), as it did for mios-gen's k3s manifest template and fleet RPM key.
"""
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CONTAINERFILE = ROOT / "Containerfile"
CRATE_ROOTS = ("src/mios-rs", "tools/native")
INCLUDE = re.compile(r'include_(?:str|bytes)!\(\s*"([^"]+)"\s*\)')


def builder_sources(text):
    """Repo-relative paths the rust-builder stage COPYs from the build context."""
    lines = text.splitlines()
    start = next(i for i, l in enumerate(lines) if re.match(r"FROM\s+\S+\s+AS\s+rust-builder\b", l))
    sources = []
    for line in lines[start + 1:]:
        if re.match(r"FROM\s", line):
            break
        m = re.match(r"COPY\s+(?!--from)(\S+)\s+/build/(\S+)", line)
        if m:
            src, dest = m.group(1).rstrip("/"), m.group(2).rstrip("/")
            if src != dest:
                raise AssertionError(f"rust-builder COPY {src} lands at /build/{dest}, not /build/{src}")
            sources.append(src)
    return sources


def shipped_embeds(root):
    """(source file, line, repo-relative embedded path) for every non-test embed."""
    out = []
    for crate_root in CRATE_ROOTS:
        for rs in sorted((root / crate_root).rglob("*.rs")):
            rel = rs.relative_to(root)
            parts = rel.parts
            if "target" in parts or "tests" in parts or "benches" in parts or "examples" in parts:
                continue
            text = rs.read_text(encoding="utf-8", errors="replace")
            # Everything after the first #[cfg(test)] is treated as test code: MiOS crates keep
            # their test module at the end of the file.
            cut = text.find("#[cfg(test)]")
            shipped = text if cut < 0 else text[:cut]
            for m in INCLUDE.finditer(shipped):
                target = (rs.parent / m.group(1)).resolve()
                try:
                    target_rel = target.relative_to(root.resolve())
                except ValueError:
                    continue
                line = shipped.count("\n", 0, m.start()) + 1
                out.append((str(rel), line, target_rel.as_posix()))
    return out


def uncovered(embeds, sources):
    return [
        (src, line, path)
        for src, line, path in embeds
        if not any(path == s or path.startswith(s + "/") for s in sources)
    ]


class RustBuilderEmbeds(unittest.TestCase):
    def test_every_shipped_embed_is_copied_into_rust_builder(self):
        sources = builder_sources(CONTAINERFILE.read_text(encoding="utf-8"))
        embeds = shipped_embeds(ROOT)
        self.assertTrue(embeds, "found no include_str!/include_bytes! at all; the scan is broken")
        missing = uncovered(embeds, sources)
        self.assertEqual(missing, [], "embedded files the rust-builder stage never COPYs: "
                         + ", ".join(f"{p} ({s}:{l})" for s, l, p in missing))

    def test_known_embeds_are_seen(self):
        paths = {p for _, _, p in shipped_embeds(ROOT)}
        self.assertIn("usr/share/mios/templates/k3s-manifest", paths)
        self.assertIn("usr/share/mios/pki/mios-local-fleet-rpm.asc", paths)

    # negative cases: the gate must refuse a stage that lacks a needed COPY
    def test_gate_refuses_a_missing_copy(self):
        text = CONTAINERFILE.read_text(encoding="utf-8")
        stripped = "\n".join(l for l in text.splitlines() if "k3s-manifest" not in l)
        missing = uncovered(shipped_embeds(ROOT), builder_sources(stripped))
        self.assertIn("usr/share/mios/templates/k3s-manifest", {p for _, _, p in missing})

    def test_directory_copy_covers_children(self):
        self.assertEqual(uncovered([("a.rs", 1, "tools/native/x/y.txt")], ["tools/native"]), [])
        self.assertEqual(len(uncovered([("a.rs", 1, "tools/nativex/y.txt")], ["tools/native"])), 1)


if __name__ == "__main__":
    unittest.main()
