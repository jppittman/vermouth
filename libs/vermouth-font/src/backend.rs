//! The win32u font backend: a line-by-line port of dlls/win32u/freetype.c's
//! font_backend_funcs onto the Rust faces in face.rs. Function names match
//! the C ones so the two can be read side by side.

use crate::consts::*;
use crate::enumerate;
use crate::face::{
    Encoding, Face, FontData, GlyphImage, GlyphMetrics, HintTarget, LoadFlags, LoadedGlyph,
};
use crate::fixed::{
    fixed_from_float, matrix_multiply, mul_div, mul_fix, vector_length, vector_transform,
    vector_unit, Fixed, Matrix, Pos, Vector,
};
use crate::names::{face_name_w, to_malloc_w, towstr, wstrlen};
use crate::outline::{bezier_outline, native_outline, Outline};
use crate::raster;
use crate::sys::{self, gdi_font, ABC, GLYPHMETRICS, GLYPHSET, KERNINGPAIR, MAT2, UINT};
use std::ffi::{c_char, c_void, CStr};
use std::panic::{catch_unwind, AssertUnwindSafe};

const GDI_ERROR: u32 = sys::GDI_ERROR;

struct FontPrivate {
    face: Face,
    _data: FontData,
}

unsafe fn private<'a>(font: *mut gdi_font) -> &'a mut FontPrivate {
    &mut *((*font).private as *mut FontPrivate)
}

unsafe fn face<'a>(font: *mut gdi_font) -> &'a mut Face {
    &mut private(font).face
}

/// Run an entry point, turning a Rust panic into the call's failure value
/// instead of unwinding into C.
fn guard<R>(fallback: R, f: impl FnOnce() -> R) -> R {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(_) => {
            ferr!("panic in the font backend");
            fallback
        }
    }
}

/* ------------------------------------------------------------------ */
/* fonts list                                                          */

unsafe extern "C" fn vermouth_load_fonts() {
    guard((), enumerate::load_system_fonts)
}

unsafe extern "C" fn vermouth_enum_family_fallbacks(
    _pitch_and_family: UINT,
    _index: i32,
    _buffer: *mut u16,
) -> i32 {
    0
}

unsafe extern "C" fn vermouth_add_font(file: *const u16, flags: UINT) -> i32 {
    guard(0, || {
        let mut unixname: *mut c_char = std::ptr::null_mut();
        sys::ntdll_get_unix_file_name(file, &mut unixname, FILE_OPEN_IF);
        if unixname.is_null() {
            return 0;
        }
        let ret = enumerate::add_font_to_list(
            file,
            Some(CStr::from_ptr(unixname)),
            std::ptr::null_mut(),
            0,
            flags,
        );
        sys::free(unixname as *mut c_void);
        ret
    })
}

unsafe extern "C" fn vermouth_add_mem_font(
    ptr: *mut c_void,
    size: sys::SIZE_T,
    flags: UINT,
) -> i32 {
    guard(0, || {
        enumerate::add_font_to_list(std::ptr::null(), None, ptr, size as usize, flags)
    })
}

/* ------------------------------------------------------------------ */
/* loading                                                             */

/// calc_ppem_for_height
fn calc_ppem_for_height(face: &Face, height: i32) -> i32 {
    const MAX_PPEM: i32 = (1 << 16) - 1;
    let Some(sf) = face.sfnt() else {
        return height.abs().max(1);
    };
    let height = if height == 0 { 16 } else { height };
    if height > 0 {
        let (win_ascent, win_descent) = sf
            .os2
            .as_ref()
            .map(|o| (o.us_win_ascent as i32, o.us_win_descent as i16 as i32))
            .unwrap_or((0, 0));
        let windescent = win_descent.abs();
        let units = if win_ascent + windescent == 0 {
            sf.hhea
                .as_ref()
                .map(|h| h.ascender as i32 - h.descender as i32)
                .unwrap_or(0)
        } else {
            win_ascent + windescent
        };
        let upem = sf.head.units_per_em as i64;
        if units == 0 {
            return 1;
        }
        let mut ppem = mul_div(upem, height as i64, units as i64) as i32;
        if ppem > 1 && mul_div(units as i64, ppem as i64, upem) > height as i64 {
            ppem -= 1;
        }
        if ppem > MAX_PPEM {
            fwarn!("Ignoring too large height {}, ppem {}", height, ppem);
            ppem = 1;
        }
        ppem
    } else if height >= -MAX_PPEM {
        -height
    } else {
        fwarn!("Ignoring too large height {}", height);
        1
    }
}

/// freetype_get_font_data, with FT_Load_Sfnt_Table's rules: a length query
/// gives the whole table size, and reads are bounded by the file, not the table.
unsafe fn get_font_data(
    font: *mut gdi_font,
    table: u32,
    offset: u32,
    buf: *mut c_void,
    cb: u32,
) -> u32 {
    let Some(sf) = face(font).sfnt() else {
        return GDI_ERROR;
    };
    let mut table = table;
    let mut offset = offset as usize;
    if (*font).ttc_item_offset != 0 {
        if table == MS_TTCF_TAG {
            table = 0;
        } else if table == 0 {
            offset += (*font).ttc_item_offset as usize;
        }
    }
    let Some((start, size)) = sf.table_range(table.swap_bytes()) else {
        ftrace!("Can't find table {:08x}", table);
        return GDI_ERROR;
    };
    let mut len = if buf.is_null() { 0 } else { cb as usize };
    if len == 0 {
        return size as u32;
    }
    if size < len {
        len = size;
    }
    let data = sf.data();
    let pos = start + offset;
    if pos >= data.len() || pos + len > data.len() {
        ftrace!("Can't read table {:08x}", table);
        return GDI_ERROR;
    }
    std::ptr::copy_nonoverlapping(data[pos..].as_ptr(), buf as *mut u8, len);
    len as u32
}

unsafe extern "C" fn vermouth_get_font_data(
    font: *mut gdi_font,
    table: UINT,
    offset: UINT,
    buf: *mut c_void,
    cb: UINT,
) -> UINT {
    guard(GDI_ERROR, || get_font_data(font, table, offset, buf, cb))
}

fn read_font_data(font: *mut gdi_font, table: u32, offset: u32, len: usize) -> Option<Vec<u8>> {
    let mut v = vec![0u8; len];
    let r = unsafe {
        get_font_data(
            font,
            table,
            offset,
            v.as_mut_ptr() as *mut c_void,
            len as u32,
        )
    };
    if r == GDI_ERROR {
        return None;
    }
    v.truncate(r as usize);
    Some(v)
}

fn be16(d: &[u8], o: usize) -> u16 {
    d.get(o..o + 2)
        .map(|b| u16::from_be_bytes([b[0], b[1]]))
        .unwrap_or(0)
}

/// load_VDMX
unsafe fn load_vdmx(font: *mut gdi_font, height: i32) -> i32 {
    let Some(hdr) = read_font_data(font, MS_VDMX_TAG, 0, 6) else {
        return 0;
    };
    let (dev_x_ratio, dev_y_ratio) = (1u8, 1u8); /* FIXME: need the real device aspect ratio */
    let num_ratios = be16(&hdr, 4) as u32;
    let mut offset: Option<u32> = None;
    for i in 0..num_ratios {
        let ratio = read_font_data(font, MS_VDMX_TAG, 6 + i * 4, 4).unwrap_or_default();
        let r = |k: usize| ratio.get(k).copied().unwrap_or(0);
        let (charset, x, ys, ye) = (r(0), r(1), r(2), r(3));
        if charset == 0 {
            continue;
        }
        if (x == 0 && ys == 0 && ye == 0)
            || (dev_x_ratio == x && dev_y_ratio >= ys && dev_y_ratio <= ye)
        {
            let g = read_font_data(font, MS_VDMX_TAG, 6 + num_ratios * 4 + i * 2, 2)
                .unwrap_or_default();
            offset = Some(be16(&g, 0) as u32);
            break;
        }
    }
    let Some(offset) = offset else { return 0 };
    let Some(group) = read_font_data(font, MS_VDMX_TAG, offset, 4) else {
        return 0;
    };
    let recs = be16(&group, 0) as usize;
    let (startsz, endsz) = (
        group.get(2).copied().unwrap_or(0) as i32,
        group.get(3).copied().unwrap_or(0) as i32,
    );
    let Some(vtable) = read_font_data(font, MS_VDMX_TAG, offset + 4, recs * 6) else {
        ffixme!("Failed to retrieve vTable");
        return 0;
    };
    let rec = |i: usize| {
        (
            be16(&vtable, i * 6),
            be16(&vtable, i * 6 + 2) as i16,
            be16(&vtable, i * 6 + 4) as i16,
        )
    };
    let f = &mut *font;
    let mut ppem = 0i32;
    if height > 0 {
        for i in 0..recs {
            let (pel, y_max, y_min) = rec(i);
            ppem = pel as i32;
            if y_max as i32 - y_min as i32 == height {
                f.yMax = y_max;
                f.yMin = y_min;
                break;
            }
            if y_max as i32 - y_min as i32 > height {
                if i == 0 {
                    return 0;
                }
                let (pel, y_max, y_min) = rec(i - 1);
                f.yMax = y_max;
                f.yMin = y_min;
                ppem = pel as i32;
                break;
            }
        }
        if f.yMax == 0 {
            ppem = 0;
            ftrace!("ppem not found for height {}", height);
        }
    } else {
        ppem = -height;
        if ppem < startsz || ppem > endsz {
            return 0;
        }
        for i in 0..recs {
            let (pel, y_max, y_min) = rec(i);
            if pel as i32 > ppem {
                ppem = 0;
                break;
            }
            if pel as i32 == ppem {
                f.yMax = y_max;
                f.yMin = y_min;
                break;
            }
        }
    }
    ftrace!(
        "VDMX height {} => ppem {} yMax {} yMin {}",
        height,
        ppem,
        f.yMax,
        f.yMin
    );
    ppem
}

