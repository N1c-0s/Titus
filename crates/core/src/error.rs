use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    #[error("erreur d'entrée/sortie : {0}")]
    Io(#[from] std::io::Error),

    #[error("erreur Windows : {0}")]
    Os(String),

    #[error("clé USB introuvable (disque n°{0}). A-t-elle été débranchée ?")]
    DriveNotFound(u32),

    #[error("la clé a changé depuis la sélection (taille ou modèle différent) : opération annulée par sécurité")]
    DriveChanged,

    #[error("ce disque n'est pas une clé USB amovible : écriture refusée")]
    NotUsb,

    #[error("ce disque contient Windows : écriture refusée")]
    SystemDrive,

    #[error("l'image ({image} octets) est plus grande que la clé ({drive} octets)")]
    ImageTooLarge { image: u64, drive: u64 },

    #[error("vérification échouée : le contenu relu ne correspond pas à l'image")]
    VerifyFailed,

    #[error("{0}")]
    VerifyMismatch(String),

    #[error("opération annulée")]
    Cancelled,

    #[error("fonction disponible uniquement sous Windows")]
    Unsupported,
}

pub type Result<T> = std::result::Result<T, Error>;
