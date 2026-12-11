//! Windows bitmap fonts: .fnt resources, alone or inside a 16-bit NE .fon
//! executable. Behaves like FreeType's winfnt driver, which is what Wine's
//! System, Fixedsys, Terminal and Small Fonts used to go through.

use crate::face::{Encoding, GlyphImage, GlyphMetrics, LoadedGlyph};
use crate::fixed::{mul_div, pix_round, Pos};

/// FT_WinFNT_HeaderRec
#[derive(Clone, Debug, Default)]
pub struct FntHeader {
    pub version: u16,
    pub nominal_point_size: u16,
    pub vertical_resolution: u16,
    pub horizontal_resolution: u16,
    pub ascent: u16,
    pub internal_leading: u16,
    pub external_leading: u16,
    pub italic: u8,
    pub underline: u8,
    pub strike_out: u8,
    pub weight: u16,
    pub charset: u8,
    pub pixel_width: u16,
    pub pixel_height: u16,
    pub pitch_and_family: u8,
    pub avg_width: u16,
    pub max_width: u16,
    pub first_char: u8,
    pub last_char: u8,
    pub default_char: u8,
    pub break_char: u8,
}

/// FT_Bitmap_Size, 26.6 where FreeType uses 26.6.
#[derive(Clone, Debug, Default)]
pub struct BitmapSize {
    pub height: i16,
    pub width: i16,
    pub size: Pos,
    pub x_ppem: Pos,
    pub y_ppem: Pos,
}

pub struct FntFace {
    data: &'static [u8],
    pub header: FntHeader,
    pub num_faces: u32,
    pub family_name: String,
    pub style_name: String,
    pub size: BitmapSize,
}

const FT_WINFNT_ID_MAC: u8 = 77;

