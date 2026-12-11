//! Écriture d'une image (ISO hybride, .img) sur une clé, en mode DD,
//! puis vérification par relecture.

use crate::devices::UsbDrive;
use crate::{Error, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Phase {
    Preparing,
    Writing,
    Verifying,
    Done,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub phase: Phase,
    pub done: u64,
    pub total: u64,
}

#[derive(Debug, Clone, Copy)]
pub struct WriteOptions {
    /// Relire la clé et comparer le SHA-256 après l'écriture.
    pub verify: bool,
}

impl Default for WriteOptions {
    fn default() -> Self {
        Self { verify: true }
    }
}

/// Tampon aligné en mémoire, requis par FILE_FLAG_NO_BUFFERING.
pub struct AlignedBuf {
    ptr: *mut u8,
    layout: std::alloc::Layout,
}

impl AlignedBuf {
    pub fn new(len: usize, align: usize) -> Self {
        let layout = std::alloc::Layout::from_size_align(len, align).expect("layout");
        // SAFETY : len > 0, layout valide ; zéroïsé à l'allocation.
        let ptr = unsafe { std::alloc::alloc_zeroed(layout) };
        assert!(!ptr.is_null(), "allocation impossible");
        Self { ptr, layout }
    }
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY : mémoire possédée, de taille layout.size().
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.layout.size()) }
    }
}

impl Drop for AlignedBuf {
    fn drop(&mut self) {
        // SAFETY : alloué avec ce même layout.
        unsafe { std::alloc::dealloc(self.ptr, self.layout) }
    }
}

// Le tampon n'est jamais partagé, seulement déplacé entre threads.
unsafe impl Send for AlignedBuf {}

fn round_up(n: usize, to: usize) -> usize {
    n.div_ceil(to) * to
}

/// Remplit `buf` autant que possible (jusqu'à EOF). Renvoie le nombre lu.
fn read_full<R: Read>(r: &mut R, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match r.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

/// Copie `len` octets de `src` vers `dst` par blocs alignés sur `sector`,
/// en complétant le dernier bloc par des zéros. Renvoie le SHA-256 de la
/// source (sans le remplissage).
pub fn copy_and_hash<R: Read, W: Write>(
    src: &mut R,
    dst: &mut W,
    len: u64,
    sector: usize,
    buf: &mut [u8],
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(u64),
) -> Result<[u8; 32]> {
    debug_assert!(buf.len() % sector == 0);
    let mut hasher = Sha256::new();
    let mut done: u64 = 0;
    while done < len {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let want = ((len - done) as usize).min(buf.len());
        let n = read_full(src, &mut buf[..want])?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        let padded = round_up(n, sector);
        buf[n..padded].fill(0);
        dst.write_all(&buf[..padded])?;
        done += n as u64;
        on_progress(done);
    }
    Ok(hasher.finalize().into())
}

/// Taille effacée en début et en fin de clé avant l'écriture (1 Mio).
pub const WIPE: u64 = 1024 * 1024;

/// Met à zéro le dernier Mio du disque. Une ancienne table GPT laisse une
/// copie de secours dans les derniers secteurs : si on ne l'efface pas,
/// le firmware UEFI la trouve, la croit valide et ignore la nouvelle image.
/// Rufus fait le même nettoyage.
pub fn wipe_tail<W: Write + Seek>(dst: &mut W, disk_size: u64, sector: u64, buf: &mut [u8]) -> Result<()> {
    if disk_size < 2 * WIPE {
        return Ok(());
    }
    let start = (disk_size - WIPE) / sector * sector;
    dst.seek(SeekFrom::Start(start))?;
    buf.fill(0);
    let mut left = disk_size - start;
    while left > 0 {
        let n = (left as usize).min(buf.len());
        dst.write_all(&buf[..n])?;
        left -= n as u64;
    }
    dst.seek(SeekFrom::Start(0))?;
    Ok(())
}

/// Relit `len` octets depuis `src` (lectures alignées) et renvoie leur SHA-256.
pub fn hash_prefix<R: Read>(
    src: &mut R,
    len: u64,
    sector: usize,
    buf: &mut [u8],
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(u64),
) -> Result<[u8; 32]> {
    let mut hasher = Sha256::new();
    let mut done: u64 = 0;
    while done < len {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let useful = ((len - done) as usize).min(buf.len());
        let n = read_full(src, &mut buf[..round_up(useful, sector)])?;
        if n < useful {
            return Err(Error::VerifyFailed);
        }
        hasher.update(&buf[..useful]);
        done += useful as u64;
        on_progress(done);
    }
    Ok(hasher.finalize().into())
}

/// Différences trouvées entre l'image et la clé relue.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Mismatch {
    /// Nombre d'octets différents
    pub bytes: u64,
    /// Décalage du premier et du dernier octet différent
    pub first: u64,
    pub last: u64,
    /// Nombre de blocs de 1 Mio touchés
    pub chunks: u64,
}

