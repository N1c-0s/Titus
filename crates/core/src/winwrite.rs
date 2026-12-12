//! Écriture d'une ISO Windows en « mode fichiers ».
//!
//! Contrairement au mode DD (copie brute), une ISO Windows doit être
//! déployée fichier par fichier sur une partition formatée, pour démarrer
//! aussi bien en UEFI qu'en BIOS. Titus orchestre les outils intégrés de
//! Windows (diskpart pour partitionner/formater, DISM pour découper un gros
//! install.wim, bootsect pour le démarrage BIOS), ce qui est plus sûr que de
//! réécrire ces briques à la main.

use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// Table de partitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scheme {
    /// GPT : pour les PC récents en UEFI.
    Gpt,
    /// MBR : pour les PC anciens en BIOS (Legacy), ou la compatibilité maximale.
    Mbr,
}

/// Système de fichiers de la partition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileSystem {
    /// FAT32 : démarre en UEFI partout, mais refuse les fichiers de plus de 4 Go.
    Fat32,
    /// NTFS : accepte les gros fichiers (install.wim), démarrage BIOS natif.
    Ntfs,
}

#[derive(Debug, Clone, Copy)]
pub struct WinWriteOptions {
    pub scheme: Scheme,
    pub filesystem: FileSystem,
}

/// Taille maximale d'un fichier sur FAT32 (4 Gio − 1 octet).
pub const FAT32_MAX_FILE: u64 = 4 * 1024 * 1024 * 1024 - 1;

/// L'install.wim doit-il être découpé ? (FAT32 ne prend pas les fichiers > 4 Go)
pub fn needs_wim_split(fs: FileSystem, wim_size: u64) -> bool {
    fs == FileSystem::Fat32 && wim_size > FAT32_MAX_FILE
}

/// Avertissements à montrer avant d'écrire, selon les options choisies.
pub fn warnings(opts: WinWriteOptions, wim_size: u64) -> Vec<String> {
    let mut w = Vec::new();
    if needs_wim_split(opts.filesystem, wim_size) {
        w.push(format!(
            "install.wim fait {:.1} Go, trop pour FAT32 : il sera découpé en plusieurs fichiers (.swm). Windows l'accepte.",
            wim_size as f64 / 1e9
        ));
    }
    if opts.filesystem == FileSystem::Ntfs && opts.scheme == Scheme::Gpt {
        w.push("NTFS + GPT : certains firmwares UEFI ne démarrent pas sur NTFS sans réglage. FAT32 est plus sûr en UEFI.".into());
    }
    w
}

/// Script diskpart pour préparer la clé : efface, partitionne, formate,
/// et (en MBR) rend la partition active pour le démarrage BIOS.
pub fn diskpart_script(disk_index: u32, opts: WinWriteOptions) -> String {
    let fs = match opts.filesystem {
        FileSystem::Fat32 => "fat32",
        FileSystem::Ntfs => "ntfs",
    };
    let mut s = format!("select disk {disk_index}\nclean\n");
    match opts.scheme {
        Scheme::Gpt => {
            s.push_str("convert gpt\n");
            s.push_str("create partition primary\n");
            s.push_str(&format!("format fs={fs} quick\n"));
        }
        Scheme::Mbr => {
            s.push_str("convert mbr\n");
            s.push_str("create partition primary\n");
            s.push_str(&format!("format fs={fs} quick\n"));
            s.push_str("active\n");
        }
    }
    s.push_str("assign\nexit\n");
    s
}

/// Taille totale des fichiers d'une arborescence (hors fichiers ignorés).
pub fn tree_size(root: &Path, skip: &dyn Fn(&Path) -> bool) -> Result<u64> {
    let mut total = 0;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        let ft = entry.file_type()?;
        if ft.is_dir() {
            total += tree_size(&path, skip)?;
        } else if ft.is_file() && !skip(&path) {
            total += entry.metadata()?.len();
        }
    }
    Ok(total)
}

/// Copie récursivement `src` vers `dst`, en ignorant les fichiers filtrés par
/// `skip`. Reporte le total d'octets copiés au fur et à mesure.
pub fn copy_tree(
    src: &Path,
    dst: &Path,
    skip: &dyn Fn(&Path) -> bool,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(u64),
) -> Result<()> {
    let mut done = 0u64;
    copy_tree_inner(src, dst, skip, cancel, &mut done, on_progress)
}

fn copy_tree_inner(
    src: &Path,
    dst: &Path,
    skip: &dyn Fn(&Path) -> bool,
    cancel: &AtomicBool,
    done: &mut u64,
    on_progress: &mut dyn FnMut(u64),
) -> Result<()> {
    fs::create_dir_all(dst)?;
    let mut entries: Vec<_> = fs::read_dir(src)?.collect::<std::result::Result<_, _>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let from = entry.path();
        let to = dst.join(entry.file_name());
        let ft = entry.file_type()?;
        if ft.is_dir() {
            copy_tree_inner(&from, &to, skip, cancel, done, on_progress)?;
        } else if ft.is_file() && !skip(&from) {
            let n = fs::copy(&from, &to)?;
            *done += n;
            on_progress(*done);
        }
    }
    Ok(())
}

