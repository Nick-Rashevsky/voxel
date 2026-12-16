use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=assets/voxel.rc");
    println!("cargo:rerun-if-changed=assets/voxel.ico");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    let mut compiler;
    let resource;
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rerun-if-env-changed=RC");
        resource = out.join("voxel.res");
        compiler = Command::new(env::var_os("RC").unwrap_or_else(|| "rc.exe".into()));
        compiler
            .args(["/nologo", "/fo"])
            .arg(&resource)
            .arg("voxel.rc");
    } else {
        println!("cargo:rerun-if-env-changed=WINDRES");
        let arch = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
            Ok("x86_64") => "x86_64",
            Ok("x86") => "i686",
            Ok("aarch64") => "aarch64",
            _ => panic!("Unsupported Windows resource architecture"),
        };
        let default = if env::var("HOST").is_ok_and(|host| host == env::var("TARGET").unwrap()) {
            "windres".into()
        } else {
            format!("{arch}-w64-mingw32-windres").into()
        };
        resource = out.join("voxel-icon.o");
        compiler = Command::new(env::var_os("WINDRES").unwrap_or(default));
        compiler
            .args(["-i", "voxel.rc", "-O", "coff", "-o"])
            .arg(&resource);
    }

    let status = compiler
        .current_dir("assets")
        .status()
        .expect("Run the Windows resource compiler");
    assert!(
        status.success(),
        "The Windows icon resource failed to compile"
    );
    println!(
        "cargo:rustc-link-arg-bin=voxel-dicom={}",
        resource.display()
    );
}
