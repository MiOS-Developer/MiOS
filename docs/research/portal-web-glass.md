# Portal glass on desktop and mobile

Use the same geometry for a Portal panel at every viewport width. The outer corner comes from `desktop.hyprland.config.decoration.rounding`. Inset controls subtract `theme.shell.inset_px` with a floor of zero. The shell's focused glass fill, outline and Hyprglass theme come from the merged configuration. Older installations can supply a Portal radius when desktop geometry is absent.

Use `--mh-glass` on cards and `--mh-raised` for the drawer, menus and touch controls above other content. The extra translucent layer uses `theme.web.page_opacity_pct` so moving content remains visible. Leave the remote video untouched. The theme backdrop puts light and colour behind the card even on phones with an opaque window. Keep reduced transparency and forced colours available.

The [MDN backdrop filter guide](https://developer.mozilla.org/en-US/docs/Web/CSS/Reference/Properties/backdrop-filter) explains why an opaque fill hides the filtered background. [Corner radii](https://developer.mozilla.org/en-US/docs/Web/CSS/Reference/Properties/border-radius) apply to the outside edge of the panel. The [transparency preference](https://developer.mozilla.org/en-US/docs/Web/CSS/Reference/At-rules/@media/prefers-reduced-transparency) controls the opaque alternative.

Edit both `portal_glass.py` and `ts/portal/styles.ts` and rebuild with `node --experimental-strip-types usr/lib/mios/ts/portal/bundle.ts --root "$PWD"`. Check CSS parity and a changed desktop radius in `test_mios_portal_home`. Inspect `/login` and `/portal/glass.css` on the serving host, then check a phone viewport and the desktop. A default 28 px desktop yields a 28 px card and a 22 px field with the default 6 px inset.
