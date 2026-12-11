//! Analyse d'une image avant écriture : peut-elle démarrer depuis une clé
//! si on la copie telle quelle (mode DD) ?
//!
//! Une ISO « hybride » (Debian officielle, live-build, Ubuntu…) contient en
//! tête un secteur de démarrage MBR et souvent une table GPT ou une partition
//! EFI : copiée brute sur une clé, elle démarre en BIOS et/ou en UEFI.
//! Une ISO « CD seulement » n'a que l'amorçage El Torito, que les BIOS
//! n'utilisent que pour les CD/DVD : copiée brute, la clé est invisible au
//! démarrage. Il faut alors le mode « fichiers » (partition FAT32 + copie).

use serde::Serialize;
use std::io::{Read, Seek, SeekFrom};

const SECTOR_ISO: u64 = 2048;

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BootInfo {
    /// Système de fichiers ISO 9660 présent (c'est bien une ISO).
    pub iso9660: bool,
    /// Code d'amorçage MBR + signature 55AA : démarre en BIOS depuis une clé.
    pub usb_bios: bool,
    /// Table GPT ou partition EFI (type 0xEF) : démarre en UEFI depuis une clé.
    pub usb_uefi: bool,
    /// Amorçage El Torito BIOS (CD/DVD uniquement).
    pub cd_bios: bool,
    /// Amorçage El Torito UEFI (CD/DVD, ou clé en mode fichiers).
    pub cd_uefi: bool,
}

impl BootInfo {
    /// La copie brute (mode DD) donnera-t-elle une clé démarrable ?
    pub fn dd_bootable(&self) -> bool {
        self.usb_bios || self.usb_uefi
    }

    /// Phrase à afficher à l'utilisateur.
    pub fn verdict(&self) -> String {
        match (self.usb_bios, self.usb_uefi) {
            (true, true) => "Image hybride : la clé démarrera en BIOS (Legacy) et en UEFI.".into(),
            (true, false) => "Image hybride BIOS : la clé démarrera en Legacy, pas en UEFI.".into(),
            (false, true) => "Image hybride UEFI : la clé démarrera en UEFI, pas en Legacy.".into(),
            (false, false) if self.iso9660 => {
                "Image NON hybride : copiée telle quelle, la clé ne sera pas vue au démarrage. \
                 Il faut le mode « fichiers » (prochain jalon) ou rendre l'ISO hybride."
                    .into()
            }
            (false, false) => "Aucun secteur de démarrage trouvé : la clé ne démarrera pas.".into(),
        }
    }
}

/// Analyse les premiers secteurs d'une image.
pub fn analyze<R: Read + Seek>(r: &mut R) -> std::io::Result<BootInfo> {
    let mut info = BootInfo::default();

    // --- Zone système : MBR (secteur 0) et GPT (secteur 1) ---
    let mut head = vec![0u8; 1024];
    r.seek(SeekFrom::Start(0))?;
    let n = read_up_to(r, &mut head)?;
    if n >= 512 {
        let sig = head[510] == 0x55 && head[511] == 0xAA;
        let boot_code = head[..440].iter().any(|&b| b != 0);
        info.usb_bios = sig && boot_code;
        if sig {
            // 4 entrées de partition de 16 octets à partir de 446 ; type à +4
            let types = (0..4).map(|i| head[446 + i * 16 + 4]);
            let efi = types.clone().any(|t| t == 0xEF);
            let protective = types.clone().any(|t| t == 0xEE);
            info.usb_uefi = efi || (protective && n >= 520 && &head[512..520] == b"EFI PART");
        }
    }
    if n >= 520 && &head[512..520] == b"EFI PART" {
        info.usb_uefi = true;
    }

    // --- ISO 9660 : descripteurs de volume à partir du secteur 16 ---
    for i in 16..32u64 {
        let mut d = [0u8; 2048];
        r.seek(SeekFrom::Start(i * SECTOR_ISO))?;
        if read_up_to(r, &mut d)? < 2048 || &d[1..6] != b"CD001" {
            break;
        }
        info.iso9660 = true;
        match d[0] {
            0 if d[7..30].starts_with(b"EL TORITO SPECIFICATION") => {
                let lba = u32::from_le_bytes(d[0x47..0x4B].try_into().unwrap()) as u64;
                read_boot_catalog(r, lba, &mut info)?;
            }
            255 => break, // terminateur
            _ => {}
        }
    }
    Ok(info)
}

