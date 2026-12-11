//! Diagnostic d'une clé : vraie capacité, blocs défectueux, vitesse.
//!
//! Principe (comme H2testw ou f3) : on écrit sur la clé des blocs de 1 Mio
//! remplis d'un motif pseudo-aléatoire propre à chaque bloc, puis on relit
//! tout. Un bloc relu différent est défectueux. Une clé contrefaite, qui
//! annonce plus de capacité qu'elle n'en a, « replie » les écritures au-delà
//! de sa vraie taille : tous les blocs à partir d'un point relisent faux.
//!
//! ATTENTION : le test est destructif, tout le contenu de la clé est effacé.

use crate::devices::{human_size, UsbDrive};
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::io::{Read, Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use crate::writer::{Phase, Progress};

/// Taille d'un bloc de test.
pub const BLOCK: u64 = 1024 * 1024;
/// Nombre de blocs testés en mode rapide.
pub const QUICK_SAMPLES: u64 = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DiagMode {
    /// ~512 blocs répartis sur toute la clé : détecte les contrefaçons
    /// et les grosses défaillances en une à deux minutes.
    Quick,
    /// Chaque bloc de la clé : détecte toutes les zones défectueuses.
    Full,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagReport {
    /// "ok", "degraded" ou "fake"
    pub status: String,
    pub verdict: String,
    pub size: u64,
    pub tested_blocks: u64,
    pub bad_blocks: u64,
    /// Capacité réellement utilisable, si la clé est contrefaite.
    pub real_capacity: Option<u64>,
    /// Octets par seconde
    pub write_speed: f64,
    pub read_speed: f64,
    /// Zones défectueuses [début, fin) en octets (au plus 8)
    pub bad_ranges: Vec<[u64; 2]>,
}

/// Blocs à tester selon le mode.
pub fn blocks_to_test(size: u64, mode: DiagMode) -> Vec<u64> {
    let n = size / BLOCK;
    if n == 0 {
        return Vec::new();
    }
    match mode {
        DiagMode::Full => (0..n).collect(),
        DiagMode::Quick => {
            let k = n.min(QUICK_SAMPLES);
            let mut v: Vec<u64> = (0..k).map(|i| i * n / k).collect();
            if *v.last().unwrap() != n - 1 {
                v.push(n - 1); // toujours le dernier bloc : c'est là que les contrefaçons trichent
            }
            v.dedup();
            v
        }
    }
}

/// Motif pseudo-aléatoire déterministe, différent pour chaque bloc.
/// Les 8 premiers octets portent le numéro du bloc : si on relit à un
/// endroit le contenu d'un autre bloc, on sait lequel (repliement).
pub fn fill_pattern(block: u64, buf: &mut [u8]) {
    buf[..8].copy_from_slice(&block.to_le_bytes());
    let mut x = (block + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    for chunk in buf[8..].chunks_exact_mut(8) {
        // xorshift64
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        chunk.copy_from_slice(&x.to_le_bytes());
    }
}

fn read_full<R: Read>(r: &mut R, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match r.read(&mut buf[filled..])? {
            0 => break,
            n => filled += n,
        }
    }
    Ok(filled)
}

/// Exécute le test sur un périphérique quelconque (clé réelle ou simulée).
/// `buf` et `expect` font BLOCK octets ; `buf` est aligné pour les accès
/// sans cache.
pub fn run<D: Read + Write + Seek>(
    dev: &mut D,
    size: u64,
    mode: DiagMode,
    buf: &mut [u8],
    expect: &mut [u8],
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(Progress),
) -> Result<DiagReport> {
    let blocks = blocks_to_test(size, mode);
    let total = blocks.len() as u64 * BLOCK;
    let mut bad = vec![false; blocks.len()];
    // Plus petit écart entre un bloc et celui dont il contient les données
    let mut alias_gap: Option<u64> = None;

    // 1. Écriture de tous les blocs AVANT toute relecture : c'est ce qui
    //    révèle le repliement des clés contrefaites.
    let t0 = Instant::now();
    for (i, &b) in blocks.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        fill_pattern(b, buf);
        let ok = dev.seek(SeekFrom::Start(b * BLOCK)).is_ok() && dev.write_all(buf).is_ok();
        if !ok {
            bad[i] = true;
        }
        on_progress(Progress { phase: Phase::Writing, done: (i as u64 + 1) * BLOCK, total });
    }
    let _ = dev.flush();
    let write_secs = t0.elapsed().as_secs_f64();

    // 2. Relecture et comparaison
    let t1 = Instant::now();
    for (i, &b) in blocks.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        fill_pattern(b, expect);
        let ok = dev.seek(SeekFrom::Start(b * BLOCK)).is_ok()
            && matches!(read_full(dev, buf), Ok(n) if n == buf.len())
            && buf == expect;
        if !ok {
            bad[i] = true;
            // Le bloc contient-il les données d'un autre bloc testé ?
            let other = u64::from_le_bytes(buf[..8].try_into().unwrap());
            if other != b && blocks.binary_search(&other).is_ok() {
                fill_pattern(other, expect);
                if buf == expect {
                    let gap = other.abs_diff(b);
                    alias_gap = Some(alias_gap.map_or(gap, |g: u64| g.min(gap)));
                }
            }
        }
        on_progress(Progress { phase: Phase::Verifying, done: (i as u64 + 1) * BLOCK, total });
    }
    let read_secs = t1.elapsed().as_secs_f64();

    Ok(analyze(size, &blocks, &bad, alias_gap, total, write_secs, read_secs))
}

