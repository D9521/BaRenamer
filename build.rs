use std::error::Error;
use std::path::PathBuf;
use std::process::Command;

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=assets/icon_64.png");
    println!("cargo:rerun-if-changed=assets/app.rc");

    slint_build::compile("ui/app.slint")?;

    #[cfg(target_os = "windows")]
    embed_windows_icon()?;

    Ok(())
}

#[cfg(target_os = "windows")]
fn embed_windows_icon() -> Result<(), Box<dyn Error>> {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR")?);
    let rc_file = manifest_dir.join("assets").join("app.rc");
    if !rc_file.exists() {
        return Ok(());
    }

    let Some(rc_exe) = find_windows_rc_exe() else {
        println!("cargo:warning=Windows SDK rc.exe not found; skipping EXE icon embedding");
        return Ok(());
    };

    let out_dir = PathBuf::from(std::env::var("OUT_DIR")?);
    let res_file = out_dir.join("barenamer_icon.res");

    match Command::new(&rc_exe)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_file)
        .arg(&rc_file)
        .status()
    {
        Ok(s) if s.success() => {
            println!("cargo:rustc-link-arg-bins={}", res_file.display());
        }
        Ok(s) => {
            println!("cargo:warning=rc.exe exited with {s}; skipping EXE icon embedding");
        }
        Err(e) => {
            println!("cargo:warning=failed to run rc.exe ({e}); skipping EXE icon embedding");
        }
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn find_windows_rc_exe() -> Option<PathBuf> {
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let cand = dir.join("rc.exe");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    let pf_x86 = std::env::var_os("ProgramFiles(x86)")
        .map_or_else(|| PathBuf::from(r"C:\Program Files (x86)"), PathBuf::from);
    let kits_bin = pf_x86.join("Windows Kits").join("10").join("bin");
    let mut versions: Vec<PathBuf> = std::fs::read_dir(&kits_bin)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    versions.sort();
    versions
        .into_iter()
        .rev()
        .map(|ver| ver.join("x64").join("rc.exe"))
        .find(|cand| cand.is_file())
}
