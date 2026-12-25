// AI-hint: Evaluates the panel style sheet that the Portal browser's autoconfig builds, and prints it as JSON. Usage: node panel-sheet.js CONFIG
// AI-related: src/mios-portal/install/mios-autoconfig.cfg, src/mios-rs/mios-tests/src/portal/served_pages.rs
const text = require("node:fs").readFileSync(process.argv[2], "utf8");
const start = text.indexOf("const miosPanelOptions = "), end = text.indexOf("function ensureMiOSChatProvider(");
if (start < 0 || end <= start) throw new Error("the config has no panel sheet section");
const branch = { getPrefType: () => 0, getStringPref: () => "" };
const Services = { appinfo: { OS: "Linux" }, prefs: { getDefaultBranch: () => branch, PREF_INVALID: 0 }, env: { get: () => "" } };
const make = new Function("Cu", "Services", text.slice(start, end) + "\nreturn { edge: miosEdgeLight(), sheet: miosPanelSheet() };");
process.stdout.write(JSON.stringify(make({ importGlobalProperties() {} }, Services)));
