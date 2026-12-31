// AI-hint: The Portal window as mios-portal-probe measures it: every panel, app button and part of the chat, in window coordinates.
// AI-related: src/mios-rs/mios-runtime/src/port/mios_portal_probe.rs
const box = (sel) => {
  const e = document.querySelector(sel);
  if (!e) return null;
  const r = e.getBoundingClientRect(), cs = getComputedStyle(e);
  return {x: r.x, y: r.y, w: r.width, h: r.height, right: r.right, bottom: r.bottom,
          hidden: cs.display == "none" || cs.visibility == "hidden",
          opacity: parseFloat(cs.opacity), transform: cs.transform, position: cs.position,
          // A blur sees the page unless the panel is a picture of its own.
          glass: cs.backdropFilter.includes("blur") && cs.viewTransitionName == "none",
          light: getComputedStyle(e, "::after").borderImageSource.startsWith("url("), radius: parseFloat(cs.borderTopLeftRadius)};
};
const scBox = box("#sidebar-container");
const railRight = scBox ? scBox.right : window.innerWidth;
const page = document.getElementById("tabbrowser-tabbox");
const sm = document.querySelector("sidebar-main");
const tools = [];
if (sm && sm.shadowRoot) {
  for (const b of sm.shadowRoot.querySelectorAll(".tools-and-extensions:not(.overflow-button) moz-button[view]")) {
    const r = b.getBoundingClientRect(), cs = getComputedStyle(b);
    const inViewport = r.width > 0 && r.height > 0 && r.top >= -0.5 && r.left >= -0.5 &&
                       r.bottom <= window.innerHeight + 0.5 && r.right <= railRight + 0.5;
    tools.push({
      view: b.getAttribute("view"),
      miosApp: b.getAttribute("data-mios-app") || "",
      label: b.getAttribute("label") || b.getAttribute("aria-label") || b.getAttribute("title") || "",
      x: r.x, y: r.y, w: r.width, h: r.height, right: r.right, bottom: r.bottom,
      shown: cs.display != "none" && cs.visibility != "hidden" && inViewport
    });
  }
}
const chat = (() => {
  const sbr = box("#sidebar-box");
  const aiBrowser = document.getElementById("ai-window-browser");
  const aiDoc = aiBrowser && aiBrowser.contentDocument;
  if (aiDoc && aiDoc.location && aiDoc.location.href.startsWith("chrome://browser/content/aiwindow/aiWindow.html")) {
    const bRect = aiBrowser.getBoundingClientRect();
    const ox = bRect.x, oy = bRect.y;
    const ebox = (el) => {
      if (!el) return null;
      const r = el.getBoundingClientRect(), cs = aiDoc.defaultView.getComputedStyle(el);
      return {
        x: ox + r.x,
        y: oy + r.y,
        w: r.width,
        h: r.height,
        shown: !el.hidden && cs.display != "none" && cs.visibility != "hidden" && r.width > 0 && r.height > 0
      };
    };
    const aiWin = aiDoc.querySelector("ai-window");
    const sr = aiWin && aiWin.shadowRoot;
    const bcRaw = sr && sr.getElementById("browser-container");
    const abRaw = sr && sr.getElementById("aichat-browser");
    const bc = (bcRaw && bcRaw.getBoundingClientRect().height > 0) ? bcRaw : (abRaw || bcRaw);
    const sb = sr && sr.getElementById("ai-window-smartbar");
    const urlInput = sb && (sb.querySelector("#urlbar-input") || sb.querySelector(".urlbar-input-box") || sb);
    const cta = sb && sb.querySelector("input-cta");
    const ms = sb && sb.querySelector("input-model-select");
    const msBtn = ms && ms.shadowRoot && ms.shadowRoot.querySelector(".input-model-select-button");
    const msItems = ms && ms.shadowRoot ? Array.from(
      ms.shadowRoot.querySelectorAll("button.model-item, panel-item[data-choice]")
    ).map(it => {
      const lblNode = it.querySelector && it.querySelector(".model-item-label");
      return {
        choice: it.getAttribute("data-choice") || "",
        label: ((lblNode && lblNode.textContent) || it.getAttribute("data-mios-label") || it.getAttribute("label") || it.textContent || "").trim()
      };
    }) : [];
    const msLabel = (msBtn && (msBtn.getAttribute("label") || msBtn.label || msBtn.textContent || "")).trim();
    const bodyText = ((aiDoc.body && aiDoc.body.innerText) || "") + " " + ((sr && sr.textContent) || "");
    const titleEl = document.getElementById("mios-chat-title");
    return {
      loaded: true,
      smartWindow: true,
      mode: (aiWin && aiWin.getAttribute("mode")) || "",
      href: aiDoc.location.href,
      title: (titleEl && titleEl.textContent) || "",
      panel: ebox(aiWin),
      messages: ebox(bc),
      input: ebox(urlInput),
      send: ebox(cta),
      modelSelect: Object.assign(ebox(ms) || {}, {
        label: msLabel,
        brand: (msBtn && msBtn.getAttribute("data-mios-brand")) || "",
        model: (msBtn && msBtn.getAttribute("data-mios-model")) || "",
        miosAi: [msLabel, ...msItems.map(i => i.label)].filter(label => /MiOS.AI/.test(label)).length > 1,
        choices: msItems
      }),
      summarizeShown: false,
      remoteBrowserShown: false,
      hasNotFound: bodyText.includes("Not Found") || bodyText.includes('"detail"')
    };
  }
  const sb = document.getElementById("sidebar");
  const sdoc = sb && sb.contentDocument;
  if (!sdoc || !sdoc.location) return {loaded: false};
  const cbox = (id) => {
    const el = sdoc.getElementById(id);
    if (!el) return null;
    const r = el.getBoundingClientRect(), cs = sdoc.defaultView.getComputedStyle(el);
    return {
      x: (sbr ? sbr.x : 0) + r.x,
      y: (sbr ? sbr.y : 0) + r.y,
      w: r.width, h: r.height,
      shown: !el.hidden && cs.display != "none" && cs.visibility != "hidden" && r.width > 0 && r.height > 0
    };
  };
  const sumBtn = cbox("summarize-button");
  const bodyText = (sdoc.body && sdoc.body.innerText) || "";
  return {
    loaded: true,
    smartWindow: false,
    href: sdoc.location.href,
    title: (sdoc.getElementById("mios-chat-title") && sdoc.getElementById("mios-chat-title").textContent) || "",
    panel: cbox("mios-chat-panel"),
    messages: cbox("mios-chat-messages"),
    input: cbox("mios-chat-input"),
    send: cbox("mios-chat-send"),
    summarizeShown: !!(sumBtn && sumBtn.shown),
    remoteBrowserShown: Array.from(sdoc.querySelectorAll("#browser-container browser")).some(b => { const r = b.getBoundingClientRect(), cs = sdoc.defaultView.getComputedStyle(b); return cs.display != "none" && r.width > 0 && r.height > 0; }),
    hasNotFound: bodyText.includes("Not Found") || bodyText.includes('"detail"')
  };
})();
const P = Services.prefs;
const pref = (k) => { const t = P.getPrefType(k); return t == 128 ? P.getBoolPref(k) : t == 64 ? P.getIntPref(k) : t == 32 ? P.getStringPref(k) : null; };
return {
  inner: {w: window.innerWidth, h: window.innerHeight},
  // One pixel of the desktop: the SSOT's lengths are the desktop's.
  px: window.desktopToDeviceScale / window.devicePixelRatio,
  tabCount: (window.gBrowser && window.gBrowser.tabs && window.gBrowser.tabs.length) || 1,
  autoconfig: {file: pref("general.config.filename"), lockedServer: P.prefIsLocked("services.settings.server")},
  expanded: !!(sm && sm.expanded),
  sidebarOpen: SidebarController.isOpen, sidebarId: SidebarController.currentID,
  uidensity: document.documentElement.getAttribute("uidensity"),
  prefs: Object.fromEntries(["sidebar.revamp", "sidebar.verticalTabs", "sidebar.position_start", "sidebar.visibility",
    "sidebar.main.tools", "browser.uidensity", "browser.ml.chat.provider", "browser.smartwindow.enabled",
    "browser.smartwindow.endpoint", "mios.portal.chat.end", "mios.portal.hide-window-controls"].map(k => [k, pref(k)])),
  content: (() => { const r = gBrowser.selectedBrowser.getBoundingClientRect(); return {x: r.x, y: r.y, w: r.width, h: r.height, right: r.right, bottom: r.bottom}; })(),
  address: {shown: sm?.shadowRoot?.getElementById("mios-zen-url-input")?.value, page: gBrowser.currentURI.host},
  pageCut: getComputedStyle(page).clipPath != "none",
  goesOn: [...document.querySelectorAll(".mios-ground canvas")].some(c => c.width > 0),
  // What a click a few pixels from the left and right edge would reach.
  edgesArePage: [3, window.innerWidth - 4].map(x => page.contains(document.elementFromPoint(x, window.innerHeight / 2))),
  boxes: Object.fromEntries(["#sidebar-container", "#vertical-tabs", "#TabsToolbar", "#tabbrowser-tabbox",
    "#sidebar-box", ".titlebar-buttonbox-container"].map(s => [s, box(s)])),
  tools,
  chat,
};
