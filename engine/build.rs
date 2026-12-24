//! Builds the Blood scanner and links the engine against it.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

fn main() {
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    let core = Path::new("../core");
    // Blood has no static libraries for Windows, so only there does a library ship beside the executable.
    let is_windows = env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows");
    let (emit, file) = if is_windows { ("cdylib", "bloodtree.dll") } else { ("staticlib", "libbloodtree.a") };
    let library = out.join(file);

    for entry in fs::read_dir(core).expect("read core/").flatten() {
        if entry.path().extension().is_some_and(|e| e == "blood") {
            println!("cargo:rerun-if-changed={}", entry.path().display());
        }
    }

    let mut blood = Command::new("blood");
    blood.current_dir(core).args(["build", "bloodtree", "--emit", emit, "-o"]).arg(&library);
    let target = env::var("TARGET").expect("cargo sets TARGET");
    if env::var("HOST").is_ok_and(|host| host != target) {
        blood.args(["--target", &target]);
    }
    let status = blood.status().expect("`blood` is not on PATH; run `mise install` in the repository");
    assert!(status.success(), "blood build failed");

    println!("cargo:rustc-link-search=native={}", out.display());
    if is_windows {
        println!("cargo:rustc-link-lib=dylib=bloodtree");
        copy_beside_executable(&library, &out);
    } else {
        println!("cargo:rustc-link-lib=static=bloodtree");
    }
}

/// Windows loads DLLs from beside the exe, which is the parent of cargo's `build` directory.
fn copy_beside_executable(library: &Path, out: &Path) {
    let build_dir = out.ancestors().find(|p| p.ends_with("build")).expect("OUT_DIR sits inside `build`");
    let profile_dir = build_dir.parent().expect("`build` sits inside the profile directory");
    let name = library.file_name().expect("the library has a file name");
    fs::copy(library, profile_dir.join(name)).expect("copy the DLL beside the executable");
}
