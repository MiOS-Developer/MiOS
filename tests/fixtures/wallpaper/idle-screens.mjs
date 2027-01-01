// AI-hint: Plays screens that come, hide, shrink and leave against the real code of Host.qml, taken out of the file, with a stand-in for the shader. Input: the QML text. Fails with the first thing that is not so.
// AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/wallpaper.rs, usr/share/mios/wallpaper/Host.qml
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
const qml = readFileSync(0, "utf8");
const found = (pattern) => qml.match(pattern) ?? assert.fail("not in the QML file: " + pattern);
// A binding goes on while a line ends with && or the next one starts with an operator.
const getters = (names) => names.map((name) => `get ${name}() { return ` +
  found(new RegExp(`property bool ${name}: (.*(?:(?<=&& *)\\n.*|\\n *(?:&&|\\|\\|).*)*)`))[1] + "\n}");
const block = (start) => found(new RegExp(`\\n( *)${start}\\{(\\n[^]*?\\n)\\1\\}\\n`))[2];
const methods = (calls) => calls.map((call) => `${call} {${block(`function ${call.replace(/[()]/g, "\\$&")} `)}}`);

const Window = { Hidden: 0, Windowed: 2, Minimized: 3 };
const Qt = { ApplicationSuspended: 0, ApplicationHidden: 1, callLater: (call) => call(),
  application: { state: 4, get screens() { return wins; } } };
const wins = [];
let clock = 0;
const Date = { now: () => clock };
const timer = () => ({ running: false, starts: 0, start() { this.running = true; this.starts++; }, stop() { this.running = false; }, restart() {} });
const host = eval(`({ activeOutputs: 0, fixedSteps: 0, introMs: 0, speed: 0.4, remoteFps: 0, pacedByCompositor: false,
  simTime: () => clock, readRate() {}, rechecked: false,
  ${[...getters(["appSuspended", "hasActiveOutput"]), ...methods(["setOutputActive(wasActive, nowActive)"])].join(",\n")} })`);
const body = [...getters(["outputActive", "needsRate", "remote", "remoteStill", "hold", "running", "negotiated", "callbacks"]),
  ...methods(["syncOutputActive()", "settle()", "reschedule()", "wake()", "advance()", "arm(delay)"])];

function screen(name, width, height, visible = true) {
  const win = { modelData: { name }, width, height, visible, visibility: Window.Windowed, rate: 30, ready: false,
    warming: true, hdrPending: false, countedActive: false, pacedRefused: false, waiting: false, lastMs: 0, dueMs: 0,
    pacedSteps: 0, shownMs: 0, clock: timer(), settled: timer(), steps: 0, updates: 0, update() { win.updates++; },
    ocean: { requested: false, step() { win.steps++; win.ocean.requested = true; } } };
  win.win = win;
  const code = new Function("scope", "host", "Window", "Qt", "Date", `with (scope) { return {
    ${body.join(",\n")},
    removed() {${block("Component\\.onDestruction: ")}},
    drawn() {${block("onAfterAnimating: ")}} } }`)(win, host, Window, Qt, Date);
  Object.defineProperties(win, Object.getOwnPropertyDescriptors(code));
  wins.push(win);
  win.syncOutputActive();
  win.ready = true;
  return win;
}
// What QML does by itself when a property changes.
function change(win, values) {
  const ran = win.running;
  Object.assign(win, values);
  win.syncOutputActive();
  if (win.running !== ran) win.reschedule();
}
const frame = () => { clock += 1000; wins.forEach((win) => win.advance()); };
const is = (what, seen, wanted) => assert.deepEqual(seen, wanted, `${what}: ${seen}, not ${wanted}`);