/// get_gasp_flags
unsafe fn get_gasp_flags(font: *mut gdi_font) -> Option<u16> {
    let size = get_font_data(font, MS_GASP_TAG, 0, std::ptr::null_mut(), 0);
    if size == GDI_ERROR || size < 8 {
        return None;
    }
    let d = read_font_data(font, MS_GASP_TAG, 0, size as usize)?;
    let version = be16(&d, 0);
    let num_recs = be16(&d, 2) as usize;
    if version > 1 || (size as usize) < (num_recs * 2 + 2) * 2 {
        ffixme!(
            "Unsupported gasp table: ver {} size {} recs {}",
            version,
            size,
            num_recs
        );
        return None;
    }
    let y_ppem = face(font).sfnt().map(|f| f.ppem).unwrap_or(0) as u16;
    let mut flags = 0;
    for i in 0..num_recs {
        flags = be16(&d, 4 + i * 4 + 2);
        if y_ppem <= be16(&d, 4 + i * 4) {
            break;
        }
    }
    ftrace!("got flags {:04x} for ppem {}", flags, y_ppem);
    Some(flags)
}

/// get_ttc_offset
fn get_ttc_offset(data: &[u8], face_index: u32) -> u32 {
    let be32 = |o: usize| {
        data.get(o..o + 4)
            .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    };
    if be32(0) != Some(u32::from_be_bytes(*b"ttcf")) {
        return 0;
    }
    be32((3 + face_index as usize) * 4).unwrap_or(0)
}

unsafe fn load_font(font: *mut gdi_font) -> bool {
    let f = &mut *font;
    let data = if f.file[0] != 0 {
        let mut filename: *mut c_char = std::ptr::null_mut();
        let mut mapping = None;
        if sys::ntdll_get_unix_file_name(f.file.as_ptr(), &mut filename, FILE_OPEN) == 0
            && !filename.is_null()
        {
            let path = std::path::Path::new(std::ffi::OsStr::from_encoded_bytes_unchecked(
                CStr::from_ptr(filename).to_bytes(),
            ));
            mapping = crate::face::map_font_file(path);
            sys::free(filename as *mut c_void);
        }
        match mapping {
            Some(m) => FontData::shared(m),
            None => {
                fwarn!(
                    "failed to map {}",
                    String::from_utf16_lossy(std::slice::from_raw_parts(
                        f.file.as_ptr(),
                        wstrlen(f.file.as_ptr())
                    ))
                );
                return false;
            }
        }
    } else {
        FontData::borrowed(f.data_ptr as *const u8, f.data_size as usize)
    };
    let Some(face) = Face::open(data.bytes(), f.face_index) else {
        return false;
    };

    f.set_scalable(face.scalable() as u32);
    if f.fs.fsCsb[0] == 0 {
        f.fs = match &face {
            Face::Sfnt(s) => enumerate::sfnt_fontsig(s),
            Face::Fnt(n) => enumerate::fnt_fontsig(n),
        };
    }
    if f.ntmFlags == 0 {
        f.ntmFlags = match &face {
            Face::Sfnt(s) => enumerate::sfnt_ntm_flags(s),
            Face::Fnt(n) => enumerate::fnt_ntm_flags(n),
        };
    }
    /* default_aa_flags is 0 without fontconfig */
    if f.otm.otmpFamilyName.is_null() {
        let lang = enumerate::system_langid();
        let (family, style, full) = face_names(&face, lang);
        f.otm.otmpFamilyName = to_malloc_w(&family) as *mut c_char;
        f.otm.otmpStyleName = to_malloc_w(&style) as *mut c_char;
        f.otm.otmpFaceName = to_malloc_w(&full) as *mut c_char;
    }

    let scalable = face.scalable();
    let charset = f.charset;
    /* load_VDMX reads through the backend, so attach the face first */
    f.private = Box::into_raw(Box::new(FontPrivate { face, _data: data })) as *mut c_void;
    if scalable {
        let mut ppem = load_vdmx(font, (*font).lf.lfHeight);
        if ppem == 0 {
            ppem = calc_ppem_for_height(&private(font).face, (*font).lf.lfHeight);
        }
        ftrace!("height {} => ppem {}", (*font).lf.lfHeight, ppem);
        let f = &mut *font;
        f.ppem = ppem;
        let sf = private(font).face.sfnt_mut().unwrap();
        f.ttc_item_offset = get_ttc_offset(sf.data(), f.face_index);
        f.otm.otmEMSquare = sf.head.units_per_em as u32;
        sf.set_pixel_sizes(ppem.max(0) as u32);
    } else if let Some(n) = private(font).face.fnt() {
        /* FT_Set_Pixel_Sizes on a bitmap face only selects its one strike */
        (*font).ppem = enumerate::fnt_bitmap_size(n).y_ppem >> 6;
    }
    private(font).face.pick_charmap(charset);
    true
}

/// ft_face_get_family_name / style_name / full_name
fn face_names(face: &Face, lang: u16) -> (Vec<u16>, Vec<u16>, Vec<u16>) {
    match face {
        Face::Sfnt(sf) => {
            let family =
                face_name_w(sf, 1, lang).unwrap_or_else(|| towstr(sf.family_name().unwrap_or("")));
            let style = face_name_w(sf, 2, lang).unwrap_or_else(|| {
                towstr(
                    &crate::names::face_name(sf, 2, crate::names::ENGLISH)
                        .unwrap_or_else(|| "Regular".into()),
                )
            });
            let full = face_name_w(sf, 4, lang).unwrap_or_else(|| {
                let mut n = family.clone();
                n.push(b' ' as u16);
                n.extend_from_slice(&style);
                fwarn!(
                    "full name not found, using {} instead",
                    String::from_utf16_lossy(&n)
                );
                n
            });
            (family, style, full)
        }
        Face::Fnt(n) => {
            let family = towstr(&n.family_name);
            let style = towstr(&n.style_name);
            let mut full = family.clone();
            full.push(b' ' as u16);
            full.extend_from_slice(&style);
            (family, style, full)
        }
    }
}

unsafe extern "C" fn vermouth_load_font(font: *mut gdi_font) -> i32 {
    guard(0, || load_font(font) as i32)
}

unsafe extern "C" fn vermouth_destroy_font(font: *mut gdi_font) {
    guard((), || {
        let p = (*font).private as *mut FontPrivate;
        if !p.is_null() {
            drop(Box::from_raw(p));
            (*font).private = std::ptr::null_mut();
        }
    })
}

/* ------------------------------------------------------------------ */
/* glyph lookup                                                        */

unsafe extern "C" fn vermouth_get_aa_flags(
    font: *mut gdi_font,
    aa_flags: UINT,
    antialias_fakes: i32,
) -> UINT {
    guard(aa_flags, || {
        let mut aa = aa_flags;
        match aa {
            /* subpixel rendering is always available */
            WINE_GGO_HRGB_BITMAP | WINE_GGO_HBGR_BITMAP | WINE_GGO_VRGB_BITMAP
            | WINE_GGO_VBGR_BITMAP => {}
            GGO_GRAY2_BITMAP | GGO_GRAY4_BITMAP | GGO_GRAY8_BITMAP | WINE_GGO_GRAY16_BITMAP => {
                let f = &*font;
                /* the TrueType interpreter is always available, so hinting is enabled */
                if antialias_fakes == 0 || (f.fake_bold() == 0 && f.fake_italic() == 0) {
                    if let Some(gasp) = get_gasp_flags(font) {
                        if gasp & GASP_DOGRAY == 0 {
                            ftrace!("font {} aa disabled by GASP", f.lf.lfHeight);
                            aa = GGO_BITMAP;
                        }
                    }
                }
            }
            _ => {}
        }
        aa
    })
}

const GASP_DOGRAY: u16 = 2;

fn get_glyph_index_symbol(face: &Face, glyph: u32) -> u32 {
    let glyph = if glyph < 0x100 { glyph + 0xf000 } else { glyph };
    /* there are a number of old pre-Unicode "broken" TTFs, which
    do have symbols at U+00XX instead of U+f0XX */
    let ret = face.char_index(glyph);
    if ret != 0 {
        ret
    } else {
        face.char_index(glyph.wrapping_sub(0xf000))
    }
}

