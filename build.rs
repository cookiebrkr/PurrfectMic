use std::path::PathBuf;
use std::process::Command;

fn main() {
    slint_build::compile("ui/openkrisp.slint").expect("compilar UI Slint");
    println!("cargo:rerun-if-changed=assets/purrfectmic.ico");
    println!("cargo:rerun-if-changed=assets/purrfectmic.rc");
    println!("cargo:rerun-if-changed=ui/openkrisp.slint");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
        let res = out_dir.join("purrfectmic-icon.res");
        if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
            // Compilacion nativa en Windows con MSVC: rc.exe del Windows SDK
            // (disponible en un entorno de desarrollo de Visual Studio).
            let rc = std::env::var("RC").unwrap_or_else(|_| "rc.exe".to_string());
            let status = Command::new(&rc)
                .args(["/nologo", "/I", "assets", "/fo"])
                .arg(&res)
                .arg("assets/purrfectmic.rc")
                .status()
                .expect("ejecutar rc.exe para incrustar el icono");
            assert!(status.success(), "rc.exe fallo al incrustar el icono");
            println!("cargo:rustc-link-arg-bins={}", res.display());
        } else {
            let windres = std::env::var("WINDRES")
                .unwrap_or_else(|_| "x86_64-w64-mingw32-windres".to_string());
            let status = Command::new(&windres)
                .args([
                    "--include-dir",
                    "assets",
                    "assets/purrfectmic.rc",
                    "-O",
                    "coff",
                    "-o",
                ])
                .arg(&res)
                .status()
                .expect("ejecutar windres para incrustar el icono");
            assert!(status.success(), "windres fallo al incrustar el icono");
            println!("cargo:rustc-link-arg-bins={}", res.display());
        }
    }
}
