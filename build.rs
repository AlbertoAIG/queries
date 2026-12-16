//! Incrusta el icono en el .exe de Windows.
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/queries.manifest");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let rc = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("assets/app.rc");
    let env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if env == "gnu" {
        let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
        let prefix = if arch == "x86" { "i686-w64-mingw32" } else { "x86_64-w64-mingw32" };
        let obj = out.join("app_icon.o");
        let windres = [format!("{prefix}-windres"), "windres".to_string()];
        for w in windres {
            let ok = Command::new(&w)
                .arg(&rc)
                .arg("-O").arg("coff")
                .arg("-o").arg(&obj)
                .current_dir(rc.parent().unwrap())
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if ok {
                println!("cargo:rustc-link-arg-bins={}", obj.display());
                return;
            }
        }
        println!("cargo:warning=windres no encontrado: el .exe no llevará icono");
    } else {
        let res = out.join("app_icon.res");
        let ok = Command::new("rc.exe")
            .arg("/nologo").arg("/fo").arg(&res).arg(&rc)
            .current_dir(rc.parent().unwrap())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok {
            println!("cargo:rustc-link-arg-bins={}", res.display());
        } else {
            println!("cargo:warning=rc.exe no encontrado (ejecuta desde «x86 Native Tools Command Prompt»): el .exe no llevará icono");
        }
    }
}
