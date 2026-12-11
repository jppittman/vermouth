//! Font files and faces: memory mapping shared by device and inode (like
//! freetype.c's mappings_list), sfnt faces read with fontations, and Windows
//! .fon/.fnt bitmap faces.

use crate::fixed::{div_fix, mul_fix, pix_ceil, pix_floor, pix_round, Fixed, Pos};
use crate::fnt::FntFace;
use crate::outline::{Outline, OutlineBuilder};
use crate::sys;
use skrifa::outline::{DrawSettings, Engine, HintingInstance, HintingOptions, SmoothMode, Target};
use skrifa::prelude::{LocationRef, Size};
use skrifa::raw::tables::cmap::{CmapSubtable, PlatformId};
use skrifa::raw::{FontRef, TableProvider};
use skrifa::{GlyphId, MetadataProvider, OutlineGlyphCollection, Tag};
use std::os::unix::fs::MetadataExt;
use std::os::unix::io::AsRawFd;
use std::sync::{Arc, Mutex, Weak};

/* ------------------------------------------------------------------ */
/* file data                                                           */

pub struct Mapping {
    ptr: *mut u8,
    len: usize,
    dev: u64,
    ino: u64,
}

unsafe impl Send for Mapping {}
unsafe impl Sync for Mapping {}

impl Drop for Mapping {
    fn drop(&mut self) {
        if self.len > 0 {
            unsafe { sys::munmap(self.ptr as *mut _, self.len) };
        }
    }
}

static MAPPINGS: Mutex<Vec<Weak<Mapping>>> = Mutex::new(Vec::new());

fn map_file(path: &std::path::Path) -> Option<Mapping> {
    let file = std::fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    let len = meta.len() as usize;
    if len == 0 {
        return None;
    }
    let ptr = unsafe {
        sys::mmap(
            std::ptr::null_mut(),
            len,
            sys::PROT_READ,
            sys::MAP_PRIVATE,
            file.as_raw_fd(),
            0,
        )
    };
    if ptr as isize == -1 {
        return None;
    }
    Some(Mapping {
        ptr: ptr as *mut u8,
        len,
        dev: meta.dev(),
        ino: meta.ino(),
    })
}

/// map_font_file: one mapping per file, shared by every font that uses it.
pub fn map_font_file(path: &std::path::Path) -> Option<Arc<Mapping>> {
    let meta = std::fs::metadata(path).ok()?;
    let mut list = MAPPINGS.lock().unwrap();
    list.retain(|w| w.strong_count() > 0);
    if let Some(m) = list
        .iter()
        .filter_map(Weak::upgrade)
        .find(|m| m.dev == meta.dev() && m.ino == meta.ino())
    {
        return Some(m);
    }
    let m = Arc::new(map_file(path)?);
    list.push(Arc::downgrade(&m));
    Some(m)
}

/// Font bytes: a shared file mapping, a temporary mapping, or memory owned by win32u.
pub struct FontData {
    _mapping: Option<Arc<Mapping>>,
    _owned: Option<Mapping>,
    bytes: &'static [u8],
}

impl FontData {
    pub fn shared(m: Arc<Mapping>) -> Self {
        let bytes = unsafe { std::slice::from_raw_parts(m.ptr, m.len) };
        Self {
            _mapping: Some(m),
            _owned: None,
            bytes,
        }
    }
    pub fn temporary(path: &std::path::Path) -> Option<Self> {
        let m = map_file(path)?;
        let bytes = unsafe { std::slice::from_raw_parts(m.ptr, m.len) };
        Some(Self {
            _mapping: None,
            _owned: Some(m),
            bytes,
        })
    }
    /// Memory that win32u keeps alive for as long as the font exists.
    ///
    /// # Safety
    ///
    /// `ptr` must be NULL or valid for reads of `len` bytes for as long as
    /// the returned value is alive.
    pub unsafe fn borrowed(ptr: *const u8, len: usize) -> Self {
        let bytes = if ptr.is_null() {
            &[][..]
        } else {
            std::slice::from_raw_parts(ptr, len)
        };
        Self {
            _mapping: None,
            _owned: None,
            bytes,
        }
    }
    pub fn bytes(&self) -> &'static [u8] {
        self.bytes
    }
}

