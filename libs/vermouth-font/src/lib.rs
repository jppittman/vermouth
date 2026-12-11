//! vermouth-font: Wine's win32u font backend, in Rust.
//!
//! A port of dlls/win32u/freetype.c that keeps win32u's `font_backend_funcs`
//! interface and replaces FreeType with fontations (skrifa) for parsing and
//! hinting and zeno for rasterizing. `init_vermouth_font` is the entry point.
//!
//! This crate is win32u's one Rust static library, so it also carries
//! vermouth-dib (the DIB engine's 32-bpp primitives).

extern crate vermouth_dib;

pub mod consts;
pub mod sys;
#[macro_use]
pub mod debug;
pub mod backend;
pub mod enumerate;
pub mod face;
pub mod fixed;
pub mod fnt;
pub mod names;
pub mod outline;
pub mod raster;
#[cfg(test)]
mod test_stubs;
