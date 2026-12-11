// "Open With" for a result, in the window's context menu, its preview's buttons, the big preview and the panel: the apps
// the system lists for the file (the shell's `apps_for`, its default first, with the code editors found on this computer
// for code), and for Markdown a direct "Open in <app>" (EazyMD, when it's installed). "Always use this app for .cs files"
// is a choice of its own at the end of the list: ticked, the app picked next is kept for the type (Settings lists it).
"use strict";

/// The apps for a file; none when the shell can't say.
async function appsFor(hit) {
  try {
    return await invoke("apps_for", { path: hit.path, code: hit.kind === "code" });
  } catch {
    return [];
  }
}

/// The app that has an action of its own for the file ("Open in EazyMD" for Markdown), or null.
async function directAppFor(hit) {
  try {
    return await invoke("direct_app_for", { path: hit.path });
  } catch {
    return null;
  }
}

/// Opens the file in `app`; with `always`, the app is kept for the file's type first. What is kept is an editor's or a
/// companion's id (`own`), else the app's bundle: an id survives the app being moved.
async function openIn(hit, app, always) {
  const extension = extensionOf(hit.path);
  if (always && extension) await invoke("set_open_with", { extension, app: app.own ? app.id : app.path, path: hit.path });
  await invoke("open_with", { path: hit.path, app: app.id, line: hit.kind === "code" ? codeLine(hit) : null });
}

/// The list of apps at (x, y) through `show(x, y, items)` (the page's menu: items are [title, action, shortcut?, enabled?],
/// null for a line). The "Always" choice shows a tick; picking it shows the list again with the tick turned.
async function showOpenWith(hit, x, y, show, failed, always = false) {
  const apps = await appsFor(hit);
  const extension = extensionOf(hit.path);
  const items = apps.length
    ? apps.map((app) => [app.name, () => openIn(hit, app, always).catch(failed)])
    : [["No other apps found", () => {}, null, false]];
  if (apps.length && extension) {
    items.push(null, [`${always ? "✓ " : ""}Always use this app for .${extension} files`,
                      () => showOpenWith(hit, x, y, show, failed, !always)]);
  }
  show(x, y, items);
}

/// The buttons for a result's actions: [the direct one, hidden until the shell says the app is there, and Open With ▾].
/// `show` is the page's menu; the page styles the buttons.
function openWithButtons(hit, show, failed) {
  const direct = element("button", "", "");
  direct.hidden = true;
  directAppFor(hit).then((app) => {
    if (!app || !direct.isConnected) return;
    direct.textContent = `Open in ${app.name}`;
    direct.hidden = false;
    direct.onclick = () => invoke("open_with", { path: hit.path, app: app.id }).catch(failed);
  });
  const choose = element("button", "", "Open With ▾");
  choose.setAttribute("aria-haspopup", "menu");
  choose.onmousedown = (event) => event.preventDefault();
  choose.onclick = () => {
    const box = choose.getBoundingClientRect();
    showOpenWith(hit, box.left, box.bottom + 4, show, failed);
  };
  return [direct, choose];
}

/// A small menu at (x, y) for pages that have none: [title, action, shortcut?, enabled?] items, null for a line.
/// It closes on a click elsewhere, on Escape (which then goes no further, so that the panel stays) and when the window
/// loses focus.
const popup = (() => {
  let menu = null;
  const hide = () => { if (menu) menu.hidden = true; };
  window.addEventListener("keydown", (event) => {
    if (menu && !menu.hidden && event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      hide();
    }
  }, true);
  document.addEventListener("mousedown", (event) => { if (menu && !menu.contains(event.target)) hide(); });
  window.addEventListener("blur", hide);
  return (x, y, items) => {
    if (!menu) {
      menu = element("div", "pv-menu");
      menu.setAttribute("role", "menu");
      document.body.append(menu);
    }
    menu.replaceChildren();
    for (const item of items) {
      if (!item) {
        menu.append(element("hr"));
        continue;
      }
      const [title, action, , enabled = true] = item;
      const button = element("button", "", title);
      button.setAttribute("role", "menuitem");
      button.disabled = !enabled;
      button.onmousedown = (event) => event.preventDefault();
      button.onclick = () => {
        hide();
        action();
      };
      menu.append(button);
    }
    menu.hidden = false;
    const { width, height } = menu.getBoundingClientRect();
    menu.style.left = `${Math.max(4, Math.min(x, innerWidth - width - 4))}px`;
    menu.style.top = `${Math.max(4, Math.min(y, innerHeight - height - 4))}px`;
  };
})();
