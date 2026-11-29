<!-- AI-hint: Root-cause receipt for the Codespace recovery-container failure: unpullable devcontainer base image and an image pipeline that has not published since 2026-08-21. -->
# Codespace build failure: base image milestone

Codespace: `fluffy-trout-p7rwx5jj9r55f67qr`. It opens in a recovery container.
Base: MiOS main `5728d29a4`. Lane branch: `claude/code-session-lryqdr`.

The live Codespace and its creation log were not reachable from the cloud
session: the GitHub App has no Codespaces permission (HTTP 403 "Resource not
accessible by integration"). The failure was reproduced from source.

## Root cause: three stacked failures

1. **Base image unpullable.** Commit `8d4a441df` (2026-11-09) moved
   `[image].ref` and `.devcontainer/Containerfile`
   `ARG MIOS_IMAGE_REF` from `ghcr.io/mios-dev/mios:latest` to
   `ghcr.io/mios-developer/mios:latest`, the publication target `[image].name`.
   Building main's devcontainer fails at step 1:

       STEP 1/8: FROM ghcr.io/mios-developer/mios:latest
       Error: ... Requesting bearer token: invalid status code from registry 403 (Forbidden)

   The registry issues no anonymous pull token for `mios-developer/mios`.
2. **The released image is too old.** `ghcr.io/mios-dev/mios:latest` (HTTP 200)
   was built 2026-08-21 from `eb7f222b`. A full stream of all 79 layers finds
   `/usr/libexec/mios/mios-toml-get` but no `/usr/libexec/mios/mios-subuid-alloc`,
   which main first carries on 2026-11-20. Containerfile line 14 requires both,
   so reverting the ref alone only moves the failure:

       [devcontainer] ERROR: MiOS base image lacks required account helper
       /usr/libexec/mios/mios-subuid-alloc

   Per `.devcontainer/README.md`, this is by design: only a current full image
   can supply the payload.
3. **Nothing has been published since 2026-08-21.** The last successful
   `mios-ci` push run on main was 2026-08-21 03:41, the same minute as the
   released image. Since then:
   - `drift-gate` fails on main (exit 101, 2026-11-28);
   - since 2026-11-29 no job starts: "The job was not started because your
     account is locked due to a billing issue."

   So `ghcr.io/mios-developer/mios` has never been published.

## What this branch carries (work in progress, not for the combined merge as is)

- `[image].ref` and the Containerfile `FROM` back on the released
  `ghcr.io/mios-dev/mios:latest`, plus a new `[image].released` list.
  `tools/ci-suites.py` requires `ref` to name a released repository.
  `tests/test-code-server-bake.py` gains coverage for that rule.
- Regenerated projections. The mios-bootstrap Containerfile mirror is on its own
  `claude/code-session-lryqdr`. The -dev-loop mirror waits (it is byte-gated
  against MiOS).

None of this makes the Codespace build by itself: the released image still lacks
the helper. The adversarial review stage never ran, because the lane agents hit
the usage limit.

## What unblocks the Codespace (operator)

1. Clear the GitHub account billing lock so Actions run again, or build and
   push a current full image from MiOS-DEV per the combined-merge plan.
2. Publish a current image that contains both helpers. Make sure Codespaces
   can pull it: make the `mios-developer/mios` package public, or grant the
   repository access to it. Package visibility is an operator setting.
3. Then set `[image].ref` (and `[image].released`) to that image. If it is
   `mios-developer`, main's current ref is already right and this branch's
   revert is superseded. Keep only the `released` guard.
4. In the Codespace, export any unpublished changes to a branch first, then
   rebuild the container.

## Operator decisions (2026-11-29, native question UI)

- Publication: "Build on MiOS-DEV". The fleet coordinator's combined-merge plan
  builds the image from main on MiOS-DEV and pushes it to ghcr, with the
  operator's OK.
- Visibility: "Public package" for `ghcr.io/mios-developer/mios`.

Consequence: main's `[image].ref = "ghcr.io/mios-developer/mios:latest"` is the
correct target once that image is published. This branch's revert to
`ghcr.io/mios-dev/mios` is superseded and must not be merged. Keep only the
`[image].released` guard, with `released = ["ghcr.io/mios-developer/mios"]`,
added after an anonymous pull of the published tag succeeds and it contains
both helpers.

## Resume

    git fetch origin claude/code-session-lryqdr
    git worktree add ../mios-codespace origin/claude/code-session-lryqdr
