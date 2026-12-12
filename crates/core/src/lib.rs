//! Cœur de Titus.
//!
//! Ce crate ne dépend pas de Tauri : il peut être testé seul et réutilisé
//! plus tard par une version en ligne de commande.

pub mod catalog;
pub mod devices;
pub mod diag;
pub mod error;
pub mod hash;
pub mod iso;
pub mod multiboot;
pub mod winwrite;
pub mod writer;

#[cfg(windows)]
mod win;

pub use devices::{list_usb_drives, UsbDrive};
pub use error::{Error, Result};
pub use writer::{verify_image, write_image, Phase, Progress, WriteOptions};
