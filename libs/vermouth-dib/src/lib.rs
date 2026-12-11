//! vermouth-dib: the DIB engine's primitives in Rust: dibdrv's `funcs_8888`,
//! `funcs_32`, `funcs_24`, `funcs_555`, `funcs_16`, `funcs_8`, `funcs_4` and
//! `funcs_1`, which is every format.
//!
//! dlls/win32u/dibdrv/primitives.c fills those tables with the functions
//! below unless WINE_DIB_BACKEND=c. VERMOUTH_CHECK=1 runs both the C and
//! the Rust primitive on every call, keeps the Rust result, and logs an
//! `err:vermouth` "dib mismatch" line for each difference in pixels or
//! results, which compares the two beyond what the tests assert. Each `vermouth_dib_<name>` stands in for the C
//! primitive `<name>` and takes the same arguments (dibdrv.h, via bindgen). This file
//! is the FFI edge: it turns those pointers into [`prim::Dib`]s whose pixel
//! memory is reached only through the bounds-checked [`surface::Surface`].
//! A primitive that would step outside a bitmap panics, and the panic stops
//! here, leaving the drawing undone, instead of corrupting memory.
//!
//! The crate is linked into win32u.so through vermouth-font's static
//! library, so the two share one copy of the Rust runtime.

mod palette;
mod pixel;
mod prim;
mod surface;
mod sys;

use std::ffi::c_int;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::slice;

use crate::prim::{Dib, Pattern};
use crate::surface::Surface;
use crate::sys::*;

unsafe extern "C" {
    /// dlls/win32u/dib.c: the colour table a palette DIB without one uses.
    fn get_default_color_table(bpp: c_int) -> *const RGBQUAD;
}

/// The colour table primitives use for `info` (get_dib_color_table()).
///
/// # Safety
///
/// `info.color_table`, when set, must hold `color_table_size` entries.
unsafe fn color_table(info: &dib_info) -> &[RGBQUAD] {
    if !info.color_table.is_null() {
        return unsafe { slice::from_raw_parts(info.color_table, info.color_table_size as usize) };
    }
    if !(1..=8).contains(&info.bit_count) {
        return &[];
    }
    let table = unsafe { get_default_color_table(info.bit_count) };
    if table.is_null() {
        return &[];
    }
    unsafe { slice::from_raw_parts(table, 1 << info.bit_count) }
}

/// A [`Dib`] over the memory `info` describes.
///
/// # Safety
///
/// `info` must be a valid dib_info whose bits span `height` rows of
/// `stride` bytes from `bits.ptr`.
unsafe fn dib<'a>(info: *const dib_info) -> Dib<'a> {
    let info = unsafe { &*info };
    Dib {
        info,
        surf: unsafe { Surface::new(info.bits.ptr.cast(), info.stride, info.height) },
        colors: unsafe { color_table(info) },
    }
}

/// Runs a primitive, stopping a panic here rather than unwinding into C.
fn guard<T>(fallback: T, f: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(fallback)
}

unsafe fn rects<'a>(rc: *const RECT, num: c_int) -> &'a [RECT] {
    if rc.is_null() || num <= 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(rc, num as usize) }
    }
}

/// # Safety
/// `dib` must be a valid 8888 dib_info and `rc` must hold `num` rectangles.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vermouth_dib_solid_rects_32(
    dib: *const dib_info,
    num: c_int,
    rc: *const RECT,
    and: u32,
    xor: u32,
) {
    guard((), || unsafe {
        prim::solid_rects(&self::dib(dib), rects(rc, num), and, xor)
    })
}

/// # Safety
/// The pointers must be valid, as for the C primitive.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vermouth_dib_solid_line_32(
    dib: *const dib_info,
    start: *const POINT,
    params: *const line_params,
    and: u32,
    xor: u32,
) {
    guard((), || unsafe {
        prim::solid_line(&self::dib(dib), &*start, &*params, and, xor)
    })
}

/// # Safety
/// The pointers must be valid, as for the C primitive; `bits` must point to
/// the brush's AND (optional) and XOR masks, laid out like `brush`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vermouth_dib_pattern_rects_32(
    dib: *const dib_info,
    num: c_int,
    rc: *const RECT,
    origin: *const POINT,
    brush: *const dib_info,
    bits: *const rop_mask_bits,
) {
    guard((), || unsafe {
        let (brush, bits) = (&*brush, &*bits);
        let mask = |p: *mut std::ffi::c_void| Surface::new(p.cast(), brush.stride, brush.height);
        let pat = Pattern {
            width: brush.width,
            height: brush.height,
            and: (!bits.and.is_null()).then(|| mask(bits.and)),
            xor: mask(bits.xor),
            bpp: brush.bit_count,
        };
        prim::pattern_rects(&self::dib(dib), rects(rc, num), &*origin, &pat)
    })
}

