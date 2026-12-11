# Titus — prototype (jalon 1)

**T**éléchargement, **I**nstallation, **T**est, **U**niversel, **S**écurisé.

Un outil Windows pour créer des clés USB démarrables, inspiré de Rufus, écrit en **Rust + Tauri**.

Ce prototype couvre le **jalon 1** de la feuille de route :

- détection à chaud des clés USB (les disques fixes et le disque Windows sont exclus côté Rust) ;
- écriture d'une image `.iso` hybride ou `.img` en mode DD (copie brute) ;
- vérification par relecture et comparaison SHA-256 ;
- interface moderne : glisser-déposer, thème clair/sombre automatique, progression avec débit et temps restant, annulation.

Les onglets Multiboot, Catalogue et Diagnostic sont en place mais vides : ce sont les jalons 3 à 5.

> ⚠️ Le mode DD convient aux ISO Linux (Ubuntu, Fedora, Debian…). Les ISO **Windows** ne démarrent pas écrites ainsi :
> elles demandent le mode « fichiers » (partition + copie), prévu au jalon 2.

## Structure

```
Cargo.toml              workspace
crates/core/            cœur Rust, sans Tauri (testable seul)
  src/devices.rs        liste des clés USB, identité, garde-fous
  src/writer.rs         écriture DD + vérification
  src/hash.rs           SHA-256 en flux
  src/win.rs            DeviceIoControl et codes IOCTL (Windows uniquement)
src-tauri/              application Tauri (commandes, manifeste admin)
ui/                     interface HTML/CSS/JS, sans étape de build
```

## Prérequis (Windows 10/11)

1. [Rust](https://rustup.rs) (toolchain MSVC) ;
2. Visual Studio Build Tools avec « Développement Desktop en C++ » ;
3. WebView2 (déjà présent sur Windows 11) ;
4. la CLI Tauri : `cargo install tauri-cli --version "^2"`.

## Lancer

L'application demande les droits administrateur (nécessaires pour écrire sur un disque physique).
Ouvre donc ton terminal **en tant qu'administrateur**, puis :

```powershell
cargo tauri dev       # version de développement
cargo tauri build     # installeur dans target\release\bundle\nsis\
```

L'exécutable seul se trouve dans `target\release\titus.exe` : il est portable, comme Rufus.

## Tests

```powershell
cargo test -p titus-core
```

Les tests couvrent le SHA-256, l'alignement des secteurs, la détection d'une clé échangée et la détection d'une corruption à la relecture. Ils tournent aussi sous Linux.

## Premier essai : utilise une clé de sacrifice

Tant que le prototype n'a pas été éprouvé, teste-le avec une clé **sans données importantes**, et débranche tes disques externes.

## Licence

GPL v3 ou ultérieure.
