//! vermouth-font: Wine's win32u font backend, in Rust.
//!
//! A port of dlls/win32u/freetype.c that keeps win32u's `font_backend_funcs`
//! interface and replaces FreeType with fontations (skrifa) for parsing and
//! hinting and zeno for rasterizing. `init_vermouth_font` is the entry point.

pub mod sys;
pub mod consts;
#[macro_use]
pub mod debug;
pub mod fixed;
pub mod outline;
pub mod raster;
pub mod face;
pub mod fnt;
pub mod names;
pub mod enumerate;
pub mod backend;
#[cfg(test)]
mod test_stubs;
