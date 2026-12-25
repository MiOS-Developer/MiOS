// AI-hint: A stand-in for the headless Portal browser: speaks Marionette and answers mios-portal-probe with the picture that SCENE names.
// AI-related: usr/libexec/mios/mios-portal-probe, src/mios-rs/mios-tests/src/portal/served_pages.rs
"use strict";
const fs = require("node:fs"), net = require("node:net");
const scene = process.env.SCENE;
process.title = "firefox-bin";
process.stdout.write(process.env.CONSOLE || "");
if (process.env.MOZ_LOG_FILE) {
  const log = process.env.HOSTS.split(" ").map((h) => `D/nsHostResolver Resolving host [${h}]<^partitionKey=%28http%29> type 0.\n`);
  fs.writeFileSync(process.env.MOZ_LOG_FILE + ".moz_log", log.join(""));
  fs.writeFileSync(process.env.MOZ_LOG_FILE + ".child-1.moz_log", "");
}
if (scene === "leaks") {
  // Connecting a UDP socket only records its peer; nothing is sent.
  const socket = require("node:dgram").createSocket("udp4");
  socket.connect(9, "192.0.2.1");
}

// ---- layout: what the window looks like in each state
const at = (x, y, w, h, more) => ({ x, y, w, h, right: x + w, shown: true, ...more });
const app = (id, y) => at(8, y, 32, 32, { view: "mios-app-" + id, miosApp: "mios-app-" + id });
function state(tabs, chat, pageX = 0) {
  const panel = (x, w, shown) => at(x, 155, w, 501, { hidden: !shown, glass: true, light: true, radius: 28 });
  return {
    inner: { w: 1440, h: 810 }, px: 1, content: at(pageX, 0, 1440 - pageX, 810), edgesArePage: [!tabs, !chat], pageCut: false, goesOn: pageX > 0,
    address: { shown: "localhost:8700/#/settings", page: "localhost" }, uidensity: "compact", autoconfig: { file: "mios.cfg", lockedServer: true },
    prefs: { "sidebar.verticalTabs": true, "browser.ml.chat.provider": "http://localhost:8200", "browser.smartwindow.endpoint": "http://localhost:8700/v1" },
    boxes: { "#sidebar-container": panel(tabs ? 8 : -235, 219, tabs), "#sidebar-box": panel(chat ? 1078 : 1448, 354, chat), "#vertical-tabs": at(8, 200, 219, 300) },
    tools: [app("portal", 680), app("settings", 720), app("ai-chat", 760)],
    chat: {
      loaded: true, smartWindow: true, href: "chrome://browser/content/aiwindow/aiWindow.html",
      panel: at(1080, 160, 350, 490), messages: at(1080, 200, 350, 340), input: at(1086, 580, 290, 34), send: at(1384, 610, 38, 32),
      modelSelect: at(1160, 610, 140, 28, { miosAi: true }),
    },
  };
}
const states = [state(false, false), state(true, false), state(true, false, 219), state(false, true), state(false, false)];
const [hidden, tabs, pinned, chat, again] = states;
const rail = "#sidebar-container", side = "#sidebar-box";
Object.assign(pinned.boxes[rail], { x: 0, right: 219, y: 0, h: 810, radius: 0 });
const scenes = {
  scaled() {
    const grow = (o) => { for (const k in o) if (o[k] && typeof o[k] === "object") grow(o[k]); else if (["x", "y", "w", "h", "right", "radius", "px"].includes(k)) o[k] *= 1.25; };
    states.forEach(grow);
  },
  wrong() {
    hidden.boxes[side].hidden = false;
    Object.assign(tabs.boxes[rail], { x: 1213, right: 1432, y: 8, radius: 23.7 });
    tabs.pageCut = true;
    tabs.address.shown = "http://localhost:8700";
    Object.assign(tabs.tools[0], { view: "viewBookmarksSidebar", miosApp: "" });
    tabs.tools[2].y = 829;
    Object.assign(pinned.boxes[rail], { x: 8, right: 227, y: 155, h: 501 });
    pinned.goesOn = false;
    Object.assign(pinned.content, { x: 0, w: 1440 });
    Object.assign(chat.boxes[side], { x: 1126, w: 306, glass: false, light: false });
    chat.content.w = 1060;
    chat.chat = { loaded: true, href: "chrome://browser/content/genai/chat.html", summarizeShown: true, remoteBrowserShown: true, hasNotFound: true };
    again.edgesArePage = [true, false];
  },
  "old chat"() {
    delete chat.chat.modelSelect;
    Object.assign(chat.chat, { smartWindow: false, href: "chrome://browser/content/genai/chat.html" });
  },
  "other model"() { chat.chat.modelSelect.miosAi = false; },
};
scenes[scene]?.();

// ---- beyond: a page of squares of 90, red, green and blue in turn, that begins at 200
const view = { x: 0, y: 0, zoom: 1 };
function squareAt([x, y]) {
  const row = Math.floor((view.y + (scene === "shifted" ? 90 : 0) + y / view.zoom) / 90);
  const square = Math.floor((view.x + (x - 200) / view.zoom) / 90) + row;
  return [0, 1, 2].map((colour) => (colour === ((square % 3) + 3) % 3 ? 120 : 9));
}

let shots = 0, measured = 0;
function run(script, args) {
  if (script.includes("delayedStartupFinished")) return true;
  if (script.includes("toDataURL")) return "data:image/png;base64," + Buffer.from("picture " + shots++).toString("base64");
  if (script.includes("getImageData")) return args[0].map(squareAt);
  if (script.includes("edgesArePage")) return states[measured++];
  if (script.includes("setResolutionAndScaleTo")) view.zoom = args[0];
  if (script.includes("scrollTo(")) [view.x, view.y] = args;
  if (script.includes("visualViewport")) return view;
  if (script.includes(".mios-ground")) return { left: 200, dpr: 1, boxes: scene === "no panels" ? [] : [[0, 155, 219, 501], [560, 155, 354, 501]] };
  return 1;
}
const profile = process.argv[process.argv.indexOf("--profile") + 1];
const port = /"marionette\.port", (\d+)/.exec(fs.readFileSync(profile + "/user.js", "utf8"))[1];
net.createServer((socket) => {
  const send = (o, then) => { const s = JSON.stringify(o); socket.write(Buffer.byteLength(s) + ":" + s, then); };
  let buffered = Buffer.alloc(0);
  send({ applicationType: "gecko", marionetteProtocol: 3 });
  socket.on("close", () => process.exit()).on("data", (data) => {
    buffered = Buffer.concat([buffered, data]);
    for (let colon; (colon = buffered.indexOf(":")) > 0;) {
      const end = colon + 1 + Number(buffered.subarray(0, colon));
      if (buffered.length < end) break;
      const [, id, command, params] = JSON.parse(buffered.subarray(colon + 1, end));
      buffered = buffered.subarray(end);
      const value = command === "WebDriver:ExecuteScript" ? run(params.script, params.args) : null;
      send([1, id, null, { value }], command === "Marionette:Quit" ? () => process.exit() : undefined);
    }
  });
}).listen(Number(port), "127.0.0.1");
// Nobody asks for this long: the probe is gone.
setTimeout(() => process.exit(1), 90000);