/* ------------------------------------------------------------------ */
/* charmaps                                                            */

/// FT_Encoding, reduced to the cases freetype.c distinguishes.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Encoding {
    None,
    Unicode,
    MsSymbol,
    AppleRoman,
    Other(u32),
}

impl Encoding {
    pub fn tag(self) -> u32 {
        let t = |s: &[u8; 4]| u32::from_be_bytes(*s);
        match self {
            Encoding::None => 0,
            Encoding::Unicode => t(b"unic"),
            Encoding::MsSymbol => t(b"symb"),
            Encoding::AppleRoman => t(b"armn"),
            Encoding::Other(v) => v,
        }
    }
}

fn record_encoding(platform: u16, encoding: u16) -> Encoding {
    let t = |s: &[u8; 4]| Encoding::Other(u32::from_be_bytes(*s));
    match (platform, encoding) {
        (0, _) => Encoding::Unicode,
        (1, _) => Encoding::AppleRoman,
        (2, 1) => Encoding::Unicode,
        (2, _) => t(b"ADBE"),
        (3, 0) => Encoding::MsSymbol,
        (3, 1) | (3, 10) => Encoding::Unicode,
        (3, 2) => t(b"sjis"),
        (3, 3) => t(b"gb  "),
        (3, 4) => t(b"big5"),
        (3, 5) => t(b"wans"),
        (3, 6) => t(b"joha"),
        _ => Encoding::None,
    }
}

#[derive(Clone)]
struct CmapRecord {
    platform: u16,
    encoding: Encoding,
    subtable: CmapSubtable<'static>,
}

/* ------------------------------------------------------------------ */
/* sfnt                                                                */

#[derive(Clone, Debug, Default)]
pub struct Os2 {
    pub version: u16,
    pub x_avg_char_width: i16,
    pub us_weight_class: u16,
    pub fs_type: u16,
    pub y_subscript: [i16; 4],
    pub y_superscript: [i16; 4],
    pub y_strikeout_size: i16,
    pub y_strikeout_position: i16,
    pub panose: [u8; 10],
    pub ul_unicode_range: [u32; 4],
    pub fs_selection: u16,
    pub us_first_char_index: u16,
    pub us_last_char_index: u16,
    pub s_typo_ascender: i16,
    pub s_typo_descender: i16,
    pub s_typo_line_gap: i16,
    pub us_win_ascent: u16,
    pub us_win_descent: u16,
    pub ul_code_page_range: [u32; 2],
    pub sx_height: i16,
    pub s_cap_height: i16,
    pub us_default_char: u16,
}

#[derive(Clone, Debug, Default)]
pub struct Hhea {
    pub ascender: i16,
    pub descender: i16,
    pub line_gap: i16,
    pub advance_width_max: u16,
    pub min_lsb: i16,
    pub min_rsb: i16,
    pub caret_slope_rise: i16,
    pub caret_slope_run: i16,
}

#[derive(Clone, Debug, Default)]
pub struct Head {
    pub units_per_em: u16,
    pub font_revision: i32,
    pub x_min: i16,
    pub y_min: i16,
    pub x_max: i16,
    pub y_max: i16,
    pub mac_style: u16,
}

#[derive(Clone, Debug, Default)]
pub struct Post {
    pub underline_position: i16,
    pub underline_thickness: i16,
    pub is_fixed_pitch: bool,
}

/// FT_Glyph_Metrics, 26.6.
#[derive(Copy, Clone, Debug, Default)]
pub struct GlyphMetrics {
    pub width: Pos,
    pub height: Pos,
    pub hori_bearing_x: Pos,
    pub hori_bearing_y: Pos,
    pub hori_advance: Pos,
    pub vert_bearing_x: Pos,
    pub vert_bearing_y: Pos,
    pub vert_advance: Pos,
}

pub enum GlyphImage {
    Outline(Outline),
    /// 1 bit per pixel, MSB first.
    Bitmap {
        width: usize,
        rows: usize,
        pitch: usize,
        buffer: Vec<u8>,
    },
}

