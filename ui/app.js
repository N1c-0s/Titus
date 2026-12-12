// Interface de Titus — JavaScript sans dépendance ni étape de build.
// L'API Tauri est exposée par window.__TAURI__ (withGlobalTauri).

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const { open, ask } = window.__TAURI__.dialog;
const { getCurrentWebview } = window.__TAURI__.webview;

const $ = (id) => document.getElementById(id);

/** Au-delà, c'est probablement un disque dur externe : double confirmation. */
const BIG_DRIVE = 256 * 1024 ** 3;

const state = {
  drives: [],
  image: null, // { path, name, size, sizeText }
  busy: false,
  startedAt: 0,
  tab: "write", // "write" | "multiboot" | "diag" | "soon"
  job: null, // "write" | "verify" | "diag" | "addiso"
  mbFolder: null, // partition Ventoy choisie
};

// ---------- Clés USB ----------

async function refreshDrives() {
  if (state.busy) return;
  const previous = $("drive").value;
  let drives;
  try {
    drives = await invoke("list_drives");
  } catch (e) {
    showMessage(String(e), "error");
    drives = [];
  }
  // Ne pas reconstruire la liste si rien n'a changé (évite de fermer le menu ouvert).
  if (JSON.stringify(drives) === JSON.stringify(state.drives) && $("drive").options.length) return;
  state.drives = drives;
  const select = $("drive");
  select.innerHTML = "";
  if (state.drives.length === 0) {
    select.append(new Option("Aucune clé USB détectée", ""));
    $("drive-hint").textContent = "Branche une clé : elle apparaîtra automatiquement.";
    $("why").hidden = false;
  } else {
    for (const d of state.drives) select.append(new Option(d.label, String(d.index)));
    if (state.drives.some((d) => String(d.index) === previous)) select.value = previous;
    $("drive-hint").textContent = "";
    $("why").hidden = true;
  }
  updateStart();
}

function selectedDrive() {
  return state.drives.find((d) => String(d.index) === $("drive").value) ?? null;
}

async function showReport() {
  $("report").textContent = "Analyse des disques…";
  $("report-box").hidden = false;
  try {
    $("report").textContent = await invoke("disk_report");
  } catch (e) {
    $("report").textContent = String(e);
  }
}

// ---------- Image ----------

async function setImage(path) {
  try {
    state.image = await invoke("image_info", { path });
    $("image-name").textContent = state.image.name;
    $("image-size").textContent = state.image.sizeText;
    $("image-boot").textContent = state.image.verdict;
    $("image-boot").className = "boot " + (state.image.ddBootable ? "good" : "bad");
    $("image-empty").hidden = true;
    $("image-chosen").hidden = false;
    showMessage("");
  } catch (e) {
    showMessage(String(e), "error");
  }
  updateStart();
}

function clearImage() {
  state.image = null;
  $("image-empty").hidden = false;
  $("image-chosen").hidden = true;
  updateStart();
}

async function browse() {
  const path = await open({
    multiple: false,
    filters: [{ name: "Images disque", extensions: ["iso", "img"] }],
  });
  if (path) setImage(path);
}

// ---------- Écriture ----------

function updateStart() {
  const d = selectedDrive();
  if (state.tab === "multiboot" || state.tab === "catalog") {
    // Les actions de ces onglets leur sont propres ; le pied ne sert qu'au message.
    $("start").hidden = true;
    $("verify-only").hidden = true;
    if (state.tab === "catalog") updateDl();
    return;
  }
  $("start").hidden = false;
  if (state.tab === "diag") {
    $("start").textContent = "Lancer le test";
    $("start").disabled = state.busy || !d;
    $("verify-only").hidden = true;
    return;
  }
  $("start").textContent = "Démarrer";
  const win = writeMode() === "win";
  $("verify-only").hidden = win; // la vérification séparée ne vaut que pour le mode DD
  let reason = "";
  if (state.image && d && state.image.size > d.size) reason = "L'image est plus grande que la clé.";
  $("start").disabled = state.busy || !d || !state.image || !!reason;
  $("verify-only").disabled = $("start").disabled;
  if (reason) showMessage(reason, "error");
}

