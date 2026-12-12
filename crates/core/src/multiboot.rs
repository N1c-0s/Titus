//! Multiboot : gérer les ISO d'une clé préparée en Ventoy.
//!
//! Titus réutilise les chargeurs de démarrage de Ventoy (GPL v3) : une fois
//! la clé « ventoyée », sa grande partition exFAT apparaît comme un lecteur
//! normal. Ce module y ajoute, liste et retire des ISO, et chaque ajout est
//! vérifié par SHA-256 comme pour une écriture classique.

use crate::devices::human_size;
use crate::hash::CHUNK;
use crate::writer::{Phase, Progress};
use crate::{Error, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IsoEntry {
    pub name: String,
    pub size: u64,
    pub size_text: String,
}

/// Liste les fichiers .iso présents à la racine de la partition.
pub fn list_isos(partition: &Path) -> Result<Vec<IsoEntry>> {
    let mut out = Vec::new();
    for entry in fs::read_dir(partition)? {
        let entry = entry?;
        let path = entry.path();
        let is_iso = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("iso"));
        if is_iso && entry.file_type()?.is_file() {
            let size = entry.metadata()?.len();
            out.push(IsoEntry {
                name: path.file_name().unwrap().to_string_lossy().into_owned(),
                size,
                size_text: human_size(size),
            });
        }
    }
    out.sort_by_key(|e| e.name.to_lowercase());
    Ok(out)
}

/// Rejette un nom qui tenterait de sortir du dossier de la clé.
fn safe_name(name: &str) -> Result<&str> {
    if name.is_empty() || name.contains('/') || name.contains('\\') || name.contains("..") {
        return Err(Error::Os(format!("nom de fichier refusé : {name}")));
    }
    Ok(name)
}

/// Retire une ISO de la clé.
pub fn remove_iso(partition: &Path, name: &str) -> Result<()> {
    let name = safe_name(name)?;
    fs::remove_file(partition.join(name))?;
    Ok(())
}

/// Copie `src` sur la partition avec progression, puis relit la copie et
/// compare le SHA-256. En cas d'échec, la copie incomplète est supprimée.
pub fn add_iso(
    src: &Path,
    partition: &Path,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(Progress),
) -> Result<()> {
    let name = src
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| Error::Os("nom de fichier source invalide".into()))?;
    safe_name(name)?;
    let len = fs::metadata(src)?.len();
    let dst_path = partition.join(name);

    on_progress(Progress { phase: Phase::Preparing, done: 0, total: len });

    let digest = {
        let mut r = fs::File::open(src)?;
        let mut w = fs::File::create(&dst_path)?;
        let d = copy_hash(&mut r, &mut w, cancel, |done| {
            on_progress(Progress { phase: Phase::Writing, done, total: len })
        });
        match d {
            Ok(d) => {
                w.flush()?;
                d
            }
            Err(e) => {
                drop(w);
                let _ = fs::remove_file(&dst_path);
                return Err(e);
            }
        }
    };

    let check = {
        let mut r = fs::File::open(&dst_path)?;
        hash_reader(&mut r, cancel, |done| {
            on_progress(Progress { phase: Phase::Verifying, done, total: len })
        })?
    };

    if check != digest {
        let _ = fs::remove_file(&dst_path);
        return Err(Error::VerifyFailed);
    }
    on_progress(Progress { phase: Phase::Done, done: len, total: len });
    Ok(())
}

fn copy_hash<R: Read, W: Write>(
    src: &mut R,
    dst: &mut W,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(u64),
) -> Result<[u8; 32]> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; CHUNK];
    let mut done = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let n = src.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        dst.write_all(&buf[..n])?;
        done += n as u64;
        on_progress(done);
    }
    Ok(hasher.finalize().into())
}

fn hash_reader<R: Read>(
    src: &mut R,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(u64),
) -> Result<[u8; 32]> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; CHUNK];
    let mut done = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let n = src.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        done += n as u64;
        on_progress(done);
    }
    Ok(hasher.finalize().into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_file(dir: &Path, name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let p = dir.join(name);
        fs::File::create(&p).unwrap().write_all(bytes).unwrap();
        p
    }

    #[test]
    fn add_then_list_then_remove() {
        let key = tempfile::tempdir().unwrap();
        let srcdir = tempfile::tempdir().unwrap();
        let data: Vec<u8> = (0..300_000u32).map(|i| (i % 255) as u8).collect();
        let src = write_file(srcdir.path(), "debian.iso", &data);

        let cancel = AtomicBool::new(false);
        add_iso(&src, key.path(), &cancel, |_| {}).unwrap();

        let list = list_isos(key.path()).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "debian.iso");
        assert_eq!(list[0].size, data.len() as u64);
        // la copie est identique à la source
        assert_eq!(fs::read(key.path().join("debian.iso")).unwrap(), data);

        remove_iso(key.path(), "debian.iso").unwrap();
        assert!(list_isos(key.path()).unwrap().is_empty());
    }

    #[test]
    fn list_ignores_non_iso() {
        let key = tempfile::tempdir().unwrap();
        write_file(key.path(), "notes.txt", b"x");
        write_file(key.path(), "ubuntu.ISO", b"0123456789");
        let list = list_isos(key.path()).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "ubuntu.ISO");
    }

    #[test]
    fn rejects_path_traversal() {
        let key = tempfile::tempdir().unwrap();
        assert!(remove_iso(key.path(), "../secret.iso").is_err());
        assert!(remove_iso(key.path(), "sub/x.iso").is_err());
    }

    #[test]
    fn cancel_stops_and_cleans_up() {
        let key = tempfile::tempdir().unwrap();
        let srcdir = tempfile::tempdir().unwrap();
        let src = write_file(srcdir.path(), "big.iso", &vec![7u8; 2 * CHUNK]);
        let cancel = AtomicBool::new(true); // annulé d'emblée
        let r = add_iso(&src, key.path(), &cancel, |_| {});
        assert!(matches!(r, Err(Error::Cancelled)));
        // pas de fichier à moitié copié laissé derrière
        assert!(list_isos(key.path()).unwrap().is_empty());
    }
}