const phone = screen("Virtual-1", 1080, 2400);
is("a shown screen is counted", [phone.running, host.activeOutputs], [true, 1]);
frame();
is("a shown screen steps", phone.steps, 1);
frame();
frame();
is("no step waits behind one that is not drawn yet", phone.steps, 1);
phone.ocean.requested = false;
frame();
is("the next step follows the drawn one", phone.steps, 2);
phone.ocean.requested = false;
for (const [what, off, on] of [["hidden", { visible: false }, { visible: true }],
  ["minimized", { visibility: Window.Minimized }, { visibility: Window.Windowed }],
  ["unmapped", { visibility: Window.Hidden }, { visibility: Window.Windowed }],
  ["without width", { width: 0 }, { width: 1080 }], ["without height", { height: 0 }, { height: 2400 }]]) {
  change(phone, off);
  const before = phone.steps;
  frame();
  is(`a screen ${what} rests`, [phone.running, host.hasActiveOutput, host.activeOutputs, phone.steps], [false, false, 0, before]);
  change(phone, on);
  is(`a screen no longer ${what} is counted`, [phone.running, host.activeOutputs], [true, 1]);
  phone.ocean.requested = false;
  frame();
  assert(phone.steps > before, `a screen no longer ${what} steps`);
  phone.ocean.requested = false;
}
for (const state of [Qt.ApplicationSuspended, Qt.ApplicationHidden]) {
  Qt.application.state = state;
  is("a suspended wallpaper rests", phone.running, false);
}
Qt.application.state = 4;
is("a resumed wallpaper runs", phone.running, true);
for (const [what, of, off, on] of [["not ready", phone, { ready: false }, { ready: true }],
  ["waiting for HDR", phone, { hdrPending: true }, { hdrPending: false }],
  ["with fixed steps", host, { fixedSteps: 5 }, { fixedSteps: 0 }]]) {
  Object.assign(of, off);
  is(`a screen ${what} takes no live step`, phone.running, false);
  Object.assign(of, on);
}
phone.removed();
wins.pop();
is("a removed screen is not counted", [host.activeOutputs, host.hasActiveOutput], [0, false]);

const desk = screen("DP-1", 2560, 1440);
const away = screen("Virtual-1", 1080, 2400, false);
is("only the shown one of two is counted", host.activeOutputs, 1);
frame();
frame();
is("a real screen waits for its frame too", [desk.steps, away.steps], [1, 0]);
desk.ocean.requested = false;
clock += 1000;
desk.drawn();
is("a frame brings no step without the compositor's pacing", [desk.steps, desk.pacedSteps], [1, 0]);
screen("DP-2", 2560, 1440, false).removed();
wins.pop();
is("a removed hidden screen changes no count", host.activeOutputs, 1);

host.pacedByCompositor = true;
change(away, {});
is("a hidden screen asks for no frame", away.updates, 0);
change(away, { visible: true });
is("a screen that comes back asks for one frame", away.updates, 1);
const before = away.steps;
clock += 1000;
away.drawn();
is("the compositor's frame brings a step", away.steps, before + 1);
change(away, { visible: false });
away.ocean.requested = false;
clock += 1000;
away.drawn();
is("a late frame of a hidden screen brings none", [away.steps, away.pacedSteps], [before + 1, 0]);

const remote = screen("HEADLESS-2", 1920, 1080);
frame();
remote.ocean.requested = false;
frame();
is("a remote still settles first", [remote.running, remote.settled.running, desk.settled.running], [true, true, false]);
is("its steps do not put off its rest", [remote.steps, remote.settled.starts], [2, 1]);
change(remote, { warming: false });
is("then it rests beside a moving screen", [remote.running, desk.running, host.activeOutputs], [false, true, 1]);
host.remoteFps = 5;
is("a remote rate keeps it moving", remote.running, true);
host.speed = 0;
change(desk, { warming: false });
is("a wallpaper without speed rests everywhere", [desk.running, host.hasActiveOutput], [false, false]);
desk.settle();
change(desk, {});
is("a resized still is drawn again", [desk.running, host.activeOutputs], [true, 1]);