impl Mismatch {
    /// Seuls les 4 octets de « signature de disque » du MBR (0x1B8) diffèrent :
    /// Windows les écrit lui-même quand il découvre un disque. Sans effet
    /// sur le démarrage.
    pub fn only_disk_signature(&self) -> bool {
        self.bytes > 0 && self.first >= 0x1B8 && self.last < 0x1BC
    }

    pub fn describe(&self) -> String {
        use crate::devices::human_size;
        let mut msg = format!(
            "vérification échouée : {} octets différents, du décalage {} (0x{:X}) au décalage {} (0x{:X}), sur {} bloc(s) de 1 Mio.",
            self.bytes, human_size(self.first), self.first, human_size(self.last), self.last, self.chunks
        );
        let gib = 1u64 << 30;
        if self.first >= gib && self.first % (256 << 20) == 0 {
            msg.push_str(
                " Les erreurs commencent pile sur une frontière ronde : signe typique d'une clé \
                 contrefaite dont la vraie capacité est plus petite que celle annoncée.",
            );
        }
        msg
    }
}

/// Compare `len` octets de l'image et de la clé, bloc par bloc.
pub fn compare<R1: Read, R2: Read>(
    image: &mut R1,
    disk: &mut R2,
    len: u64,
    sector: usize,
    disk_buf: &mut [u8],
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(u64),
) -> Result<Mismatch> {
    let mut img_buf = vec![0u8; disk_buf.len()];
    let mut m = Mismatch::default();
    let mut done: u64 = 0;
    while done < len {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let useful = ((len - done) as usize).min(disk_buf.len());
        let a = read_full(image, &mut img_buf[..useful])?;
        let b = read_full(disk, &mut disk_buf[..round_up(useful, sector)])?;
        if a < useful || b < useful {
            return Err(Error::VerifyFailed);
        }
        let mut touched = false;
        for (i, (x, y)) in img_buf[..useful].iter().zip(&disk_buf[..useful]).enumerate() {
            if x != y {
                let off = done + i as u64;
                if m.bytes == 0 {
                    m.first = off;
                }
                m.last = off;
                m.bytes += 1;
                touched = true;
            }
        }
        if touched {
            m.chunks += 1;
        }
        done += useful as u64;
        on_progress(done);
    }
    Ok(m)
}

/// Erreur si la relecture diffère (hors signature de disque Windows).
pub fn check_mismatch(m: &Mismatch) -> Result<()> {
    if m.bytes > 0 && !m.only_disk_signature() {
        return Err(Error::VerifyMismatch(m.describe()));
    }
    Ok(())
}

/// Compare la clé à l'image SANS rien écrire. Sert à vérifier une clé
/// préparée par un autre outil (Rufus…) ou à relire deux fois la même clé.
pub fn verify_image(
    expected: &UsbDrive,
    image: &Path,
    cancel: &AtomicBool,
    on_progress: impl FnMut(Progress),
) -> Result<()> {
    imp::verify_image(expected, image, cancel, on_progress)
}

