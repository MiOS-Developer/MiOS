// AI-hint: The Portal's Settings page at work (usr/lib/mios/ts/portal/setpage.ts) with keys and clicks in a small document: a value that is not allowed stays and is named, what somebody else changed is not overwritten unseen, what another file decides is said, and the keyboard keeps its place.
// AI-related: /usr/lib/mios/ts/portal/setpage.ts, /tests/portal-home/page.ts, /src/mios-rs/mios-tests/src/portal/build_and_launch.rs
// AI-functions: settings, open

import { test } from "node:test";
import assert from "node:assert/strict";

import { editToml, parseToml, valueAt } from "../../usr/lib/mios/ts/portal/toml.ts";
import type { TomlEdit, TomlValue } from "../../usr/lib/mios/ts/portal/toml.ts";
import { mountSettings } from "../../usr/lib/mios/ts/portal/setpage.ts";
import type { SettingsStore } from "../../usr/lib/mios/ts/portal/setpage.ts";
import { openPage } from "./page.ts";
import type { El } from "./page.ts";

const SETTINGS = `[identity]
hostname = "box"
default_password = "<redacted>"

[demo]
size = 5
on = false
rows = [{ name = "one" }]

[security.secret_keys]
paths = ["identity.default_password"]

[settings_page]
groups = [{ id = "start", label = "Start", tables = [] }, { id = "all", label = "All", applies = "at once", tables = ["identity", "demo"] }]
fields = [{ key = "demo.size", label = "Size", min = 1, max = 9 }, { key = "demo.rows", entry = { name = "" } }]
`;
const rest = () => new Promise((done) => setTimeout(done, 25));
/** Waits until something is so, ten seconds at most; the caller's own check then says what is wrong. */
const until = async (so: () => boolean) => { for (const end = Date.now() + 10_000; !so() && Date.now() < end;) await rest(); };

async function open(item: string) {
  const page = openPage();
  const server = { text: SETTINGS, saved: [] as TomlEdit[][], frozen: "", during: () => undefined as void };
  const said: string[] = [];
  const store: SettingsStore = {
    base: "#", saved: "Saved.",
    read: async () => server.text,
    about: async () => null,
    write: async (edits, check) => {
      const wrong = check ? check(server.text) : [];
      if (wrong.length) return wrong;
      server.during();
      server.saved.push(edits);
      server.text = editToml(server.text, edits.filter((e) => e.path.join(".") !== server.frozen));
      return [];
    },
  };
  const view = mountSettings(page.box as unknown as HTMLElement, store, (t) => said.push(t));
  view.show(item);
  await rest();
  const field = (id: string) => page.box.querySelector('[data-set="' + id + '"]') as El;
  const button = (act: string, n = 0) => page.box.querySelectorAll('[data-act="' + act + '"]')[n] as El;
  return {
    ...page, server, said, view, field, button,
    /** Types into a field as a person does: it has the keyboard then. */
    type: (id: string, text: string) => { const f = field(id); f.focus(); f.value = text; f.setSelectionRange(text.length, text.length); f.fire("input"); },
    press: async (b: El) => { b.focus(); b.fire("click"); await rest(); },
    now: (id: string) => valueAt(parseToml(server.text).root, id.split(".")) as TomlValue,
    foot: () => (page.box.querySelector(".mh-set-foot") as El).textContent,
  };
}

test("a value that is not allowed stays on the page, stops the save and is named", async () => {
  const p = await open("demo");
  p.type("demo.size", "50");
  p.view.show("identity");
  p.type("identity.hostname", "new");
  await p.press(p.button("set-save"));
  assert.match(p.foot(), /Nothing was saved.*“Size”: The largest value is 9\./);
  p.view.show("demo");
  assert.equal(p.field("demo.size").value, "50");
  assert.match((p.field("demo.size").closest("[data-field]") as El).textContent, /The largest value is 9/);
  await p.press(p.button("set-undo"));
  assert.equal(p.field("demo.size").value, "5");
  assert.equal(p.focused(), p.field("demo.size"), "after Undo the keyboard is in the field");
  await p.press(p.button("set-save"));
  assert.deepEqual([p.server.saved.length, p.now("identity.hostname")], [1, "new"]);
});

