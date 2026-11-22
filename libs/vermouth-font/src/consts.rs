//! Win32 constants. These are fixed by the Windows ABI; wingdi.h spells many
//! of them with casts that bindgen cannot evaluate, so they live here.

pub const GGO_METRICS: u32 = 0;
pub const GGO_BITMAP: u32 = 1;
pub const GGO_NATIVE: u32 = 2;
pub const GGO_BEZIER: u32 = 3;
pub const GGO_GRAY2_BITMAP: u32 = 4;
pub const GGO_GRAY4_BITMAP: u32 = 5;
pub const GGO_GRAY8_BITMAP: u32 = 6;
pub const GGO_GLYPH_INDEX: u32 = 0x80;
pub const GGO_UNHINTED: u32 = 0x100;
pub const WINE_GGO_GRAY16_BITMAP: u32 = 0x10;
pub const WINE_GGO_HRGB_BITMAP: u32 = 0x11;
pub const WINE_GGO_HBGR_BITMAP: u32 = 0x12;
pub const WINE_GGO_VRGB_BITMAP: u32 = 0x13;
pub const WINE_GGO_VBGR_BITMAP: u32 = 0x14;

pub const TT_POLYGON_TYPE: u32 = 24;
pub const TT_PRIM_LINE: u16 = 1;
pub const TT_PRIM_QSPLINE: u16 = 2;
pub const TT_PRIM_CSPLINE: u16 = 3;

pub const NTM_ITALIC: u32 = 0x1;
pub const NTM_BOLD: u32 = 0x20;
pub const NTM_REGULAR: u32 = 0x40;
pub const NTM_PS_OPENTYPE: u32 = 0x20000;

pub const FS_LATIN1: u32 = 0x1;
pub const FS_LATIN2: u32 = 0x2;
pub const FS_CYRILLIC: u32 = 0x4;
pub const FS_GREEK: u32 = 0x8;
pub const FS_TURKISH: u32 = 0x10;
pub const FS_HEBREW: u32 = 0x20;
pub const FS_ARABIC: u32 = 0x40;
pub const FS_BALTIC: u32 = 0x80;
pub const FS_VIETNAMESE: u32 = 0x100;
pub const FS_THAI: u32 = 0x10000;
pub const FS_JISJAPAN: u32 = 0x20000;
pub const FS_CHINESESIMP: u32 = 0x40000;
pub const FS_WANSUNG: u32 = 0x80000;
pub const FS_CHINESETRAD: u32 = 0x100000;
pub const FS_JOHAB: u32 = 0x200000;
pub const FS_SYMBOL: u32 = 0x80000000;

pub const ANSI_CHARSET: u8 = 0;
pub const SYMBOL_CHARSET: u8 = 2;
pub const SHIFTJIS_CHARSET: u8 = 128;
pub const HANGEUL_CHARSET: u8 = 129;
pub const JOHAB_CHARSET: u8 = 130;
pub const GB2312_CHARSET: u8 = 134;
pub const CHINESEBIG5_CHARSET: u8 = 136;
pub const GREEK_CHARSET: u8 = 161;
pub const TURKISH_CHARSET: u8 = 162;
pub const VIETNAMESE_CHARSET: u8 = 163;
pub const HEBREW_CHARSET: u8 = 177;
pub const ARABIC_CHARSET: u8 = 178;
pub const BALTIC_CHARSET: u8 = 186;
pub const RUSSIAN_CHARSET: u8 = 204;
pub const THAI_CHARSET: u8 = 222;
pub const EASTEUROPE_CHARSET: u8 = 238;

pub const FW_NORMAL: u32 = 400;
pub const FW_BOLD: u32 = 700;

pub const TMPF_FIXED_PITCH: u8 = 0x01;
pub const TMPF_VECTOR: u8 = 0x02;
pub const TMPF_TRUETYPE: u8 = 0x04;
pub const TMPF_DEVICE: u8 = 0x08;

pub const FF_DONTCARE: u8 = 0x00;
pub const FF_ROMAN: u8 = 0x10;
pub const FF_SWISS: u8 = 0x20;
pub const FF_MODERN: u8 = 0x30;
pub const FF_SCRIPT: u8 = 0x40;
pub const FF_DECORATIVE: u8 = 0x50;
pub const FIXED_PITCH: u32 = 0x01;

pub const PAN_FAMILYTYPE_INDEX: usize = 0;
pub const PAN_SERIFSTYLE_INDEX: usize = 1;
pub const PAN_PROPORTION_INDEX: usize = 3;
pub const PAN_ANY: u8 = 0;
pub const PAN_NO_FIT: u8 = 1;
pub const PAN_FAMILY_SCRIPT: u8 = 3;
pub const PAN_FAMILY_DECORATIVE: u8 = 4;
pub const PAN_PROP_MONOSPACED: u8 = 9;
pub const PAN_SERIF_COVE: u8 = 2;
pub const PAN_SERIF_OBTUSE_COVE: u8 = 3;
pub const PAN_SERIF_SQUARE_COVE: u8 = 4;
pub const PAN_SERIF_OBTUSE_SQUARE_COVE: u8 = 5;
pub const PAN_SERIF_SQUARE: u8 = 6;
pub const PAN_SERIF_THIN: u8 = 7;
pub const PAN_SERIF_BONE: u8 = 8;
pub const PAN_SERIF_EXAGGERATED: u8 = 9;
pub const PAN_SERIF_TRIANGLE: u8 = 10;
pub const PAN_SERIF_NORMAL_SANS: u8 = 11;
pub const PAN_SERIF_OBTUSE_SANS: u8 = 12;
pub const PAN_SERIF_PERP_SANS: u8 = 13;
pub const PAN_SERIF_FLARED: u8 = 14;
pub const PAN_SERIF_ROUNDED: u8 = 15;

pub const ADDFONT_EXTERNAL_FONT: u32 = 0x01;
pub const ADDFONT_ALLOW_BITMAP: u32 = 0x02;
pub const fn addfont_aa_flags(flags: u32) -> u32 {
    flags << 16
}

pub const FILE_OPEN: u32 = 1;
pub const FILE_OPEN_IF: u32 = 3;

pub const LANG_NEUTRAL: u32 = 0x00;
pub const LANG_ENGLISH: u32 = 0x09;
pub const LANG_HEBREW: u32 = 0x0d;
pub const LANG_ESTONIAN: u32 = 0x25;
pub const LANG_LATVIAN: u32 = 0x26;
pub const LANG_LITHUANIAN: u32 = 0x27;
pub const SUBLANG_NEUTRAL: u32 = 0x00;
pub const SUBLANG_DEFAULT: u32 = 0x01;

pub const LF_FACESIZE: usize = 32;

pub const fn ms_make_tag(a: u8, b: u8, c: u8, d: u8) -> u32 {
    (d as u32) << 24 | (c as u32) << 16 | (b as u32) << 8 | a as u32
}
pub const MS_GASP_TAG: u32 = ms_make_tag(b'g', b'a', b's', b'p');
pub const MS_KERN_TAG: u32 = ms_make_tag(b'k', b'e', b'r', b'n');
pub const MS_TTCF_TAG: u32 = ms_make_tag(b't', b't', b'c', b'f');
pub const MS_VDMX_TAG: u32 = ms_make_tag(b'V', b'D', b'M', b'X');