/// Écrit `image` sur la clé `expected`, puis vérifie si demandé.
///
/// La clé est ré-identifiée juste avant l'écriture : si elle a été
/// débranchée ou remplacée depuis la sélection, rien n'est écrit.
pub fn write_image(
    expected: &UsbDrive,
    image: &Path,
    opts: WriteOptions,
    cancel: &AtomicBool,
    on_progress: impl FnMut(Progress),
) -> Result<()> {
    imp::write_image(expected, image, opts, cancel, on_progress)
}

#[cfg(windows)]
pub(crate) mod imp {
    use super::*;
    use crate::devices;
    use crate::win::*;
    use crate::hash::CHUNK;
    use std::fs::File;
    use std::time::Duration;

    /// Clé ouverte en exclusivité : volumes verrouillés et démontés,
    /// disque physique ouvert sans cache. Les volumes restent verrouillés
    /// tant que la structure vit.
    pub(crate) struct Exclusive {
        pub drive: UsbDrive,
        pub volumes: Vec<File>,
        pub disk: File,
    }

    /// Revérifie l'identité de la clé puis l'ouvre en exclusivité.
    pub(crate) fn open_exclusive(expected: &UsbDrive) -> Result<Exclusive> {
        // 1. Garde-fou : la clé est-elle toujours la même ?
        let current = devices::find(expected.index)?.ok_or(Error::DriveNotFound(expected.index))?;
        if !current.same_identity(expected) {
            return Err(Error::DriveChanged);
        }

        // 2. Verrouiller et démonter chaque volume ; les handles restent
        //    ouverts jusqu'à la fin pour que Windows ne remonte rien.
        //    On parcourt TOUS les volumes (pas seulement ceux qui ont une
        //    lettre) : Windows refuse d'écrire (erreur 5) sur les secteurs
        //    d'un volume encore monté, par ex. la partition EFI sans lettre
        //    laissée par une précédente ISO hybride.
        let mut volumes = Vec::new();
        for name in all_volumes() {
            let Ok(probe) = open_query(&name) else { continue };
            if !volume_disks(&probe).contains(&current.index) {
                continue;
            }
            drop(probe);
            let v = open_rw(&name, 0)
                .map_err(|e| Error::Os(format!("ouverture du volume {name} impossible : {e}")))?;
            lock_with_retry(&v)?;
            let _ = ioctl(&v, FSCTL_DISMOUNT_VOLUME, &[], &mut []);
            volumes.push(v);
        }

        // 3. Ouvrir le disque physique sans cache.
        let disk = open_rw(&current.path, FILE_FLAG_NO_BUFFERING | FILE_FLAG_WRITE_THROUGH)?;
        let _ = ioctl(&disk, FSCTL_ALLOW_EXTENDED_DASD_IO, &[], &mut []);
        // Échec non bloquant : le contenu est de toute façon écrasé.
        let _ = ioctl(&disk, IOCTL_DISK_DELETE_DRIVE_LAYOUT, &[], &mut []);
        Ok(Exclusive { drive: current, volumes, disk })
    }

    pub fn write_image(
        expected: &UsbDrive,
        image: &Path,
        opts: WriteOptions,
        cancel: &AtomicBool,
        mut on_progress: impl FnMut(Progress),
    ) -> Result<()> {
        on_progress(Progress { phase: Phase::Preparing, done: 0, total: 0 });

        let mut src = File::open(image)?;
        let len = src.metadata()?.len();
        if len > expected.size {
            return Err(Error::ImageTooLarge { image: len, drive: expected.size });
        }
        let Exclusive { drive: current, volumes, mut disk } = open_exclusive(expected)?;

        let sector = current.sector_size as usize;
        let mut buf = AlignedBuf::new(CHUNK, sector.max(4096));

        // 4. Effacer l'ancienne GPT de secours en fin de clé, puis écrire
        wipe_tail(&mut disk, current.size, sector as u64, buf.as_mut_slice())?;
        let mut written = 0u64;
        let digest = copy_and_hash(&mut src, &mut disk, len, sector, buf.as_mut_slice(), cancel, |d| {
            written = d;
            on_progress(Progress { phase: Phase::Writing, done: d, total: len })
        })
        .map_err(|e| match e {
            Error::Io(io) => Error::Os(format!(
                "Windows a refusé l'écriture après {} : {io}. \
                 Ferme l'Explorateur et tout programme qui utilise la clé, puis réessaie.",
                crate::devices::human_size(written)
            )),
            other => other,
        })?;
        disk.sync_all()?; // FlushFileBuffers

        // 5. Vérification
        if opts.verify {
            let _ = digest; // l'empreinte de l'image reste calculée pour l'affichage futur
            disk.seek(SeekFrom::Start(0))?;
            src.seek(SeekFrom::Start(0))?;
            let m = compare(&mut src, &mut disk, len, sector, buf.as_mut_slice(), cancel, |d| {
                on_progress(Progress { phase: Phase::Verifying, done: d, total: len })
            })?;
            check_mismatch(&m)?;
        }

        // 6. Rendre la main à Windows et lui faire relire la clé.
        drop(volumes);
        let _ = ioctl(&disk, IOCTL_DISK_UPDATE_PROPERTIES, &[], &mut []);
        on_progress(Progress { phase: Phase::Done, done: len, total: len });
        Ok(())
    }