pub struct LoadedGlyph {
    pub metrics: GlyphMetrics,
    pub image: GlyphImage,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct LoadFlags {
    pub no_hinting: bool,
    pub pedantic: bool,
    pub vertical_layout: bool,
    pub target: HintTarget,
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum HintTarget {
    Mono,
    #[default]
    Normal,
    Lcd,
    LcdV,
}

impl HintTarget {
    fn index(self) -> usize {
        self as usize
    }
    fn options(self) -> HintingOptions {
        let target = match self {
            HintTarget::Mono => Target::Mono,
            HintTarget::Normal => SmoothMode::Normal.into(),
            HintTarget::Lcd => SmoothMode::Lcd.into(),
            HintTarget::LcdV => SmoothMode::VerticalLcd.into(),
        };
        /* FreeType never autohints TrueType unless asked; use the font's own hints */
        HintingOptions {
            engine: Engine::Interpreter,
            target,
        }
    }
}

pub struct SfntFace {
    pub font: FontRef<'static>,
    outlines: OutlineGlyphCollection<'static>,
    data: &'static [u8],
    face_offset: usize,
    pub head: Head,
    pub hhea: Option<Hhea>,
    pub os2: Option<Os2>,
    pub post: Option<Post>,
    pub num_glyphs: u32,
    has_vertical: bool,
    vmtx: Option<(&'static [u8], u16)>,
    cmaps: Vec<CmapRecord>,
    charmap: Option<usize>,
    scalable: bool,
    family_name: Option<String>,
    pub ppem: u32,
    pub x_scale: Fixed,
    pub y_scale: Fixed,
    hinters: Mutex<[Option<Option<HintingInstance>>; 4]>,
}

fn be16(d: &[u8], o: usize) -> Option<u16> {
    d.get(o..o + 2).map(|b| u16::from_be_bytes([b[0], b[1]]))
}
fn be32(d: &[u8], o: usize) -> Option<u32> {
    d.get(o..o + 4)
        .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

/// Offset of the face's table directory in the file.
fn face_offset(data: &[u8], index: u32) -> Option<usize> {
    if be32(data, 0)? == u32::from_be_bytes(*b"ttcf") {
        Some(be32(data, 12 + 4 * index as usize)? as usize)
    } else if index == 0 {
        Some(0)
    } else {
        None
    }
}

impl SfntFace {
    pub fn open(data: &'static [u8], index: u32) -> Option<Self> {
        let font = FontRef::from_index(data, index).ok()?;
        let head = font.head().ok()?;
        let head = Head {
            units_per_em: head.units_per_em(),
            font_revision: head.font_revision().to_bits(),
            x_min: head.x_min(),
            y_min: head.y_min(),
            x_max: head.x_max(),
            y_max: head.y_max(),
            mac_style: head.mac_style().bits(),
        };
        if head.units_per_em == 0 {
            return None;
        }
        let hhea = font.hhea().ok().map(|h| Hhea {
            ascender: h.ascender().to_i16(),
            descender: h.descender().to_i16(),
            line_gap: h.line_gap().to_i16(),
            advance_width_max: h.advance_width_max().to_u16(),
            min_lsb: h.min_left_side_bearing().to_i16(),
            min_rsb: h.min_right_side_bearing().to_i16(),
            caret_slope_rise: h.caret_slope_rise(),
            caret_slope_run: h.caret_slope_run(),
        });
        let os2 = font.os2().ok().map(|o| {
            let mut panose = [0u8; 10];
            for (d, s) in panose.iter_mut().zip(o.panose_10()) {
                *d = *s;
            }
            let v = o.version();
            Os2 {
                version: v,
                x_avg_char_width: o.x_avg_char_width(),
                us_weight_class: o.us_weight_class(),
                fs_type: o.fs_type(),
                y_subscript: [
                    o.y_subscript_x_size(),
                    o.y_subscript_y_size(),
                    o.y_subscript_x_offset(),
                    o.y_subscript_y_offset(),
                ],
                y_superscript: [
                    o.y_superscript_x_size(),
                    o.y_superscript_y_size(),
                    o.y_superscript_x_offset(),
                    o.y_superscript_y_offset(),
                ],
                y_strikeout_size: o.y_strikeout_size(),
                y_strikeout_position: o.y_strikeout_position(),
                panose,
                ul_unicode_range: [
                    o.ul_unicode_range_1(),
                    o.ul_unicode_range_2(),
                    o.ul_unicode_range_3(),
                    o.ul_unicode_range_4(),
                ],
                fs_selection: o.fs_selection().bits(),
                us_first_char_index: o.us_first_char_index(),
                us_last_char_index: o.us_last_char_index(),
                s_typo_ascender: o.s_typo_ascender(),
                s_typo_descender: o.s_typo_descender(),
                s_typo_line_gap: o.s_typo_line_gap(),
                us_win_ascent: o.us_win_ascent(),
                us_win_descent: o.us_win_descent(),
                ul_code_page_range: [
                    o.ul_code_page_range_1().unwrap_or(0),
                    o.ul_code_page_range_2().unwrap_or(0),
                ],
                sx_height: o.sx_height().unwrap_or(0),
                s_cap_height: o.s_cap_height().unwrap_or(0),
                us_default_char: o.us_default_char().unwrap_or(0),
            }
        });
        let post = font.post().ok().map(|p| Post {
            underline_position: p.underline_position().to_i16(),
            underline_thickness: p.underline_thickness().to_i16(),
            is_fixed_pitch: p.is_fixed_pitch() != 0,
        });
        let num_glyphs = font.maxp().map(|m| m.num_glyphs() as u32).unwrap_or(0);
        let vmtx = match (
            font.table_data(Tag::new(b"vhea")),
            font.table_data(Tag::new(b"vmtx")),
        ) {
            (Some(vhea), Some(vmtx)) => be16(vhea.as_bytes(), 34).map(|n| (vmtx.as_bytes(), n)),
            _ => None,
        };
        let mut cmaps = Vec::new();
        if let Ok(cmap) = font.cmap() {
            for rec in cmap.encoding_records() {
                let platform = rec.platform_id() as u16;
                if rec.platform_id() == PlatformId::Unknown {
                    continue;
                }
                let Ok(subtable) = rec.subtable(cmap.offset_data()) else {
                    continue;
                };
                if matches!(subtable, CmapSubtable::Format14(_)) {
                    continue; /* variation sequences are not a charmap */
                }
                cmaps.push(CmapRecord {
                    platform,
                    encoding: record_encoding(platform, rec.encoding_id()),
                    subtable,
                });
            }
        }
        let outlines = font.outline_glyphs();
        let scalable = font.table_data(Tag::new(b"glyf")).is_some()
            || font.table_data(Tag::new(b"CFF ")).is_some()
            || font.table_data(Tag::new(b"CFF2")).is_some();
        let mut face = SfntFace {
            font,
            outlines,
            data,
            face_offset: face_offset(data, index)?,
            head,
            hhea,
            os2,
            post,
            num_glyphs,
            has_vertical: vmtx.is_some(),
            vmtx,
            cmaps,
            charmap: None,
            scalable,
            family_name: None,
            ppem: 0,
            x_scale: 0,
            y_scale: 0,
            hinters: Mutex::new([None, None, None, None]),
        };
        face.family_name = crate::names::face_name(&face, 1, crate::names::ENGLISH);
        /* FreeType selects a Unicode charmap when the face is opened */
        face.charmap = face
            .cmaps
            .iter()
            .rposition(|c| c.encoding == Encoding::Unicode && c.platform == 3)
            .or_else(|| {
                face.cmaps
                    .iter()
                    .position(|c| c.encoding == Encoding::Unicode)
            });
        Some(face)
    }

    pub fn table(&self, tag: &[u8; 4]) -> Option<&'static [u8]> {
        self.font.table_data(Tag::new(tag)).map(|d| d.as_bytes())
    }

    /// FT_Load_Sfnt_Table: (offset of the data in the file, its length).
    /// Tag 0 is the whole file.
    pub fn table_range(&self, tag: u32) -> Option<(usize, usize)> {
        if tag == 0 {
            return Some((0, self.data.len()));
        }
        let d = self.data;
        let o = self.face_offset;
        let num_tables = be16(d, o + 4)? as usize;
        for i in 0..num_tables {
            let r = o + 12 + i * 16;
            if be32(d, r)? == tag {
                return Some((be32(d, r + 8)? as usize, be32(d, r + 12)? as usize));
            }
        }
        None
    }

    pub fn data(&self) -> &'static [u8] {
        self.data
    }

    pub fn scalable(&self) -> bool {
        self.scalable
    }

    pub fn family_name(&self) -> Option<&str> {
        self.family_name.as_deref()
    }

    pub fn is_fixed_width(&self) -> bool {
        self.post.as_ref().is_some_and(|p| p.is_fixed_pitch)
    }

    /// FT_STYLE_FLAG_ITALIC / FT_STYLE_FLAG_BOLD
    pub fn style_flags(&self) -> (bool, bool) {
        match &self.os2 {
            Some(os2) if os2.version != 0xffff => {
                let s = os2.fs_selection;
                (s & 1 != 0 || s & 512 != 0, s & 32 != 0)
            }
            _ => (self.head.mac_style & 2 != 0, self.head.mac_style & 1 != 0),
        }
    }

    pub fn has_vertical(&self) -> bool {
        self.has_vertical
    }

    pub fn has_charmap_encoding(&self, enc: Encoding) -> bool {
        self.cmaps.iter().any(|c| c.encoding == enc)
    }

    pub fn has_charmaps(&self) -> bool {
        !self.cmaps.is_empty()
    }

    pub fn charmap_encoding(&self) -> Encoding {
        self.charmap
            .map(|i| self.cmaps[i].encoding)
            .unwrap_or(Encoding::None)
    }

    /// select_charmap: prefer the Microsoft table, then Mac, ISO, Unicode, others.
    pub fn select_charmap(&mut self, enc: Encoding) -> bool {
        let mut by_platform: [Option<usize>; 5] = [None; 5];
        for (i, c) in self.cmaps.iter().enumerate() {
            if c.encoding == enc {
                let slot = match c.platform {
                    0 => 0,
                    1 => 1,
                    2 => 2,
                    3 => 3,
                    _ => 4,
                };
                by_platform[slot] = Some(i);
            }
        }
        let pick = by_platform[3]
            .or(by_platform[1])
            .or(by_platform[2])
            .or(by_platform[0])
            .or(by_platform[4]);
        if pick.is_some() {
            self.charmap = pick;
        }
        pick.is_some()
    }

    pub fn set_first_charmap(&mut self) {
        if self.charmap.is_none() && !self.cmaps.is_empty() {
            self.charmap = Some(0);
        }
    }

    /// FT_Get_Char_Index
    pub fn char_index(&self, code: u32) -> u32 {
        let Some(i) = self.charmap else { return 0 };
        self.cmaps[i]
            .subtable
            .map_codepoint(code)
            .map(|g| g.to_u32())
            .unwrap_or(0)
    }

    /// Every (char code, glyph) of the selected charmap, ascending by char
    /// code, without unmapped codes (FT_Get_First_Char / FT_Get_Next_Char).
    pub fn char_map_entries(&self) -> Vec<(u32, u32)> {
        let Some(i) = self.charmap else {
            return Vec::new();
        };
        let mut v: Vec<(u32, u32)> = self.cmaps[i]
            .subtable
            .iter()
            .map(|(c, g)| (c, g.to_u32()))
            .filter(|&(_, g)| g != 0)
            .collect();
        v.sort_unstable_by_key(|e| e.0);
        v.dedup_by_key(|e| e.0);
        v
    }

    /// FT_Set_Pixel_Sizes for a scalable face.
    pub fn set_pixel_sizes(&mut self, ppem: u32) {
        let upem = self.head.units_per_em as i64;
        self.ppem = ppem;
        self.x_scale = div_fix(ppem as i64 * 64, upem);
        self.y_scale = self.x_scale;
        *self.hinters.lock().unwrap() = [None, None, None, None];
    }

    fn with_hinter<R>(
        &self,
        target: HintTarget,
        f: impl FnOnce(Option<&HintingInstance>) -> R,
    ) -> R {
        let mut hinters = self.hinters.lock().unwrap();
        let slot = &mut hinters[target.index()];
        if slot.is_none() {
            let inst = HintingInstance::new(
                &self.outlines,
                Size::new(self.ppem as f32),
                LocationRef::default(),
                target.options(),
            );
            if let Err(e) = &inst {
                fwarn!("hinting setup failed at ppem {}: {:?}", self.ppem, e);
            }
            *slot = Some(inst.ok());
        }
        f(slot.as_ref().unwrap().as_ref())
    }

    fn advance_units(&self, gid: u32) -> i64 {
        let hmtx = self.table(b"hmtx");
        let n = self
            .font
            .hhea()
            .map(|h| h.number_of_h_metrics() as u32)
            .unwrap_or(0);
        let Some(hmtx) = hmtx else { return 0 };
        if n == 0 {
            return 0;
        }
        let idx = gid.min(n - 1) as usize;
        be16(hmtx, idx * 4).unwrap_or(0) as i64
    }

    fn vertical_units(&self, gid: u32) -> Option<(i64, i64)> {
        let (vmtx, n) = self.vmtx?;
        if n == 0 {
            return None;
        }
        let idx = gid.min(n as u32 - 1) as usize;
        let adv = be16(vmtx, idx * 4)? as i64;
        let tsb = if gid < n as u32 {
            be16(vmtx, idx * 4 + 2)? as i16 as i64
        } else {
            be16(vmtx, n as usize * 4 + (gid - n as u32) as usize * 2)
                .map(|v| v as i16 as i64)
                .unwrap_or(0)
        };
        Some((adv, tsb))
    }

    /// FT_Load_Glyph for an outline glyph.
    pub(crate) fn load_glyph(&self, glyph: u32, flags: LoadFlags) -> Result<LoadedGlyph, ()> {
        if glyph >= self.num_glyphs.max(1) && self.num_glyphs != 0 {
            return Err(());
        }
        let gid = GlyphId::new(glyph);
        let og = self.outlines.get(gid).ok_or(())?;
        let mut builder = OutlineBuilder::default();
        let hinted = !flags.no_hinting;
        let adjusted = if hinted {
            self.with_hinter(flags.target, |inst| match inst {
                Some(inst) => og.draw(DrawSettings::hinted(inst, flags.pedantic), &mut builder),
                None => og.draw(
                    DrawSettings::unhinted(Size::new(self.ppem as f32), LocationRef::default()),
                    &mut builder,
                ),
            })
        } else {
            og.draw(
                DrawSettings::unhinted(Size::new(self.ppem as f32), LocationRef::default()),
                &mut builder,
            )
        };
        let adjusted = adjusted.map_err(|e| fwarn!("glyph {glyph:#x}: {e:?}"))?;
        let outline = builder.finish();
        let cbox = outline.cbox();

        let linear = mul_fix(self.advance_units(glyph), self.x_scale);
        let mut m = GlyphMetrics {
            width: cbox.x_max - cbox.x_min,
            height: cbox.y_max - cbox.y_min,
            hori_bearing_x: cbox.x_min,
            hori_bearing_y: cbox.y_max,
            hori_advance: if hinted {
                adjusted
                    .advance_width
                    .map(|a| (a as f64 * 64.0).round() as Pos)
                    .unwrap_or_else(|| pix_round(linear))
            } else {
                linear
            },
            ..Default::default()
        };

        /* vertical metrics, as in ttgload.c compute_glyph_metrics */
        let (top_bearing, advance_height) = match self.vertical_units(glyph) {
            Some((adv, tsb)) => (tsb, adv),
            None => {
                let height = div_fix(cbox.y_max - cbox.y_min, self.y_scale);
                let adv = match &self.os2 {
                    Some(os2) if os2.version != 0xffff => {
                        os2.s_typo_ascender as i64 - os2.s_typo_descender as i64
                    }
                    _ => self
                        .hhea
                        .as_ref()
                        .map(|h| h.ascender as i64 - h.descender as i64)
                        .unwrap_or(0),
                };
                ((adv - height) / 2, adv)
            }
        };
        m.vert_bearing_x = m.hori_bearing_x - m.hori_advance / 2;
        m.vert_bearing_y = mul_fix(top_bearing, self.y_scale);
        m.vert_advance = mul_fix(advance_height, self.y_scale);

        if hinted {
            grid_fit_metrics(&mut m, flags.vertical_layout);
        }
        Ok(LoadedGlyph {
            metrics: m,
            image: GlyphImage::Outline(outline),
        })
    }
}

/// ft_glyphslot_grid_fit_metrics
fn grid_fit_metrics(m: &mut GlyphMetrics, vertical: bool) {
    if vertical {
        m.hori_bearing_x = pix_floor(m.hori_bearing_x);
        m.hori_bearing_y = pix_ceil(m.hori_bearing_y);
        let right = pix_ceil(m.vert_bearing_x + m.width);
        let bottom = pix_ceil(m.vert_bearing_y + m.height);
        m.vert_bearing_x = pix_floor(m.vert_bearing_x);
        m.vert_bearing_y = pix_floor(m.vert_bearing_y);
        m.width = right - m.vert_bearing_x;
        m.height = bottom - m.vert_bearing_y;
    } else {
        m.vert_bearing_x = pix_floor(m.vert_bearing_x);
        m.vert_bearing_y = pix_floor(m.vert_bearing_y);
        let right = pix_ceil(m.hori_bearing_x + m.width);
        let bottom = pix_floor(m.hori_bearing_y - m.height);
        m.hori_bearing_x = pix_floor(m.hori_bearing_x);
        m.hori_bearing_y = pix_ceil(m.hori_bearing_y);
        m.width = right - m.hori_bearing_x;
        m.height = m.hori_bearing_y - bottom;
    }
    m.hori_advance = pix_round(m.hori_advance);
    m.vert_advance = pix_round(m.vert_advance);
}

/* ------------------------------------------------------------------ */
/* either kind of face                                                 */

#[allow(
    clippy::large_enum_variant,
    reason = "one per loaded font; boxing buys nothing"
)]
pub enum Face {
    Sfnt(SfntFace),
    Fnt(FntFace),
}

