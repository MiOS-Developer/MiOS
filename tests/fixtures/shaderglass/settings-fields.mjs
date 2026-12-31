// AI-hint: Prints which of the settings named after the checkout path the Settings page of the portal shows, one per line.
// AI-related: usr/lib/mios/ts/portal/settings.ts, src/mios-rs/mios-tests/src/hyprland_and_3d/shaderglass.rs
import { readFileSync } from "node:fs";
const [root, ...ids] = process.argv.slice(2);
const toml = await import(`${root}/usr/lib/mios/ts/portal/toml.ts`);
const settings = await import(`${root}/usr/lib/mios/ts/portal/settings.ts`);
const shipped = readFileSync(`${root}/usr/share/mios/mios.toml`, "utf8");
const model = settings.makeModel(shipped, toml.parseToml(shipped), null);
for (const id of ids) {
  const path = settings.splitPath(id);
  const mark = `data-field="${toml.pathId(path).replace(/"/g, "&quot;")}"`;
  // A small table is shown on the page of the table above it.
  const pages = [-1, -2].map((up) => settings.settingsPage(model, "#", toml.pathId(path.slice(0, up)), "", -1));
  if (pages.some((page) => page.includes(mark))) console.log(id);
}
