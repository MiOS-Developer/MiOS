<!-- AI-hint: Compatibility patch that keeps the dock inside the visible viewport of one exact installed viewer. -->
# B550 installed viewer: visible viewport follow-up

This compatibility patch targets only the installed viewer with SHA-256
`eebc60d63735743c8c1161f212623e1bd9ad36eae4e94d40b1f0d3a5e737090d`.
The patch is not automatically applied by the build. In an isolated checkout
containing that exact file, run `git apply --check` before applying it.
Expected output SHA-256:
`3797c07213dc8da31c5af93e69cace10401f65d390e74be6bed57b8b7ebb76dd`.

Run `node tools/patches/portal/test-visible-dock.cjs PATH_TO_PORTAL_APP_PY`
before and after. The regression must fail before and pass after. At normal
zoom the viewport cannot extend below the area the browser reports visible.
The exact JavaScript fixture covers the clipped Android dock, software
keyboard, pinch zoom, rotation and desktop fallback.

This is a browser fit correction, not guest framebuffer negotiation. It
does not modify authentication, Guacamole resize policy, shared or private
seat dimensions, or the cursor. A physical Android check after a controlled
Portal reload is required before calling the dock fixed live.
