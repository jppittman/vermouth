//! Generates Rust bindings for the bcrypt unix-call interface (bcrypt_internal.h)
//! and the BCrypt/CAPI key blob layouts.
//!
//! WINE_SRCDIR points at the Wine source tree and WINE_BUILDDIR at the
//! configured build tree (for include/config.h). The Wine makefile sets both.
//! Without WINE_BUILDDIR (plain `cargo test`), a stub config.h is used.

use std::env;
use std::path::PathBuf;

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let default_src = manifest.join("../..");
    let srcdir = env::var("WINE_SRCDIR")
        .map(PathBuf::from)
        .unwrap_or(default_src);
    let builddir = env::var("WINE_BUILDDIR").map(PathBuf::from).ok();
    let target = env::var("TARGET").unwrap();
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());

    println!("cargo:rerun-if-env-changed=WINE_SRCDIR");
    println!("cargo:rerun-if-env-changed=WINE_BUILDDIR");
    println!("cargo:rerun-if-changed=src/wine.h");
    for h in [
        "dlls/bcrypt/bcrypt_internal.h",
        "include/bcrypt.h",
        "include/wincrypt.h",
    ] {
        println!("cargo:rerun-if-changed={}", srcdir.join(h).display());
    }

    // config.h only matters for a few platform macros; an empty one is enough
    // for the types we use when building outside a configured Wine tree.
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
        .clang_arg(format!("-I{}", srcdir.join("dlls/bcrypt").display()))
        .clang_args(["-D__WINESRC__", "-DWINE_UNIX_LIB"])
        .allowlist_type("key")
        .allowlist_type("key_(symmetric|asymmetric)_.*_params")
        .allowlist_type("(alg_id|chain_mode|ecc_curve_id)")
        .allowlist_type(
            "_?BCRYPT_(RSAKEY_BLOB|ECCKEY_BLOB|DSA_KEY_BLOB|DH_KEY_BLOB|DH_PARAMETER_HEADER)",
        )
        .allowlist_type("_?BCRYPT_(PKCS1|PSS|OAEP)_PADDING_INFO")
        .allowlist_type("_?(BLOBHEADER|PUBLICKEYSTRUC|DSSPUBKEY|DSSSEED)")
        .allowlist_var("KEY_(FLAG|EXPORT_FLAG|IMPORT_FLAG)_.*")
        .allowlist_var("BCRYPT_.*_MAGIC")
        .allowlist_var("BCRYPT_PAD_.*")
        .allowlist_var("(PUBLICKEYBLOB|PRIVATEKEYBLOB|CALG_DSS_SIGN)")
        .rustified_enum("(alg_id|chain_mode|ecc_curve_id)")
        .derive_default(true)
        .layout_tests(false)
        .generate_comments(false)
        .generate()
        .expect("failed to generate Wine bindings");

    bindings
        .write_to_file(out.join("wine.rs"))
        .expect("failed to write Wine bindings");
}
