// Black hole: tells the Black hole app which tabs are open, and switches to
// or closes a tab when the app asks. Everything stays on this computer: the
// app is reached through Firefox's native messaging, which starts the
// installed Black hole program and talks to it over a pipe.
"use strict";

const HOST = "blackhole";
// While the app is not installed, try again now and then.
const RETRY_MS = 30000;
// Tabs change in bursts (a page loading); send the list once it settles.
const SETTLE_MS = 300;

let port = null;
let sendTimer = null;

function connect() {
  try {
    port = browser.runtime.connectNative(HOST);
  } catch (e) {
    port = null;
    setTimeout(connect, RETRY_MS);
    return;
  }
  port.onMessage.addListener(onCommand);
  port.onDisconnect.addListener(() => {
    port = null;
    setTimeout(connect, RETRY_MS);
  });
  sendTabs();
}

async function sendTabs() {
  sendTimer = null;
  if (!port) {
    return;
  }
  const tabs = await browser.tabs.query({});
  const list = tabs
    .filter((t) => !t.incognito && !t.hidden)
    .map((t) => ({
      id: t.id,
      windowId: t.windowId,
      title: t.title || "",
      url: t.url || "",
      pinned: !!t.pinned,
      lastAccessed: t.lastAccessed || 0,
    }));
  if (port) {
    port.postMessage({ type: "tabs", tabs: list });
  }
}

function tabsChanged() {
  if (sendTimer === null) {
    sendTimer = setTimeout(sendTabs, SETTLE_MS);
  }
}

async function onCommand(msg) {
  if (!msg || typeof msg.id !== "number") {
    return;
  }
  try {
    if (msg.type === "activate") {
      const tab = await browser.tabs.update(msg.id, { active: true });
      await browser.windows.update(tab.windowId, { focused: true });
    } else if (msg.type === "close") {
      await browser.tabs.remove(msg.id);
    }
  } catch (e) {
    // The tab has gone already: the next list tells the app.
    tabsChanged();
  }
}

browser.tabs.onCreated.addListener(tabsChanged);
browser.tabs.onRemoved.addListener(tabsChanged);
browser.tabs.onActivated.addListener(tabsChanged);
browser.tabs.onMoved.addListener(tabsChanged);
browser.tabs.onAttached.addListener(tabsChanged);
browser.tabs.onDetached.addListener(tabsChanged);
browser.tabs.onReplaced.addListener(tabsChanged);
try {
  browser.tabs.onUpdated.addListener(tabsChanged, { properties: ["title", "url", "pinned", "hidden"] });
} catch (e) {
  // An older Firefox without this filter: listen to every update.
  browser.tabs.onUpdated.addListener(tabsChanged);
}

connect();