fn le16(d: &[u8], o: usize) -> Option<u16> {
    d.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]))
}
fn le32(d: &[u8], o: usize) -> Option<u32> {
    d.get(o..o + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// The FONT resources of a .fon, or the whole file for a bare .fnt.
fn font_resources(data: &'static [u8]) -> Vec<&'static [u8]> {
    if le16(data, 0) == Some(0x5a4d) {
        let mut out = Vec::new();
        let Some(ne) = le32(data, 0x3c).map(|v| v as usize) else {
            return out;
        };
        if le16(data, ne) != Some(0x454e) {
            return out; /* PE .fon files are not supported */
        }
        let Some(rsrc) = le16(data, ne + 0x24).map(|v| ne + v as usize) else {
            return out;
        };
        let Some(shift) = le16(data, rsrc) else {
            return out;
        };
        let mut p = rsrc + 2;
        while let Some(type_id) = le16(data, p) {
            if type_id == 0 {
                break;
            }
            let count = le16(data, p + 2).unwrap_or(0) as usize;
            p += 8;
            for i in 0..count {
                let e = p + i * 12;
                if type_id == 0x8008 {
                    let (Some(off), Some(len)) = (le16(data, e), le16(data, e + 2)) else {
                        break;
                    };
                    let (off, len) = ((off as usize) << shift, (len as usize) << shift);
                    if let Some(res) = data.get(off..(off + len).min(data.len())) {
                        out.push(res);
                    }
                }
            }
            p += count * 12;
        }
        out
    } else if matches!(le16(data, 0), Some(0x200) | Some(0x300)) {
        vec![data]
    } else {
        Vec::new()
    }
}

impl FntFace {
    pub fn open(data: &'static [u8], index: u32) -> Option<Self> {
        let resources = font_resources(data);
        let res = *resources.get(index as usize)?;
        let h = FntHeader {
            version: le16(res, 0)?,
            nominal_point_size: le16(res, 68)?,
            vertical_resolution: le16(res, 70)?,
            horizontal_resolution: le16(res, 72)?,
            ascent: le16(res, 74)?,
            internal_leading: le16(res, 76)?,
            external_leading: le16(res, 78)?,
            italic: *res.get(80)?,
            underline: *res.get(81)?,
            strike_out: *res.get(82)?,
            weight: le16(res, 83)?,
            charset: *res.get(85)?,
            pixel_width: le16(res, 86)?,
            pixel_height: le16(res, 88)?,
            pitch_and_family: *res.get(90)?,
            avg_width: le16(res, 91)?,
            max_width: le16(res, 93)?,
            first_char: *res.get(95)?,
            last_char: *res.get(96)?,
            default_char: *res.get(97)?,
            break_char: *res.get(98)?,
        };
        if h.version != 0x200 && h.version != 0x300 {
            return None;
        }
        if h.last_char < h.first_char || h.pixel_height == 0 {
            return None;
        }
        let name_off = le32(res, 105)? as usize;
        let name = res.get(name_off..)?;
        let name = &name[..name.iter().position(|&b| b == 0).unwrap_or(name.len())];
        if name.is_empty() {
            return None;
        }
        let family_name: String = name.iter().map(|&b| b as char).collect();
        let bold = h.weight >= 800;
        let style_name = match (bold, h.italic != 0) {
            (false, false) => "Regular",
            (true, false) => "Bold",
            (false, true) => "Italic",
            (true, true) => "Bold Italic",
        }
        .to_string();

        /* winfnt.c: the nominal size, corrected when it disagrees with the pixel height */
        let x_res = if h.horizontal_resolution != 0 {
            h.horizontal_resolution
        } else {
            72
        } as i64;
        let y_res = if h.vertical_resolution != 0 {
            h.vertical_resolution
        } else {
            72
        } as i64;
        let mut size = BitmapSize {
            height: (h.pixel_height + h.external_leading) as i16,
            width: h.avg_width as i16,
            size: (h.nominal_point_size as i64) << 6,
            ..Default::default()
        };
        size.y_ppem = pix_round(mul_div(size.size, y_res, 72));
        if size.y_ppem > (h.pixel_height as i64) << 6 {
            size.y_ppem = (h.pixel_height as i64) << 6;
            size.size = mul_div(size.y_ppem, 72, y_res);
        }
        size.x_ppem = pix_round(mul_div(size.size, x_res, 72));

        Some(FntFace {
            data: res,
            header: h,
            num_faces: resources.len() as u32,
            family_name,
            style_name,
            size,
        })
    }

    pub fn encoding(&self) -> Encoding {
        if self.header.charset == FT_WINFNT_ID_MAC {
            Encoding::AppleRoman
        } else {
            Encoding::None
        }
    }

    fn num_glyphs(&self) -> u32 {
        self.header.last_char as u32 - self.header.first_char as u32 + 1
    }

    /// The winfnt charmap: glyph 0 is the default character.
    pub fn char_index(&self, code: u32) -> u32 {
        let (first, last) = (self.header.first_char as u32, self.header.last_char as u32);
        if code >= first && code <= last {
            code - first + 1
        } else {
            0
        }
    }

    /// Every (char code, glyph), ascending, like FT_Get_First_Char/Next_Char.
    pub fn char_map_entries(&self) -> Vec<(u32, u32)> {
        let first = self.header.first_char as u32;
        (first..=self.header.last_char as u32)
            .map(|c| (c, c - first + 1))
            .collect()
    }

    pub(crate) fn load_glyph(&self, glyph: u32) -> Result<LoadedGlyph, ()> {
        let index = if glyph > 0 {
            glyph - 1
        } else {
            self.header.default_char as u32
        };
        if index >= self.num_glyphs() {
            return Err(());
        }
        let v3 = self.header.version == 0x300;
        let (table, entry) = if v3 {
            (148usize, 6usize)
        } else {
            (118usize, 4usize)
        };
        let e = table + index as usize * entry;
        let width = le16(self.data, e).ok_or(())? as usize;
        let offset = if v3 {
            le32(self.data, e + 2).ok_or(())? as usize
        } else {
            le16(self.data, e + 2).ok_or(())? as usize
        };
        let rows = self.header.pixel_height as usize;
        let pitch = width.div_ceil(8);
        let src = self.data.get(offset..offset + pitch * rows).ok_or(())?;
        /* FNT stores each 8-pixel column as `rows` consecutive bytes */
        let mut buffer = vec![0u8; pitch * rows];
        for col in 0..pitch {
            for row in 0..rows {
                buffer[row * pitch + col] = src[col * rows + row];
            }
        }
        let mut metrics = GlyphMetrics {
            width: (width as Pos) << 6,
            height: (rows as Pos) << 6,
            hori_bearing_x: 0,
            hori_bearing_y: (self.header.ascent as Pos) << 6,
            hori_advance: (width as Pos) << 6,
            ..Default::default()
        };
        /* ft_synthesize_vertical_metrics( &metrics, rows << 6 ) */
        let advance = (rows as Pos) << 6;
        let mut height = metrics.height;
        if metrics.hori_bearing_y < 0 {
            height = height.max(metrics.hori_bearing_y);
        } else if metrics.hori_bearing_y > 0 {
            height -= metrics.hori_bearing_y;
        }
        metrics.vert_bearing_x = metrics.hori_bearing_x - metrics.hori_advance / 2;
        metrics.vert_bearing_y = (advance - height) / 2;
        metrics.vert_advance = advance;
        Ok(LoadedGlyph {
            metrics,
            image: GlyphImage::Bitmap {
                width,
                rows,
                pitch,
                buffer,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A one-resource .fnt (v2) with 2 glyphs ('A'..'B'), 9 px wide, 2 rows.
    fn tiny_fnt() -> &'static [u8] {
        let mut d = vec![0u8; 118 + 3 * 4];
        d[0..2].copy_from_slice(&0x200u16.to_le_bytes());
        d[68..70].copy_from_slice(&10u16.to_le_bytes()); /* points */
        d[70..72].copy_from_slice(&96u16.to_le_bytes());
        d[72..74].copy_from_slice(&96u16.to_le_bytes());
        d[74..76].copy_from_slice(&2u16.to_le_bytes()); /* ascent */
        d[83..85].copy_from_slice(&400u16.to_le_bytes());
        d[88..90].copy_from_slice(&2u16.to_le_bytes()); /* pixel height */
        d[91..93].copy_from_slice(&9u16.to_le_bytes());
        d[95] = b'A';
        d[96] = b'B';
        let bits = d.len();
        for g in 0..3 {
            let e = 118 + g * 4;
            d[e..e + 2].copy_from_slice(&9u16.to_le_bytes());
            d[e + 2..e + 4].copy_from_slice(&((bits + g * 4) as u16).to_le_bytes());
        }
        /* glyph bitmaps: column 0 rows (0xff, 0x00), column 1 rows (0x80, 0x00) */
        for _ in 0..3 {
            d.extend_from_slice(&[0xff, 0x00, 0x80, 0x00]);
        }
        let name = d.len() as u32;
        d[105..109].copy_from_slice(&name.to_le_bytes());
        d.extend_from_slice(b"Tiny\0");
        Box::leak(d.into_boxed_slice())
    }

    #[test]
    fn parses_bare_fnt() {
        let f = FntFace::open(tiny_fnt(), 0).unwrap();
        assert_eq!(f.family_name, "Tiny");
        assert_eq!(f.style_name, "Regular");
        assert_eq!(f.num_faces, 1);
        assert_eq!(f.char_index(b'A' as u32), 1);
        assert_eq!(f.char_index(b'C' as u32), 0);
        /* 10pt at 96dpi is 13px, more than the 2px glyphs, so ppem falls back to the pixel height */
        assert_eq!(f.size.y_ppem, 2 << 6);
    }

    #[test]
    fn converts_columns_to_rows() {
        let f = FntFace::open(tiny_fnt(), 0).unwrap();
        let g = f.load_glyph(1).unwrap();
        let GlyphImage::Bitmap {
            width,
            rows,
            pitch,
            buffer,
        } = g.image
        else {
            panic!()
        };
        assert_eq!((width, rows, pitch), (9, 2, 2));
        assert_eq!(buffer, vec![0xff, 0x80, 0x00, 0x00]);
        assert_eq!(g.metrics.hori_advance, 9 << 6);
    }
}
