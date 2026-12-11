//! Generates Rust bindings for the parts of win32u the font backend uses.
//!
//! WINE_SRCDIR points at the Wine source tree and WINE_BUILDDIR at the
//! configured build tree (for include/config.h). The Wine makefile sets both.

use std::env;
use std::path::PathBuf;

fn main() {
    let srcdir = PathBuf::from(env::var("WINE_SRCDIR").unwrap_or_else(|_| "../..".into()));
    let builddir = PathBuf::from(env::var("WINE_BUILDDIR").unwrap_or_else(|_| "../..".into()));
    let target = env::var("TARGET").unwrap();

    println!("cargo:rerun-if-env-changed=WINE_SRCDIR");
    println!("cargo:rerun-if-env-changed=WINE_BUILDDIR");
    println!("cargo:rerun-if-changed=src/wine.h");
    for h in [
        "dlls/win32u/ntgdi_private.h",
        "dlls/win32u/win32u_private.h",
        "include/wingdi.h",
    ] {
        println!("cargo:rerun-if-changed={}", srcdir.join(h).display());
    }

    let bindings = bindgen::Builder::default()
        .header("src/wine.h")
        .clang_arg(format!("--target={target}"))
        .clang_arg(format!("-I{}", builddir.join("include").display()))
        .clang_arg(format!("-I{}", srcdir.join("include").display()))
        .clang_arg(format!("-I{}", srcdir.join("dlls/win32u").display()))
        .clang_args(["-D__WINESRC__", "-D_WIN32U_", "-DWINE_UNIX_LIB"])
        .allowlist_type("gdi_font")
        .allowlist_type("font_backend_funcs")
        .allowlist_type("bitmap_font_size")
        .allowlist_type("char_width_info")
        .allowlist_type("opentype_name")
        .allowlist_type("(OUTLINETEXTMETRICW|TEXTMETRICW|GLYPHMETRICS|ABC|MAT2|POINTFX|FIXED)")
        .allowlist_type("(TTPOLYGONHEADER|TTPOLYCURVE|GLYPHSET|WCRANGE|KERNINGPAIR|FONTSIGNATURE)")
        .allowlist_function("add_gdi_face")
        .allowlist_function("opentype_.*")
        .allowlist_function("get_cptable")
        .allowlist_function("win32u_(mbtowc|wctomb)")
        .allowlist_function("ntdll_get_(dos|unix)_file_name")
        .allowlist_var("ansi_cp")
        .allowlist_var("(GGO|WINE_GGO|TT_PRIM|TT_POLYGON|NTM|FS|FW|TMPF|FF|PAN|ADDFONT|FILE_OPEN|LANG|SUBLANG|FIXED_PITCH)_.*")
        .allowlist_var("(ANSI|EASTEUROPE|RUSSIAN|GREEK|TURKISH|HEBREW|ARABIC|BALTIC|VIETNAMESE|THAI|SHIFTJIS|GB2312|HANGEUL|CHINESEBIG5|JOHAB|SYMBOL)_CHARSET")
        .allowlist_var("PANOSE_COUNT|LF_FACESIZE")
        .derive_default(true)
        .layout_tests(false)
        .generate_comments(false)
        .generate()
        .expect("failed to generate Wine bindings");

    let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join("wine.rs");
    bindings
        .write_to_file(out)
        .expect("failed to write Wine bindings");
}
