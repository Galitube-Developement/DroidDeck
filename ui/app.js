// DroidDeck UI (plain JS, no bundler). Talks to Rust through window.__TAURI__.
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (id) => document.getElementById(id);
const esc = (s) => String(s ?? "").replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" }[c]));
const SYMBOL = { ok: "✓", warn: "!", fail: "✕", wait: "…" };

function snack(msg) {
  const s = $("snackbar");
  s.textContent = msg;
  s.classList.add("show");
  clearTimeout(snack.t);
  snack.t = setTimeout(() => s.classList.remove("show"), 6000);
}

function fmtSize(bytes) {
  if (!bytes) return "";
  const mb = bytes / 1048576;
  return mb >= 1024 ? `${(mb / 1024).toFixed(1)} GB` : `${Math.round(mb)} MB`;
}

// ---------- Navigation ----------
let page = "phones";
function show(name) {
  page = name;
  document.querySelectorAll(".rail-item").forEach((b) => b.classList.toggle("active", b.dataset.page === name));
  document.querySelectorAll(".page").forEach((p) => (p.hidden = p.id !== `page-${name}`));
  if (name === "phones") refreshPhones();
  if (name === "setup" && !show.setupLoaded) {
    show.setupLoaded = true;
    runChecks();
    loadSdk();
  }
}
document.querySelectorAll(".rail-item").forEach((b) => b.addEventListener("click", () => show(b.dataset.page)));
document.addEventListener("click", (e) => {
  const g = e.target.closest("[data-goto]");
  if (g) show(g.dataset.goto);
});

// ---------- Licenses ----------
function askLicense(lic) {
  return new Promise((resolve) => {
    const d = $("license");
    $("license-text").textContent = lic.text;
    const done = (ok) => { d.close(); resolve(ok); };
    $("accept").onclick = () => done(true);
    $("decline").onclick = () => done(false);
    d.oncancel = () => resolve(false);
    d.showModal();
  });
}

/// Ask for each license that isn't accepted yet. False if the user declines.
async function acceptLicenses(licenses) {
  for (const lic of licenses.filter((l) => !l.accepted)) {
    if (!(await askLicense(lic))) return false;
    await invoke("sdk_accept_license", { id: lic.id });
    lic.accepted = true;
  }
  return true;
}

function confirmDialog(title, text, yes = "Delete") {
  return new Promise((resolve) => {
    const d = $("confirm");
    $("confirm-title").textContent = title;
    $("confirm-text").textContent = text;
    $("confirm-yes").textContent = yes;
    const done = (ok) => { d.close(); resolve(ok); };
    $("confirm-yes").onclick = () => done(true);
    $("confirm-no").onclick = () => done(false);
    d.oncancel = () => resolve(false);
    d.showModal();
  });
}

// Progress events go to whichever bar is waiting for them.
let progressTarget = null;
listen("sdk-progress", ({ payload: p }) => {
  if (!progressTarget) return;
  const name = progressTarget.name(p.path);
  const pct = p.total ? Math.floor((p.downloaded * 100) / p.total) : 0;
  const label = { downloading: `Downloading ${name} · ${pct}% of ${fmtSize(p.total)}`, extracting: `Unpacking ${name}…`, done: `${name} installed` };
  progressTarget.label.textContent = label[p.phase];
  progressTarget.fill.style.width = `${p.phase === "downloading" ? pct : 100}%`;
});

// ---------- Phones ----------
const STATE_LABEL = { stopped: "Stopped", starting: "Starting", booting: "Booting", running: "Running", stopping: "Stopping" };
const ICON = {
  play: '<svg viewBox="0 0 24 24"><path d="M8 5v14l11-7z"/></svg>',
  stop: '<svg viewBox="0 0 24 24"><path d="M7 7h10v10H7z"/></svg>',
  del: '<svg viewBox="0 0 24 24"><path d="M9 3h6l1 2h4v2H4V5h4zm-3 6h12l-1 12H7z"/></svg>',
  copy: '<svg viewBox="0 0 24 24"><path d="M8 3h11v13h-2V5H8zM5 7h10v14H5z"/></svg>',
};
let catalog = null;
let phones = [];
const busy = new Set();