fn analyze(
    size: u64,
    blocks: &[u64],
    bad: &[bool],
    alias_gap: Option<u64>,
    total: u64,
    write_secs: f64,
    read_secs: f64,
) -> DiagReport {
    let bad_blocks = bad.iter().filter(|&&b| b).count() as u64;
    let speed = |secs: f64| if secs > 0.0 { total as f64 / secs } else { 0.0 };

    // Zones défectueuses : blocs testés consécutifs fusionnés
    let mut ranges: Vec<[u64; 2]> = Vec::new();
    let mut prev: Option<usize> = None;
    for (i, &is_bad) in bad.iter().enumerate() {
        if !is_bad {
            continue;
        }
        let start = blocks[i] * BLOCK;
        let end = start + BLOCK;
        match (prev, ranges.last_mut()) {
            (Some(p), Some(last)) if p + 1 == i => last[1] = end,
            _ => ranges.push([start, end]),
        }
        prev = Some(i);
    }
    let range_count = ranges.len();
    ranges.truncate(8);

    // Contrefaçon, deux comportements possibles :
    //  - repliement : un bloc relit les données d'un autre (écart = vraie taille) ;
    //  - écritures perdues : tout est bon avant un point, tout est mauvais après.
    let first_bad = bad.iter().position(|&b| b);
    let tail_fake = first_bad
        .filter(|&f| f > 0 && bad.len() - f >= 2 && bad[f..].iter().all(|&b| b))
        .map(|f| blocks[f] * BLOCK);
    let fake_real = alias_gap.map(|g| (g * BLOCK).min(size)).or(tail_fake);

    let tested = blocks.len() as u64;
    let (status, verdict, real_capacity) = if bad_blocks == 0 {
        (
            "ok",
            format!(
                "Clé saine : {} blocs de 1 Mio écrits et relus sans aucune erreur.",
                tested
            ),
            None,
        )
    } else if let Some(real) = fake_real {
        (
            "fake",
            format!(
                "Clé CONTREFAITE : elle annonce {} mais n'en stocke réellement qu'environ {}. \
                 Au-delà, les données sont perdues.",
                human_size(size),
                human_size(real)
            ),
            Some(real),
        )
    } else {
        (
            "degraded",
            format!(
                "Clé DÉGRADÉE : {bad_blocks} bloc(s) de 1 Mio sur {tested} relus avec des erreurs, \
                 répartis en {range_count} zone(s). À ne plus utiliser pour des données importantes."
            ),
            None,
        )
    };

    DiagReport {
        status: status.into(),
        verdict,
        size,
        tested_blocks: tested,
        bad_blocks,
        real_capacity,
        write_speed: speed(write_secs),
        read_speed: speed(read_secs),
        bad_ranges: ranges,
    }
}

/// Lance le diagnostic sur une clé. Efface tout son contenu.
pub fn diagnose(
    expected: &UsbDrive,
    mode: DiagMode,
    cancel: &AtomicBool,
    on_progress: impl FnMut(Progress),
) -> Result<DiagReport> {
    imp::diagnose(expected, mode, cancel, on_progress)
}

#[cfg(windows)]
mod imp {
    use super::*;
    use crate::win::*;
    use crate::writer::imp::{open_exclusive, Exclusive};
    use crate::writer::{wipe_tail, AlignedBuf};

