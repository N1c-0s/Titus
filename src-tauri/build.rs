fn main() {
    // L'écriture brute sur \\.\PhysicalDriveN exige les droits administrateur :
    // le manifeste demande l'élévation au lancement, comme Rufus.
    let attrs = tauri_build::Attributes::new().windows_attributes(
        tauri_build::WindowsAttributes::new().app_manifest(include_str!("app.manifest")),
    );
    tauri_build::try_build(attrs).expect("échec de tauri-build");
}