    pub fn verify_image(
        expected: &UsbDrive,
        image: &Path,
        cancel: &AtomicBool,
        mut on_progress: impl FnMut(Progress),
    ) -> Result<()> {
        on_progress(Progress { phase: Phase::Preparing, done: 0, total: 0 });
        let current = devices::find(expected.index)?.ok_or(Error::DriveNotFound(expected.index))?;
        if !current.same_identity(expected) {
            return Err(Error::DriveChanged);
        }
        let mut src = File::open(image)?;
        let len = src.metadata()?.len();
        if len > current.size {
            return Err(Error::ImageTooLarge { image: len, drive: current.size });
        }
        // Lecture seule, sans cache : on lit vraiment la mémoire flash.
        let mut disk = open_read_flags(&current.path, FILE_FLAG_NO_BUFFERING)?;
        let sector = current.sector_size as usize;
        let mut buf = AlignedBuf::new(CHUNK, sector.max(4096));
        let m = compare(&mut src, &mut disk, len, sector, buf.as_mut_slice(), cancel, |d| {
            on_progress(Progress { phase: Phase::Verifying, done: d, total: len })
        })?;
        check_mismatch(&m)?;
        on_progress(Progress { phase: Phase::Done, done: len, total: len });
        Ok(())
    }

    fn lock_with_retry(v: &File) -> Result<()> {
        let mut last = None;
        for _ in 0..20 {
            match ioctl(v, FSCTL_LOCK_VOLUME, &[], &mut []) {
                Ok(_) => return Ok(()),
                Err(e) => last = Some(e),
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        Err(Error::Os(format!(
            "impossible de verrouiller le volume (un programme l'utilise-t-il ?) — {}",
            last.map(|e| e.to_string()).unwrap_or_default()
        )))
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    pub fn write_image(
        _expected: &UsbDrive,
        _image: &Path,
        _opts: WriteOptions,
        _cancel: &AtomicBool,
        _on_progress: impl FnMut(Progress),
    ) -> Result<()> {
        Err(Error::Unsupported)
    }

    pub fn verify_image(
        _expected: &UsbDrive,
        _image: &Path,
        _cancel: &AtomicBool,
        _on_progress: impl FnMut(Progress),
    ) -> Result<()> {
        Err(Error::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn copy_pads_last_sector_and_hashes_source() {
        let data: Vec<u8> = (0..3000u32).map(|i| (i % 251) as u8).collect();
        let mut dst = Vec::new();
        let mut buf = AlignedBuf::new(1024, 512);
        let cancel = AtomicBool::new(false);
        let digest = copy_and_hash(
            &mut Cursor::new(&data), &mut dst, data.len() as u64, 512,
            buf.as_mut_slice(), &cancel, |_| {},
        )
        .unwrap();

        assert_eq!(dst.len(), 3072); // arrondi au secteur
        assert_eq!(&dst[..3000], &data[..]);
        assert!(dst[3000..].iter().all(|&b| b == 0));
        let expected: [u8; 32] = Sha256::digest(&data).into();
        assert_eq!(digest, expected);

        // La relecture ignore le remplissage et retrouve la même empreinte.
        let check = hash_prefix(
            &mut Cursor::new(&dst), data.len() as u64, 512,
            buf.as_mut_slice(), &cancel, |_| {},
        )
        .unwrap();
        assert_eq!(check, digest);
    }

    #[test]
    fn verify_detects_corruption() {
        let data = vec![7u8; 2048];
        let mut dst = Vec::new();
        let mut buf = AlignedBuf::new(1024, 512);
        let cancel = AtomicBool::new(false);
        let digest = copy_and_hash(
            &mut Cursor::new(&data), &mut dst, 2048, 512, buf.as_mut_slice(), &cancel, |_| {},
        )
        .unwrap();
        dst[1500] ^= 0xFF; // un octet corrompu sur la « clé »
        let check = hash_prefix(
            &mut Cursor::new(&dst), 2048, 512, buf.as_mut_slice(), &cancel, |_| {},
        )
        .unwrap();
        assert_ne!(check, digest);
    }

    #[test]
    fn wipe_tail_clears_backup_gpt_only() {
        let size = 4 * 1024 * 1024u64;
        let mut disk = Cursor::new(vec![0xAAu8; size as usize]);
        let mut buf = AlignedBuf::new(64 * 1024, 512);
        wipe_tail(&mut disk, size, 512, buf.as_mut_slice()).unwrap();
        let d = disk.get_ref();
        assert!(d[(size - WIPE) as usize..].iter().all(|&b| b == 0));
        assert!(d[..(size - WIPE) as usize].iter().all(|&b| b == 0xAA));
        assert_eq!(disk.position(), 0);
    }

    #[test]
    fn compare_locates_differences() {
        let img = vec![5u8; 3 * 1024];
        let mut disk = img.clone();
        disk[2000] = 0;
        disk[2003] = 0;
        let mut buf = AlignedBuf::new(1024, 512);
        let cancel = AtomicBool::new(false);
        let m = compare(&mut Cursor::new(&img), &mut Cursor::new(&disk), 3072, 512,
            buf.as_mut_slice(), &cancel, |_| {}).unwrap();
        assert_eq!((m.bytes, m.first, m.last, m.chunks), (2, 2000, 2003, 1));
        assert!(!m.only_disk_signature());
    }

    #[test]
    fn windows_disk_signature_is_tolerated() {
        let img = vec![0u8; 1024];
        let mut disk = img.clone();
        disk[0x1B8..0x1BC].copy_from_slice(&[1, 2, 3, 4]);
        let mut buf = AlignedBuf::new(1024, 512);
        let cancel = AtomicBool::new(false);
        let m = compare(&mut Cursor::new(&img), &mut Cursor::new(&disk), 1024, 512,
            buf.as_mut_slice(), &cancel, |_| {}).unwrap();
        assert!(m.only_disk_signature());
    }

    #[test]
    fn fake_capacity_hint() {
        let m = Mismatch { bytes: 10, first: 2 << 30, last: (2 << 30) + 9, chunks: 1 };
        assert!(m.describe().contains("contrefaite"));
    }

    #[test]
    fn short_device_fails_verification() {
        let mut buf = AlignedBuf::new(1024, 512);
        let cancel = AtomicBool::new(false);
        let r = hash_prefix(&mut Cursor::new(vec![0u8; 512]), 2048, 512, buf.as_mut_slice(), &cancel, |_| {});
        assert!(matches!(r, Err(Error::VerifyFailed)));
    }

    #[test]
    fn progress_reaches_total() {
        let data = vec![1u8; 5000];
        let mut buf = AlignedBuf::new(1024, 512);
        let cancel = AtomicBool::new(false);
        let mut last = 0;
        copy_and_hash(
            &mut Cursor::new(&data), &mut std::io::sink(), 5000, 512,
            buf.as_mut_slice(), &cancel, |d| last = d,
        )
        .unwrap();
        assert_eq!(last, 5000);
    }
}