test("what somebody else changed meanwhile is kept, and named when it is the same setting", async () => {
  const p = await open("identity");
  p.type("identity.hostname", "mine");
  p.server.text = editToml(SETTINGS, [{ path: ["identity", "hostname"], value: "theirs" }, { path: ["demo", "on"], value: true }]);
  await p.press(p.button("set-save"));
  assert.match(p.foot(), /changed somewhere else in the meantime, to: theirs/);
  assert.deepEqual([p.server.saved.length, p.field("identity.hostname").value], [0, "mine"]);
  await p.press(p.button("set-save"));
  assert.deepEqual([p.now("identity.hostname"), p.now("demo.on")], ["mine", true]);
});

test("a setting that another file decides is not called saved and done", async () => {
  const p = await open("demo");
  p.server.frozen = "demo.size";
  p.type("demo.size", "7");
  await p.press(p.button("set-save"));
  await until(() => p.foot().includes("stayed as it was"));
  assert.match(p.foot(), /Saved, but this stayed as it was\..*“Size”/);
  assert.equal(p.field("demo.size").value, "5");
});

test("what is typed while a save runs is not lost", async () => {
  const p = await open("demo");
  p.type("demo.size", "7");
  p.server.during = () => p.type("demo.size", "8");
  await p.press(p.button("set-save"));
  assert.deepEqual([(p.now("demo.size") as { raw: string }).raw, p.field("demo.size").value], ["7", "8"]);
  assert.match(p.foot(), /1 change not saved/);
});

test("drawing the page anew leaves the keyboard and what is being typed alone", async () => {
  const p = await open("identity");
  p.type("identity.hostname", "two words ");
  p.focused()?.setSelectionRange(3, 3);
  await p.view.reload();
  assert.equal(p.focused(), p.field("identity.hostname"));
  assert.deepEqual([p.field("identity.hostname").value, p.field("identity.hostname").selectionStart], ["two words ", 3]);
});

test("a new entry is open and has the keyboard; Ctrl+S saves", async () => {
  const p = await open("demo");
  await p.press(p.button("row-add"));
  const at = p.focused() as El;
  assert.deepEqual([at.dataset.part, at.dataset.row, at.closest("details")?.hasAttribute("open")], ["name", "1", true]);
  at.value = "two";
  at.fire("input");
  at.fire("keydown", { ctrlKey: true, key: "s" });
  await rest();
  assert.deepEqual((p.now("demo.rows") as { name: string }[]).map((r) => r.name), ["one", "two"]);
  assert.match(p.said[0], /^Saved\./);
});

test("a password that was saved is hidden again at once", async () => {
  const p = await open("identity");
  p.type("identity.default_password", "fixture-word");
  await p.press(p.button("set-save"));
  assert.equal(p.now("identity.default_password"), "fixture-word");
  assert.doesNotMatch(p.box.querySelectorAll("input").map((x) => x.value + x.getAttribute("value")).join(), /fixture-word|redacted/);
});

test("the page as a file says which file the installer waits for", async () => {
  const page = openPage({ protocol: "file:", search: "?suggested_path=/tmp/mios-config.x.toml", hash: "" });
  page.box.innerHTML = '<div id="ms-root"></div><script id="ms-seed">' + SETTINGS.replace(/</g, "&lt;").replace(/"/g, "&quot;") + "</script>";
  await import("../../usr/lib/mios/ts/portal/editor.ts");
  await rest();
  const text = page.box.textContent;
  assert.match(text, /installer waits for this file: \/tmp\/mios-config\.x\.toml/);
  assert.match(text, /Choose “Open a file”/);
  assert.ok(page.box.querySelector(".mh-set-body .mh-card"), "no settings on the page");
});
