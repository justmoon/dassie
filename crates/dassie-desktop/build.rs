//! Tauri's build step: reads tauri.conf.json and the icons, which
//! `tauri::generate_context!` embeds.

use std::path::PathBuf;
use std::{env, fs, io};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // `tauri-build` writes capability JSON schemas into `./gen/schemas`. Inside
    // a read-only source checkout (such as `vbuild` CAS), stage symlinks to the
    // manifest inputs in `$OUT_DIR` so schema generation succeeds without
    // mutating the source tree.
    if let Err(err) = fs::create_dir_all("gen/schemas")
        && matches!(
            err.kind(),
            io::ErrorKind::ReadOnlyFilesystem | io::ErrorKind::PermissionDenied
        )
    {
        let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?);
        let work_dir = PathBuf::from(env::var("OUT_DIR")?).join("tauri-build-cwd");
        fs::create_dir_all(&work_dir)?;
        for name in ["Cargo.toml", "tauri.conf.json", "icons", "resources", "ui"] {
            let src = manifest_dir.join(name);
            let dst = work_dir.join(name);
            if src.exists() && !dst.exists() {
                #[cfg(unix)]
                std::os::unix::fs::symlink(&src, &dst)?;
            }
        }
        env::set_current_dir(&work_dir)?;
    }
    tauri_build::build();
    Ok(())
}