    pub fn diagnose(
        expected: &UsbDrive,
        mode: DiagMode,
        cancel: &AtomicBool,
        mut on_progress: impl FnMut(Progress),
    ) -> Result<DiagReport> {
        on_progress(Progress { phase: Phase::Preparing, done: 0, total: 0 });
        let Exclusive { drive, volumes, mut disk } = open_exclusive(expected)?;
        let sector = drive.sector_size as usize;
        let mut buf = AlignedBuf::new(BLOCK as usize, sector.max(4096));
        let mut expect = vec![0u8; BLOCK as usize];

        let result = run(&mut disk, drive.size, mode, buf.as_mut_slice(), &mut expect, cancel, &mut on_progress);

        // Laisser une clé « vierge » que Windows proposera de formater :
        // début et fin remis à zéro, quelle que soit l'issue du test.
        let b = buf.as_mut_slice();
        let _ = wipe_tail(&mut disk, drive.size, sector as u64, b);
        b.fill(0);
        let _ = disk.seek(SeekFrom::Start(0)).and_then(|_| disk.write_all(b));
        let _ = disk.sync_all();
        drop(volumes);
        let _ = ioctl(&disk, IOCTL_DISK_UPDATE_PROPERTIES, &[], &mut []);

        let report = result?;
        on_progress(Progress { phase: Phase::Done, done: 1, total: 1 });
        Ok(report)
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    pub fn diagnose(
        _expected: &UsbDrive,
        _mode: DiagMode,
        _cancel: &AtomicBool,
        _on_progress: impl FnMut(Progress),
    ) -> Result<DiagReport> {
        Err(Error::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// Clé simulée : `real` octets de vraie mémoire, adresses repliées
    /// au-delà (contrefaçon), et blocs listés dans `rotten` qui relisent faux.
    struct SimKey {
        mem: Vec<u8>,
        pos: u64,
        rotten: Vec<u64>,
    }

    impl SimKey {
        fn new(real: u64, rotten: Vec<u64>) -> Self {
            Self { mem: vec![0; real as usize], pos: 0, rotten }
        }
        fn addr(&self) -> usize {
            (self.pos % self.mem.len() as u64) as usize
        }
    }

    impl Read for SimKey {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let a = self.addr();
            let n = buf.len().min(self.mem.len() - a);
            buf[..n].copy_from_slice(&self.mem[a..a + n]);
            if self.rotten.contains(&(self.pos / BLOCK)) {
                buf[0] ^= 0xFF;
            }
            self.pos += n as u64;
            Ok(n)
        }
    }
    impl Write for SimKey {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            let a = self.addr();
            let n = buf.len().min(self.mem.len() - a);
            self.mem[a..a + n].copy_from_slice(&buf[..n]);
            self.pos += n as u64;
            Ok(n)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl Seek for SimKey {
        fn seek(&mut self, p: SeekFrom) -> std::io::Result<u64> {
            if let SeekFrom::Start(s) = p {
                self.pos = s;
            }
            Ok(self.pos)
        }
    }

    fn bufs() -> (Vec<u8>, Vec<u8>) {
        (vec![0u8; BLOCK as usize], vec![0u8; BLOCK as usize])
    }

    #[test]
    fn healthy_key() {
        let size = 16 * BLOCK;
        let mut dev = Cursor::new(vec![0u8; size as usize]);
        let (mut b, mut e) = bufs();
        let r = run(&mut dev, size, DiagMode::Full, &mut b, &mut e, &AtomicBool::new(false), |_| {}).unwrap();
        assert_eq!(r.status, "ok");
        assert_eq!((r.tested_blocks, r.bad_blocks), (16, 0));
    }

    #[test]
    fn fake_key_detected_with_real_capacity() {
        // annonce 32 Mio, n'en a que 8
        let size = 32 * BLOCK;
        let mut dev = SimKey::new(8 * BLOCK, vec![]);
        let (mut b, mut e) = bufs();
        let r = run(&mut dev, size, DiagMode::Full, &mut b, &mut e, &AtomicBool::new(false), |_| {}).unwrap();
        assert_eq!(r.status, "fake");
        assert_eq!(r.real_capacity, Some(8 * BLOCK));
    }

    #[test]
    fn fake_key_detected_by_quick_mode() {
        let size = 2048 * BLOCK; // > 512 blocs : vrai échantillonnage
        let mut dev = SimKey::new(512 * BLOCK, vec![]);
        let (mut b, mut e) = bufs();
        let r = run(&mut dev, size, DiagMode::Quick, &mut b, &mut e, &AtomicBool::new(false), |_| {}).unwrap();
        assert_eq!(r.status, "fake");
        assert!(r.tested_blocks <= QUICK_SAMPLES + 1);
        assert_eq!(r.real_capacity, Some(512 * BLOCK));
    }

    #[test]
    fn degraded_key_lists_zones() {
        let size = 32 * BLOCK;
        let mut dev = SimKey::new(size, vec![5, 6, 20]);
        let (mut b, mut e) = bufs();
        let r = run(&mut dev, size, DiagMode::Full, &mut b, &mut e, &AtomicBool::new(false), |_| {}).unwrap();
        assert_eq!(r.status, "degraded");
        assert_eq!(r.bad_blocks, 3);
        assert_eq!(r.bad_ranges, vec![[5 * BLOCK, 7 * BLOCK], [20 * BLOCK, 21 * BLOCK]]);
    }

    #[test]
    fn patterns_differ_between_blocks() {
        let (mut a, mut b) = (vec![0u8; 64], vec![0u8; 64]);
        fill_pattern(1, &mut a);
        fill_pattern(2, &mut b);
        assert_ne!(a, b);
    }
}