function imageLabel(path) {
  const img = catalog?.images.find((i) => i.path === path);
  if (img) return `Android ${img.androidVersion}${img.playStore ? '<span class="badge">Play</span>' : ""}`;
  const m = /android-(\d+)/.exec(path);
  return m ? `API ${m[1]}` : esc(path);
}

let lastRender = "";
function renderPhones() {
  // Polling calls this every 2 s. Rebuilding identical HTML would swap the
  // buttons out from under a click in progress, so skip when nothing changed.
  const key = JSON.stringify([phones, [...busy], !!catalog]);
  if (key === lastRender) return;
  lastRender = key;
  const running = phones.filter((p) => p.state !== "stopped").length;
  $("phones-summary").textContent = phones.length
    ? `${phones.length} phone${phones.length > 1 ? "s" : ""}, ${running} running.`
    : "Create a phone to get started.";
  $("phones-empty").hidden = phones.length > 0;
  $("phones").innerHTML = phones
    .map((p) => {
      const on = p.state !== "stopped";
      const b = busy.has(p.id);
      return `<article class="phone" data-id="${esc(p.id)}">
        <div class="phone-head">
          <h3>${esc(p.name)}</h3>
          <span class="state ${p.state}">${STATE_LABEL[p.state]}</span>
        </div>
        <div class="specs">${imageLabel(p.image)}<br>${p.cores} cores · ${p.ramMb / 1024} GB · ${p.width} × ${p.height}</div>
        ${p.serial ? `<div class="serial" title="adb serial">${esc(p.serial)}</div>` : ""}
        <div class="phone-actions">
          ${on
            ? `<button class="btn tonal small" data-act="stop" ${b || p.state === "stopping" ? "disabled" : ""}>${ICON.stop}&nbsp;Stop</button>`
            : `<button class="btn filled small" data-act="start" ${b ? "disabled" : ""}>${ICON.play}&nbsp;Start</button>`}
          <span class="spacer"></span>
          ${p.serial ? `<button class="icon-btn" data-act="copy" title="Copy adb serial">${ICON.copy}</button>` : ""}
          <button class="icon-btn" data-act="delete" title="${on ? "Stop the phone to delete it" : "Delete"}" ${on || b ? "disabled" : ""}>${ICON.del}</button>
        </div>
      </article>`;
    })
    .join("");
}

async function refreshPhones() {
  try {
    phones = await invoke("instances_list");
    renderPhones();
  } catch (e) {
    $("phones-summary").textContent = String(e);
  }
}

async function loadCatalog(refresh = false) {
  try {
    catalog = await invoke("image_catalog", { refresh });
    $("tools-banner").hidden = catalog.toolsReady;
    renderPhones();
  } catch (e) {
    snack("Could not load the Android versions from Google: " + e);
  }
}

$("phones").addEventListener("click", async (e) => {
  const btn = e.target.closest("[data-act]");
  if (!btn) return;
  const id = btn.closest(".phone").dataset.id;
  const p = phones.find((x) => x.id === id);
  if (btn.dataset.act === "copy") {
    await navigator.clipboard.writeText(p.serial);
    return snack(`Copied ${p.serial}`);
  }
  if (btn.dataset.act === "delete" && !(await confirmDialog(`Delete ${p.name}?`, "Its apps and data are removed for good. This can't be undone."))) return;
  busy.add(id);
  renderPhones();
  try {
    await invoke(`instance_${btn.dataset.act}`, { id });
    if (btn.dataset.act === "delete") snack(`${p.name} deleted.`);
  } catch (err) {
    snack(String(err));
  } finally {
    busy.delete(id);
    await refreshPhones();
  }
});