unsafe fn get_glyph_index(font: *mut gdi_font, glyph: &mut u32, use_encoding: bool) -> bool {
    let face = face(font);
    let enc = face.charmap_encoding();
    if (!use_encoding) ^ (enc == Encoding::None) {
        return false;
    }
    if enc == Encoding::MsSymbol {
        *glyph = get_glyph_index_symbol(face, *glyph);
        if *glyph == 0 {
            /* like freetype.c, this converts the already-cleared index, so it looks up character 0 */
            let wc: u16 = *glyph as u16;
            let mut ch: c_char = 0;
            let len = sys::win32u_wctomb(std::ptr::addr_of_mut!(sys::ansi_cp), &mut ch, 1, &wc, 1);
            if len != 0 {
                *glyph = get_glyph_index_symbol(face, ch as u8 as u32);
            }
        }
        return true;
    }
    *glyph = face.char_index(*glyph);
    true
}

unsafe extern "C" fn vermouth_get_glyph_index(
    font: *mut gdi_font,
    glyph: *mut UINT,
    use_encoding: i32,
) -> i32 {
    guard(0, || {
        get_glyph_index(font, &mut *glyph, use_encoding != 0) as i32
    })
}

unsafe extern "C" fn vermouth_get_default_glyph(font: *mut gdi_font) -> UINT {
    guard(32, || {
        let face = face(font);
        if let Some(os2) = face.os2() {
            let mut glyph = os2.us_default_char as u32;
            if glyph != 0 {
                get_glyph_index(font, &mut glyph, true);
            }
            return glyph;
        }
        if let Some(n) = face.fnt() {
            return n.header.default_char as u32 + n.header.first_char as u32;
        }
        32
    })
}

/* ------------------------------------------------------------------ */
/* text metrics                                                        */

unsafe fn set_bitmap_text_metrics(font: *mut gdi_font) -> bool {
    let f = &mut *font;
    if f.otm.otmSize != 0 {
        return true;
    }
    f.otm.otmSize = std::mem::offset_of!(sys::OUTLINETEXTMETRICW, otmFiller) as u32;
    let face = face(font);
    let (fake_bold, charset) = (f.fake_bold() != 0, f.charset as u8);
    let (underline, strikeout) = (f.lf.lfUnderline != 0, f.lf.lfStrikeOut != 0);
    let tm = &mut f.otm.otmTextMetrics;
    match face {
        Face::Fnt(n) => {
            let h = &n.header;
            tm.tmHeight = h.pixel_height as i32;
            tm.tmAscent = h.ascent as i32;
            tm.tmDescent = tm.tmHeight - tm.tmAscent;
            tm.tmInternalLeading = h.internal_leading as i32;
            tm.tmExternalLeading = h.external_leading as i32;
            tm.tmAveCharWidth = h.avg_width as i32;
            tm.tmMaxCharWidth = h.max_width as i32;
            tm.tmWeight = h.weight as i32;
            tm.tmOverhang = 0;
            tm.tmDigitizedAspectX = h.horizontal_resolution as i32;
            tm.tmDigitizedAspectY = h.vertical_resolution as i32;
            tm.tmFirstChar = h.first_char as u16;
            tm.tmLastChar = h.last_char as u16;
            tm.tmDefaultChar = h.default_char as u16 + h.first_char as u16;
            tm.tmBreakChar = h.break_char as u16 + h.first_char as u16;
            tm.tmItalic = h.italic;
            tm.tmPitchAndFamily = h.pitch_and_family;
            tm.tmCharSet = h.charset;
        }
        Face::Sfnt(sf) => {
            /* FT_Size_Metrics of a scalable TrueType face */
            let (asc, desc, gap, max_adv) = sf
                .hhea
                .as_ref()
                .map(|h| {
                    (
                        h.ascender as i64,
                        h.descender as i64,
                        h.line_gap as i64,
                        h.advance_width_max as i64,
                    )
                })
                .unwrap_or((0, 0, 0, 0));
            let round = |v: i64| (v + 32) & !63;
            let ascender = round(mul_fix(asc, sf.y_scale));
            let descender = round(mul_fix(desc, sf.y_scale));
            let height = round(mul_fix(asc - desc + gap, sf.y_scale));
            let max_advance = round(mul_fix(max_adv, sf.x_scale));
            let (italic, bold) = sf.style_flags();
            tm.tmAscent = (ascender >> 6) as i32;
            tm.tmDescent = (-descender >> 6) as i32;
            tm.tmHeight = tm.tmAscent + tm.tmDescent;
            tm.tmInternalLeading = tm.tmHeight - sf.ppem as i32;
            tm.tmExternalLeading = (height >> 6) as i32 - tm.tmHeight;
            tm.tmMaxCharWidth = (max_advance >> 6) as i32;
            tm.tmAveCharWidth = tm.tmMaxCharWidth * 2 / 3; /* FIXME */
            tm.tmWeight = if bold {
                FW_BOLD as i32
            } else {
                FW_NORMAL as i32
            };
            tm.tmOverhang = 0;
            tm.tmDigitizedAspectX = 96; /* FIXME */
            tm.tmDigitizedAspectY = 96; /* FIXME */
            tm.tmFirstChar = 1;
            tm.tmLastChar = 255;
            tm.tmDefaultChar = 32;
            tm.tmBreakChar = 32;
            tm.tmItalic = italic as u8;
            /* NB inverted meaning of TMPF_FIXED_PITCH */
            tm.tmPitchAndFamily = if sf.is_fixed_width() {
                0
            } else {
                TMPF_FIXED_PITCH
            };
            tm.tmCharSet = charset;
        }
    }
    tm.tmUnderlined = if underline { 0xff } else { 0 };
    tm.tmStruckOut = if strikeout { 0xff } else { 0 };
    if fake_bold {
        tm.tmWeight = FW_BOLD as i32;
    }
    true
}

unsafe extern "C" fn vermouth_set_bitmap_text_metrics(font: *mut gdi_font) -> i32 {
    guard(0, || set_bitmap_text_metrics(font) as i32)
}