/// # Safety
/// The pointers must be valid, as for the C primitive.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vermouth_dib_copy_rect_32(
    dst: *const dib_info,
    rc: *const RECT,
    src: *const dib_info,
    origin: *const POINT,
    rop2: c_int,
    overlap: c_int,
) {
    guard((), || unsafe {
        prim::copy_rect(
            &dib(dst),
            &*rc,
            &dib(src),
            &*origin,
            rop2 as u32,
            overlap as u32,
        )
    })
}

/// # Safety
/// The pointers must be valid, as for the C primitive.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vermouth_dib_blend_rects_8888(
    dst: *const dib_info,
    num: c_int,
    rc: *const RECT,
    src: *const dib_info,
    offset: *const POINT,
    blend: BLENDFUNCTION,
) {
    guard((), || unsafe {
        prim::blend_rects(&dib(dst), rects(rc, num), &dib(src), &*offset, &blend)
    })
}

/// # Safety
/// The pointers must be valid; `v` must hold 3 vertices for
/// GRADIENT_FILL_TRIANGLE and 2 otherwise.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vermouth_dib_gradient_rect_8888(
    dib: *const dib_info,
    rc: *const RECT,
    v: *const TRIVERTEX,
    mode: c_int,
) -> BOOL {
    guard(0, || unsafe {
        let n = if mode as u32 == GRADIENT_FILL_TRIANGLE {
            3
        } else {
            2
        };
        prim::gradient_rect(
            &self::dib(dib),
            &*rc,
            slice::from_raw_parts(v, n),
            mode as u32,
        ) as BOOL
    })
}

/// # Safety
/// The pointers must be valid, as for the C primitive; `src` is 1 bpp.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vermouth_dib_mask_rect_32(
    dst: *const dib_info,
    rc: *const RECT,
    src: *const dib_info,
    origin: *const POINT,
    rop2: c_int,
) {
    guard((), || unsafe {
        prim::mask_rect(&dib(dst), &*rc, &dib(src), &*origin, rop2 as u32)
    })
}

/// # Safety
/// The pointers must be valid; `ranges` must hold 17 entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vermouth_dib_draw_glyph_8888(
    dst: *const dib_info,
    rc: *const RECT,
    glyph: *const dib_info,
    origin: *const POINT,
    text_pixel: u32,
    ranges: *const intensity_range,
) {
    guard((), || unsafe {
        let ranges = &*ranges.cast::<[intensity_range; 17]>();
        prim::draw_glyph(&dib(dst), &*rc, &dib(glyph), &*origin, text_pixel, ranges)
    })
}

/// # Safety
/// The pointers must be valid; `gamma_ramp` may be NULL.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vermouth_dib_draw_subpixel_glyph_8888(
    dst: *const dib_info,
    rc: *const RECT,
    glyph: *const dib_info,
    origin: *const POINT,
    text_pixel: u32,
    gamma_ramp: *const font_gamma_ramp,
) {
    guard((), || unsafe {
        let ramp = gamma_ramp.as_ref();
        prim::draw_subpixel_glyph(&dib(dst), &*rc, &dib(glyph), &*origin, text_pixel, ramp)
    })
}

/// # Safety
/// `dib` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vermouth_dib_get_pixel_32(
    dib: *const dib_info,
    x: c_int,
    y: c_int,
) -> u32 {
    guard(0, || unsafe { self::dib(dib).get(x, y) })
}

#[unsafe(no_mangle)]
pub extern "C" fn vermouth_dib_colorref_to_pixel_888(_dib: *const dib_info, color: u32) -> u32 {
    pixel::swap_rb(color)
}

#[unsafe(no_mangle)]
pub extern "C" fn vermouth_dib_pixel_to_colorref_888(_dib: *const dib_info, pixel: u32) -> u32 {
    pixel::swap_rb(pixel)
}

/// # Safety
/// The pointers must be valid, as for the C primitive.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vermouth_dib_convert_to_8888(
    dst: *mut dib_info,
    src: *const dib_info,
    src_rect: *const RECT,
    _dither: BOOL,
) {
    guard((), || unsafe {
        prim::convert_to(&dib(dst), &dib(src), &*src_rect)
    })
}

/// # Safety
/// `hatch` must hold 8 bytes and `bits` two 8x8 masks laid out like `dib`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vermouth_dib_create_rop_masks_32(
    dib: *const dib_info,
    hatch: *const u8,
    fg: *const rop_mask,
    bg: *const rop_mask,
    bits: *mut rop_mask_bits,
) {
    guard((), || unsafe {
        let (dib, bits) = (&*dib, &*bits);
        let and = Surface::new(bits.and.cast(), dib.stride, dib.height);
        let xor = Surface::new(bits.xor.cast(), dib.stride, dib.height);
        let hatch = &*hatch.cast::<[u8; 8]>();
        prim::create_rop_masks(&and, &xor, dib.bit_count, hatch, &*fg, &*bg)
    })
}