/** Double confirmation pour les disques de grande taille. */
async function confirmBigDrive(d) {
  if (d.size <= BIG_DRIVE) return true;
  return ask(
    `Ce disque fait ${d.sizeText} : c'est inhabituel pour une clé USB, il s'agit peut-être d'un disque dur externe.\n\nEs-tu certain de vouloir l'effacer ?`,
    { title: "Disque de grande taille", kind: "warning", okLabel: "Oui, effacer", cancelLabel: "Annuler" },
  );
}

/** L'objet envoyé au cœur Rust, qui revérifie l'identité de la clé. */
function driveForCore(d) {
  const { label, sizeText, ...drive } = d;
  return drive;
}

async function launch(job, command, args) {
  state.job = job;
  setBusy(true);
  showMessage("");
  try {
    await invoke(command, args);
  } catch (e) {
    setBusy(false);
    showMessage(String(e), "error");
  }
}

function writeMode() {
  const el = document.querySelector('input[name="wmode"]:checked');
  return el ? el.value : "dd";
}

function syncWriteMode() {
  const win = writeMode() === "win";
  $("win-options").hidden = !win;
  // La vérification n'a de sens qu'en mode DD (copie exacte).
  $("verify-section").hidden = win;
  updateStart();
}

async function start() {
  if (state.tab === "diag") return startDiag();
  const d = selectedDrive();
  if (!d || !state.image) return;

  if (writeMode() === "win") return startWinWrite(d);

  if (!state.image.ddBootable) {
    const anyway = await ask(
      `${state.image.verdict}\n\nÉcrire quand même ?`,
      { title: "Cette image ne démarrera sans doute pas", kind: "warning", okLabel: "Écrire quand même", cancelLabel: "Annuler" },
    );
    if (!anyway) return;
  }

  const sure = await ask(
    `Toutes les données de « ${d.label} » vont être effacées.\n\nContinuer ?`,
    { title: "Effacer la clé ?", kind: "warning", okLabel: "Effacer et écrire", cancelLabel: "Annuler" },
  );
  if (!sure) return;

  if (!(await confirmBigDrive(d))) return;

  launch("write", "start_write", { drive: driveForCore(d), image: state.image.path, verify: $("verify").checked });
}

async function verifyOnly() {
  const d = selectedDrive();
  if (!d || !state.image) return;
  launch("verify", "start_verify", { drive: driveForCore(d), image: state.image.path });
}

async function startWinWrite(d) {
  const scheme = document.querySelector('input[name="scheme"]:checked').value;
  const fs = document.querySelector('input[name="fs"]:checked').value;

  const sure = await ask(
    `Mode Windows : la clé « ${d.label} » va être repartitionnée en ${scheme.toUpperCase()} / ${fs.toUpperCase()} et tout son contenu effacé.\n\nContinuer ?`,
    { title: "Préparer une clé Windows ?", kind: "warning", okLabel: "Effacer et écrire", cancelLabel: "Annuler" },
  );
  if (!sure) return;
  if (!(await confirmBigDrive(d))) return;

  launch("winwrite", "start_win_write", { drive: driveForCore(d), image: state.image.path, scheme, filesystem: fs });
}

// ---------- Diagnostic ----------

async function startDiag() {
  const d = selectedDrive();
  if (!d) return;
  const mode = document.querySelector('input[name="mode"]:checked').value;
  const sure = await ask(
    `Le test va écrire sur toute la clé « ${d.label} » : tout son contenu sera effacé.\n\nContinuer ?`,
    { title: "Tester la clé ?", kind: "warning", okLabel: "Effacer et tester", cancelLabel: "Annuler" },
  );
  if (!sure) return;
  if (!(await confirmBigDrive(d))) return;
  $("diag-result").hidden = true;
  launch("diag", "start_diag", { drive: driveForCore(d), mode });
}