unsafe fn set_outline_text_metrics(font: *mut gdi_font) -> bool {
    let f = &mut *font;
    if f.scalable() == 0 {
        return false;
    }
    if f.otm.otmSize != 0 {
        return true;
    }
    let Some(sf) = face(font).sfnt() else {
        return false;
    };
    let lang = enumerate::system_langid();

    /* note: we store actual pointers in the names instead of offsets,
    they are fixed up when returned to the app */
    if f.otm.otmpFullName.is_null() {
        f.otm.otmpFullName = match face_name_w(sf, 3, lang) {
            Some(n) => to_malloc_w(&n),
            None => {
                ffixme!("failed to read full_nameW for font");
                to_malloc_w(&"fake name".encode_utf16().collect::<Vec<_>>())
            }
        } as *mut c_char;
    }
    let len = |p: *mut c_char| wstrlen(p as *const u16) + 1;
    let needed = std::mem::size_of::<sys::OUTLINETEXTMETRICW>()
        + (len(f.otm.otmpFamilyName)
            + len(f.otm.otmpStyleName)
            + len(f.otm.otmpFaceName)
            + len(f.otm.otmpFullName))
            * 2;

    let upem = sf.head.units_per_em as i64;
    let em_scale: Fixed = mul_div(f.ppem as i64, 1 << 16, upem);

    let Some(os2) = sf.os2.as_ref() else {
        ffixme!("Can't find OS/2 table - not TT font?");
        return false;
    };
    let Some(hori) = sf.hhea.as_ref() else {
        ffixme!("Can't find HHEA table - not TT font?");
        return false;
    };
    let post = sf.post.as_ref();

    f.otm.otmSize = needed as u32;
    let sx = |v: i64| mul_fix(v, em_scale) as i32;
    let sy = sx;

    let windescent = (os2.us_win_descent as i16 as i32).abs();
    let (ascent, descent) = if os2.us_win_ascent as i32 + windescent == 0 {
        (hori.ascender as i64, -(hori.descender as i64))
    } else {
        (os2.us_win_ascent as i64, windescent as i64)
    };

    f.ntmAvgWidth = os2.x_avg_char_width as i32 as u32;

    let (y_max, y_min) = (f.yMax, f.yMin);
    let ppem = sf.ppem as i32;
    let tm = &mut f.otm.otmTextMetrics;
    if y_max != 0 {
        tm.tmAscent = y_max as i32;
        tm.tmDescent = -(y_min as i32);
        tm.tmInternalLeading = (tm.tmAscent + tm.tmDescent) - ppem;
    } else {
        tm.tmAscent = sy(ascent);
        tm.tmDescent = sy(descent);
        tm.tmInternalLeading = sy(ascent + descent - upem);
    }
    tm.tmHeight = tm.tmAscent + tm.tmDescent;

    /* MSDN says:
     el = MAX(0, LineGap - ((WinAscent + WinDescent) - (Ascender - Descender)))
    */
    tm.tmExternalLeading = 0.max(sy(hori.line_gap as i64
        - ((ascent + descent) - (hori.ascender as i64 - hori.descender as i64))));

    tm.tmAveCharWidth = sx(os2.x_avg_char_width as i64);
    if tm.tmAveCharWidth == 0 {
        tm.tmAveCharWidth = 1;
    }
    let head = &sf.head;
    tm.tmMaxCharWidth = sx(head.x_max as i64 - head.x_min as i64);
    let fake_bold = f.fake_bold() != 0;
    let fake_italic = f.fake_italic() != 0;
    let tm = &mut f.otm.otmTextMetrics;
    tm.tmWeight = if fake_bold {
        FW_BOLD as i32
    } else {
        os2.us_weight_class as i32
    };
    tm.tmOverhang = 0;
    tm.tmDigitizedAspectX = 96; /* FIXME */
    tm.tmDigitizedAspectY = 96; /* FIXME */

    /* It appears that for fonts with SYMBOL_CHARSET Windows always sets
     * symbol range to 0 - f0ff */
    if sf.has_charmap_encoding(Encoding::MsSymbol)
        || (os2.us_first_char_index >= 0xf000 && os2.us_first_char_index < 0xf100)
    {
        tm.tmFirstChar = 0;
        tm.tmLastChar = match sys::primarylangid(lang) as u32 {
            LANG_HEBREW => 0xf896,
            LANG_ESTONIAN | LANG_LATVIAN | LANG_LITHUANIAN => 0xf8fd,
            _ => 0xf0ff,
        };
        tm.tmBreakChar = 0x20;
        tm.tmDefaultChar = 0x1f;
    } else {
        tm.tmFirstChar = os2.us_first_char_index;
        tm.tmLastChar = os2.us_last_char_index;
        tm.tmBreakChar = if os2.us_first_char_index <= 1 {
            os2.us_first_char_index + 2
        } else if os2.us_first_char_index > 0xff {
            0x20
        } else {
            os2.us_first_char_index
        };
        tm.tmDefaultChar = tm.tmBreakChar.wrapping_sub(1);
    }
    let (italic, _) = sf.style_flags();
    tm.tmItalic = if fake_italic || italic { 255 } else { 0 };
    let (underline, strikeout) = (f.lf.lfUnderline != 0, f.lf.lfStrikeOut != 0);
    let tm = &mut f.otm.otmTextMetrics;
    tm.tmUnderlined = if underline { 255 } else { 0 };
    tm.tmStruckOut = if strikeout { 255 } else { 0 };

    let panose = &os2.panose;
    /* Yes TPMF_FIXED_PITCH is correct; braindead api */
    tm.tmPitchAndFamily = if !sf.is_fixed_width()
        && (os2.version == 0xffff || panose[PAN_PROPORTION_INDEX] != PAN_PROP_MONOSPACED)
    {
        TMPF_FIXED_PITCH
    } else {
        0
    };
    match panose[PAN_FAMILYTYPE_INDEX] {
        PAN_FAMILY_SCRIPT => tm.tmPitchAndFamily |= FF_SCRIPT,
        PAN_FAMILY_DECORATIVE => tm.tmPitchAndFamily |= FF_DECORATIVE,
        _ => {
            if tm.tmPitchAndFamily == 0 || panose[PAN_PROPORTION_INDEX] == PAN_PROP_MONOSPACED {
                tm.tmPitchAndFamily = FF_MODERN;
            } else {
                tm.tmPitchAndFamily |= match panose[PAN_SERIFSTYLE_INDEX] {
                    PAN_SERIF_COVE
                    | PAN_SERIF_OBTUSE_COVE
                    | PAN_SERIF_SQUARE_COVE
                    | PAN_SERIF_OBTUSE_SQUARE_COVE
                    | PAN_SERIF_SQUARE
                    | PAN_SERIF_THIN
                    | PAN_SERIF_BONE
                    | PAN_SERIF_EXAGGERATED
                    | PAN_SERIF_TRIANGLE => FF_ROMAN,
                    PAN_SERIF_NORMAL_SANS
                    | PAN_SERIF_OBTUSE_SANS
                    | PAN_SERIF_PERP_SANS
                    | PAN_SERIF_FLARED
                    | PAN_SERIF_ROUNDED => FF_SWISS,
                    _ => FF_DONTCARE,
                };
            }
        }
    }
    if sf.scalable() {
        tm.tmPitchAndFamily |= TMPF_VECTOR;
    }
    let ps_opentype = f.ntmFlags & NTM_PS_OPENTYPE != 0;
    let charset = f.charset as u8;
    let tm = &mut f.otm.otmTextMetrics;
    tm.tmPitchAndFamily |= if ps_opentype {
        TMPF_DEVICE
    } else {
        TMPF_TRUETYPE
    };
    tm.tmCharSet = charset;
    let (tm_ascent, tm_descent) = (tm.tmAscent, tm.tmDescent);

    let otm = &mut f.otm;
    otm.otmFiller = 0;
    let pn = &mut otm.otmPanoseNumber;
    pn.bFamilyType = panose[0];
    pn.bSerifStyle = panose[1];
    pn.bWeight = panose[2];
    pn.bProportion = panose[3];
    pn.bContrast = panose[4];
    pn.bStrokeVariation = panose[5];
    pn.bArmStyle = panose[6];
    pn.bLetterform = panose[7];
    pn.bMidline = panose[8];
    pn.bXHeight = panose[9];
    otm.otmfsSelection = os2.fs_selection as u32;
    if fake_italic {
        otm.otmfsSelection |= 1;
    }
    if fake_bold {
        otm.otmfsSelection |= 1 << 5;
    }
    /* Only return valid bits that define embedding and subsetting restrictions */
    otm.otmfsType = os2.fs_type as u32 & 0x30e;
    otm.otmsCharSlopeRise = hori.caret_slope_rise as i32;
    otm.otmsCharSlopeRun = hori.caret_slope_run as i32;
    otm.otmItalicAngle = 0; /* POST table */
    otm.otmAscent = sy(os2.s_typo_ascender as i64);
    otm.otmDescent = sy(os2.s_typo_descender as i64);
    otm.otmLineGap = sy(os2.s_typo_line_gap as i64) as u32;
    otm.otmsCapEmHeight = sy(os2.s_cap_height as i64) as u32;
    otm.otmsXHeight = sy(os2.sx_height as i64) as u32;
    otm.otmrcFontBox.left = sx(head.x_min as i64);
    otm.otmrcFontBox.right = sx(head.x_max as i64);
    otm.otmrcFontBox.top = sy(head.y_max as i64);
    otm.otmrcFontBox.bottom = sy(head.y_min as i64);
    otm.otmMacAscent = tm_ascent;
    otm.otmMacDescent = -tm_descent;
    otm.otmMacLineGap = sy(hori.line_gap as i64) as u32;
    otm.otmusMinimumPPEM = 0; /* TT Header */
    let [sub_xs, sub_ys, sub_xo, sub_yo] = os2.y_subscript.map(|v| v as i64);
    let [sup_xs, sup_ys, sup_xo, sup_yo] = os2.y_superscript.map(|v| v as i64);
    otm.otmptSubscriptSize.x = sx(sub_xs);
    otm.otmptSubscriptSize.y = sy(sub_ys);
    otm.otmptSubscriptOffset.x = sx(sub_xo);
    otm.otmptSubscriptOffset.y = sy(sub_yo);
    otm.otmptSuperscriptSize.x = sx(sup_xs);
    otm.otmptSuperscriptSize.y = sy(sup_ys);
    otm.otmptSuperscriptOffset.x = sx(sup_xo);
    otm.otmptSuperscriptOffset.y = sy(sup_yo);
    otm.otmsStrikeoutSize = sy(os2.y_strikeout_size as i64) as u32;
    otm.otmsStrikeoutPosition = sy(os2.y_strikeout_position as i64);
    match post {
        Some(p) => {
            otm.otmsUnderscoreSize = sy(p.underline_thickness as i64);
            otm.otmsUnderscorePosition = sy(p.underline_position as i64);
        }
        None => {
            otm.otmsUnderscoreSize = 0;
            otm.otmsUnderscorePosition = 0;
        }
    }
    true
}

unsafe extern "C" fn vermouth_set_outline_text_metrics(font: *mut gdi_font) -> i32 {
    guard(0, || set_outline_text_metrics(font) as i32)
}

unsafe extern "C" fn vermouth_get_char_width_info(
    font: *mut gdi_font,
    info: *mut sys::char_width_info,
) -> i32 {
    guard(0, || {
        let Some(sf) = face(font).sfnt() else {
            return 0;
        };
        let Some(h) = sf.hhea.as_ref() else { return 0 };
        let em_scale = mul_div((*font).ppem as i64, 1 << 16, sf.head.units_per_em as i64);
        (*info).lsb = mul_fix(h.min_lsb as i64, em_scale) as i16 as i32;
        (*info).rsb = mul_fix(h.min_rsb as i64, em_scale) as i16 as i32;
        1
    })
}

/* ------------------------------------------------------------------ */
/* glyph outlines and bitmaps                                          */

const MATRIX_HORI: usize = 0;
const MATRIX_VERT: usize = 1;
const MATRIX_UNROTATED: usize = 2;

