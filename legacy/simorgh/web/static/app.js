/* Simorgh dashboard — vanilla JS, no dependencies. */
"use strict";

const I18N = {
  fa: {
    tagline: "یک لایه اجرای تمیز و سریع برای بازی‌های ویندوزی — روی هر لینوکس، x86_64 و ARM64",
    score: "امتیاز سلامت",
    tabs: { dashboard: "سیستم", games: "بازی‌ها", runtimes: "اجراگرها", settings: "تنظیمات" },
    findings: "یافته‌های بررسی سیستم",
    arch: "معماری", kernel: "کرنل", pagesize: "اندازه صفحه", ntsync: "NTSYNC",
    vulkan: "Vulkan", ram: "رم", gpu: "گرافیک", cpu: "پردازنده", distro: "توزیع",
    yes: "بله", no: "خیر", active: "فعال", inactive: "غیرفعال", unknown: "نامشخص",
    addGame: "افزودن بازی", name: "نام بازی", exe: "مسیر فایل exe.", args: "آرگومان‌ها",
    profile: "پروفایل", add: "افزودن", library: "کتابخانه بازی‌ها",
    emptyGames: "هنوز بازی‌ای اضافه نشده. یک فایل exe. ویندوزی اضافه کنید.",
    launch: "اجرا", plan: "پلن اجرا", log: "لاگ", remove: "حذف", tune: "تنظیم",
    installed: "اجراگرهای نصب‌شده", available: "قابل نصب", install: "نصب",
    installing: "در حال نصب…", none: "چیزی پیدا نشد",
    runtimeNote: "نکته: دانلود از GitHub Releases انجام می‌شود. اگر شبکه محدود است، آرشیو را دستی دانلود و با CLI نصب کنید: simorgh runtime install <kind> --from-file <path>",
    settings: "تنظیمات سراسری",
    settingsNote: "این تنظیمات پیش‌فرض همه بازی‌ها هستند؛ هر بازی می‌تواند override riêng داشته باشد.",
    gamemode: "GameMode (بوست CPU)", mangohud: "MangoHud (اورلی FPS)",
    gamescope: "Gamescope (کامپوزیتور گیمینگ)", wayland: "ترجیح Wayland",
    ntsyncPref: "ترجیح NTSYNC", shaderCache: "کش شیدر", defaultProfile: "پروفایل پیش‌فرض",
    command: "دستور", environment: "محیط", notes: "یادداشت‌ها", runtime: "اجراگر",
    prefix: "Prefix", confirmLaunch: "اجرای واقعی", dryRun: "فقط نمایش پلن",
    close: "بستن", launched: "اجرا شد", launchFailed: "اجرا ممکن نیست",
    added: "بازی اضافه شد", removed: "حذف شد", saved: "ذخیره شد",
    confirmRemove: "این بازی از کتابخانه حذف شود؟",
    footer: "سیمرغ — الهام‌گرفته از Proton، Hangover، Winlator، Lutris و SteamOS · ساخته‌شده با پایتون خالص",
    profiles: {
      performance: "عملکرد", balanced: "متعادل", compatibility: "سازگاری",
      battery: "کم‌مصرف", debug: "عیب‌یابی",
    },
    archNote: { x64: "۶۴ بیتی", x86: "۳۲ بیتی", arm64: "ARM64 نیتیو", arm32: "ARM32" },
    running: "در حال اجرا",
  },
  en: {
    tagline: "One clean, fast Windows-game runtime — on every Linux, x86_64 & ARM64",
    score: "Health score",
    tabs: { dashboard: "System", games: "Games", runtimes: "Runtimes", settings: "Settings" },
    findings: "System findings",
    arch: "Architecture", kernel: "Kernel", pagesize: "Page size", ntsync: "NTSYNC",
    vulkan: "Vulkan", ram: "RAM", gpu: "GPU", cpu: "CPU", distro: "Distro",
    yes: "yes", no: "no", active: "active", inactive: "inactive", unknown: "unknown",
    addGame: "Add a game", name: "Game name", exe: "Path to .exe", args: "Arguments",
    profile: "Profile", add: "Add", library: "Game library",
    emptyGames: "No games yet. Add a Windows .exe to get started.",
    launch: "Launch", plan: "Launch plan", log: "Log", remove: "Remove", tune: "Tune",
    installed: "Installed runtimes", available: "Available to install", install: "Install",
    installing: "Installing…", none: "Nothing found",
    runtimeNote: "Note: downloads come from GitHub Releases. On restricted networks, download the archive manually and install via CLI: simorgh runtime install <kind> --from-file <path>",
    settings: "Global settings",
    settingsNote: "These are defaults for all games; each game can override them.",
    gamemode: "GameMode (CPU boost)", mangohud: "MangoHud (FPS overlay)",
    gamescope: "Gamescope (gaming compositor)", wayland: "Prefer Wayland",
    ntsyncPref: "Prefer NTSYNC", shaderCache: "Shader cache", defaultProfile: "Default profile",
    command: "Command", environment: "Environment", notes: "Notes", runtime: "Runtime",
    prefix: "Prefix", confirmLaunch: "Launch for real", dryRun: "Show plan only",
    close: "Close", launched: "Launched", launchFailed: "Cannot launch",
    added: "Game added", removed: "Removed", saved: "Saved",
    confirmRemove: "Remove this game from the library?",
    footer: "Simorgh — inspired by Proton, Hangover, Winlator, Lutris & SteamOS · built with pure Python",
    profiles: {
      performance: "Performance", balanced: "Balanced", compatibility: "Compatibility",
      battery: "Battery", debug: "Debug",
    },
    archNote: { x64: "64-bit", x86: "32-bit", arm64: "ARM64 native", arm32: "ARM32" },
    running: "Running",
  },
};

