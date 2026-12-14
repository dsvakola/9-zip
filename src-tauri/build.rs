fn main() {
    // On Windows, put the 7-Zip engine next to the program that cargo builds
    // (target\debug or target\release), so "pnpm tauri dev" and the portable
    // 9-zip.exe find it in their own folder, as the installed program does.
    if std::env::var("CARGO_CFG_WINDOWS").is_ok()
        && let (Ok(dir), Ok(profile)) = (
            std::env::var("CARGO_MANIFEST_DIR"),
            std::env::var("PROFILE"),
        )
    {
        let manifest = std::path::PathBuf::from(dir);
        let target_dir = std::env::var("CARGO_TARGET_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|_| manifest.join("target"));
        // 7z.dll (the engine) and 7z.sfx (the self-extractor).
        for name in ["7z.dll", "7z.sfx"] {
            let source = manifest.join("vendor").join("7-zip").join(name);
            let dest = target_dir.join(&profile).join(name);
            if source.is_file() {
                let _ = std::fs::create_dir_all(target_dir.join(&profile));
                let same = std::fs::metadata(&dest)
                    .map(|m| m.len() == std::fs::metadata(&source).map(|s| s.len()).unwrap_or(0))
                    .unwrap_or(false);
                if !same {
                    let _ = std::fs::copy(&source, &dest);
                }
            }
            println!("cargo:rerun-if-changed=vendor/7-zip/{name}");
        }
    }
    tauri_build::build()
}
