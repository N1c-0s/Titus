//! Couche Win32 minimale : DeviceIoControl et ouverture de périphériques.
//!
//! On passe par `std::fs::File` (qui appelle CreateFileW) et on ne déclare
//! à la main que DeviceIoControl. Les codes IOCTL sont calculés selon la
//! macro CTL_CODE du SDK Windows.

#![cfg(windows)]

use crate::{Error, Result};
use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;

pub const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;
pub const IOCTL_STORAGE_GET_DEVICE_NUMBER: u32 = 0x002D_1080;
pub const IOCTL_DISK_GET_LENGTH_INFO: u32 = 0x0007_405C;
pub const IOCTL_DISK_GET_DRIVE_GEOMETRY: u32 = 0x0007_0000;
pub const IOCTL_DISK_DELETE_DRIVE_LAYOUT: u32 = 0x0007_C100;
pub const IOCTL_DISK_UPDATE_PROPERTIES: u32 = 0x0007_0140;
pub const FSCTL_LOCK_VOLUME: u32 = 0x0009_0018;
pub const FSCTL_DISMOUNT_VOLUME: u32 = 0x0009_0020;
pub const FSCTL_ALLOW_EXTENDED_DASD_IO: u32 = 0x0009_0083;
pub const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x0056_0000;

pub const FILE_SHARE_READ_WRITE: u32 = 0x1 | 0x2;
pub const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
pub const FILE_FLAG_WRITE_THROUGH: u32 = 0x8000_0000;

/// BusType de STORAGE_DEVICE_DESCRIPTOR pour l'USB.
pub const BUS_TYPE_USB: u32 = 7;
/// DeviceType de STORAGE_DEVICE_NUMBER pour un disque.
pub const FILE_DEVICE_DISK: u32 = 7;

#[link(name = "kernel32")]
extern "system" {
    fn DeviceIoControl(
        hdevice: *mut c_void,
        code: u32,
        inbuf: *const c_void,
        insize: u32,
        outbuf: *mut c_void,
        outsize: u32,
        returned: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;
    fn FindFirstVolumeW(name: *mut u16, len: u32) -> *mut c_void;
    fn FindNextVolumeW(h: *mut c_void, name: *mut u16, len: u32) -> i32;
    fn FindVolumeClose(h: *mut c_void) -> i32;
}

/// Tous les volumes du système, sous la forme \\?\Volume{GUID}
/// (sans la barre finale, pour pouvoir ouvrir le volume lui-même).
/// Contrairement aux lettres de lecteur, cette liste inclut les volumes
/// sans lettre, comme la partition EFI d'une ISO hybride.
pub fn all_volumes() -> Vec<String> {
    let mut out = Vec::new();
    let mut buf = [0u16; 260];
    // SAFETY : tampon de 260 caractères passé avec sa taille ; handle fermé.
    unsafe {
        let h = FindFirstVolumeW(buf.as_mut_ptr(), buf.len() as u32);
        if h as isize == -1 {
            return out;
        }
        loop {
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            let name = String::from_utf16_lossy(&buf[..end]);
            out.push(name.trim_end_matches('\\').to_string());
            if FindNextVolumeW(h, buf.as_mut_ptr(), buf.len() as u32) == 0 {
                break;
            }
        }
        FindVolumeClose(h);
    }
    out
}

/// Numéros des disques physiques sur lesquels repose un volume.
pub fn volume_disks(volume: &File) -> Vec<u32> {
    let mut out = [0u8; 8 + 24 * 8];
    match ioctl(volume, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, &[], &mut out) {
        Ok(_) => {
            let n = (u32_at(&out, 0) as usize).min(8);
            (0..n).map(|i| u32_at(&out, 8 + i * 24)).collect()
        }
        Err(_) => Vec::new(),
    }
}

/// Envoie un IOCTL et renvoie le nombre d'octets écrits dans `out`.
pub fn ioctl(file: &File, code: u32, input: &[u8], out: &mut [u8]) -> Result<usize> {
    let mut returned: u32 = 0;
    // SAFETY : les pointeurs et tailles proviennent de tranches valides,
    // et le handle reste ouvert pendant tout l'appel (emprunt de `file`).
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle() as *mut c_void,
            code,
            if input.is_empty() { std::ptr::null() } else { input.as_ptr().cast() },
            input.len() as u32,
            if out.is_empty() { std::ptr::null_mut() } else { out.as_mut_ptr().cast() },
            out.len() as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(Error::Os(format!(
            "DeviceIoControl 0x{code:08X} : {}",
            std::io::Error::last_os_error()
        )));
    }
    Ok(returned as usize)
}

/// Ouvre un périphérique sans droit d'accès (suffisant pour les requêtes).
pub fn open_query(path: &str) -> std::io::Result<File> {
    OpenOptions::new()
        .access_mode(0)
        .share_mode(FILE_SHARE_READ_WRITE)
        .open(path)
}

/// Ouvre un périphérique en lecture seule (requis pour lire la taille).
pub fn open_read(path: &str) -> std::io::Result<File> {
    OpenOptions::new().read(true).share_mode(FILE_SHARE_READ_WRITE).open(path)
}

/// Ouvre un périphérique en lecture seule avec des options (ex. sans cache).
pub fn open_read_flags(path: &str, flags: u32) -> std::io::Result<File> {
    OpenOptions::new().read(true).share_mode(FILE_SHARE_READ_WRITE).custom_flags(flags).open(path)
}

/// Ouvre un périphérique en lecture/écriture.
pub fn open_rw(path: &str, flags: u32) -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(FILE_SHARE_READ_WRITE)
        .custom_flags(flags)
        .open(path)
}

pub fn u32_at(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(buf[off..off + 4].try_into().unwrap())
}

pub fn u64_at(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(buf[off..off + 8].try_into().unwrap())
}

/// Lit une chaîne C terminée par 0 à partir d'un décalage (0 = absente).
pub fn cstr_at(buf: &[u8], off: usize) -> String {
    if off == 0 || off >= buf.len() {
        return String::new();
    }
    let end = buf[off..].iter().position(|&b| b == 0).map_or(buf.len(), |p| off + p);
    String::from_utf8_lossy(&buf[off..end]).trim().to_string()
}