fn fixed_from_fixed(f: sys::FIXED) -> Fixed {
    ((f.value as i32) << 16 | f.fract as i32) as i64
}

/// get_transform_matrices
unsafe fn get_transform_matrices(
    font: *mut gdi_font,
    vertical: bool,
    user: *const MAT2,
) -> Option<[Matrix; 3]> {
    let mut m = [Matrix::IDENTITY; 3];
    let mut needs_transform = false;
    let f = &*font;
    let width_ratio = if f.aveWidth != 0 {
        if !set_outline_text_metrics(font) {
            set_bitmap_text_metrics(font);
        }
        let f = &*font;
        f.aveWidth as f64 / f.otm.otmTextMetrics.tmAveCharWidth as f64
    } else {
        f.scale_y as f64
    };
    let f = &*font;
    if width_ratio != 1.0 || f.scale_y != 1 {
        let scale = Matrix {
            xx: fixed_from_float(width_ratio),
            xy: 0,
            yx: 0,
            yy: (f.scale_y as i64) << 16,
        };
        matrix_multiply(&scale, &mut m[MATRIX_UNROTATED]);
        needs_transform = true;
    }
    if f.fake_italic() != 0 {
        let slant = Matrix {
            xx: 1 << 16,
            xy: (1 << 16) >> 2,
            yx: 0,
            yy: 1 << 16,
        };
        matrix_multiply(&slant, &mut m[MATRIX_UNROTATED]);
        needs_transform = true;
    }
    m[MATRIX_HORI] = m[MATRIX_UNROTATED];
    if f.scalable() != 0 && f.lf.lfOrientation % 3600 != 0 {
        let angle = vector_unit(mul_div(1 << 16, f.lf.lfOrientation as i64, 10));
        let rot = Matrix {
            xx: angle.x,
            xy: -angle.y,
            yx: angle.y,
            yy: angle.x,
        };
        matrix_multiply(&rot, &mut m[MATRIX_HORI]);
        needs_transform = true;
    }
    m[MATRIX_VERT] = m[MATRIX_HORI];
    if vertical {
        let v = Matrix {
            xx: 0,
            xy: -(1 << 16),
            yx: 1 << 16,
            yy: 0,
        };
        matrix_multiply(&v, &mut m[MATRIX_VERT]);
        needs_transform = true;
    }
    let w = &f.matrix;
    /* is_identity_FMAT2 compares bytes, so -0.0 is not the identity */
    let identity = [1.0f32, 0.0, 0.0, 1.0].map(f32::to_bits);
    if [w.eM11, w.eM12, w.eM21, w.eM22].map(f32::to_bits) != identity {
        let world = Matrix {
            xx: fixed_from_float(w.eM11 as f64),
            xy: -fixed_from_float(w.eM21 as f64),
            yx: -fixed_from_float(w.eM12 as f64),
            yy: fixed_from_float(w.eM22 as f64),
        };
        for mm in &mut m {
            matrix_multiply(&world, mm);
        }
        needs_transform = true;
    }
    if !user.is_null() {
        let u = &*user;
        let um = Matrix {
            xx: fixed_from_fixed(u.eM11),
            xy: fixed_from_fixed(u.eM21),
            yx: fixed_from_fixed(u.eM12),
            yy: fixed_from_fixed(u.eM22),
        };
        for mm in &mut m {
            matrix_multiply(&um, mm);
        }
        needs_transform = true;
    }
    needs_transform.then_some(m)
}

fn normalize_vector(v: &Vector) -> Vector {
    let len = vector_length(v);
    if len != 0 {
        Vector::new((v.x << 6) / len, (v.y << 6) / len)
    } else {
        Vector::new(0, 0)
    }
}

/// get_advance_metric
unsafe fn get_advance_metric(
    font: *mut gdi_font,
    base_advance: Pos,
    trans: Option<&Matrix>,
) -> Vector {
    let incoming = if (*font).base_font.is_null() {
        font
    } else {
        (*font).base_font
    };
    let mut adv = Vector::new(base_advance, 0);
    let mut em_scale = 0;
    let mut fixed_pitch_full = false;
    if set_outline_text_metrics(incoming)
        && (*incoming).otm.otmTextMetrics.tmPitchAndFamily & TMPF_FIXED_PITCH == 0
    {
        let upem = face(incoming)
            .sfnt()
            .map(|s| s.head.units_per_em as i64)
            .unwrap_or(1);
        em_scale = mul_div((*incoming).ppem as i64, 1 << 16, upem);
        let avg_width = (*incoming).ntmAvgWidth as i32 as i64;
        let avg_advance = mul_fix(avg_width, em_scale) as u32;
        fixed_pitch_full =
            avg_advance > 0 && (base_advance + 63) >> 6 == mul_fix(avg_width * 2, em_scale);
        if fixed_pitch_full && trans.is_none() {
            adv.x = ((avg_advance * 2) as i64) << 6;
        }
    }
    if let Some(t) = trans {
        vector_transform(&mut adv, t);
        if fixed_pitch_full && adv.y == 0 {
            let mut v = Vector::new((*incoming).ntmAvgWidth as i32 as i64, 0);
            vector_transform(&mut v, t);
            adv.x = (mul_fix(v.x, em_scale) * 2) << 6;
        }
    }
    if (*font).fake_bold() != 0 {
        match trans {
            None => adv.x += 1 << 6,
            Some(t) => {
                let mut v = Vector::new(1 << 6, 0);
                vector_transform(&mut v, t);
                let b = normalize_vector(&v);
                adv.x += b.x;
                adv.y += b.y;
            }
        }
    }
    adv.x = (adv.x + 63) & -64;
    adv.y = -((adv.y + 63) & -64);
    adv
}

#[derive(Copy, Clone, Debug, Default)]
struct BBox {
    x_min: Pos,
    y_min: Pos,
    x_max: Pos,
    y_max: Pos,
}

/// get_transformed_bbox
fn get_transformed_bbox(m: &GlyphMetrics, matrices: Option<&[Matrix; 3]>) -> BBox {
    match matrices {
        None => BBox {
            x_min: m.hori_bearing_x & -64,
            x_max: (m.hori_bearing_x + m.width + 63) & -64,
            y_max: (m.hori_bearing_y + 63) & -64,
            y_min: (m.hori_bearing_y - m.height) & -64,
        },
        Some(mats) => {
            let mut b = BBox::default();
            for xc in 0..2 {
                for yc in 0..2 {
                    let mut v = Vector::new(
                        m.hori_bearing_x + xc * m.width,
                        m.hori_bearing_y - yc * m.height,
                    );
                    vector_transform(&mut v, &mats[MATRIX_VERT]);
                    if xc == 0 && yc == 0 {
                        b = BBox {
                            x_min: v.x,
                            x_max: v.x,
                            y_min: v.y,
                            y_max: v.y,
                        };
                    } else {
                        if v.x < b.x_min {
                            b.x_min = v.x;
                        } else if v.x > b.x_max {
                            b.x_max = v.x;
                        }
                        if v.y < b.y_min {
                            b.y_min = v.y;
                        } else if v.y > b.y_max {
                            b.y_max = v.y;
                        }
                    }
                }
            }
            BBox {
                x_min: b.x_min & -64,
                x_max: (b.x_max + 63) & -64,
                y_min: b.y_min & -64,
                y_max: (b.y_max + 63) & -64,
            }
        }
    }
}

