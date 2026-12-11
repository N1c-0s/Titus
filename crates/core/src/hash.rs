//! Calcul d'empreintes SHA-256, en flux, avec annulation et progression.

use crate::{Error, Result};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};

/// Taille des blocs lus (1 Mio).
pub const CHUNK: usize = 1024 * 1024;

/// Calcule le SHA-256 des `limit` premiers octets de `reader`
/// (ou jusqu'à la fin si `limit` vaut `None`).
pub fn sha256_reader<R: Read>(
    mut reader: R,
    limit: Option<u64>,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(u64),
) -> Result<[u8; 32]> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; CHUNK];
    let mut done: u64 = 0;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let want = match limit {
            Some(l) if l - done < CHUNK as u64 => (l - done) as usize,
            _ => CHUNK,
        };
        if want == 0 {
            break;
        }
        let n = reader.read(&mut buf[..want])?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        done += n as u64;
        on_progress(done);
    }
    Ok(hasher.finalize().into())
}

/// Représentation hexadécimale d'une empreinte.
pub fn to_hex(digest: &[u8]) -> String {
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_known_value() {
        let cancel = AtomicBool::new(false);
        let d = sha256_reader(&b"abc"[..], None, &cancel, |_| {}).unwrap();
        assert_eq!(
            to_hex(&d),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn sha256_respects_limit() {
        let cancel = AtomicBool::new(false);
        let a = sha256_reader(&b"abcdef"[..], Some(3), &cancel, |_| {}).unwrap();
        let b = sha256_reader(&b"abc"[..], None, &cancel, |_| {}).unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn sha256_cancel() {
        let cancel = AtomicBool::new(true);
        assert!(matches!(
            sha256_reader(&b"abc"[..], None, &cancel, |_| {}),
            Err(Error::Cancelled)
        ));
    }
}
