//! Generates Rust bindings for the dibdrv primitive interface
//! (dlls/win32u/dibdrv/dibdrv.h): dib_info, the primitive parameter structs
//! and the GDI constants the primitives use.
//!
//! WINE_SRCDIR points at the Wine source tree and WINE_BUILDDIR at the
//! configured build tree (for include/config.h); the Wine makefile sets both
//! when it builds vermouth-font, which links this crate. Without
//! WINE_BUILDDIR (plain `cargo test`), a stub config.h is used.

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
    for h in [
        "dlls/win32u/dibdrv/dibdrv.h",
        "dlls/win32u/ntgdi_private.h",
        "include/wine/gdi_driver.h",
    ] {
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
        .clang_arg(format!("-I{}", srcdir.join("dlls/win32u").display()))
        .clang_args(["-D__WINESRC__", "-D_WIN32U_", "-DWINE_UNIX_LIB"])
        .allowlist_type("dib_info|rop_mask|rop_mask_bits|line_params|stretch_params")
        .allowlist_type("bitblt_coords|intensity_range|font_gamma_ramp|primitive_funcs")
        .allowlist_type("_?(TRIVERTEX|BLENDFUNCTION|RGBQUAD)")
        .allowlist_var("R2_.*|STRETCH_(ANDSCANS|ORSCANS|DELETESCANS)|GRADIENT_FILL_.*")
        .allowlist_var("AC_SRC_ALPHA|BI_RGB|BI_BITFIELDS|OVERLAP_.*")
        .derive_default(true)
        .layout_tests(false)
        .generate_comments(false)
        .generate()
        .expect("failed to generate Wine bindings");

    bindings
        .write_to_file(out.join("wine.rs"))
        .expect("failed to write Wine bindings");
}
