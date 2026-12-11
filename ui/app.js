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
  let reason = "";
  if (state.image && d && state.image.size > d.size) reason = "L'image est plus grande que la clé.";
  $("start").disabled = state.busy || !d || !state.image || !!reason;
  $("verify-only").disabled = $("start").disabled;
  if (reason) showMessage(reason, "error");
}

async function start() {
  const d = selectedDrive();
  if (!d || !state.image) return;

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

  if (d.size > BIG_DRIVE) {
    const reallySure = await ask(
      `Ce disque fait ${d.sizeText} : c'est inhabituel pour une clé USB, il s'agit peut-être d'un disque dur externe.\n\nEs-tu certain de vouloir l'effacer ?`,
      { title: "Disque de grande taille", kind: "warning", okLabel: "Oui, effacer", cancelLabel: "Annuler" },
    );
    if (!reallySure) return;
  }

  // On envoie l'objet tel qu'il a été listé : le cœur Rust revérifie
  // l'identité de la clé (numéro, taille, modèle) juste avant d'écrire.
  const { label, sizeText, ...drive } = d;
  setBusy(true);
  showMessage("");
  try {
    await invoke("start_write", { drive, image: state.image.path, verify: $("verify").checked });
  } catch (e) {
    setBusy(false);
    showMessage(String(e), "error");
  }
}

async function verifyOnly() {
  const d = selectedDrive();
  if (!d || !state.image) return;
  const { label, sizeText, ...drive } = d;
  setBusy(true);
  showMessage("");
  state.verifyOnly = true;
  try {
    await invoke("start_verify", { drive, image: state.image.path });
  } catch (e) {
    setBusy(false);
    showMessage(String(e), "error");
  }
}

function setBusy(busy) {
  state.busy = busy;
  state.startedAt = Date.now();
  $("progress-box").hidden = !busy;
  $("cancel").hidden = !busy;
  for (const id of ["drive", "refresh", "browse", "image-clear", "verify", "verify-only"]) $(id).disabled = busy;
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
  const label = { preparing: "Préparation", writing: "Écriture", verifying: "Vérification", done: "Terminé" }[phase];
  $("status").textContent =
    phase === "writing" || phase === "verifying"
      ? `${label} — ${pct.toFixed(0)} % — ${mbps} Mo/s — reste ${formatDuration(eta)}`
      : `${label}…`;
}

function onFinished({ ok, error }) {
  setBusy(false);
  setTimeout(() => (state.verifyOnly = false), 0);
  const total = formatDuration((Date.now() - state.startedAt) / 1000);
  if (ok && state.verifyOnly) showMessage(`Clé identique à l'image ✔ (${total})`, "ok");
  else if (ok) showMessage(`Clé prête ✔ (${total})`, "ok");
  else showMessage(error, "error");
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
    $("tab-write").hidden = tab.dataset.tab !== "write";
    $("tab-soon").hidden = tab.dataset.tab !== "soon";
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
refreshDrives();
setInterval(refreshDrives, 2000);