// Poll while the Phones page is visible.
setInterval(() => {
  if (page === "phones" && !document.hidden) refreshPhones();
}, 2000);

// ---------- New phone ----------
const RAM_CHOICES = [2048, 3072, 4096, 6144, 8192];

function fillCreateForm() {
  const imgs = catalog.images;
  $("f-image").innerHTML = imgs
    .map((i) => `<option value="${esc(i.path)}" ${i.recommended ? "selected" : ""}>Android ${esc(i.androidVersion)} · ${i.playStore ? "Google Play" : "Google APIs"}${i.installed ? "" : ` · ${fmtSize(i.size)} download`}${i.recommended ? " (recommended)" : ""}</option>`)
    .join("");
  $("f-screen").innerHTML = catalog.presets.map((p, i) => `<option value="${i}">${esc(p.label)}</option>`).join("");
  const cores = [1, 2, 4, 6, 8, 12, 16].filter((n) => n <= catalog.maxCores);
  $("f-cores").innerHTML = cores.map((n) => `<option value="${n}" ${n === 4 ? "selected" : ""}>${n}</option>`).join("");
  $("f-ram").innerHTML = RAM_CHOICES.map((mb) => `<option value="${mb}" ${mb === 4096 ? "selected" : ""}>${mb / 1024} GB</option>`).join("");
  $("f-name").value = `Phone ${phones.length + 1}`;
  updateNote();
}

function updateNote() {
  const img = catalog.images.find((i) => i.path === $("f-image").value);
  $("f-note").textContent = !img ? "" : img.installed
    ? ""
    : `Android ${img.androidVersion} is downloaded once (${fmtSize(img.size)}) and shared by every phone that uses it.`;
}
$("f-image").addEventListener("change", updateNote);

$("new-phone").addEventListener("click", async () => {
  if (!catalog) await loadCatalog();
  if (!catalog) return;
  if (!catalog.toolsReady) {
    snack("Install the Android tools first.");
    return show("setup");
  }
  fillCreateForm();
  $("create-progress").hidden = true;
  $("create-ok").disabled = false;
  $("create").showModal();
  $("f-name").select();
});

$("create-cancel").addEventListener("click", () => $("create").close());
$("create").addEventListener("cancel", (e) => {
  if ($("create-ok").disabled) e.preventDefault(); // downloading: keep the dialog
});

$("create-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  const img = catalog.images.find((i) => i.path === $("f-image").value);
  const preset = catalog.presets[+$("f-screen").value];
  const lic = catalog.licenses.filter((l) => l.id === img.license);
  if (!(await acceptLicenses(lic))) return snack("The image can't be downloaded without accepting its license.");

  $("create-ok").disabled = true;
  $("create-cancel").disabled = true;
  try {
    if (!img.installed) {
      $("create-progress").hidden = false;
      progressTarget = { label: $("create-progress-label"), fill: $("create-progress-fill"), name: () => `Android ${img.androidVersion}` };
      await invoke("image_install", { path: img.path });
      img.installed = true;
    }
    const cfg = await invoke("instance_create", {
      new: {
        name: $("f-name").value.trim(),
        image: img.path,
        cores: +$("f-cores").value,
        ramMb: +$("f-ram").value,
        width: preset.width,
        height: preset.height,
        dpi: preset.dpi,
      },
    });
    $("create").close();
    snack(`${cfg.name} created. Press Start to boot it.`);
    await refreshPhones();
  } catch (err) {
    snack(String(err));
  } finally {
    progressTarget = null;
    $("create-ok").disabled = false;
    $("create-cancel").disabled = false;
    $("create-progress").hidden = true;
  }
});

