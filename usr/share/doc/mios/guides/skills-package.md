<!-- AI-hint: How to derive a re-rooted, upload-ready skills package (skills/, tools/catalog, context/) from the tracked SKILLS/ export instead of committing a binary archive to the repository.
     AI-related: SKILLS/README.md, SKILLS/MANIFEST.json, SKILLS/SHA256SUMS, SKILLS/mios-global-skills.tar.gz, tools/manifest.json -->
# Skills package (derived, never committed)

`SKILLS/` is the tracked, checksummed export of the global MiOS skills:
16 instruction skills (`definitions/<name>/SKILL.md` plus supporting files),
the 12 typed procedure definitions (`catalog/*.json`), the coordination and
MCP context contracts (`context/`), `MANIFEST.json` (provenance, including the
source commit) and `SHA256SUMS`. `SKILLS/mios-global-skills.tar.gz` is the
standalone archive of the same payload; see `SKILLS/README.md` for the
detached download and install steps.

Some skill consumers that read the Agent Skills format (`<name>/SKILL.md` with
`name:` and `description:` frontmatter) expect a flatter layout with the
skills under `skills/`. That package is a **build output**: build it locally
from `SKILLS/` when you need it. Do not commit the archive; the repository
root is allowlist-only in `.gitignore`, and a derived binary at the root
duplicates content that is already tracked as text.

## Build the re-rooted package

Run from the repository root. The output goes to a fresh directory outside
the checkout.

```sh
out="${XDG_CACHE_HOME:-$HOME/.cache}/mios/skills-package/$(git rev-parse --short HEAD)"
pkg="$out/mios-skills"
test ! -e "$pkg" || { echo "already built: $pkg" >&2; exit 1; }
mkdir -p "$pkg/tools"
cp -a SKILLS/definitions "$pkg/skills"
cp -a SKILLS/catalog "$pkg/tools/catalog"
cp -a tools/manifest.json "$pkg/tools/manifest.json"
cp -a SKILLS/context SKILLS/MANIFEST.json SKILLS/SHA256SUMS "$pkg/"
(cd "$out" && zip -qr mios-skills.zip mios-skills && sha256sum mios-skills.zip > mios-skills.zip.sha256)
```

Layout of the result:

| Path | Source | Content |
|---|---|---|
| `skills/<name>/` | `SKILLS/definitions/<name>/` | one self-contained instruction skill per folder |
| `tools/catalog/*.json` | `SKILLS/catalog/` | MiOS agent-pipe procedure definitions (not SKILL.md skills) |
| `tools/manifest.json` | `tools/manifest.json` | knowledge index of the repository `tools/` scripts |
| `context/` | `SKILLS/context/` | coordination and MCP contracts, reference only |
| `MANIFEST.json`, `SHA256SUMS` | `SKILLS/` | provenance and checksums |

## Notes

- `SHA256SUMS` paths are relative to `SKILLS/`, not to the re-rooted
  package. Verify against the tracked tree (`cd SKILLS && sha256sum -c
  SHA256SUMS`) before building, not against the package.
- The procedure definitions need a running MiOS runtime; on a MiOS host
  they are imported with `mios-skills import --source <dir>`. A consumer
  that only reads SKILL.md folders treats them as reference data.
- Upload each `skills/<name>/` folder as one skill. Use the frontmatter
  `name` and `description` for the consumer's name and description fields.
- `context/` changes no host policy when installed elsewhere.
