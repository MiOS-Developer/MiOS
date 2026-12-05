#!/usr/bin/sh
# AI-hint: dracut cmdline hook of the field drive's live MiOS: accepts root=live:CDLABEL=<label>, so dracut does not stop on a root it has no handler for. The mount itself is mios-live-root.service.
# AI-related: usr/lib/dracut/modules.d/90mios-live/mios-live-generator.sh, usr/lib/dracut/modules.d/90mios-live/mios-live-root.sh

[ -z "$root" ] && root=$(getarg root=)
# shellcheck disable=SC2034  # rootok is read by dracut after the hook
case "$root" in
    live:CDLABEL=*) rootok=1 ;;
esac