impl Face {
    /// FT_New_Memory_Face
    pub fn open(data: &'static [u8], index: u32) -> Option<Face> {
        if let Some(f) = SfntFace::open(data, index) {
            return Some(Face::Sfnt(f));
        }
        FntFace::open(data, index).map(Face::Fnt)
    }

    pub fn is_sfnt(&self) -> bool {
        matches!(self, Face::Sfnt(_))
    }

    pub fn scalable(&self) -> bool {
        match self {
            Face::Sfnt(f) => f.scalable(),
            Face::Fnt(_) => false,
        }
    }

    pub fn sfnt(&self) -> Option<&SfntFace> {
        match self {
            Face::Sfnt(f) => Some(f),
            Face::Fnt(_) => None,
        }
    }

    pub fn sfnt_mut(&mut self) -> Option<&mut SfntFace> {
        match self {
            Face::Sfnt(f) => Some(f),
            Face::Fnt(_) => None,
        }
    }

    pub fn fnt(&self) -> Option<&FntFace> {
        match self {
            Face::Fnt(f) => Some(f),
            Face::Sfnt(_) => None,
        }
    }

    pub fn charmap_encoding(&self) -> Encoding {
        match self {
            Face::Sfnt(f) => f.charmap_encoding(),
            Face::Fnt(f) => f.encoding(),
        }
    }

