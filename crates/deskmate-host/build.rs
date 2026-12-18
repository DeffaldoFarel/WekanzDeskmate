//! Embeds the Wekanz Deskmate icon (`assets/icon.ico`, the "DM" logo) as the
//! Windows executable's resource icon (Explorer, taskbar, installer) — no
//! extra build dependency: the Windows SDK's `rc.exe` compiles the `.rc` and
//! the resulting `.res` is handed to the linker.
//!
//! On non-Windows targets this is a no-op.

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=assets/deskmate.rc");

    #[cfg(windows)]
    embed_icon();
}

#[cfg(windows)]
fn embed_icon() {
    use std::path::PathBuf;

    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR set by cargo"));
    let assets =
        PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("manifest dir")).join("assets");
    let res = out_dir.join("deskmate.res");

    let Some(rc) = find_rc() else {
        println!("cargo:warning=rc.exe (Windows SDK) not found — the exe icon is not embedded");
        return;
    };

    match std::process::Command::new(&rc)
        .current_dir(&assets)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res)
        .arg("deskmate.rc")
        .status()
    {
        Ok(s) if s.success() => {
            println!("cargo:rustc-link-arg={}", res.display());
        }
        Ok(s) => println!("cargo:warning=rc.exe exited with {s} — the exe icon is not embedded"),
        Err(e) => {
            println!("cargo:warning=rc.exe failed to start ({e}) — the exe icon is not embedded")
        }
    }
}

/// Locate `rc.exe`: `RC_EXE` env → PATH → newest Windows Kits 10 install.
#[cfg(windows)]
fn find_rc() -> Option<std::path::PathBuf> {
    use std::path::PathBuf;

    if let Ok(explicit) = std::env::var("RC_EXE") {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(paths) = std::env::var("PATH") {
        for dir in std::env::split_paths(&paths) {
            let cand = dir.join("rc.exe");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    let kits = std::env::var("ProgramFiles(x86)")
        .or_else(|_| std::env::var("ProgramFiles"))
        .ok()?;
    let bin = PathBuf::from(kits)
        .join("Windows Kits")
        .join("10")
        .join("bin");
    let mut versions: Vec<PathBuf> = std::fs::read_dir(bin)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect();
    versions.sort();
    for v in versions.into_iter().rev() {
        for arch in ["x64", "x86"] {
            let cand = v.join(arch).join("rc.exe");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}