// ---------- Setup: system check ----------
async function runChecks() {
  $("prereq-summary").textContent = "Checking your PC…";
  $("recheck").disabled = true;
  try {
    const r = await invoke("prereq_check");
    const failed = r.checks.filter((c) => c.status === "fail").length;
    const warned = r.checks.filter((c) => c.status === "warn").length;
    $("prereq-summary").textContent = r.ready
      ? `Ready to run Android${warned ? `, with ${warned} warning${warned > 1 ? "s" : ""}` : ""}.${r.cpuName ? " " + r.cpuName : ""}`
      : `${failed} problem${failed > 1 ? "s" : ""} to fix before phones can start.`;
    $("checks").innerHTML = r.checks
      .map(
        (c) => `<li>
          <span class="icon ${c.status}" aria-label="${c.status}">${SYMBOL[c.status]}</span>
          <div><div class="title">${esc(c.title)}</div><div class="detail">${esc(c.detail)}</div>
          ${c.hint ? `<div class="hint">${esc(c.hint)}</div>` : ""}</div>
          ${c.fix === "enableWhpx" ? `<button class="btn tonal small" data-fix="enableWhpx">Turn on</button>` : "<span></span>"}
        </li>`
      )
      .join("");
  } catch (e) {
    $("prereq-summary").textContent = "The check could not run.";
    snack(String(e));
  } finally {
    $("recheck").disabled = false;
  }
}

$("checks").addEventListener("click", async (ev) => {
  if (!ev.target.closest("[data-fix]")) return;
  try {
    await invoke("enable_whpx");
    snack("Windows will ask for permission. Restart Windows when it finishes, then check again.");
  } catch (e) {
    snack(String(e));
  }
});
$("recheck").addEventListener("click", runChecks);

// ---------- Setup: Android tools ----------
let sdk = null;
let installing = false;

async function loadSdk(refresh = false) {
  try {
    sdk = await invoke("sdk_status", { refresh });
    renderSdk();
  } catch (e) {
    $("sdk-summary").textContent = "Could not reach Google's download server. Check your connection.";
    snack(String(e));
  }
}

function renderSdk() {
  const todo = sdk.components.filter((c) => c.updateAvailable);
  const total = todo.reduce((n, c) => n + c.size, 0);
  $("sdk-summary").textContent = todo.length
    ? `${todo.length} to install or update (${fmtSize(total)} download).`
    : "Everything is installed and up to date.";
  $("components").innerHTML = sdk.components
    .map((c) => {
      const state = c.installed ? (c.updateAvailable ? "warn" : "ok") : "wait";
      const status = c.installed
        ? c.updateAvailable ? `${c.installed} → ${c.latest}` : c.installed
        : `Not installed · ${fmtSize(c.size)}`;
      return `<li>
        <span class="icon ${state}">${SYMBOL[state]}</span>
        <div><div class="title">${esc(c.displayName)}</div><div class="detail">${esc(status)}</div></div>
        <span class="chip ${c.updateAvailable ? "" : "ok"}">${c.updateAvailable ? "Needed" : "Installed"}</span>
      </li>`;
    })
    .join("");
  $("sdk-root").textContent = `Installed to ${sdk.sdkRoot}`;
  $("install").textContent = todo.some((c) => c.installed) ? "Update" : "Install";
  $("install").disabled = installing || !todo.length;
}

$("install").addEventListener("click", async () => {
  if (!(await acceptLicenses(sdk.licenses))) return snack("The tools can't be installed without accepting the license.");
  installing = true;
  renderSdk();
  $("progress").hidden = false;
  progressTarget = {
    label: $("progress-label"),
    fill: $("progress-fill"),
    name: (path) => sdk?.components.find((c) => c.path === path)?.displayName ?? path,
  };
  try {
    await invoke("sdk_install");
    snack("Android tools installed. You can create phones now.");
  } catch (e) {
    snack(String(e));
  } finally {
    installing = false;
    progressTarget = null;
    $("progress").hidden = true;
    await loadSdk();
    await loadCatalog();
  }
});

// ---------- Start ----------
(async () => {
  await refreshPhones();
  await loadCatalog();
  // First run: nothing installed yet, so open Setup.
  if (catalog && !catalog.toolsReady && phones.length === 0) show("setup");
})();