    pub fn char_index(&self, code: u32) -> u32 {
        match self {
            Face::Sfnt(f) => f.char_index(code),
            Face::Fnt(f) => f.char_index(code),
        }
    }

    pub(crate) fn load_glyph(&self, glyph: u32, flags: LoadFlags) -> Result<LoadedGlyph, ()> {
        match self {
            Face::Sfnt(f) => f.load_glyph(glyph, flags),
            Face::Fnt(f) => f.load_glyph(glyph),
        }
    }

    /// FT_Get_Sfnt_Table(ft_sfnt_os2)
    pub fn os2(&self) -> Option<&Os2> {
        self.sfnt().and_then(|f| f.os2.as_ref())
    }

    pub fn style_flags(&self) -> (bool, bool) {
        match self {
            Face::Sfnt(f) => f.style_flags(),
            Face::Fnt(f) => (f.header.italic != 0, f.header.weight >= 800),
        }
    }

    /// pick_charmap
    pub fn pick_charmap(&mut self, charset: u32) {
        let Face::Sfnt(f) = self else { return };
        let regular = [Encoding::Unicode, Encoding::AppleRoman, Encoding::MsSymbol];
        let symbol = [Encoding::MsSymbol, Encoding::Unicode, Encoding::AppleRoman];
        let order = if charset == crate::consts::SYMBOL_CHARSET as u32 {
            symbol
        } else {
            regular
        };
        for enc in order {
            if f.select_charmap(enc) {
                break;
            }
        }
        f.set_first_charmap();
    }
}