let LANG = localStorage.getItem("simorgh-lang") || "fa";
let TAB = "dashboard";
let SYS = null, GAMES = [], RUNTIMES = null, CFG = null, PROFILES = {};
let installTimer = null;

const $ = (id) => document.getElementById(id);
const t = (k) => I18N[LANG][k] ?? k;

async function api(path, method = "GET", body = null) {
  const opt = { method, headers: { "Content-Type": "application/json" } };
  if (body) opt.body = JSON.stringify(body);
  const res = await fetch(path, opt);
  const data = await res.json().catch(() => ({}));
  if (!res.ok) throw new Error(data.error || res.statusText);
  return data;
}

function toast(msg, isErr = false) {
  const el = $("toast");
  el.textContent = msg;
  el.className = "toast" + (isErr ? " err" : "");
  setTimeout(() => el.classList.add("hidden"), 3200);
}

function esc(s) {
  return String(s ?? "").replace(/[&<>"']/g, (c) =>
    ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
}

/* ---------------------------------------------------------------- render */

function renderChrome() {
  document.body.dir = LANG === "fa" ? "rtl" : "ltr";
  document.documentElement.lang = LANG;
  $("tagline").textContent = t("tagline");
  $("scoreLabel").textContent = t("score");
  $("langBtn").textContent = LANG === "fa" ? "EN" : "فا";
  $("tabs").innerHTML = Object.entries(I18N[LANG].tabs).map(([k, v]) =>
    `<button class="tab ${k === TAB ? "active" : ""}" data-tab="${k}">${v}</button>`).join("");
  $("tabs").querySelectorAll(".tab").forEach((b) =>
    b.addEventListener("click", () => { TAB = b.dataset.tab; renderAll(); }));
  $("footer").textContent = t("footer");
  ["dashboard", "games", "runtimes", "settings"].forEach((v) =>
    $(`view-${v}`).classList.toggle("hidden", v !== TAB));
}

function sysCard(label, value, sub = "") {
  return `<div class="card"><h3>${label}</h3><div class="big">${value}</div>${sub ? `<div class="sub">${sub}</div>` : ""}</div>`;
}

function renderDashboard() {
  if (!SYS) return;
  const i = SYS.info;
  $("scoreVal").textContent = SYS.score;
  $("scoreVal").style.color = SYS.score >= 80 ? "var(--green)" : SYS.score >= 50 ? "var(--yellow)" : "var(--red)";
  const gpu = i.gpus?.[0]?.name || t("unknown");
  $("sysCards").innerHTML = [
    sysCard(t("arch"), i.arch, i.distro.name),
    sysCard(t("kernel"), i.kernel, `page ${i.page_size}`),
    sysCard(t("ntsync"), i.ntsync.usable ? t("active") : t("inactive"), i.ntsync.kernel_ok ? "kernel ≥ 6.14" : "kernel < 6.14"),
    sysCard(t("vulkan"), i.vulkan.available ? (i.vulkan.version || t("yes")) : t("no"), i.vulkan.driver || ""),
    sysCard(t("cpu"), i.cpu.model, `${i.cpu.cores} cores`),
    sysCard(t("ram"), i.memory.total_gb + " GB", `${i.memory.available_gb} GB free`),
    sysCard(t("gpu"), gpu),
    sysCard(t("pagesize"), i.page_size, i.page_size === 4096 ? "Windows ABI ✓" : "⚠"),
  ].join("");
  $("findingsTitle").textContent = t("findings");
  const icons = { ok: "✔", warn: "⚠", error: "✖", info: "•" };
  $("findings").innerHTML = SYS.findings.map((f) => `
    <div class="finding ${f.severity}">
      <span class="ico">${icons[f.severity]}</span>
      <div>
        <div>${esc(LANG === "fa" ? f.title_fa : f.title)}</div>
        ${(LANG === "fa" ? f.fix_fa : f.fix) ? `<div class="fix">↳ ${esc(LANG === "fa" ? f.fix_fa : f.fix)}</div>` : ""}
      </div>
    </div>`).join("");
}

function profileOptions(selected) {
  return Object.keys(PROFILES).map((p) =>
    `<option value="${p}" ${p === selected ? "selected" : ""}>${I18N[LANG].profiles[p] || p}</option>`).join("");
}

function renderGames() {
  $("addGameTitle").textContent = t("addGame");
  $("lblName").textContent = t("name");
  $("lblExe").textContent = t("exe");
  $("lblArgs").textContent = t("args");
  $("lblProfile").textContent = t("profile");
  $("addBtn").textContent = t("add");
  $("gProfile").innerHTML = profileOptions("balanced");
  $("libraryTitle").textContent = t("library");
  if (!GAMES.length) {
    $("gameGrid").innerHTML = `<div class="empty" style="grid-column:1/-1">${t("emptyGames")}</div>`;
    return;
  }
  $("gameGrid").innerHTML = GAMES.map((g) => `
    <div class="card game-card">
      <div class="top">
        <span class="name">${esc(g.name)}</span>
        <span class="badge gold">${esc(g.arch)}${g.arm64ec ? " EC" : ""}</span>
      </div>
      <div class="meta mono">${esc(g.exe)}</div>
      <div class="top">
        <span class="badge">${I18N[LANG].profiles[g.profile] || g.profile}</span>
        <span class="badge blue">${esc(g.runtime)}</span>
        ${g.launch_count ? `<span class="badge green">${g.launch_count}×</span>` : ""}
      </div>
      <div class="form-row single" style="margin:0">
        <select data-tune="${g.id}">${profileOptions(g.profile)}</select>
      </div>
      <div class="actions">
        <button class="btn primary small" data-launch="${g.id}">▶ ${t("launch")}</button>
        <button class="btn small" data-plan="${g.id}">${t("plan")}</button>
        <button class="btn small" data-log="${g.id}">${t("log")}</button>
        <button class="btn danger small" data-remove="${g.id}">${t("remove")}</button>
      </div>
    </div>`).join("");
  $("gameGrid").querySelectorAll("[data-launch]").forEach((b) =>
    b.addEventListener("click", () => showPlan(b.dataset.launch, true)));
  $("gameGrid").querySelectorAll("[data-plan]").forEach((b) =>
    b.addEventListener("click", () => showPlan(b.dataset.plan, false)));
  $("gameGrid").querySelectorAll("[data-log]").forEach((b) =>
    b.addEventListener("click", () => showLog(b.dataset.log)));
  $("gameGrid").querySelectorAll("[data-remove]").forEach((b) =>
    b.addEventListener("click", async () => {
      if (!confirm(t("confirmRemove"))) return;
      await api(`/api/games/${b.dataset.remove}`, "DELETE");
      toast(t("removed")); await refreshGames();
    }));
  $("gameGrid").querySelectorAll("[data-tune]").forEach((s) =>
    s.addEventListener("change", async () => {
      await api(`/api/games/${s.dataset.tune}/tune`, "POST", { profile: s.value });
      toast(t("saved")); await refreshGames();
    }));
}

function renderRuntimes() {
  $("installedTitle").textContent = t("installed");
  $("availableTitle").textContent = t("available");
  $("runtimeNote").textContent = t("runtimeNote");
  if (!RUNTIMES) return;
  const rows = [];
  RUNTIMES.proton.forEach((p) => rows.push(["Proton", p.version, p.path]));
  RUNTIMES.wine.forEach((w) => rows.push([w.hangover ? "Hangover" : "Wine", w.version || "?", w.wine || w.path]));
  RUNTIMES.graphics.forEach((g) => rows.push([g.kind, g.version, g.path]));
  RUNTIMES.translators.forEach((tr) => rows.push(["CPU", tr.name, tr.path]));
  if (RUNTIMES.umu) rows.push(["umu-run", "", RUNTIMES.umu]);
  $("installedRuntimes").innerHTML = rows.length
    ? `<table><tr><th>${t("runtime")}</th><th>Version</th><th>Path</th></tr>${rows.map((r) =>
        `<tr><td>${esc(r[0])}</td><td>${esc(r[1])}</td><td class="mono">${esc(r[2])}</td></tr>`).join("")}</table>`
    : `<div class="empty">${t("none")}</div>`;
}

async function renderAvailable() {
  const avail = await api("/api/runtimes/available");
  $("availableRuntimes").innerHTML = Object.entries(avail).map(([k, v]) => `
    <div class="card">
      <div class="top" style="display:flex;align-items:center;gap:8px">
        <b style="flex:1">${esc(k)}</b>
        <button class="btn small primary" data-install="${k}">${t("install")}</button>
      </div>
      <div class="sub" style="margin-top:6px">${esc(v.desc)}</div>
      <div class="sub mono">${esc(v.repo)}</div>
    </div>`).join("");
  $("availableRuntimes").querySelectorAll("[data-install]").forEach((b) =>
    b.addEventListener("click", async () => {
      b.disabled = true; b.innerHTML = `<span class="spin">⏳</span> ${t("installing")}`;
      try {
        await api("/api/runtimes/install", "POST", { kind: b.dataset.install });
        pollInstall();
      } catch (e) { toast(e.message, true); b.disabled = false; b.textContent = t("install"); }
    }));
}

function pollInstall() {
  clearInterval(installTimer);
  installTimer = setInterval(async () => {
    const st = await api("/api/install-status");
    if (!st.running) {
      clearInterval(installTimer);
      toast(st.message, !st.result);
      await refreshRuntimes(); await renderAvailable();
    }
  }, 1500);
}

function renderSettings() {
  if (!CFG) return;
  const toggles = [
    ["use_gamemode", t("gamemode")],
    ["use_mangohud", t("mangohud")],
    ["use_gamescope", t("gamescope")],
    ["prefer_wayland", t("wayland")],
    ["prefer_ntsync", t("ntsyncPref")],
    ["shader_cache", t("shaderCache")],
  ];
  $("settingsCard").innerHTML = `
    <div class="section-title" style="margin-top:0">${t("settings")}</div>
    ${toggles.map(([k, label]) => `
      <div class="toggle-row">
        <div>${label}</div>
        <label class="switch"><input type="checkbox" data-cfg="${k}" ${CFG[k] ? "checked" : ""}><span class="slider"></span></label>
      </div>`).join("")}
    <div class="toggle-row">
      <div>${t("defaultProfile")}</div>
      <select data-cfg-select="default_profile" style="width:200px">${profileOptions(CFG.default_profile)}</select>
    </div>`;
  $("settingsNote").textContent = t("settingsNote");
  $("settingsCard").querySelectorAll("[data-cfg]").forEach((cb) =>
    cb.addEventListener("change", async () => {
      await api("/api/config", "POST", { key: cb.dataset.cfg, value: cb.checked });
      CFG = await api("/api/config"); toast(t("saved"));
    }));
  $("settingsCard").querySelectorAll("[data-cfg-select]").forEach((s) =>
    s.addEventListener("change", async () => {
      await api("/api/config", "POST", { key: s.dataset.cfgSelect, value: s.value });
      CFG = await api("/api/config"); toast(t("saved"));
    }));
}

/* ---------------------------------------------------------------- modals */

function openModal(title, bodyHtml, actions) {
  $("modalTitle").textContent = title;
  $("modalBody").innerHTML = bodyHtml;
  $("modalActions").innerHTML = "";
  actions.forEach(([label, cls, fn]) => {
    const b = document.createElement("button");
    b.className = "btn " + cls; b.textContent = label;
    b.addEventListener("click", fn);
    $("modalActions").appendChild(b);
  });
  $("modalBackdrop").classList.remove("hidden");
}
function closeModal() { $("modalBackdrop").classList.add("hidden"); }
$("modalBackdrop").addEventListener("click", (e) => { if (e.target === $("modalBackdrop")) closeModal(); });

async function showPlan(gid, launchIntent) {
  let plan;
  try { plan = await api(`/api/games/${gid}/plan`); }
  catch (e) { return toast(e.message, true); }
  const envLines = Object.entries(plan.env || {}).map(([k, v]) => `${k}=${v}`).join("\n");
  const body = `
    <div class="top" style="display:flex;gap:8px;flex-wrap:wrap;margin-bottom:12px">
      <span class="badge gold">${esc(plan.runtime_kind || "?")}</span>
      <span class="badge">${I18N[LANG].profiles[plan.profile] || plan.profile}</span>
      <span class="badge blue">${esc(plan.game_arch || "")}</span>
    </div>
    ${!plan.ok ? `<div class="note" style="border-color:var(--red)">${t("launchFailed")}</div>` : ""}
    <h3 style="margin:10px 0 6px">${t("command")}</h3>
    <pre>${esc((plan.command || []).join(" ")) || "—"}</pre>
    <h3 style="margin:10px 0 6px">${t("notes")}</h3>
    <pre>${esc((plan.notes || []).join("\n")) || "—"}</pre>
    <h3 style="margin:10px 0 6px">${t("environment")}</h3>
    <pre>${esc(envLines) || "—"}</pre>`;
  const actions = [[t("close"), "", closeModal]];
  if (plan.ok && launchIntent) {
    actions.unshift([t("confirmLaunch"), "primary", async () => {
      try {
        const res = await api(`/api/games/${gid}/launch`, "POST", {});
        toast(`${t("launched")} (pid ${res.pid})`);
        closeModal(); await refreshGames();
      } catch (e) { toast(e.message, true); }
    }]);
  }
  openModal(`${t("plan")}: ${esc(plan.name || gid)}`, body, actions);
}

async function showLog(gid) {
  const data = await api(`/api/games/${gid}/log`);
  openModal(`${t("log")}: ${gid}`, `<pre>${esc(data.log) || "—"}</pre>`,
    [[t("close"), "", closeModal]]);
}

/* ---------------------------------------------------------------- data */

async function refreshGames() { GAMES = await api("/api/games"); renderGames(); }
async function refreshRuntimes() { RUNTIMES = await api("/api/runtimes"); renderRuntimes(); }

async function refreshAll() {
  [SYS, GAMES, RUNTIMES, CFG, PROFILES] = await Promise.all([
    api("/api/system"), api("/api/games"), api("/api/runtimes"),
    api("/api/config"), api("/api/profiles"),
  ]);
  renderAll();
  if (TAB === "runtimes") renderAvailable();
}

function renderAll() {
  renderChrome();
  renderDashboard();
  renderGames();
  renderRuntimes();
  renderSettings();
}

/* ---------------------------------------------------------------- events */

$("langBtn").addEventListener("click", () => {
  LANG = LANG === "fa" ? "en" : "fa";
  localStorage.setItem("simorgh-lang", LANG);
  renderAll();
  if (TAB === "runtimes") renderAvailable();
});

$("addBtn").addEventListener("click", async () => {
  const name = $("gName").value.trim(), exe = $("gExe").value.trim();
  if (!name || !exe) return toast(LANG === "fa" ? "نام و مسیر exe لازم است" : "Name and exe path required", true);
  try {
    await api("/api/games", "POST", {
      name, exe, args: $("gArgs").value, profile: $("gProfile").value,
    });
    $("gName").value = ""; $("gExe").value = ""; $("gArgs").value = "";
    toast(t("added")); await refreshGames();
  } catch (e) { toast(e.message, true); }
});

refreshAll().catch((e) => toast(e.message, true));
setInterval(async () => { if (TAB === "dashboard") { SYS = await api("/api/system"); renderDashboard(); } }, 15000);