/// Direct-colour DIBs need no dithering.
#[unsafe(no_mangle)]
pub extern "C" fn vermouth_dib_create_dither_masks_null(
    _dib: *const dib_info,
    _rop2: c_int,
    _color: u32,
    _bits: *mut rop_mask_bits,
) {
}

/// # Safety
/// The pointers must be valid, as for the C primitive.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vermouth_dib_stretch_row_32(
    dst: *const dib_info,
    dst_start: *const POINT,
    src: *const dib_info,
    src_start: *const POINT,
    params: *const stretch_params,
    mode: c_int,
    keep_dst: BOOL,
) {
    guard((), || unsafe {
        prim::stretch_row(
            &dib(dst),
            &*dst_start,
            &dib(src),
            &*src_start,
            &*params,
            mode,
            keep_dst != 0,
        )
    })
}

/// # Safety
/// The pointers must be valid, as for the C primitive.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vermouth_dib_shrink_row_32(
    dst: *const dib_info,
    dst_start: *const POINT,
    src: *const dib_info,
    src_start: *const POINT,
    params: *const stretch_params,
    mode: c_int,
    keep_dst: BOOL,
) {
    guard((), || unsafe {
        prim::shrink_row(
            &dib(dst),
            &*dst_start,
            &dib(src),
            &*src_start,
            &*params,
            mode,
            keep_dst != 0,
        )
    })
}

/// # Safety
/// The pointers must be valid, as for the C primitive.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vermouth_dib_halftone_888(
    dst: *const dib_info,
    dst_coords: *const bitblt_coords,
    src: *const dib_info,
    src_coords: *const bitblt_coords,
) {
    guard((), || unsafe {
        prim::halftone(&dib(dst), &*dst_coords, &dib(src), &*src_coords)
    })
}

/// # Safety
/// The pointers must be valid, as for the C primitive.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vermouth_dib_convert_to_32(
    dst: *mut dib_info,
    src: *const dib_info,
    src_rect: *const RECT,
    dither: BOOL,
) {
    unsafe { vermouth_dib_convert_to_8888(dst, src, src_rect, dither) }
}

/// # Safety
/// The pointers must be valid, as for the C primitive.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vermouth_dib_halftone_32(
    dst: *const dib_info,
    dst_coords: *const bitblt_coords,
    src: *const dib_info,
    src_coords: *const bitblt_coords,
) {
    unsafe { vermouth_dib_halftone_888(dst, dst_coords, src, src_coords) }
}

/// # Safety
/// The pointers must be valid, as for the C primitive.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vermouth_dib_blend_rects_32(
    dst: *const dib_info,
    num: c_int,
    rc: *const RECT,
    src: *const dib_info,
    offset: *const POINT,
    blend: BLENDFUNCTION,
) {
    guard((), || unsafe {
        prim::blend_rects_masks(&dib(dst), rects(rc, num), &dib(src), &*offset, &blend)
    })
}

/// # Safety
/// As for vermouth_dib_gradient_rect_8888.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vermouth_dib_gradient_rect_32(
    dib: *const dib_info,
    rc: *const RECT,
    v: *const TRIVERTEX,
    mode: c_int,
) -> BOOL {
    guard(0, || unsafe {
        let n = if mode as u32 == GRADIENT_FILL_TRIANGLE {
            3
        } else {
            2
        };
        let v = slice::from_raw_parts(v, n);
        prim::gradient_rect_masks(&self::dib(dib), &*rc, v, mode as u32) as BOOL
    })
}

/// # Safety
/// As for vermouth_dib_draw_glyph_8888.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vermouth_dib_draw_glyph_32(
    dst: *const dib_info,
    rc: *const RECT,
    glyph: *const dib_info,
    origin: *const POINT,
    text_pixel: u32,
    ranges: *const intensity_range,
) {
    guard((), || unsafe {
        let ranges = &*ranges.cast::<[intensity_range; 17]>();
        prim::draw_glyph_masks(&dib(dst), &*rc, &dib(glyph), &*origin, text_pixel, ranges)
    })
}

/// # Safety
/// As for vermouth_dib_draw_subpixel_glyph_8888.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vermouth_dib_draw_subpixel_glyph_32(
    dst: *const dib_info,
    rc: *const RECT,
    glyph: *const dib_info,
    origin: *const POINT,
    text_pixel: u32,
    gamma_ramp: *const font_gamma_ramp,
) {
    guard((), || unsafe {
        let ramp = gamma_ramp.as_ref();
        prim::draw_subpixel_glyph_masks(&dib(dst), &*rc, &dib(glyph), &*origin, text_pixel, ramp)
    })
}

