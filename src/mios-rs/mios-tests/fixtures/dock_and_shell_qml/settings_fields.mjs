// AI-hint: Prints which of the settings named on stdin the Settings page offers, with their kind and limits, by running the page's own code on the shipped mios.toml.
// AI-related: usr/lib/mios/ts/portal/settings.ts, usr/lib/mios/ts/portal/toml.ts, src/mios-rs/mios-tests/src/dock_and_shell_qml/dock.rs, src/mios-rs/mios-tests/src/dock_and_shell_qml/hud.rs
import { readFileSync } from "node:fs";
const toml = await import(process.cwd() + "/usr/lib/mios/ts/portal/toml.ts"), settings = await import(process.cwd() + "/usr/lib/mios/ts/portal/settings.ts");
const shipped = readFileSync("usr/share/mios/mios.toml", "utf8"), model = settings.makeModel(shipped, toml.parseToml(shipped), null);
const pages = {}, page = path => pages[toml.pathId(path)] ??= settings.settingsPage(model, "#", toml.pathId(path), "", -1);
const shown = {};
for (const key of JSON.parse(readFileSync(0, "utf8"))) {
  const path = settings.splitPath(key), mark = 'data-field="' + toml.pathId(path).replace(/"/g, "&quot;") + '"';
  // A small table is shown on the page of the table above it.
  if (page(path.slice(0, -1)).includes(mark) || page(path.slice(0, -2)).includes(mark)) {
    const { kind, words } = settings.fieldOf(model, path);
    shown[key] = [kind, words.min, words.max];
  }
}
console.log(JSON.stringify(shown));
