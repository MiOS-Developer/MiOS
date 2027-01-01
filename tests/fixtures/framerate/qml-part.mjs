// AI-hint: Runs one function, block or binding taken out of a QML file, with stand-ins for the objects it uses. Input: {text, from, rows: [[scope, args]]}; in a scope "@name" is a function that notes it was called, "=5" one that returns 5. Output per row: [value, or else what it changed in the scope, names called].
// AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/framerate.rs
import { readFileSync } from "node:fs";
const { text, from, rows } = JSON.parse(readFileSync(0, "utf8"));
const at = text.indexOf(from);
if (at < 0) throw new Error("not in the QML file: " + from);
const line = text.slice(at, text.indexOf("\n", at));
let code;
if (line.trimEnd().endsWith("{")) {
  let depth = 0, end = at + line.lastIndexOf("{");
  const open = end;
  do depth += { "{": 1, "}": -1 }[text[end++]] || 0; while (depth);
  code = from.startsWith("function") ? "return (" + text.slice(at, end) + ")(...args)" : text.slice(open, end);
} else {
  const indent = (l) => l.length - l.trimStart().length;
  const [first, ...rest] = text.slice(text.lastIndexOf("\n", at) + 1).split("\n");
  const more = rest.findIndex((l) => indent(l) <= indent(first));
  code = "return (" + [text.slice(at + from.length, at + line.length), ...rest.slice(0, more)].join("\n") + "\n)";
}
const run = new Function("scope", "args", "with (scope) { " + code + " }");
const out = rows.map(([scope, args]) => {
  const called = [];
  const stand = (v) => typeof v === "string" && v[0] === "@" ? () => { called.push(v.slice(1)); }
    : typeof v === "string" && v[0] === "=" ? () => JSON.parse(v.slice(1))
    : v && typeof v === "object" ? Object.fromEntries(Object.entries(v).map(([k, x]) => [k, stand(x)])) : v;
  const live = stand(scope), changed = {};
  const value = run(live, args);
  const look = (was, now, path) => Object.entries(was).forEach(([key, old]) => {
    if (old && typeof old === "object") look(old, now[key], `${path}${key}.`);
    else if (typeof now[key] !== "function" && now[key] !== old) changed[path + key] = now[key];
  });
  look(scope, live, "");
  return [value ?? (Object.keys(changed).length ? changed : null), called];
});
console.log(JSON.stringify(out));
