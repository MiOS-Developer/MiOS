<!-- AI-hint: How to derive a re-rooted, upload-ready skills package (skills/, tools/catalog, context/) from the published SKILLS archive, which mios-gen skills-archive packs from the authoritative skill trees.
     AI-related: SKILLS/README.md, SKILLS/MANIFEST.json, SKILLS/mios-global-skills.tar.gz, tools/native/mios-gen/src/main.rs (skills-archive), tools/manifest.json -->
# Skills package (derived, never committed)

`SKILLS/mios-global-skills.tar.gz` is the published, checksummed archive of
the global MiOS skills. `mios-gen skills-archive` packs it from the
authoritative trees that `SKILLS/MANIFEST.json` names in `source_files`
(`/.agents/skills`, the MiOS CI/CD plugin skill, `/usr/share/mios/hermes/skills`,
the procedure catalog `/usr/share/mios/skills`, and the context contracts).
The repository tracks no copy of those files under `SKILLS/`; only the
README, the inventory, the archive and its checksum. Inside the archive,
under `SKILLS/`: 16 instruction skills (`definitions/<name>/SKILL.md` plus
supporting files), the 12 typed procedure definitions (`catalog/*.json`),
the coordination and MCP context contracts (`context/`), `LICENSE`,
`README.md`, `MANIFEST.json` and `SHA256SUMS`. See `SKILLS/README.md` for
the detached download and install steps.

Some skill consumers that read the Agent Skills format (`<name>/SKILL.md` with
`name:` and `description:` frontmatter) expect a flatter layout with the
skills under `skills/`. That package is a **build output**: build it locally
from the archive when you need it. Do not commit it; the repository root is
allowlist-only in `.gitignore`, and a second derived archive duplicates
content that is already published.

## Build the re-rooted package

Run from the repository root. Verify the archive first; the output goes to a
fresh directory outside the checkout.

```sh
mios-gen skills-archive --root . --check
out="${XDG_CACHE_HOME:-$HOME/.cache}/mios/skills-package/$(git rev-parse --short HEAD)"
pkg="$out/mios-skills"
test ! -e "$pkg" || { echo "already built: $pkg" >&2; exit 1; }
mkdir -p "$out/extract" "$pkg/tools"
tar -xzf SKILLS/mios-global-skills.tar.gz -C "$out/extract"
(cd "$out/extract/SKILLS" && sha256sum -c --quiet SHA256SUMS)
cp -a "$out/extract/SKILLS/definitions" "$pkg/skills"
cp -a "$out/extract/SKILLS/catalog" "$pkg/tools/catalog"
cp -a tools/manifest.json "$pkg/tools/manifest.json"
cp -a "$out/extract/SKILLS/context" "$out/extract/SKILLS/MANIFEST.json" "$out/extract/SKILLS/SHA256SUMS" "$pkg/"
(cd "$out" && zip -qr mios-skills.zip mios-skills && sha256sum mios-skills.zip > mios-skills.zip.sha256)
```

Layout of the result:

| Path | Source (in the archive) | Content |
|---|---|---|
| `skills/<name>/` | `SKILLS/definitions/<name>/` | one self-contained instruction skill per folder |
| `tools/catalog/*.json` | `SKILLS/catalog/` | MiOS agent-pipe procedure definitions (not SKILL.md skills) |
| `tools/manifest.json` | `tools/manifest.json` (repository) | knowledge index of the repository `tools/` scripts |
| `context/` | `SKILLS/context/` | coordination and MCP contracts, reference only |
| `MANIFEST.json`, `SHA256SUMS` | `SKILLS/` | provenance and checksums |

## Notes

- `SHA256SUMS` paths are relative to the archive's `SKILLS/` directory, not
  to the re-rooted package. Verify the extracted archive (as above) before
  building, not the package.
- After a skill source changes, run `mios-gen skills-archive --root .` to
  repack; `--check` (and `src/mios-rs/mios-tests/src/units_and_boot/changes_and_git.rs`) fail until
  you do.
- The procedure definitions need a running MiOS runtime; on a MiOS host
  they are imported with `mios-skills import --source <dir>`. A consumer
  that only reads SKILL.md folders treats them as reference data.
- Upload each `skills/<name>/` folder as one skill. Use the frontmatter
  `name` and `description` for the consumer's name and description fields.
- `context/` changes no host policy when installed elsewhere.
