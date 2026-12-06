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

// ---------- System check ----------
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
  const btn = ev.target.closest("[data-fix]");
  if (!btn) return;
  try {
    await invoke("enable_whpx");
    snack("Windows will ask for permission. Restart Windows when it finishes, then check again.");
  } catch (e) {
    snack(String(e));
  }
});
$("recheck").addEventListener("click", runChecks);

// ---------- Android tools ----------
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

$("install").addEventListener("click", async () => {
  for (const lic of sdk.licenses.filter((l) => !l.accepted)) {
    if (!(await askLicense(lic))) return snack("The tools can't be installed without accepting the license.");
    await invoke("sdk_accept_license", { id: lic.id });
    lic.accepted = true;
  }
  installing = true;
  renderSdk();
  $("progress").hidden = false;
  try {
    await invoke("sdk_install");
    snack("Android tools installed.");
  } catch (e) {
    snack(String(e));
  } finally {
    installing = false;
    $("progress").hidden = true;
    await loadSdk();
  }
});

listen("sdk-progress", ({ payload: p }) => {
  const name = sdk?.components.find((c) => c.path === p.path)?.displayName ?? p.path;
  const pct = p.total ? Math.floor((p.downloaded * 100) / p.total) : 0;
  const label = { downloading: `Downloading ${name} · ${pct}% of ${fmtSize(p.total)}`, extracting: `Unpacking ${name}…`, done: `${name} installed` };
  $("progress-label").textContent = label[p.phase];
  $("progress-fill").style.width = `${p.phase === "downloading" ? pct : 100}%`;
});

runChecks();
loadSdk();