/// compute_metrics
#[allow(clippy::too_many_arguments)]
unsafe fn compute_metrics(
    font: *mut gdi_font,
    bbox: BBox,
    m: &GlyphMetrics,
    vertical: bool,
    vertical_metrics: bool,
    matrices: Option<&[Matrix; 3]>,
    gm: &mut GLYPHMETRICS,
    abc: &mut ABC,
) {
    let base_advance = if vertical_metrics {
        m.vert_advance
    } else {
        m.hori_advance
    };
    let origin;
    let mut adv;
    match matrices {
        None => {
            adv = get_advance_metric(font, base_advance, None);
            gm.gmCellIncX = (adv.x >> 6) as i16;
            gm.gmCellIncY = 0;
            origin = Vector::new(bbox.x_min, bbox.y_max);
            abc.abcA = (origin.x >> 6) as i32;
            abc.abcB = ((m.width + 63) >> 6) as u32;
        }
        Some(mats) => {
            let mut lsb;
            if vertical && set_outline_text_metrics(font) {
                let descent = (*font).otm.otmDescent as i64;
                lsb = if vertical_metrics {
                    m.hori_bearing_y + m.vert_bearing_y
                } else {
                    m.vert_advance + (descent << 6)
                };
                let mut v = Vector::new(lsb, descent << 6);
                vector_transform(&mut v, &mats[MATRIX_HORI]);
                origin = Vector::new((v.x + bbox.x_min) & -64, (v.y + bbox.y_max + 63) & -64);
                lsb -= m.hori_bearing_y;
            } else {
                origin = Vector::new(bbox.x_min, bbox.y_max);
                lsb = m.hori_bearing_x;
            }
            adv = get_advance_metric(font, base_advance, Some(&mats[MATRIX_HORI]));
            gm.gmCellIncX = (adv.x >> 6) as i16;
            gm.gmCellIncY = (adv.y >> 6) as i16;

            adv = get_advance_metric(font, base_advance, Some(&mats[MATRIX_UNROTATED]));
            adv.x = vector_length(&adv);
            adv.y = 0;

            let mut v = Vector::new(lsb, 0);
            vector_transform(&mut v, &mats[MATRIX_UNROTATED]);
            abc.abcA = if lsb > 0 {
                (vector_length(&v) >> 6) as i32
            } else {
                -((vector_length(&v) + 63) >> 6) as i32
            };

            /* We use lsb again to avoid rounding errors */
            let mut v = Vector::new(lsb + if vertical { m.height } else { m.width }, 0);
            vector_transform(&mut v, &mats[MATRIX_UNROTATED]);
            abc.abcB = (((vector_length(&v) + 63) >> 6) as i32 - abc.abcA) as u32;
        }
    }
    if abc.abcB == 0 {
        abc.abcB = 1;
    }
    abc.abcC = (adv.x >> 6) as i32 - abc.abcA - abc.abcB as i32;

    gm.gmptGlyphOrigin.x = (origin.x >> 6) as i32;
    gm.gmptGlyphOrigin.y = (origin.y >> 6) as i32;
    gm.gmBlackBoxX = ((bbox.x_max - bbox.x_min) >> 6) as u32;
    gm.gmBlackBoxY = ((bbox.y_max - bbox.y_min) >> 6) as u32;
    if gm.gmBlackBoxX == 0 {
        gm.gmBlackBoxX = 1;
    }
    if gm.gmBlackBoxY == 0 {
        gm.gmBlackBoxY = 1;
    }
    ftrace!(
        "gm: {}, {}, ({},{}), {}, {} abc {}, {}, {}",
        gm.gmBlackBoxX,
        gm.gmBlackBoxY,
        gm.gmptGlyphOrigin.x,
        gm.gmptGlyphOrigin.y,
        gm.gmCellIncX,
        gm.gmCellIncY,
        abc.abcA,
        abc.abcB,
        abc.abcC
    );
}

/// get_bold_glyph_outline
fn get_bold_glyph_outline(glyph: &mut LoadedGlyph, ppem: i32) -> bool {
    let GlyphImage::Outline(outline) = &mut glyph.image else {
        return false;
    };
    let strength = mul_div(ppem as i64, 1 << 6, 24);
    if !outline.embolden(strength) {
        return false;
    }
    let b = outline.cbox();
    let m = &mut glyph.metrics;
    m.width = b.x_max - b.x_min;
    m.height = b.y_max - b.y_min;
    m.hori_bearing_x = b.x_min;
    m.hori_bearing_y = b.y_max;
    m.vert_bearing_x = m.hori_bearing_x - m.hori_advance / 2;
    m.vert_bearing_y = (m.vert_advance - m.height) / 2;
    true
}

fn get_max_level(format: u32) -> u32 {
    match format {
        GGO_GRAY2_BITMAP => 4,
        GGO_GRAY4_BITMAP => 16,
        GGO_GRAY8_BITMAP => 64,
        _ => 255,
    }
}

fn positioned(outline: &Outline, matrices: Option<&[Matrix; 3]>, dx: Pos, dy: Pos) -> Outline {
    let mut o = outline.clone();
    if let Some(m) = matrices {
        o.transform(&m[MATRIX_VERT]);
    }
    o.translate(dx, dy);
    o
}

/// get_mono_glyph_bitmap
fn get_mono_glyph_bitmap(
    glyph: &LoadedGlyph,
    bbox: BBox,
    fake_bold: bool,
    matrices: Option<&[Matrix; 3]>,
    buf: Option<&mut [u8]>,
) -> u32 {
    let width = ((bbox.x_max - bbox.x_min) >> 6) as usize;
    let height = ((bbox.y_max - bbox.y_min) >> 6) as usize;
    let pitch = ((width + 31) >> 5) << 2;
    let needed = pitch * height;
    let Some(buf) = buf.filter(|b| !b.is_empty()) else {
        return needed as u32;
    };
    if needed == 0 || needed > buf.len() {
        return GDI_ERROR;
    }
    match &glyph.image {
        GlyphImage::Bitmap {
            width: bw,
            rows,
            pitch: src_pitch,
            buffer,
        } => {
            let w = pitch.min(bw.div_ceil(8));
            let h = height.min(*rows);
            for row in 0..h {
                let src = &buffer[row * src_pitch..];
                let dst = &mut buf[row * pitch..(row + 1) * pitch];
                if !fake_bold {
                    dst[..w].copy_from_slice(&src[..w]);
                } else {
                    dst[0] = 0;
                    for x in 0..w {
                        dst[x] = (dst[x] & 0x80) | (src[x] >> 1) | src[x];
                        if x + 1 < pitch {
                            dst[x + 1] = (src[x] & 0x01) << 7;
                        }
                    }
                }
            }
        }
        GlyphImage::Outline(outline) => {
            let o = positioned(outline, matrices, -bbox.x_min, -bbox.y_min);
            /* Note: only 'black' bits are set */
            buf.fill(0);
            raster::render_mono(&o, width, height, pitch, buf);
        }
    }
    needed as u32
}

/// get_antialias_glyph_bitmap
fn get_antialias_glyph_bitmap(
    glyph: &LoadedGlyph,
    bbox: BBox,
    format: u32,
    fake_bold: bool,
    matrices: Option<&[Matrix; 3]>,
    buf: Option<&mut [u8]>,
) -> u32 {
    let width = ((bbox.x_max - bbox.x_min) >> 6) as usize;
    let height = ((bbox.y_max - bbox.y_min) >> 6) as usize;
    let pitch = width.div_ceil(4) * 4;
    let needed = pitch * height;
    let Some(buf) = buf.filter(|b| !b.is_empty()) else {
        return needed as u32;
    };
    if needed == 0 || needed > buf.len() {
        return GDI_ERROR;
    }
    let max_level = get_max_level(format);
    buf.fill(0);
    match &glyph.image {
        GlyphImage::Bitmap {
            width: bw,
            rows,
            pitch: src_pitch,
            buffer,
        } => {
            let w = pitch.min(*bw);
            let h = height.min(*rows);
            for row in 0..h {
                let src = &buffer[row * src_pitch..];
                let dst = &mut buf[row * pitch..(row + 1) * pitch];
                for x in 0..w {
                    if src[x / 8] & (0x80 >> (x % 8)) != 0 {
                        dst[x] = max_level as u8;
                        if fake_bold && x + 1 < pitch {
                            dst[x + 1] = max_level as u8;
                        }
                    }
                }
            }
        }
        GlyphImage::Outline(outline) => {
            let o = positioned(outline, matrices, -bbox.x_min, -bbox.y_min);
            raster::render_gray(&o, width, height, pitch, buf);
            if max_level != 255 {
                for row in 0..height {
                    for p in &mut buf[row * pitch..row * pitch + width] {
                        *p = ((*p as u32 * (max_level + 1)) / 256) as u8;
                    }
                }
            }
        }
    }
    needed as u32
}

/// get_subpixel_glyph_bitmap
#[allow(clippy::too_many_arguments)]
fn get_subpixel_glyph_bitmap(
    glyph: &LoadedGlyph,
    bbox: BBox,
    format: u32,
    fake_bold: bool,
    matrices: Option<&[Matrix; 3]>,
    gm: &mut GLYPHMETRICS,
    buf: Option<&mut [u8]>,
) -> u32 {
    let mut bbox = bbox;
    let width = ((bbox.x_max - bbox.x_min) >> 6) as usize;
    let height = ((bbox.y_max - bbox.y_min) >> 6) as usize;
    let buf = buf.filter(|b| !b.is_empty());
    match &glyph.image {
        GlyphImage::Bitmap {
            width: bw,
            rows,
            pitch: src_pitch,
            buffer,
        } => {
            let pitch = width * 4;
            let needed = pitch * height;
            let Some(buf) = buf else { return needed as u32 };
            if needed == 0 || needed > buf.len() {
                return GDI_ERROR;
            }
            buf.fill(0);
            let w = width.min(*bw);
            let h = height.min(*rows);
            for row in 0..h {
                let src = &buffer[row * src_pitch..];
                for x in 0..w {
                    if src[x / 8] & (0x80 >> (x % 8)) != 0 {
                        let o = row * pitch + x * 4;
                        buf[o..o + 4].fill(0xff);
                        if fake_bold && x + 1 < width {
                            buf[o + 4..o + 8].fill(0xff);
                        }
                    }
                }
            }
            needed as u32
        }
        GlyphImage::Outline(outline) => {
            if width == 0 || height == 0 {
                return if buf.is_none() { 0 } else { GDI_ERROR };
            }
            let horizontal = format == WINE_GGO_HRGB_BITMAP || format == WINE_GGO_HBGR_BITMAP;
            if horizontal {
                gm.gmBlackBoxX += 2;
                gm.gmptGlyphOrigin.x -= 1;
                bbox.x_min -= 1 << 6;
            } else {
                gm.gmBlackBoxY += 2;
                gm.gmptGlyphOrigin.y += 1;
                bbox.y_max += 1 << 6;
            }
            let width = gm.gmBlackBoxX as usize;
            let height = gm.gmBlackBoxY as usize;
            let pitch = width * 4;
            let needed = pitch * height;
            let Some(buf) = buf else { return needed as u32 };
            if needed > buf.len() {
                return GDI_ERROR;
            }
            /* render straight into the destination box; FreeType renders the
            outline's own box and copies, which gives the same pixels */
            let bottom = bbox.y_max - ((height as i64) << 6);
            let o = positioned(outline, matrices, -bbox.x_min, -bottom);
            let sub = raster::render_lcd(&o, width, height, horizontal);
            let order: [usize; 3] =
                if format == WINE_GGO_HRGB_BITMAP || format == WINE_GGO_VRGB_BITMAP {
                    [0, 1, 2]
                } else {
                    [2, 1, 0]
                };
            buf.fill(0);
            for row in 0..height {
                for x in 0..width {
                    let s = |k: usize| -> u32 {
                        if horizontal {
                            sub[row * width * 3 + x * 3 + k] as u32
                        } else {
                            sub[(row * 3 + k) * width + x] as u32
                        }
                    };
                    let v = (s(order[0]) << 16) | (s(order[1]) << 8) | s(order[2]);
                    let o = row * pitch + x * 4;
                    buf[o..o + 4].copy_from_slice(&v.to_ne_bytes());
                }
            }
            needed as u32
        }
    }
}