/// # Safety
/// `dib` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vermouth_dib_colorref_to_pixel_masks(
    dib: *const dib_info,
    color: u32,
) -> u32 {
    guard(0, || unsafe {
        pixel::Masks::of(&*dib).encode(color, color >> 8, color >> 16)
    })
}

/// # Safety
/// `dib` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vermouth_dib_pixel_to_colorref_masks(
    dib: *const dib_info,
    pixel: u32,
) -> u32 {
    guard(0, || unsafe {
        pixel::swap_rb(pixel::Masks::of(&*dib).decode(pixel))
    })
}

/// # Safety
/// As for vermouth_dib_gradient_rect_8888.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vermouth_dib_gradient_rect_555(
    dib: *const dib_info,
    rc: *const RECT,
    v: *const TRIVERTEX,
    mode: c_int,
) -> BOOL {
    guard(0, || unsafe {
        let n = if mode as u32 == GRADIENT_FILL_TRIANGLE {
            3
        } else {
            2
        };
        let v = slice::from_raw_parts(v, n);
        prim::gradient_rect_dither(&self::dib(dib), &*rc, v, mode as u32) as BOOL
    })
}

/// # Safety
/// As for vermouth_dib_draw_subpixel_glyph_8888. The 16-bpp formats blend
/// without gamma correction, as in C, so the ramp is ignored.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vermouth_dib_draw_subpixel_glyph_555(
    dst: *const dib_info,
    rc: *const RECT,
    glyph: *const dib_info,
    origin: *const POINT,
    text_pixel: u32,
    _gamma_ramp: *const font_gamma_ramp,
) {
    guard((), || unsafe {
        prim::draw_subpixel_glyph_masks(&dib(dst), &*rc, &dib(glyph), &*origin, text_pixel, None)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn vermouth_dib_colorref_to_pixel_555(_dib: *const dib_info, color: u32) -> u32 {
    pixel::Masks::RGB555.encode(color, color >> 8, color >> 16)
}

#[unsafe(no_mangle)]
pub extern "C" fn vermouth_dib_pixel_to_colorref_555(_dib: *const dib_info, pixel: u32) -> u32 {
    pixel::swap_rb(pixel::Masks::RGB555.decode(pixel))
}

/// # Safety
/// The pointers must be valid, as for the C primitive.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vermouth_dib_blend_rects_8(
    dst: *const dib_info,
    num: c_int,
    rc: *const RECT,
    src: *const dib_info,
    offset: *const POINT,
    blend: BLENDFUNCTION,
) {
    guard((), || unsafe {
        palette::blend_rects(&dib(dst), rects(rc, num), &dib(src), &*offset, &blend)
    })
}

/// # Safety
/// As for vermouth_dib_gradient_rect_8888.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vermouth_dib_gradient_rect_8(
    dib: *const dib_info,
    rc: *const RECT,
    v: *const TRIVERTEX,
    mode: c_int,
) -> BOOL {
    guard(0, || unsafe {
        let n = if mode as u32 == GRADIENT_FILL_TRIANGLE {
            3
        } else {
            2
        };
        let v = slice::from_raw_parts(v, n);
        palette::gradient_rect(&self::dib(dib), &*rc, v, mode as u32) as BOOL
    })
}

/// # Safety
/// As for vermouth_dib_draw_glyph_8888; palette text ignores `ranges`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vermouth_dib_draw_glyph_8(
    dst: *const dib_info,
    rc: *const RECT,
    glyph: *const dib_info,
    origin: *const POINT,
    text_pixel: u32,
    _ranges: *const intensity_range,
) {
    guard((), || unsafe {
        palette::draw_glyph(&dib(dst), &*rc, &dib(glyph), &*origin, text_pixel)
    })
}

/// Palette DIBs get no subpixel text.
#[unsafe(no_mangle)]
pub extern "C" fn vermouth_dib_draw_subpixel_glyph_null(
    _dst: *const dib_info,
    _rc: *const RECT,
    _glyph: *const dib_info,
    _origin: *const POINT,
    _text_pixel: u32,
    _gamma_ramp: *const font_gamma_ramp,
) {
}

/// # Safety
/// `dib` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vermouth_dib_colorref_to_pixel_colortable(
    dib: *const dib_info,
    color: u32,
) -> u32 {
    guard(0, || unsafe {
        palette::colorref_to_pixel(&self::dib(dib), color)
    })
}

/// # Safety
/// `dib` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vermouth_dib_pixel_to_colorref_colortable(
    dib: *const dib_info,
    pixel: u32,
) -> u32 {
    guard(0, || unsafe {
        palette::pixel_to_colorref(&self::dib(dib), pixel)
    })
}