/// Écrit une ISO Windows sur la clé en mode fichiers.
pub fn write_windows(
    expected: &crate::devices::UsbDrive,
    iso: &Path,
    opts: WinWriteOptions,
    cancel: &AtomicBool,
    on_progress: impl FnMut(crate::writer::Progress),
) -> Result<()> {
    imp::write_windows(expected, iso, opts, cancel, on_progress)
}

#[cfg(windows)]
mod imp {
    use super::*;
    use crate::devices::{self, UsbDrive};
    use crate::writer::{Phase, Progress};
    use std::path::PathBuf;
    use std::process::Command;

    pub fn write_windows(
        expected: &UsbDrive,
        iso: &Path,
        opts: WinWriteOptions,
        cancel: &AtomicBool,
        mut on_progress: impl FnMut(Progress),
    ) -> Result<()> {
        on_progress(Progress { phase: Phase::Preparing, done: 0, total: 0 });

        // 1. Garde-fou : même clé qu'à la sélection ?
        let current = devices::find(expected.index)?.ok_or(Error::DriveNotFound(expected.index))?;
        if !current.same_identity(expected) {
            return Err(Error::DriveChanged);
        }

        // 2. Partitionner et formater avec diskpart.
        run_diskpart(&diskpart_script(current.index, opts))?;

        // La clé a une nouvelle lettre ; on la retrouve.
        let target = wait_for_letter(current.index)?;

        // 3. Monter l'ISO et repérer sa lettre.
        let iso_str = iso.to_string_lossy().to_string();
        let src_letter = mount_iso(&iso_str)?;
        let result: Result<()> = (|| {
            let src = PathBuf::from(format!(r"{src_letter}:\"));
            let dst = PathBuf::from(format!(r"{target}:\"));

            // Faut-il découper install.wim ?
            let wim = src.join(r"sources\install.wim");
            let split = wim.exists()
                && needs_wim_split(opts.filesystem, fs::metadata(&wim).map(|m| m.len()).unwrap_or(0));

            let skip: Box<dyn Fn(&Path) -> bool> = if split {
                Box::new(|p: &Path| {
                    p.file_name().map(|n| n.eq_ignore_ascii_case("install.wim")).unwrap_or(false)
                })
            } else {
                Box::new(|_: &Path| false)
            };

            let total = tree_size(&src, &skip)?;
            let mut copied = 0u64;
            copy_tree(&src, &dst, &skip, cancel, &mut |d| {
                copied = d;
                on_progress(Progress { phase: Phase::Writing, done: d, total });
            })?;
            let _ = copied;

            // 4. Découpe de install.wim si nécessaire.
            if split {
                on_progress(Progress { phase: Phase::Writing, done: total, total });
                fs::create_dir_all(dst.join("sources"))?;
                run_dism_split(&wim, &dst.join(r"sources\install.swm"))?;
            }

            // 5. Démarrage BIOS (MBR) : écrire le code d'amorçage.
            if opts.scheme == Scheme::Mbr {
                let bootsect = src.join(r"boot\bootsect.exe");
                if bootsect.exists() {
                    run_bootsect(&bootsect, target)?;
                }
            }
            Ok(())
        })();

        let _ = dismount_iso(&iso_str);
        result?;
        on_progress(Progress { phase: Phase::Done, done: 1, total: 1 });
        Ok(())
    }

    fn run_diskpart(script: &str) -> Result<()> {
        let tmp = std::env::temp_dir().join("titus_diskpart.txt");
        fs::write(&tmp, script)?;
        let out = Command::new("diskpart").arg("/s").arg(&tmp).output()?;
        let _ = fs::remove_file(&tmp);
        if !out.status.success() {
            return Err(Error::Os(format!(
                "diskpart a échoué : {}",
                String::from_utf8_lossy(&out.stdout)
            )));
        }
        Ok(())
    }

    /// Attend que Windows attribue une lettre au disque fraîchement formaté.
    fn wait_for_letter(index: u32) -> Result<char> {
        for _ in 0..20 {
            if let Some(d) = devices::find(index)? {
                if let Some(l) = d.letters.first().and_then(|s| s.chars().next()) {
                    return Ok(l);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
        Err(Error::Os("la clé n'a pas reçu de lettre après le formatage".into()))
    }

    fn mount_iso(iso: &str) -> Result<char> {
        let ps = format!(
            "$ErrorActionPreference='Stop'; \
             $v = Mount-DiskImage -ImagePath '{iso}' -PassThru | Get-Volume; \
             Write-Output $v.DriveLetter"
        );
        let out = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &ps])
            .output()?;
        if !out.status.success() {
            return Err(Error::Os(format!(
                "montage de l'ISO impossible : {}",
                String::from_utf8_lossy(&out.stderr)
            )));
        }
        String::from_utf8_lossy(&out.stdout)
            .trim()
            .chars()
            .next()
            .ok_or_else(|| Error::Os("l'ISO montée n'a pas de lettre".into()))
    }

    fn dismount_iso(iso: &str) -> Result<()> {
        let ps = format!("Dismount-DiskImage -ImagePath '{iso}'");
        Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &ps])
            .output()?;
        Ok(())
    }

    fn run_dism_split(wim: &Path, swm: &Path) -> Result<()> {
        let out = Command::new("Dism")
            .arg("/Split-Image")
            .arg(format!("/ImageFile:{}", wim.display()))
            .arg(format!("/SWMFile:{}", swm.display()))
            .arg("/FileSize:3800")
            .output()?;
        if !out.status.success() {
            return Err(Error::Os(format!(
                "découpe de install.wim échouée : {}",
                String::from_utf8_lossy(&out.stdout)
            )));
        }
        Ok(())
    }

    fn run_bootsect(bootsect: &Path, target: char) -> Result<()> {
        let out = Command::new(bootsect)
            .arg("/nt60")
            .arg(format!("{target}:"))
            .arg("/force")
            .arg("/mbr")
            .output()?;
        if !out.status.success() {
            return Err(Error::Os(format!(
                "écriture du secteur de démarrage échouée : {}",
                String::from_utf8_lossy(&out.stdout)
            )));
        }
        Ok(())
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;
    use crate::writer::Progress;

    pub fn write_windows(
        _expected: &crate::devices::UsbDrive,
        _iso: &Path,
        _opts: WinWriteOptions,
        _cancel: &AtomicBool,
        _on_progress: impl FnMut(Progress),
    ) -> Result<()> {
        Err(Error::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;

    fn opts(scheme: Scheme, fs: FileSystem) -> WinWriteOptions {
        WinWriteOptions { scheme, filesystem: fs }
    }

    #[test]
    fn wim_split_only_on_fat32_over_4gb() {
        assert!(needs_wim_split(FileSystem::Fat32, 5_000_000_000));
        assert!(!needs_wim_split(FileSystem::Fat32, 3_000_000_000));
        assert!(!needs_wim_split(FileSystem::Ntfs, 9_000_000_000));
    }

    #[test]
    fn diskpart_gpt_fat32() {
        let s = diskpart_script(2, opts(Scheme::Gpt, FileSystem::Fat32));
        assert!(s.contains("select disk 2"));
        assert!(s.contains("clean"));
        assert!(s.contains("convert gpt"));
        assert!(s.contains("format fs=fat32 quick"));
        assert!(!s.contains("active")); // actif seulement en MBR
    }

    #[test]
    fn diskpart_mbr_ntfs_marks_active() {
        let s = diskpart_script(1, opts(Scheme::Mbr, FileSystem::Ntfs));
        assert!(s.contains("convert mbr"));
        assert!(s.contains("format fs=ntfs quick"));
        assert!(s.contains("active"));
    }

    #[test]
    fn warnings_flag_fat32_big_wim_and_ntfs_uefi() {
        assert!(warnings(opts(Scheme::Gpt, FileSystem::Fat32), 5_000_000_000)[0].contains("découpé"));
        assert!(warnings(opts(Scheme::Gpt, FileSystem::Ntfs), 1000)[0].contains("UEFI"));
        assert!(warnings(opts(Scheme::Mbr, FileSystem::Fat32), 1000).is_empty());
    }

    #[test]
    fn copy_tree_copies_and_skips() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        fs::create_dir_all(src.path().join("sources")).unwrap();
        File::create(src.path().join("bootmgr")).unwrap().write_all(&[1; 100]).unwrap();
        File::create(src.path().join("sources/install.wim")).unwrap().write_all(&[2; 500]).unwrap();
        File::create(src.path().join("sources/boot.wim")).unwrap().write_all(&[3; 50]).unwrap();

        let skip = |p: &Path| p.file_name().map(|n| n == "install.wim").unwrap_or(false);
        let total = tree_size(src.path(), &skip).unwrap();
        assert_eq!(total, 150); // 100 + 50, install.wim ignoré

        let cancel = AtomicBool::new(false);
        let mut last = 0;
        copy_tree(src.path(), dst.path(), &skip, &cancel, &mut |d| last = d).unwrap();
        assert_eq!(last, 150);
        assert!(dst.path().join("bootmgr").exists());
        assert!(dst.path().join("sources/boot.wim").exists());
        assert!(!dst.path().join("sources/install.wim").exists()); // bien ignoré
    }

    #[test]
    fn copy_tree_cancel() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        File::create(src.path().join("a")).unwrap().write_all(&[0; 10]).unwrap();
        let cancel = AtomicBool::new(true);
        let skip = |_: &Path| false;
        assert!(matches!(
            copy_tree(src.path(), dst.path(), &skip, &cancel, &mut |_| {}),
            Err(Error::Cancelled)
        ));
    }
}
