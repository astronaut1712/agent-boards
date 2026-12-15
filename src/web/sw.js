// agent-boards __VERSION__: shows the pushes the server sends while the page is closed or the
// phone is locked, and opens the agent when one is tapped. It caches nothing: the page always
// comes from the server.
"use strict";

self.addEventListener("install", () => self.skipWaiting());
self.addEventListener("activate", (e) => e.waitUntil(self.clients.claim()));

// Every push shows a notification, straight away: browsers stop the pushes of a site whose
// pushes show nothing. One per agent, a newer one in its place.
self.addEventListener("push", (e) => {
  let n = {};
  try { n = e.data ? e.data.json() : {}; } catch (err) { /* shown with the defaults */ }
  const tag = n.tag || "agent-boards";
  e.waitUntil(self.registration.showNotification(n.title || "agent-boards", {
    body: n.body || "",
    tag,
    renotify: true,
    icon: "/icon-192.png",
    badge: "/badge.png",
    timestamp: n.at ? n.at * 1000 : Date.now(),
    requireInteraction: n.kind === "input",
    data: {url: n.url || "/"},
  }));
});

// A tap opens the agent: in the page if one is open, else in a new one.
self.addEventListener("notificationclick", (e) => {
  e.notification.close();
  const url = new URL((e.notification.data && e.notification.data.url) || "/", self.registration.scope);
  e.waitUntil((async () => {
    const pages = await self.clients.matchAll({type: "window", includeUncontrolled: true});
    const page = pages.find((c) => new URL(c.url).origin === url.origin);
    if (page) {
      await page.focus();
      page.postMessage({type: "open", hash: url.hash});
      return;
    }
    await self.clients.openWindow(url.href);
  })());
});