fn read_boot_catalog<R: Read + Seek>(r: &mut R, lba: u64, info: &mut BootInfo) -> std::io::Result<()> {
    let mut c = [0u8; 2048];
    r.seek(SeekFrom::Start(lba * SECTOR_ISO))?;
    if read_up_to(r, &mut c)? < 64 || c[0] != 0x01 {
        return Ok(()); // entrée de validation absente
    }
    let mut mark = |platform: u8| match platform {
        0x00 => info.cd_bios = true,
        0xEF => info.cd_uefi = true,
        _ => {}
    };
    // Entrée par défaut (32..64), plateforme donnée par l'entrée de validation
    if c[32] == 0x88 {
        mark(c[1]);
    }
    // Sections suivantes : en-têtes 0x90 (suite) / 0x91 (dernière)
    let mut off = 64;
    while off + 32 <= c.len() && (c[off] == 0x90 || c[off] == 0x91) {
        let platform = c[off + 1];
        let count = u16::from_le_bytes([c[off + 2], c[off + 3]]) as usize;
        let last = c[off] == 0x91;
        off += 32;
        for _ in 0..count {
            if off + 32 > c.len() {
                break;
            }
            if c[off] == 0x88 {
                mark(platform);
            }
            off += 32;
        }
        if last {
            break;
        }
    }
    Ok(())
}

fn read_up_to<R: Read>(r: &mut R, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match r.read(&mut buf[filled..])? {
            0 => break,
            n => filled += n,
        }
    }
    Ok(filled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// Fabrique une ISO minimale : PVD, enregistrement El Torito, catalogue.
    fn fake_iso(hybrid_mbr: bool, efi_part: bool, bios: bool, efi: bool) -> Vec<u8> {
        let mut img = vec![0u8; 40 * 2048];
        if hybrid_mbr {
            img[0] = 0xEB; // un peu de code d'amorçage
            img[510] = 0x55;
            img[511] = 0xAA;
            if efi_part {
                img[446 + 16 + 4] = 0xEF; // partition 2 de type EFI
            }
        }
        // Secteur 16 : descripteur primaire
        img[16 * 2048] = 1;
        img[16 * 2048 + 1..16 * 2048 + 6].copy_from_slice(b"CD001");
        // Secteur 17 : enregistrement de démarrage El Torito, catalogue en 20
        let b = 17 * 2048;
        img[b] = 0;
        img[b + 1..b + 6].copy_from_slice(b"CD001");
        img[b + 7..b + 30].copy_from_slice(b"EL TORITO SPECIFICATION");
        img[b + 0x47..b + 0x4B].copy_from_slice(&20u32.to_le_bytes());
        // Secteur 18 : terminateur
        img[18 * 2048] = 255;
        img[18 * 2048 + 1..18 * 2048 + 6].copy_from_slice(b"CD001");
        // Secteur 20 : catalogue
        let c = 20 * 2048;
        img[c] = 0x01;
        img[c + 1] = 0x00; // plateforme x86
        if bios {
            img[c + 32] = 0x88;
        }
        if efi {
            img[c + 64] = 0x91;
            img[c + 65] = 0xEF;
            img[c + 66] = 1;
            img[c + 96] = 0x88;
        }
        img
    }

    #[test]
    fn debian_like_hybrid_iso() {
        let i = analyze(&mut Cursor::new(fake_iso(true, true, true, true))).unwrap();
        assert!(i.iso9660 && i.usb_bios && i.usb_uefi && i.cd_bios && i.cd_uefi);
        assert!(i.dd_bootable());
    }

    #[test]
    fn cd_only_iso_is_not_dd_bootable() {
        let i = analyze(&mut Cursor::new(fake_iso(false, false, true, true))).unwrap();
        assert!(i.iso9660 && i.cd_bios && i.cd_uefi);
        assert!(!i.usb_bios && !i.usb_uefi);
        assert!(!i.dd_bootable());
        assert!(i.verdict().contains("NON hybride"));
    }

    #[test]
    fn bios_only_hybrid() {
        let i = analyze(&mut Cursor::new(fake_iso(true, false, true, false))).unwrap();
        assert!(i.usb_bios && !i.usb_uefi);
    }

    #[test]
    fn gpt_disk_image() {
        let mut img = vec![0u8; 4096];
        img[0] = 0xFA;
        img[510] = 0x55;
        img[511] = 0xAA;
        img[446 + 4] = 0xEE;
        img[512..520].copy_from_slice(b"EFI PART");
        let i = analyze(&mut Cursor::new(img)).unwrap();
        assert!(!i.iso9660 && i.usb_bios && i.usb_uefi);
    }
}
