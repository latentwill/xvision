use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let Ok(output) = Command::new("clang").arg("--print-resource-dir").output() else {
        return;
    };
    if !output.status.success() {
        return;
    }
    let resource_dir = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let darwin_lib_dir = PathBuf::from(&resource_dir).join("lib").join("darwin");
    if darwin_lib_dir.join("libclang_rt.osx.a").is_file() {
        println!("cargo:rustc-link-search=native={}", darwin_lib_dir.display());
        println!("cargo:rustc-link-lib=static=clang_rt.osx");
    }
}
