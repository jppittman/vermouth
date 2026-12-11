//! Generates Rust bindings for the crypt32 unix-call interface
//! (the "Unix interface" section of dlls/crypt32/crypt32_private.h) and the
//! CAPI key blob headers.
//!
//! WINE_SRCDIR points at the Wine source tree and WINE_BUILDDIR at the
//! configured build tree (for include/config.h). The Wine makefile sets both.
//! Without WINE_BUILDDIR (plain `cargo test`), a stub config.h is used.

use std::env;
use std::path::PathBuf;

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let srcdir = env::var("WINE_SRCDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| manifest.join("../.."));
    let builddir = env::var("WINE_BUILDDIR").map(PathBuf::from).ok();
    let target = env::var("TARGET").unwrap();
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());

    println!("cargo:rerun-if-env-changed=WINE_SRCDIR");
    println!("cargo:rerun-if-env-changed=WINE_BUILDDIR");
    println!("cargo:rerun-if-changed=src/wine.h");
    for h in ["dlls/crypt32/crypt32_private.h", "include/wincrypt.h"] {
        println!("cargo:rerun-if-changed={}", srcdir.join(h).display());
    }

    let config_dir = match builddir {
        Some(b) => b.join("include"),
        None => {
            let d = out.join("stub-include");
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("config.h"), "/* stub */\n").unwrap();
            d
        }
    };

    let bindings = bindgen::Builder::default()
        .header("src/wine.h")
        .clang_arg(format!("--target={target}"))
        .clang_arg(format!("-I{}", config_dir.display()))
        .clang_arg(format!("-I{}", srcdir.join("include").display()))
        .clang_arg(format!("-I{}", srcdir.join("dlls/crypt32").display()))
        .clang_args(["-D__WINESRC__", "-DWINE_UNIX_LIB"])
        .allowlist_type("(open_cert_store|import_store_key|import_store_cert|close_cert_store|enum_root_certs)_params")
        .allowlist_type("_?(BLOBHEADER|RSAPUBKEY)")
        .allowlist_var("(PRIVATEKEYBLOB|CUR_BLOB_VERSION|CALG_RSA_KEYX)")
        .derive_default(true)
        .layout_tests(false)
        .generate_comments(false)
        .generate()
        .expect("failed to generate Wine bindings");

    bindings
        .write_to_file(out.join("wine.rs"))
        .expect("failed to write Wine bindings");
}