function sizeFr(bytes) {
  const units = ["o", "Ko", "Mo", "Go", "To"];
  let v = bytes;
  let u = 0;
  while (v >= 1024 && u < units.length - 1) {
    v /= 1024;
    u++;
  }
  return u === 0 ? `${bytes} o` : `${v.toFixed(1).replace(".", ",")} ${units[u]}`;
}

function renderDiag(r) {
  $("diag-verdict").textContent = r.verdict;
  $("diag-verdict").className = r.status;
  const speed = (b) => `${(b / 1024 ** 2).toFixed(1).replace(".", ",")} Mo/s`;
  const rows = [
    ["Capacité annoncée", sizeFr(r.size)],
    ["Capacité réelle", r.realCapacity != null ? `≈ ${sizeFr(r.realCapacity)}` : "conforme"],
    ["Blocs de 1 Mio testés", String(r.testedBlocks)],
    ["Blocs défectueux", String(r.badBlocks)],
    ["Vitesse d'écriture", speed(r.writeSpeed)],
    ["Vitesse de lecture", speed(r.readSpeed)],
  ];
  if (r.badRanges.length) {
    rows.push(["Zones défectueuses", r.badRanges.map(([a, b]) => `${sizeFr(a)} → ${sizeFr(b)}`).join("\n")]);
  }
  const table = $("diag-table");
  table.innerHTML = "";
  for (const [k, v] of rows) {
    const tr = table.insertRow();
    tr.insertCell().textContent = k;
    const td = tr.insertCell();
    td.textContent = v;
    td.style.whiteSpace = "pre-line";
  }
  $("diag-result").hidden = false;
}

// ---------- Catalogue ----------

async function loadCatalog() {
  let entries = [];
  try {
    entries = await invoke("catalog_list");
  } catch (e) {
    showMessage(String(e), "error");
  }
  const ul = $("cat-list");
  ul.innerHTML = "";
  for (const e of entries) {
    const li = document.createElement("li");
    const top = document.createElement("div");
    top.className = "top";
    const name = document.createElement("span");
    name.className = "cat-name";
    name.textContent = e.name;
    const tag = document.createElement("span");
    tag.className = "cat-tag";
    tag.textContent = e.category;
    top.append(name, tag);
    const note = document.createElement("p");
    note.className = "cat-note";
    note.textContent = e.note;
    const btn = document.createElement("button");
    btn.textContent = "Ouvrir la page officielle";
    btn.onclick = () => invoke("open_page", { url: e.url }).catch((err) => showMessage(String(err), "error"));
    li.append(top, note, btn);
    ul.append(li);
  }
}

async function pickDlFolder() {
  const folder = await open({ directory: true, multiple: false });
  if (!folder) return;
  $("dl-folder").value = folder;
  updateDl();
}

function updateDl() {
  const ok = $("dl-url").value.startsWith("https://") && $("dl-folder").value;
  $("dl-go").disabled = state.busy || !ok;
}

async function startDownload() {
  const url = $("dl-url").value.trim();
  const checksumUrl = $("dl-sum").value.trim();
  const folder = $("dl-folder").value;
  if (!url.startsWith("https://") || !folder) return;
  launch("download", "start_download", { url, checksumUrl: checksumUrl || null, folder });
}

// ---------- Multiboot ----------

async function prepVentoy() {
  try {
    const msg = await invoke("launch_ventoy");
    showMessage(msg, "ok");
  } catch (e) {
    showMessage(String(e), "error");
  }
}

async function pickMbFolder() {
  const folder = await open({ directory: true, multiple: false });
  if (!folder) return;
  state.mbFolder = folder;
  $("mb-folder").value = folder;
  $("mb-list-box").hidden = false;
  refreshIsos();
}

