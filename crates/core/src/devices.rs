//! Détection des clés USB.
//!
//! Règle de sécurité n°1 : seuls les disques sur bus USB sont listés, et le
//! disque qui contient Windows est toujours exclu, ici, côté Rust.

use crate::Result;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsbDrive {
    /// Numéro N de \\.\PhysicalDriveN
    pub index: u32,
    pub path: String,
    pub vendor: String,
    pub model: String,
    /// Taille en octets
    pub size: u64,
    pub sector_size: u32,
    /// Lettres des volumes montés, ex. ["E:"]
    pub letters: Vec<String>,
}

impl UsbDrive {
    /// Nom lisible : « SanDisk Ultra (E:) — 29,8 Go »
    pub fn label(&self) -> String {
        let name = format!("{} {}", self.vendor, self.model).trim().to_string();
        let letters = if self.letters.is_empty() {
            String::new()
        } else {
            format!(" ({})", self.letters.join(", "))
        };
        format!("{name}{letters} — {}", human_size(self.size))
    }

    /// Même disque physique qu'au moment de la sélection ?
    pub fn same_identity(&self, other: &UsbDrive) -> bool {
        self.index == other.index
            && self.size == other.size
            && self.vendor == other.vendor
            && self.model == other.model
    }
}

/// Taille en unités binaires, avec virgule française.
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["o", "Ko", "Mo", "Go", "To"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{bytes} o")
    } else {
        format!("{v:.1} {}", UNITS[u]).replace('.', ",")
    }
}

/// Liste les clés USB branchées (hors disque système).
pub fn list_usb_drives() -> Result<Vec<UsbDrive>> {
    imp::list()
}

/// Retrouve une clé par son numéro, ou `None` si elle a disparu.
pub fn find(index: u32) -> Result<Option<UsbDrive>> {
    Ok(list_usb_drives()?.into_iter().find(|d| d.index == index))
}

#[cfg(windows)]
mod imp {
    use super::UsbDrive;
    use crate::win::*;
    use crate::Result;

    /// Nombre maximal de disques physiques sondés.
    const MAX_DRIVES: u32 = 32;

    pub fn list() -> Result<Vec<UsbDrive>> {
        let system_disk = system_disk_number();
        let mut out = Vec::new();
        for index in 0..MAX_DRIVES {
            if Some(index) == system_disk {
                continue;
            }
            if let Some(d) = probe(index) {
                out.push(d);
            }
        }
        Ok(out)
    }

    fn probe(index: u32) -> Option<UsbDrive> {
        let path = format!(r"\\.\PhysicalDrive{index}");
        let f = open_query(&path).ok()?;

        // STORAGE_PROPERTY_QUERY { StorageDeviceProperty, PropertyStandardQuery }
        let query = [0u8; 12];
        let mut desc = vec![0u8; 1024];
        let n = ioctl(&f, IOCTL_STORAGE_QUERY_PROPERTY, &query, &mut desc).ok()?;
        if n < 36 {
            return None;
        }
        let desc = &desc[..n];
        // Décalages de STORAGE_DEVICE_DESCRIPTOR
        let bus_type = u32_at(desc, 28);
        if bus_type != BUS_TYPE_USB {
            return None;
        }
        let vendor = cstr_at(desc, u32_at(desc, 12) as usize);
        let model = cstr_at(desc, u32_at(desc, 16) as usize);

        let mut len = [0u8; 8];
        ioctl(&f, IOCTL_DISK_GET_LENGTH_INFO, &[], &mut len).ok()?;
        let size = u64_at(&len, 0);
        if size == 0 {
            return None; // lecteur de cartes vide
        }

        // DISK_GEOMETRY : BytesPerSector à l'octet 20
        let mut geo = [0u8; 24];
        let sector_size = match ioctl(&f, IOCTL_DISK_GET_DRIVE_GEOMETRY, &[], &mut geo) {
            Ok(_) => u32_at(&geo, 20).max(512),
            Err(_) => 512,
        };

        Some(UsbDrive {
            index,
            path,
            vendor,
            model,
            size,
            sector_size,
            letters: letters_of(index),
        })
    }

    /// Numéro de disque physique d'un volume (« C: »).
    fn disk_number_of_volume(letter: &str) -> Option<u32> {
        let f = open_query(&format!(r"\\.\{letter}")).ok()?;
        let mut num = [0u8; 12];
        ioctl(&f, IOCTL_STORAGE_GET_DEVICE_NUMBER, &[], &mut num).ok()?;
        (u32_at(&num, 0) == FILE_DEVICE_DISK).then(|| u32_at(&num, 4))
    }

    fn letters_of(index: u32) -> Vec<String> {
        (b'A'..=b'Z')
            .map(|c| format!("{}:", c as char))
            .filter(|l| disk_number_of_volume(l) == Some(index))
            .collect()
    }

    fn system_disk_number() -> Option<u32> {
        let sys = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        disk_number_of_volume(&sys)
    }
}

#[cfg(not(windows))]
mod imp {
    use super::UsbDrive;
    use crate::Result;

    /// Hors Windows : aucune clé (permet de développer l'interface ailleurs).
    pub fn list() -> Result<Vec<UsbDrive>> {
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drive() -> UsbDrive {
        UsbDrive {
            index: 2,
            path: r"\\.\PhysicalDrive2".into(),
            vendor: "SanDisk".into(),
            model: "Ultra".into(),
            size: 32_017_047_552,
            sector_size: 512,
            letters: vec!["E:".into()],
        }
    }

    #[test]
    fn label_is_readable() {
        assert_eq!(drive().label(), "SanDisk Ultra (E:) — 29,8 Go");
    }

    #[test]
    fn identity_detects_swap() {
        let a = drive();
        let mut b = drive();
        assert!(a.same_identity(&b));
        b.size -= 512;
        assert!(!a.same_identity(&b));
        // Changer de lettre ne change pas l'identité physique
        let mut c = drive();
        c.letters = vec!["F:".into()];
        assert!(a.same_identity(&c));
    }

    #[test]
    fn human_sizes() {
        assert_eq!(human_size(500), "500 o");
        assert_eq!(human_size(1536), "1,5 Ko");
        assert_eq!(human_size(8 * 1024 * 1024 * 1024), "8,0 Go");
    }
}