fn load_flags_for(format: u32) -> LoadFlags {
    let mut flags = LoadFlags::default();
    if format & GGO_UNHINTED != 0 {
        flags.no_hinting = true;
        return flags;
    }
    flags.target = match format & !GGO_GLYPH_INDEX {
        GGO_BITMAP => HintTarget::Mono,
        WINE_GGO_HRGB_BITMAP | WINE_GGO_HBGR_BITMAP => HintTarget::Lcd,
        WINE_GGO_VRGB_BITMAP | WINE_GGO_VBGR_BITMAP => HintTarget::LcdV,
        _ => HintTarget::Normal,
    };
    flags
}

#[allow(clippy::too_many_arguments)]
unsafe fn get_glyph_outline(
    font: *mut gdi_font,
    glyph: u32,
    format: u32,
    gm: &mut GLYPHMETRICS,
    abc: &mut ABC,
    buflen: u32,
    buf: *mut c_void,
    mat: *const MAT2,
    tategaki: bool,
) -> u32 {
    let base_font = if (*font).base_font.is_null() {
        font
    } else {
        (*font).base_font
    };
    let mut flags = load_flags_for(format);
    let format = format & !GGO_UNHINTED;
    let matrices = get_transform_matrices(font, tategaki, mat);
    let face = face(font);
    let vertical_metrics = tategaki && face.sfnt().is_some_and(|s| s.has_vertical());
    flags.vertical_layout = vertical_metrics;
    if !flags.no_hinting {
        flags.pedantic = true;
    }
    let mut loaded = face.load_glyph(glyph, flags);
    if loaded.is_err() && !flags.no_hinting {
        fwarn!(
            "Failed to load glyph {:#x}, retrying without hinting.",
            glyph
        );
        flags.no_hinting = true;
        flags.pedantic = false;
        loaded = face.load_glyph(glyph, flags);
    }
    let Ok(mut loaded) = loaded else {
        fwarn!("Failed to load glyph {:#x}.", glyph);
        return GDI_ERROR;
    };

    if (*font).fake_bold() != 0
        && !get_bold_glyph_outline(&mut loaded, (*font).ppem)
        && loaded.metrics.width != 0
    {
        loaded.metrics.width += 1 << 6;
    }
    let mut metrics = loaded.metrics;

    /* Some poorly-created fonts contain glyphs that exceed the boundaries set
     * by the text metrics. The proper behavior is to clip the glyph metrics to
     * fit within the maximums specified in the text metrics. */
    if set_outline_text_metrics(base_font) || set_bitmap_text_metrics(base_font) {
        let tm = &(*base_font).otm.otmTextMetrics;
        let top = (metrics.hori_bearing_y as i32).min(tm.tmAscent << 6) as i64;
        let bottom =
            ((metrics.hori_bearing_y - metrics.height) as i32).max(-(tm.tmDescent << 6)) as i64;
        metrics.hori_bearing_y = top;
        metrics.height = top - bottom;
    }

    let bbox = get_transformed_bbox(&metrics, matrices.as_ref());
    compute_metrics(
        font,
        bbox,
        &metrics,
        tategaki,
        vertical_metrics,
        matrices.as_ref(),
        gm,
        abc,
    );

    let out: Option<&mut [u8]> = if buf.is_null() || buflen == 0 {
        None
    } else {
        Some(std::slice::from_raw_parts_mut(
            buf as *mut u8,
            buflen as usize,
        ))
    };
    let fake_bold = (*font).fake_bold() != 0;

    match format {
        GGO_METRICS => 1, /* FIXME */
        GGO_BITMAP => get_mono_glyph_bitmap(&loaded, bbox, fake_bold, matrices.as_ref(), out),
        GGO_GRAY2_BITMAP | GGO_GRAY4_BITMAP | GGO_GRAY8_BITMAP | WINE_GGO_GRAY16_BITMAP => {
            /* CodeWeavers hack to fix HL2 crash: glyphs 0x2e and 0x39 of this font
            render larger than on Windows and HL2 copies them into a fixed size
            stack buffer, so clip glyphs from that font into a smaller box */
            if let Some(name) = face.sfnt().and_then(|s| s.family_name()) {
                if name == "HL2MP" || name == "csd" {
                    let mut width = ((bbox.x_max - bbox.x_min) >> 6) as u32;
                    let mut height = ((bbox.y_max - bbox.y_min) >> 6) as u32;
                    width = width.saturating_sub(1);
                    for _ in 0..2 {
                        if height != 0 {
                            height -= 1;
                            gm.gmptGlyphOrigin.y -= 1;
                        }
                    }
                    gm.gmBlackBoxX = width.max(1);
                    gm.gmBlackBoxY = height.max(1);
                }
            }
            get_antialias_glyph_bitmap(&loaded, bbox, format, fake_bold, matrices.as_ref(), out)
        }
        WINE_GGO_HRGB_BITMAP | WINE_GGO_HBGR_BITMAP | WINE_GGO_VRGB_BITMAP
        | WINE_GGO_VBGR_BITMAP => {
            get_subpixel_glyph_bitmap(&loaded, bbox, format, fake_bold, matrices.as_ref(), gm, out)
        }
        GGO_NATIVE | GGO_BEZIER => {
            let GlyphImage::Outline(outline) = &mut loaded.image else {
                ftrace!("loaded a bitmap");
                return GDI_ERROR;
            };
            if let (Some(m), Some(_)) = (&matrices, &out) {
                outline.transform(&m[MATRIX_VERT]);
            }
            let write = if format == GGO_NATIVE {
                native_outline
            } else {
                bezier_outline
            };
            let needed = write(outline, None);
            let Some(out) = out else { return needed as u32 };
            if needed > out.len() {
                return GDI_ERROR;
            }
            write(outline, Some(out)) as u32
        }
        _ => {
            ffixme!("Unsupported format {}", format);
            GDI_ERROR
        }
    }
}

unsafe extern "C" fn vermouth_get_glyph_outline(
    font: *mut gdi_font,
    glyph: UINT,
    format: UINT,
    gm: *mut GLYPHMETRICS,
    abc: *mut ABC,
    buflen: UINT,
    buf: *mut c_void,
    mat: *const MAT2,
    tategaki: i32,
) -> UINT {
    guard(GDI_ERROR, || {
        get_glyph_outline(
            font,
            glyph,
            format,
            &mut *gm,
            &mut *abc,
            buflen,
            buf,
            mat,
            tategaki != 0,
        )
    })
}

/* ------------------------------------------------------------------ */
/* ranges and kerning                                                  */

unsafe extern "C" fn vermouth_get_unicode_ranges(font: *mut gdi_font, gs: *mut GLYPHSET) -> UINT {
    guard(0, || {
        let face = face(font);
        let Face::Sfnt(sf) = face else {
            ffixme!(
                "encoding {:08x} not supported",
                face.charmap_encoding().tag()
            );
            return 0;
        };
        if sf.charmap_encoding() != Encoding::Unicode {
            ffixme!("encoding {:08x} not supported", sf.charmap_encoding().tag());
            return 0;
        }
        let entries = sf.char_map_entries();
        let Some(&(first, _)) = entries.first() else {
            return 0;
        };
        let range = |i: usize| (*gs).ranges.as_mut_ptr().add(i);
        if !gs.is_null() {
            (*range(0)).wcLow = first as u16;
            (*range(0)).cGlyphs = 0;
            (*gs).cGlyphsSupported = 0;
        }
        let mut num_ranges = 1usize;
        let mut prev = first;
        for &(code, _) in &entries {
            if code - prev > 1 {
                num_ranges += 1;
                if !gs.is_null() {
                    (*range(num_ranges - 1)).wcLow = code as u16;
                    (*range(num_ranges - 1)).cGlyphs = 1;
                    (*gs).cGlyphsSupported += 1;
                }
            } else if !gs.is_null() {
                (*range(num_ranges - 1)).cGlyphs += 1;
                (*gs).cGlyphsSupported += 1;
            }
            prev = code;
        }
        num_ranges as u32
    })
}