async function refreshIsos() {
  if (!state.mbFolder) return;
  let isos = [];
  try {
    isos = await invoke("list_isos", { folder: state.mbFolder });
  } catch (e) {
    showMessage(String(e), "error");
  }
  const ul = $("mb-list");
  ul.innerHTML = "";
  if (isos.length === 0) {
    const li = document.createElement("li");
    li.className = "empty";
    li.textContent = "Aucune ISO sur cette clé pour l'instant.";
    ul.append(li);
  }
  for (const iso of isos) {
    const li = document.createElement("li");
    const left = document.createElement("span");
    left.className = "name";
    left.textContent = iso.name;
    const size = document.createElement("span");
    size.className = "size";
    size.textContent = iso.sizeText;
    const del = document.createElement("button");
    del.className = "del";
    del.textContent = "🗑";
    del.title = "Retirer de la clé";
    del.onclick = () => removeIso(iso.name);
    const right = document.createElement("span");
    right.append(size, del);
    li.append(left, right);
    ul.append(li);
  }
}

async function removeIso(name) {
  if (state.busy) return;
  const sure = await ask(`Retirer « ${name} » de la clé ?`, {
    title: "Retirer l'ISO", kind: "warning", okLabel: "Retirer", cancelLabel: "Annuler",
  });
  if (!sure) return;
  try {
    await invoke("remove_iso", { folder: state.mbFolder, name });
    refreshIsos();
  } catch (e) {
    showMessage(String(e), "error");
  }
}

async function addIso() {
  if (!state.mbFolder) return;
  const path = await open({ multiple: false, filters: [{ name: "Images ISO", extensions: ["iso"] }] });
  if (!path) return;
  launch("addiso", "start_add_iso", { folder: state.mbFolder, image: path });
}

function setBusy(busy) {
  state.busy = busy;
  state.startedAt = Date.now();
  $("progress-box").hidden = !busy;
  $("cancel").hidden = !busy;
  for (const id of ["drive", "refresh", "browse", "image-clear", "verify", "verify-only", "prep-ventoy", "mb-pick", "mb-add", "dl-pick", "dl-go"])
    $(id).disabled = busy;
  document.querySelectorAll('input[name="mode"], input[name="wmode"], input[name="scheme"], input[name="fs"]')
    .forEach((r) => (r.disabled = busy));
  if (busy) {
    $("bar").style.width = "0%";
    $("status").textContent = "Préparation…";
  }
  updateStart();
}

function formatDuration(s) {
  if (!isFinite(s) || s < 0) return "…";
  const m = Math.floor(s / 60);
  return m > 0 ? `${m} min ${Math.round(s % 60)} s` : `${Math.round(s)} s`;
}

let phaseStart = { phase: null, at: 0 };

function onProgress({ phase, done, total }) {
  if (phase !== phaseStart.phase) phaseStart = { phase, at: Date.now() };
  const pct = total ? (done / total) * 100 : 0;
  const bar = $("bar");
  bar.style.width = `${pct.toFixed(1)}%`;
  bar.classList.toggle("verifying", phase === "verifying");

  const elapsed = (Date.now() - phaseStart.at) / 1000;
  const speed = elapsed > 0 ? done / elapsed : 0;
  const eta = speed > 0 ? (total - done) / speed : NaN;
  const mbps = (speed / 1024 ** 2).toFixed(1).replace(".", ",");
  const labels =
    state.job === "diag"
      ? { preparing: "Préparation", writing: "Écriture des blocs de test", verifying: "Relecture", done: "Terminé" }
      : state.job === "addiso"
        ? { preparing: "Préparation", writing: "Copie sur la clé", verifying: "Vérification", done: "Terminé" }
        : state.job === "download"
          ? { preparing: "Connexion", writing: "Téléchargement", verifying: "Vérification", done: "Terminé" }
          : state.job === "winwrite"
            ? { preparing: "Partitionnement", writing: "Copie des fichiers", verifying: "Finition", done: "Terminé" }
            : { preparing: "Préparation", writing: "Écriture", verifying: "Vérification", done: "Terminé" };
  const label = labels[phase];
  $("status").textContent =
    phase === "writing" || phase === "verifying"
      ? `${label} — ${pct.toFixed(0)} % — ${mbps} Mo/s — reste ${formatDuration(eta)}`
      : `${label}…`;
}

