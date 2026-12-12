//! Catalogue d'outils : une liste de sources officielles, et de quoi
//! vérifier qu'une image téléchargée correspond bien à son empreinte.
//!
//! Le catalogue intégré pointe vers les pages officielles (toujours à jour).
//! Le téléchargement direct dans Titus marche pour toute URL d'ISO que tu
//! fournis ; la vérification se fait contre le fichier de sommes officiel,
//! jamais contre une empreinte inventée.

use crate::hash::CHUNK;
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogEntry {
    pub id: String,
    pub name: String,
    pub category: String,
    pub note: String,
    /// Page officielle de téléchargement (toujours présente).
    pub url: String,
}

/// Catalogue intégré : des outils libres et une distribution par usage.
pub fn builtin() -> Vec<CatalogEntry> {
    parse(BUILTIN).expect("catalogue intégré valide")
}

pub fn parse(json: &str) -> Result<Vec<CatalogEntry>> {
    serde_json::from_str(json).map_err(|e| Error::Os(format!("catalogue illisible : {e}")))
}

/// Dans un fichier de sommes (« hash  nom » par ligne), renvoie l'empreinte
/// SHA-256 associée à `filename`.
pub fn sha_for(checksums: &str, filename: &str) -> Option<String> {
    for line in checksums.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 2 {
            continue;
        }
        let hash = parts[0];
        let name = parts[parts.len() - 1].trim_start_matches('*');
        let is_hash = hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit());
        if is_hash && (name == filename || name.ends_with(&format!("/{filename}"))) {
            return Some(hash.to_lowercase());
        }
    }
    None
}

/// Nom de fichier déduit d'une URL.
pub fn filename_from_url(url: &str) -> String {
    let last = url
        .split(['?', '#'])
        .next()
        .unwrap_or(url)
        .rsplit('/')
        .next()
        .unwrap_or("");
    if last.is_empty() {
        "image.iso".to_string()
    } else {
        last.to_string()
    }
}

/// Empreinte SHA-256 hexadécimale d'un fichier, avec progression.
pub fn file_sha256(
    path: &Path,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(u64),
) -> Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; CHUNK];
    let mut done = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        done += n as u64;
        on_progress(done);
    }
    Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Vrai si le fichier correspond à l'empreinte attendue.
pub fn verify_file(
    path: &Path,
    expected: &str,
    cancel: &AtomicBool,
    on_progress: impl FnMut(u64),
) -> Result<bool> {
    let got = file_sha256(path, cancel, on_progress)?;
    Ok(got.eq_ignore_ascii_case(expected.trim()))
}

const BUILTIN: &str = r#"[
  {"id":"systemrescue","name":"SystemRescue","category":"Dépannage","note":"Boîte à outils : mot de passe (chntpw), récupération de fichiers, partitions, SMART.","url":"https://www.system-rescue.org/Download/"},
  {"id":"clonezilla","name":"Clonezilla Live","category":"Clonage","note":"Imager un disque de référence et le déployer sur d'autres PC.","url":"https://clonezilla.org/downloads.php"},
  {"id":"memtest","name":"Memtest86+","category":"Diagnostic","note":"Tester la mémoire RAM d'un PC instable.","url":"https://memtest.org/"},
  {"id":"gparted","name":"GParted Live","category":"Partitions","note":"Créer, redimensionner et déplacer des partitions.","url":"https://gparted.org/download.php"},
  {"id":"ubuntu","name":"Ubuntu Desktop","category":"Système","note":"Démarrer un Linux complet, ou récupérer des fichiers.","url":"https://ubuntu.com/download/desktop"},
  {"id":"debian","name":"Debian","category":"Système","note":"Distribution stable ; base de ta vyros-live.","url":"https://www.debian.org/distrib/"},
  {"id":"rescuezilla","name":"Rescuezilla","category":"Clonage","note":"Clonezilla avec une interface graphique, plus simple à prendre en main.","url":"https://rescuezilla.com/download"}
]"#;

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn builtin_parses_and_is_not_empty() {
        let c = builtin();
        assert!(c.len() >= 5);
        assert!(c.iter().all(|e| e.url.starts_with("https://")));
    }

    #[test]
    fn sha_for_handles_sha256sums_format() {
        let sums = "\
abc123  other.iso
e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 *ubuntu-24.04-desktop-amd64.iso
deadbeef  short.iso";
        let h = sha_for(sums, "ubuntu-24.04-desktop-amd64.iso").unwrap();
        assert_eq!(h, "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert!(sha_for(sums, "absent.iso").is_none());
    }

    #[test]
    fn filename_from_url_strips_query() {
        assert_eq!(filename_from_url("https://x.org/a/b/debian.iso?mirror=1"), "debian.iso");
        assert_eq!(filename_from_url("https://x.org/"), "image.iso");
    }

    #[test]
    fn verify_file_matches_known_hash() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("f.bin");
        std::fs::File::create(&p).unwrap().write_all(b"abc").unwrap();
        let cancel = AtomicBool::new(false);
        // SHA-256("abc")
        let ok = verify_file(&p, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad", &cancel, |_| {}).unwrap();
        assert!(ok);
        assert!(!verify_file(&p, "0".repeat(64).as_str(), &cancel, |_| {}).unwrap());
    }
}