unsafe extern "C" fn vermouth_get_kerning_pairs(
    font: *mut gdi_font,
    pairs: *mut *mut KERNINGPAIR,
) -> UINT {
    guard(0, || {
        let length = get_font_data(font, MS_KERN_TAG, 0, std::ptr::null_mut(), 0);
        if length == GDI_ERROR {
            ftrace!("no kerning data in the font");
            return 0;
        }
        let Some(buf) = read_font_data(font, MS_KERN_TAG, 0, length as usize) else {
            return 0;
        };
        let face = face(font);
        let mut glyph_to_char = vec![0u16; 65536];
        match face.sfnt() {
            Some(sf) if sf.charmap_encoding() == Encoding::Unicode => {
                /* FIXME: Windows does fancy things with duplicate glyph index to
                 * char code mappings; we just avoid overriding existing entries */
                for (code, glyph) in sf.char_map_entries() {
                    if glyph <= 65535 && glyph_to_char[glyph as usize] == 0 {
                        glyph_to_char[glyph as usize] = code as u16;
                    }
                }
            }
            _ => {
                ffixme!(
                    "encoding {:08x} not supported",
                    face.charmap_encoding().tag()
                );
                for (n, g) in glyph_to_char.iter_mut().enumerate() {
                    *g = n as u16;
                }
            }
        }
        let (ppem, upem) = (
            (*font).ppem,
            face.sfnt().map(|s| s.head.units_per_em as i32).unwrap_or(1),
        );
        let n_tables = be16(&buf, 2) as usize;
        let mut count = 0usize;
        let mut sub = 4usize;
        for _ in 0..n_tables {
            if sub + 6 > buf.len() {
                break;
            }
            let length = be16(&buf, sub + 2) as usize;
            let coverage = be16(&buf, sub + 4);
            /* According to the TrueType specification this is the only format
             * that will be properly interpreted by Windows and OS/2 */
            if coverage >> 8 == 0 {
                let f0 = sub + 6;
                let n_pairs = be16(&buf, f0) as usize;
                let new_total = count + n_pairs;
                *pairs = sys::realloc(
                    *pairs as *mut c_void,
                    new_total * std::mem::size_of::<KERNINGPAIR>(),
                ) as *mut KERNINGPAIR;
                if (*pairs).is_null() {
                    return 0;
                }
                for i in 0..n_pairs {
                    let p = f0 + 8 + i * 6;
                    let kp = &mut *(*pairs).add(count + i);
                    kp.wFirst = glyph_to_char[be16(&buf, p) as usize];
                    kp.wSecond = glyph_to_char[be16(&buf, p + 2) as usize];
                    /* this algorithm appears to better match what Windows does */
                    let mut amount = be16(&buf, p + 4) as i16 as i32 * ppem;
                    if amount < 0 {
                        amount -= upem / 2;
                        amount -= ppem;
                    } else if amount > 0 {
                        amount += upem / 2;
                        amount += ppem;
                    }
                    kp.iKernAmount = amount / upem;
                }
                count = new_total;
            } else {
                ftrace!("skipping kerning table format {}", coverage >> 8);
            }
            sub += length;
        }
        count as u32
    })
}

/* ------------------------------------------------------------------ */
/* the table                                                           */

static FONT_FUNCS: sys::font_backend_funcs = sys::font_backend_funcs {
    load_fonts: Some(vermouth_load_fonts),
    enum_family_fallbacks: Some(vermouth_enum_family_fallbacks),
    add_font: Some(vermouth_add_font),
    add_mem_font: Some(vermouth_add_mem_font),
    load_font: Some(vermouth_load_font),
    get_font_data: Some(vermouth_get_font_data),
    get_aa_flags: Some(vermouth_get_aa_flags),
    get_glyph_index: Some(vermouth_get_glyph_index),
    get_default_glyph: Some(vermouth_get_default_glyph),
    get_glyph_outline: Some(vermouth_get_glyph_outline),
    get_unicode_ranges: Some(vermouth_get_unicode_ranges),
    get_char_width_info: Some(vermouth_get_char_width_info),
    set_outline_text_metrics: Some(vermouth_set_outline_text_metrics),
    set_bitmap_text_metrics: Some(vermouth_set_bitmap_text_metrics),
    get_kerning_pairs: Some(vermouth_get_kerning_pairs),
    destroy_font: Some(vermouth_destroy_font),
};

/// The backend, or NULL when `WINE_FONT_BACKEND=freetype` asks for the C one.
#[no_mangle]
pub extern "C" fn init_vermouth_font() -> *const sys::font_backend_funcs {
    if std::env::var("WINE_FONT_BACKEND").is_ok_and(|v| v.eq_ignore_ascii_case("freetype")) {
        return std::ptr::null();
    }
    enumerate::init_system_lcid();
    ftrace!("vermouth font backend");
    &FONT_FUNCS
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A gdi_font for Wine's own Tahoma at -16 px, loaded from memory.
    fn tahoma() -> *mut gdi_font {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fonts/tahoma.ttf");
        let data: &'static [u8] = Box::leak(std::fs::read(path).unwrap().into_boxed_slice());
        unsafe {
            let font = Box::into_raw(Box::new(std::mem::zeroed::<gdi_font>()));
            (*font).data_ptr = data.as_ptr() as *mut c_void;
            (*font).data_size = data.len() as _;
            (*font).lf.lfHeight = -16;
            (*font).scale_y = 1;
            (*font).matrix.eM11 = 1.0;
            (*font).matrix.eM22 = 1.0;
            assert!(load_font(font));
            font
        }
    }

    #[test]
    fn tahoma_metrics_and_glyphs() {
        let font = tahoma();
        unsafe {
            assert_eq!((*font).ppem, 16);
            assert!(set_outline_text_metrics(font));
            let tm = &(*font).otm.otmTextMetrics;
            assert!(
                tm.tmAscent > 12 && tm.tmAscent < 20,
                "ascent {}",
                tm.tmAscent
            );
            assert!(tm.tmPitchAndFamily & TMPF_TRUETYPE != 0);

            let mut g = b'A' as u32;
            assert!(get_glyph_index(font, &mut g, true));
            assert_ne!(g, 0);

            let mut gm: GLYPHMETRICS = std::mem::zeroed();
            let mut abc: ABC = std::mem::zeroed();
            let needed = get_glyph_outline(
                font,
                g,
                GGO_GRAY8_BITMAP,
                &mut gm,
                &mut abc,
                0,
                std::ptr::null_mut(),
                std::ptr::null(),
                false,
            );
            assert!(needed != GDI_ERROR && needed > 0);
            assert!(
                gm.gmBlackBoxX >= 8 && gm.gmBlackBoxX <= 12,
                "{:?}",
                gm.gmBlackBoxX
            );
            assert!(gm.gmCellIncX >= 8 && gm.gmCellIncX <= 12);
            let mut buf = vec![0u8; needed as usize];
            let r = get_glyph_outline(
                font,
                g,
                GGO_GRAY8_BITMAP,
                &mut gm,
                &mut abc,
                needed,
                buf.as_mut_ptr() as _,
                std::ptr::null(),
                false,
            );
            assert_eq!(r, needed);
            assert!(buf.contains(&64) && buf.iter().all(|&v| v <= 64));

            let n = get_glyph_outline(
                font,
                g,
                GGO_NATIVE,
                &mut gm,
                &mut abc,
                0,
                std::ptr::null_mut(),
                std::ptr::null(),
                false,
            );
            assert!(n != GDI_ERROR && n > 16);
            let n = get_glyph_outline(
                font,
                g,
                GGO_BITMAP,
                &mut gm,
                &mut abc,
                0,
                std::ptr::null_mut(),
                std::ptr::null(),
                false,
            );
            assert_eq!(n, (gm.gmBlackBoxX.div_ceil(32) * 4) * gm.gmBlackBoxY);
            let n = get_glyph_outline(
                font,
                g,
                WINE_GGO_HRGB_BITMAP,
                &mut gm,
                &mut abc,
                0,
                std::ptr::null_mut(),
                std::ptr::null(),
                false,
            );
            assert_eq!(n, gm.gmBlackBoxX * 4 * gm.gmBlackBoxY);

            let mut pairs: *mut KERNINGPAIR = std::ptr::null_mut();
            let count = vermouth_get_kerning_pairs(font, &mut pairs);
            let _ = count;
            let ranges = vermouth_get_unicode_ranges(font, std::ptr::null_mut());
            assert!(ranges > 0);
            vermouth_destroy_font(font);
        }
    }
}