function onFinished({ ok, error, report }) {
  const job = state.job;
  const total = formatDuration((Date.now() - state.startedAt) / 1000);
  setBusy(false);
  state.job = null;
  if (!ok) showMessage(error, "error");
  else if (job === "diag") {
    renderDiag(report);
    showMessage(`Test terminé (${total}). La clé est vide : formate-la ou écris une image.`, "");
  } else if (job === "verify") showMessage(`Clé identique à l'image ✔ (${total})`, "ok");
  else if (job === "addiso") {
    showMessage(`ISO ajoutée et vérifiée ✔ (${total})`, "ok");
    refreshIsos();
    return;
  } else if (job === "download") {
    showMessage(`Téléchargement terminé et vérifié ✔ (${total})`, "ok");
    return;
  } else if (job === "winwrite") {
    showMessage(`Clé Windows prête ✔ (${total}) — teste-la au démarrage.`, "ok");
  } else showMessage(`Clé prête ✔ (${total}) — tu peux la retirer.`, "ok");
  refreshDrives();
}

function showMessage(text, kind = "") {
  const m = $("message");
  m.textContent = text;
  m.className = kind;
}

// ---------- Onglets ----------

for (const tab of document.querySelectorAll(".tab")) {
  tab.addEventListener("click", () => {
    if (state.busy) return;
    document.querySelectorAll(".tab").forEach((t) => t.classList.toggle("active", t === tab));
    state.tab = tab.dataset.tab;
    $("tab-write").hidden = state.tab !== "write";
    $("tab-multiboot").hidden = state.tab !== "multiboot";
    $("tab-catalog").hidden = state.tab !== "catalog";
    $("tab-diag").hidden = state.tab !== "diag";
    $("tab-soon").hidden = state.tab !== "soon";
    // Le choix de clé sert à Écrire et Diagnostic ; les autres ont leur propre flux.
    $("drive-section").hidden = ["soon", "multiboot", "catalog"].includes(state.tab);
    $("actions").hidden = state.tab === "soon";
    if (state.tab === "catalog" && !$("cat-list").children.length) loadCatalog();
    showMessage("");
    updateStart();
  });
}

// ---------- Branchements ----------

$("refresh").addEventListener("click", refreshDrives);
$("why").addEventListener("click", showReport);
$("copy-report").addEventListener("click", async () => {
  await navigator.clipboard.writeText($("report").textContent);
  $("copy-report").textContent = "Copié ✔";
  setTimeout(() => ($("copy-report").textContent = "Copier le rapport"), 1500);
});
$("drive").addEventListener("change", updateStart);
$("browse").addEventListener("click", browse);
$("image-clear").addEventListener("click", clearImage);
$("start").addEventListener("click", start);
$("verify-only").addEventListener("click", verifyOnly);
$("cancel").addEventListener("click", () => invoke("cancel_write"));
$("prep-ventoy").addEventListener("click", prepVentoy);
$("mb-pick").addEventListener("click", pickMbFolder);
$("mb-add").addEventListener("click", addIso);
$("dl-pick").addEventListener("click", pickDlFolder);
$("dl-url").addEventListener("input", updateDl);
$("dl-go").addEventListener("click", startDownload);
document.querySelectorAll('input[name="wmode"]').forEach((r) => r.addEventListener("change", syncWriteMode));

listen("write-progress", (e) => onProgress(e.payload));
listen("write-finished", (e) => onFinished(e.payload));

getCurrentWebview().onDragDropEvent((e) => {
  const drop = $("drop");
  const t = e.payload.type;
  if (state.busy) return;
  if (t === "enter" || t === "over") drop.classList.add("over");
  else drop.classList.remove("over");
  if (t === "drop" && e.payload.paths?.length) {
    const path = e.payload.paths[0];
    if (/\.(iso|img)$/i.test(path)) setImage(path);
    else showMessage("Seules les images .iso et .img sont acceptées.", "error");
  }
});

// Détection à chaud : on resonde les clés toutes les 2 secondes.
syncWriteMode();
refreshDrives();
setInterval(refreshDrives, 2000);