/// # Safety
/// The pointers must be valid, as for the C primitive.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vermouth_dib_convert_to_8(
    dst: *mut dib_info,
    src: *const dib_info,
    src_rect: *const RECT,
    dither: BOOL,
) {
    guard((), || unsafe {
        palette::convert_to(&dib(dst), &dib(src), &*src_rect, dither != 0)
    })
}

/// # Safety
/// `bits` must hold two 8x8 masks laid out like `dib`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vermouth_dib_create_dither_masks_8(
    dib: *const dib_info,
    rop2: c_int,
    color: u32,
    bits: *mut rop_mask_bits,
) {
    guard((), || unsafe {
        let (dib, bits) = (&*dib, &*bits);
        let and = Surface::new(bits.and.cast(), dib.stride, dib.height);
        let xor = Surface::new(bits.xor.cast(), dib.stride, dib.height);
        palette::create_dither_masks(&and, &xor, dib.bit_count, rop2 as u32, color)
    })
}

/// # Safety
/// The pointers must be valid, as for the C primitive.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vermouth_dib_halftone_8(
    dst: *const dib_info,
    dst_coords: *const bitblt_coords,
    src: *const dib_info,
    src_coords: *const bitblt_coords,
) {
    guard((), || unsafe {
        palette::halftone(&dib(dst), &*dst_coords, &dib(src), &*src_coords)
    })
}

/// 1-bpp DIBs take no masked blits through this primitive.
#[unsafe(no_mangle)]
pub extern "C" fn vermouth_dib_mask_rect_null(
    _dst: *const dib_info,
    _rc: *const RECT,
    _src: *const dib_info,
    _origin: *const POINT,
    _rop2: c_int,
) {
}

/// Exports `$name` as another name for `$target`: the primitives above read
/// and write pixels at the DIB's own depth and decode colours through its
/// masks, so one function serves several formats.
macro_rules! aliases {
    ($($name:ident = $target:ident($($arg:ident: $ty:ty),*) $(-> $ret:ty)?;)*) => {$(
        /// # Safety
        #[doc = concat!("As for `", stringify!($target), "`.")]
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name($($arg: $ty),*) $(-> $ret)? {
            unsafe { $target($($arg),*) }
        }
    )*};
}

