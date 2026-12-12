// Pas de console noire en version finale.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use titus_core::diag::{diagnose, DiagMode};
use titus_core::{devices::human_size, list_usb_drives, verify_image, write_image, Phase, Progress, UsbDrive, WriteOptions};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, State};

#[derive(Default)]
struct AppState {
    cancel: Arc<AtomicBool>,
    busy: Arc<AtomicBool>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DriveView {
    #[serde(flatten)]
    drive: UsbDrive,
    label: String,
    size_text: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ImageInfo {
    path: String,
    name: String,
    size: u64,
    size_text: String,
    boot: titus_core::iso::BootInfo,
    dd_bootable: bool,
    verdict: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Finished {
    ok: bool,
    error: Option<String>,
    /// Rapport de diagnostic, le cas échéant
    report: Option<serde_json::Value>,
}

#[tauri::command]
fn list_drives() -> Result<Vec<DriveView>, String> {
    let drives = list_usb_drives().map_err(|e| e.to_string())?;
    Ok(drives
        .into_iter()
        .map(|d| DriveView { label: d.label(), size_text: human_size(d.size), drive: d })
        .collect())
}

#[tauri::command]
fn disk_report() -> String {
    build_report()
}

fn build_report() -> String {
    titus_core::devices::detection_report().join("\n")
}

#[tauri::command]
fn image_info(path: String) -> Result<ImageInfo, String> {
    let p = PathBuf::from(&path);
    let meta = std::fs::metadata(&p).map_err(|e| format!("fichier illisible : {e}"))?;
    if !meta.is_file() {
        return Err("ce n'est pas un fichier".into());
    }
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut f = std::fs::File::open(&p).map_err(|e| format!("fichier illisible : {e}"))?;
    let boot = titus_core::iso::analyze(&mut f).map_err(|e| format!("analyse impossible : {e}"))?;
    Ok(ImageInfo {
        path,
        name,
        size: meta.len(),
        size_text: human_size(meta.len()),
        dd_bootable: boot.dd_bootable(),
        verdict: boot.verdict(),
        boot,
    })
}

/// Lance une opération longue dans un thread, avec progression et fin
/// envoyées à l'interface sous forme d'événements.
fn run_job<F>(app: AppHandle, state: &AppState, job: F) -> Result<(), String>
where
    F: FnOnce(&AtomicBool, &mut dyn FnMut(Progress)) -> titus_core::Result<Option<serde_json::Value>>
        + Send
        + 'static,
{
    if state.busy.swap(true, Ordering::SeqCst) {
        return Err("une opération est déjà en cours".into());
    }
    state.cancel.store(false, Ordering::SeqCst);
    let cancel = state.cancel.clone();
    let busy = state.busy.clone();

    std::thread::spawn(move || {
        let mut last_emit = Instant::now() - Duration::from_secs(1);
        let mut last_phase = None;
        let mut emit = |p: Progress| {
            // Limite à ~5 événements par seconde, sauf changement de phase.
            let phase_changed = last_phase != Some(p.phase);
            if phase_changed || p.phase == Phase::Done || last_emit.elapsed() >= Duration::from_millis(200) {
                let _ = app.emit("write-progress", &p);
                last_emit = Instant::now();
                last_phase = Some(p.phase);
            }
        };
        let result = job(&cancel, &mut emit);
        busy.store(false, Ordering::SeqCst);
        let msg = match result {
            Ok(report) => Finished { ok: true, error: None, report },
            Err(e) => Finished { ok: false, error: Some(e.to_string()), report: None },
        };
        let _ = app.emit("write-finished", msg);
    });
    Ok(())
}

#[tauri::command]
fn start_write(
    app: AppHandle,
    state: State<'_, AppState>,
    drive: UsbDrive,
    image: String,
    verify: bool,
) -> Result<(), String> {
    run_job(app, &state, move |cancel, emit| {
        write_image(&drive, std::path::Path::new(&image), WriteOptions { verify }, cancel, |p| emit(p))
            .map(|_| None)
    })
}

#[tauri::command]
fn start_verify(app: AppHandle, state: State<'_, AppState>, drive: UsbDrive, image: String) -> Result<(), String> {
    run_job(app, &state, move |cancel, emit| {
        verify_image(&drive, std::path::Path::new(&image), cancel, |p| emit(p)).map(|_| None)
    })
}

#[tauri::command]
fn start_win_write(
    app: AppHandle,
    state: State<'_, AppState>,
    drive: UsbDrive,
    image: String,
    scheme: titus_core::winwrite::Scheme,
    filesystem: titus_core::winwrite::FileSystem,
) -> Result<(), String> {
    let opts = titus_core::winwrite::WinWriteOptions { scheme, filesystem };
    run_job(app, &state, move |cancel, emit| {
        titus_core::winwrite::write_windows(&drive, std::path::Path::new(&image), opts, cancel, |p| emit(p))
            .map(|_| None)
    })
}

#[tauri::command]
fn start_diag(app: AppHandle, state: State<'_, AppState>, drive: UsbDrive, mode: DiagMode) -> Result<(), String> {
    run_job(app, &state, move |cancel, emit| {
        let report = diagnose(&drive, mode, cancel, |p| emit(p))?;
        Ok(Some(serde_json::to_value(report).expect("rapport sérialisable")))
    })
}

// ---------- Multiboot ----------

#[tauri::command]
fn list_isos(folder: String) -> Result<Vec<titus_core::multiboot::IsoEntry>, String> {
    titus_core::multiboot::list_isos(std::path::Path::new(&folder)).map_err(|e| e.to_string())
}

#[tauri::command]
fn remove_iso(folder: String, name: String) -> Result<(), String> {
    titus_core::multiboot::remove_iso(std::path::Path::new(&folder), &name).map_err(|e| e.to_string())
}

#[tauri::command]
fn start_add_iso(app: AppHandle, state: State<'_, AppState>, folder: String, image: String) -> Result<(), String> {
    run_job(app, &state, move |cancel, emit| {
        titus_core::multiboot::add_iso(
            std::path::Path::new(&image),
            std::path::Path::new(&folder),
            cancel,
            |p| emit(p),
        )
        .map(|_| None)
    })
}

/// Lance l'installeur officiel de Ventoy s'il est posé à côté de Titus
/// (dossier `ventoy\Ventoy2Disk.exe`), sinon ouvre le site de Ventoy.
/// Titus ne prépare pas la clé lui-même : il s'appuie sur l'outil vérifié
/// de Ventoy, qui a sa propre confirmation avant d'effacer le disque.
#[tauri::command]
fn launch_ventoy() -> Result<String, String> {
    #[cfg(windows)]
    {
        use std::process::Command;
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let dir = exe.parent().ok_or("dossier introuvable")?.join("ventoy");
        for name in ["Ventoy2Disk.exe", "Ventoy2Disk_X64.exe"] {
            let p = dir.join(name);
            if p.exists() {
                Command::new(&p).current_dir(&dir).spawn().map_err(|e| e.to_string())?;
                return Ok("Ventoy lancé : choisis ta clé puis Install.".into());
            }
        }
        Command::new("cmd").args(["/C", "start", "", "https://www.ventoy.net/en/download.html"])
            .spawn().map_err(|e| e.to_string())?;
        Err("Ventoy n'est pas installé à côté de Titus. J'ai ouvert son site : \
             télécharge-le, mets le dossier « ventoy » à côté de titus.exe, et réessaie.".into())
    }
    #[cfg(not(windows))]
    {
        Err("Disponible uniquement sous Windows.".into())
    }
}

// ---------- Catalogue ----------

#[tauri::command]
fn catalog_list() -> Vec<titus_core::catalog::CatalogEntry> {
    titus_core::catalog::builtin()
}

/// Ouvre une page (navigateur par défaut).
#[tauri::command]
fn open_page(url: String) -> Result<(), String> {
    if !url.starts_with("https://") {
        return Err("adresse refusée".into());
    }
    #[cfg(windows)]
    {
        std::process::Command::new("cmd")
            .args(["/C", "start", "", &url])
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Télécharge une ISO vers `folder`, puis la vérifie si une URL de somme
/// est fournie (le fichier de sommes vient de la source officielle).
#[tauri::command]
fn start_download(
    app: AppHandle,
    state: State<'_, AppState>,
    url: String,
    checksum_url: Option<String>,
    folder: String,
) -> Result<(), String> {
    run_job(app, &state, move |cancel, emit| {
        use std::io::{Read, Write};
        use titus_core::catalog::{filename_from_url, sha_for, verify_file};
        use titus_core::Error;

        let filename = filename_from_url(&url);
        let dst = std::path::Path::new(&folder).join(&filename);

        emit(Progress { phase: Phase::Preparing, done: 0, total: 0 });
        let resp = ureq::get(&url)
            .call()
            .map_err(|e| Error::Os(format!("téléchargement impossible : {e}")))?;
        let total: u64 = resp
            .header("Content-Length")
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);

        let mut reader = resp.into_reader();
        let mut file = std::fs::File::create(&dst)?;
        let mut buf = vec![0u8; 1 << 20];
        let mut done = 0u64;
        loop {
            if cancel.load(Ordering::SeqCst) {
                drop(file);
                let _ = std::fs::remove_file(&dst);
                return Err(Error::Cancelled);
            }
            let n = reader.read(&mut buf).map_err(Error::Io)?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n])?;
            done += n as u64;
            emit(Progress { phase: Phase::Writing, done, total });
        }
        file.flush()?;

        // Vérification contre le fichier de sommes officiel, si fourni.
        if let Some(cu) = checksum_url.filter(|s| !s.is_empty()) {
            let sums = ureq::get(&cu)
                .call()
                .map_err(|e| Error::Os(format!("somme de contrôle inaccessible : {e}")))?
                .into_string()
                .map_err(|e| Error::Os(e.to_string()))?;
            match sha_for(&sums, &filename) {
                Some(hash) => {
                    let total = std::fs::metadata(&dst)?.len();
                    let ok = verify_file(&dst, &hash, cancel, |d| {
                        emit(Progress { phase: Phase::Verifying, done: d, total })
                    })?;
                    if !ok {
                        let _ = std::fs::remove_file(&dst);
                        return Err(Error::VerifyFailed);
                    }
                }
                None => {
                    return Err(Error::Os(format!(
                        "empreinte de {filename} introuvable dans le fichier de sommes : vérifie l'adresse."
                    )));
                }
            }
        }
        emit(Progress { phase: Phase::Done, done: total, total });
        Ok(None)
    })
}

#[tauri::command]
fn cancel_write(state: State<'_, AppState>) {
    state.cancel.store(true, Ordering::SeqCst);
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![
            list_drives, disk_report, image_info, start_write, start_verify, start_win_write, start_diag,
            list_isos, remove_iso, start_add_iso, launch_ventoy,
            catalog_list, open_page, start_download, cancel_write
        ])
        .run(tauri::generate_context!())
        .expect("impossible de lancer Titus");
}