aliases! {
    vermouth_dib_solid_rects_24 = vermouth_dib_solid_rects_32(
        dib: *const dib_info, num: c_int, rc: *const RECT, and: u32, xor: u32);
    vermouth_dib_solid_rects_16 = vermouth_dib_solid_rects_32(
        dib: *const dib_info, num: c_int, rc: *const RECT, and: u32, xor: u32);
    vermouth_dib_solid_line_24 = vermouth_dib_solid_line_32(
        dib: *const dib_info, start: *const POINT, params: *const line_params, and: u32, xor: u32);
    vermouth_dib_solid_line_16 = vermouth_dib_solid_line_32(
        dib: *const dib_info, start: *const POINT, params: *const line_params, and: u32, xor: u32);
    vermouth_dib_pattern_rects_24 = vermouth_dib_pattern_rects_32(
        dib: *const dib_info, num: c_int, rc: *const RECT, origin: *const POINT,
        brush: *const dib_info, bits: *const rop_mask_bits);
    vermouth_dib_pattern_rects_16 = vermouth_dib_pattern_rects_32(
        dib: *const dib_info, num: c_int, rc: *const RECT, origin: *const POINT,
        brush: *const dib_info, bits: *const rop_mask_bits);
    vermouth_dib_copy_rect_24 = vermouth_dib_copy_rect_32(
        dst: *const dib_info, rc: *const RECT, src: *const dib_info, origin: *const POINT,
        rop2: c_int, overlap: c_int);
    vermouth_dib_copy_rect_16 = vermouth_dib_copy_rect_32(
        dst: *const dib_info, rc: *const RECT, src: *const dib_info, origin: *const POINT,
        rop2: c_int, overlap: c_int);
    vermouth_dib_blend_rects_24 = vermouth_dib_blend_rects_32(
        dst: *const dib_info, num: c_int, rc: *const RECT, src: *const dib_info,
        offset: *const POINT, blend: BLENDFUNCTION);
    vermouth_dib_blend_rects_555 = vermouth_dib_blend_rects_32(
        dst: *const dib_info, num: c_int, rc: *const RECT, src: *const dib_info,
        offset: *const POINT, blend: BLENDFUNCTION);
    vermouth_dib_blend_rects_16 = vermouth_dib_blend_rects_32(
        dst: *const dib_info, num: c_int, rc: *const RECT, src: *const dib_info,
        offset: *const POINT, blend: BLENDFUNCTION);
    vermouth_dib_gradient_rect_24 = vermouth_dib_gradient_rect_32(
        dib: *const dib_info, rc: *const RECT, v: *const TRIVERTEX, mode: c_int) -> BOOL;
    vermouth_dib_gradient_rect_16 = vermouth_dib_gradient_rect_555(
        dib: *const dib_info, rc: *const RECT, v: *const TRIVERTEX, mode: c_int) -> BOOL;
    vermouth_dib_mask_rect_24 = vermouth_dib_mask_rect_32(
        dst: *const dib_info, rc: *const RECT, src: *const dib_info, origin: *const POINT,
        rop2: c_int);
    vermouth_dib_mask_rect_16 = vermouth_dib_mask_rect_32(
        dst: *const dib_info, rc: *const RECT, src: *const dib_info, origin: *const POINT,
        rop2: c_int);
    vermouth_dib_draw_glyph_24 = vermouth_dib_draw_glyph_32(
        dst: *const dib_info, rc: *const RECT, glyph: *const dib_info, origin: *const POINT,
        text_pixel: u32, ranges: *const intensity_range);
    vermouth_dib_draw_glyph_555 = vermouth_dib_draw_glyph_32(
        dst: *const dib_info, rc: *const RECT, glyph: *const dib_info, origin: *const POINT,
        text_pixel: u32, ranges: *const intensity_range);
    vermouth_dib_draw_glyph_16 = vermouth_dib_draw_glyph_32(
        dst: *const dib_info, rc: *const RECT, glyph: *const dib_info, origin: *const POINT,
        text_pixel: u32, ranges: *const intensity_range);
    vermouth_dib_draw_subpixel_glyph_24 = vermouth_dib_draw_subpixel_glyph_32(
        dst: *const dib_info, rc: *const RECT, glyph: *const dib_info, origin: *const POINT,
        text_pixel: u32, gamma_ramp: *const font_gamma_ramp);
    vermouth_dib_draw_subpixel_glyph_16 = vermouth_dib_draw_subpixel_glyph_555(
        dst: *const dib_info, rc: *const RECT, glyph: *const dib_info, origin: *const POINT,
        text_pixel: u32, gamma_ramp: *const font_gamma_ramp);
    vermouth_dib_get_pixel_24 = vermouth_dib_get_pixel_32(
        dib: *const dib_info, x: c_int, y: c_int) -> u32;
    vermouth_dib_get_pixel_16 = vermouth_dib_get_pixel_32(
        dib: *const dib_info, x: c_int, y: c_int) -> u32;
    vermouth_dib_convert_to_24 = vermouth_dib_convert_to_8888(
        dst: *mut dib_info, src: *const dib_info, src_rect: *const RECT, dither: BOOL);
    vermouth_dib_convert_to_555 = vermouth_dib_convert_to_8888(
        dst: *mut dib_info, src: *const dib_info, src_rect: *const RECT, dither: BOOL);
    vermouth_dib_convert_to_16 = vermouth_dib_convert_to_8888(
        dst: *mut dib_info, src: *const dib_info, src_rect: *const RECT, dither: BOOL);
    vermouth_dib_create_rop_masks_24 = vermouth_dib_create_rop_masks_32(
        dib: *const dib_info, hatch: *const u8, fg: *const rop_mask, bg: *const rop_mask,
        bits: *mut rop_mask_bits);
    vermouth_dib_create_rop_masks_16 = vermouth_dib_create_rop_masks_32(
        dib: *const dib_info, hatch: *const u8, fg: *const rop_mask, bg: *const rop_mask,
        bits: *mut rop_mask_bits);
    vermouth_dib_stretch_row_24 = vermouth_dib_stretch_row_32(
        dst: *const dib_info, dst_start: *const POINT, src: *const dib_info,
        src_start: *const POINT, params: *const stretch_params, mode: c_int, keep_dst: BOOL);
    vermouth_dib_stretch_row_16 = vermouth_dib_stretch_row_32(
        dst: *const dib_info, dst_start: *const POINT, src: *const dib_info,
        src_start: *const POINT, params: *const stretch_params, mode: c_int, keep_dst: BOOL);
    vermouth_dib_shrink_row_24 = vermouth_dib_shrink_row_32(
        dst: *const dib_info, dst_start: *const POINT, src: *const dib_info,
        src_start: *const POINT, params: *const stretch_params, mode: c_int, keep_dst: BOOL);
    vermouth_dib_shrink_row_16 = vermouth_dib_shrink_row_32(
        dst: *const dib_info, dst_start: *const POINT, src: *const dib_info,
        src_start: *const POINT, params: *const stretch_params, mode: c_int, keep_dst: BOOL);
    vermouth_dib_halftone_24 = vermouth_dib_halftone_888(
        dst: *const dib_info, dst_coords: *const bitblt_coords, src: *const dib_info,
        src_coords: *const bitblt_coords);
    vermouth_dib_halftone_555 = vermouth_dib_halftone_888(
        dst: *const dib_info, dst_coords: *const bitblt_coords, src: *const dib_info,
        src_coords: *const bitblt_coords);
    vermouth_dib_halftone_16 = vermouth_dib_halftone_888(
        dst: *const dib_info, dst_coords: *const bitblt_coords, src: *const dib_info,
        src_coords: *const bitblt_coords);
    vermouth_dib_solid_rects_8 = vermouth_dib_solid_rects_32(
        dib: *const dib_info, num: c_int, rc: *const RECT, and: u32, xor: u32);
    vermouth_dib_solid_line_8 = vermouth_dib_solid_line_32(
        dib: *const dib_info, start: *const POINT, params: *const line_params, and: u32, xor: u32);
    vermouth_dib_pattern_rects_8 = vermouth_dib_pattern_rects_32(
        dib: *const dib_info, num: c_int, rc: *const RECT, origin: *const POINT,
        brush: *const dib_info, bits: *const rop_mask_bits);
    vermouth_dib_copy_rect_8 = vermouth_dib_copy_rect_32(
        dst: *const dib_info, rc: *const RECT, src: *const dib_info, origin: *const POINT,
        rop2: c_int, overlap: c_int);
    vermouth_dib_mask_rect_8 = vermouth_dib_mask_rect_32(
        dst: *const dib_info, rc: *const RECT, src: *const dib_info, origin: *const POINT,
        rop2: c_int);
    vermouth_dib_get_pixel_8 = vermouth_dib_get_pixel_32(
        dib: *const dib_info, x: c_int, y: c_int) -> u32;
    vermouth_dib_create_rop_masks_8 = vermouth_dib_create_rop_masks_32(
        dib: *const dib_info, hatch: *const u8, fg: *const rop_mask, bg: *const rop_mask,
        bits: *mut rop_mask_bits);
    vermouth_dib_stretch_row_8 = vermouth_dib_stretch_row_32(
        dst: *const dib_info, dst_start: *const POINT, src: *const dib_info,
        src_start: *const POINT, params: *const stretch_params, mode: c_int, keep_dst: BOOL);
    vermouth_dib_shrink_row_8 = vermouth_dib_shrink_row_32(
        dst: *const dib_info, dst_start: *const POINT, src: *const dib_info,
        src_start: *const POINT, params: *const stretch_params, mode: c_int, keep_dst: BOOL);
    vermouth_dib_solid_rects_4 = vermouth_dib_solid_rects_32(
        dib: *const dib_info, num: c_int, rc: *const RECT, and: u32, xor: u32);
    vermouth_dib_solid_line_4 = vermouth_dib_solid_line_32(
        dib: *const dib_info, start: *const POINT, params: *const line_params, and: u32, xor: u32);
    vermouth_dib_pattern_rects_4 = vermouth_dib_pattern_rects_32(
        dib: *const dib_info, num: c_int, rc: *const RECT, origin: *const POINT,
        brush: *const dib_info, bits: *const rop_mask_bits);
    vermouth_dib_copy_rect_4 = vermouth_dib_copy_rect_32(
        dst: *const dib_info, rc: *const RECT, src: *const dib_info, origin: *const POINT,
        rop2: c_int, overlap: c_int);
    vermouth_dib_blend_rects_4 = vermouth_dib_blend_rects_8(
        dst: *const dib_info, num: c_int, rc: *const RECT, src: *const dib_info,
        offset: *const POINT, blend: BLENDFUNCTION);
    vermouth_dib_gradient_rect_4 = vermouth_dib_gradient_rect_8(
        dib: *const dib_info, rc: *const RECT, v: *const TRIVERTEX, mode: c_int) -> BOOL;
    vermouth_dib_draw_glyph_4 = vermouth_dib_draw_glyph_8(
        dst: *const dib_info, rc: *const RECT, glyph: *const dib_info, origin: *const POINT,
        text_pixel: u32, ranges: *const intensity_range);
    vermouth_dib_get_pixel_4 = vermouth_dib_get_pixel_32(
        dib: *const dib_info, x: c_int, y: c_int) -> u32;
    vermouth_dib_convert_to_4 = vermouth_dib_convert_to_8(
        dst: *mut dib_info, src: *const dib_info, src_rect: *const RECT, dither: BOOL);
    vermouth_dib_create_rop_masks_4 = vermouth_dib_create_rop_masks_32(
        dib: *const dib_info, hatch: *const u8, fg: *const rop_mask, bg: *const rop_mask,
        bits: *mut rop_mask_bits);
    vermouth_dib_create_dither_masks_4 = vermouth_dib_create_dither_masks_8(
        dib: *const dib_info, rop2: c_int, color: u32, bits: *mut rop_mask_bits);
    vermouth_dib_stretch_row_4 = vermouth_dib_stretch_row_32(
        dst: *const dib_info, dst_start: *const POINT, src: *const dib_info,
        src_start: *const POINT, params: *const stretch_params, mode: c_int, keep_dst: BOOL);
    vermouth_dib_shrink_row_4 = vermouth_dib_shrink_row_32(
        dst: *const dib_info, dst_start: *const POINT, src: *const dib_info,
        src_start: *const POINT, params: *const stretch_params, mode: c_int, keep_dst: BOOL);
    vermouth_dib_halftone_4 = vermouth_dib_halftone_8(
        dst: *const dib_info, dst_coords: *const bitblt_coords, src: *const dib_info,
        src_coords: *const bitblt_coords);
    vermouth_dib_mask_rect_4 = vermouth_dib_mask_rect_32(
        dst: *const dib_info, rc: *const RECT, src: *const dib_info, origin: *const POINT,
        rop2: c_int);
    vermouth_dib_solid_rects_1 = vermouth_dib_solid_rects_32(
        dib: *const dib_info, num: c_int, rc: *const RECT, and: u32, xor: u32);
    vermouth_dib_solid_line_1 = vermouth_dib_solid_line_32(
        dib: *const dib_info, start: *const POINT, params: *const line_params, and: u32, xor: u32);
    vermouth_dib_pattern_rects_1 = vermouth_dib_pattern_rects_32(
        dib: *const dib_info, num: c_int, rc: *const RECT, origin: *const POINT,
        brush: *const dib_info, bits: *const rop_mask_bits);
    vermouth_dib_copy_rect_1 = vermouth_dib_copy_rect_32(
        dst: *const dib_info, rc: *const RECT, src: *const dib_info, origin: *const POINT,
        rop2: c_int, overlap: c_int);
    vermouth_dib_blend_rects_1 = vermouth_dib_blend_rects_8(
        dst: *const dib_info, num: c_int, rc: *const RECT, src: *const dib_info,
        offset: *const POINT, blend: BLENDFUNCTION);
    vermouth_dib_gradient_rect_1 = vermouth_dib_gradient_rect_8(
        dib: *const dib_info, rc: *const RECT, v: *const TRIVERTEX, mode: c_int) -> BOOL;
    vermouth_dib_draw_glyph_1 = vermouth_dib_draw_glyph_8(
        dst: *const dib_info, rc: *const RECT, glyph: *const dib_info, origin: *const POINT,
        text_pixel: u32, ranges: *const intensity_range);
    vermouth_dib_get_pixel_1 = vermouth_dib_get_pixel_32(
        dib: *const dib_info, x: c_int, y: c_int) -> u32;
    vermouth_dib_convert_to_1 = vermouth_dib_convert_to_8(
        dst: *mut dib_info, src: *const dib_info, src_rect: *const RECT, dither: BOOL);
    vermouth_dib_create_rop_masks_1 = vermouth_dib_create_rop_masks_32(
        dib: *const dib_info, hatch: *const u8, fg: *const rop_mask, bg: *const rop_mask,
        bits: *mut rop_mask_bits);
    vermouth_dib_create_dither_masks_1 = vermouth_dib_create_dither_masks_8(
        dib: *const dib_info, rop2: c_int, color: u32, bits: *mut rop_mask_bits);
    vermouth_dib_stretch_row_1 = vermouth_dib_stretch_row_32(
        dst: *const dib_info, dst_start: *const POINT, src: *const dib_info,
        src_start: *const POINT, params: *const stretch_params, mode: c_int, keep_dst: BOOL);
    vermouth_dib_shrink_row_1 = vermouth_dib_shrink_row_32(
        dst: *const dib_info, dst_start: *const POINT, src: *const dib_info,
        src_start: *const POINT, params: *const stretch_params, mode: c_int, keep_dst: BOOL);
    vermouth_dib_halftone_1 = vermouth_dib_halftone_8(
        dst: *const dib_info, dst_coords: *const bitblt_coords, src: *const dib_info,
        src_coords: *const bitblt_coords);
}

#[cfg(test)]
mod test_stubs {
    use super::RGBQUAD;

    /// Stands in for win32u's default palettes in unit tests: grey ramps.
    #[unsafe(no_mangle)]
    extern "C" fn get_default_color_table(bpp: i32) -> *const RGBQUAD {
        static TABLE: std::sync::OnceLock<Vec<RGBQUAD>> = std::sync::OnceLock::new();
        let t = TABLE.get_or_init(|| {
            (0..256)
                .map(|i| RGBQUAD {
                    rgbBlue: i as u8,
                    rgbGreen: i as u8,
                    rgbRed: i as u8,
                    rgbReserved: 0,
                })
                .collect()
        });
        let _ = bpp;
        t.as_ptr()
    }
}
