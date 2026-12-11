//! Name table lookup with freetype.c's language matching, and the UTF-16
//! string helpers the backend needs.

use crate::consts::*;
use crate::face::SfntFace;
use crate::sys;

pub const ENGLISH: u16 = sys::makelangid(LANG_ENGLISH, SUBLANG_DEFAULT);
pub const NEUTRAL: u16 = sys::makelangid(LANG_NEUTRAL, SUBLANG_NEUTRAL);

/// mac_langid_table: Mac language ids (TT_MAC_LANGID_*) to Windows LANGIDs.
static MAC_LANGID_TABLE: [u16; 151] = [
    0x0409, 0x040c, 0x0407, 0x0410, 0x0413, 0x041d, 0x040a, 0x0406, 0x0416, 0x0414, 0x040d, 0x0411,
    0x0401, 0x040b, 0x0408, 0x040f, 0x043a, 0x041f, 0x041a, 0x7c04, 0x0420, 0x0439, 0x041e, 0x0412,
    0x0427, 0x0415, 0x040e, 0x0425, 0x0426, 0x043b, 0x0438, 0x0429, 0x0419, 0x0404, 0x0813, 0x043c,
    0x041c, 0x0418, 0x0405, 0x041b, 0x0424, 0x0000, 0x041a, 0x042f, 0x0402, 0x0422, 0x0423, 0x0443,
    0x043f, 0x082c, 0x0000, 0x042b, 0x0437, 0x0000, 0x0440, 0x0428, 0x0442, 0x0450, 0x0450, 0x0463,
    0x0000, 0x0460, 0x0459, 0x0451, 0x0461, 0x044f, 0x044e, 0x0445, 0x044d, 0x0447, 0x0446, 0x0448,
    0x044c, 0x044b, 0x0449, 0x044a, 0x045b, 0x0000, 0x0453, 0x0454, 0x042a, 0x0421, 0x0000, 0x043e,
    0x0000, 0x045e, 0x0473, 0x0000, 0x0000, 0x0441, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000,
    0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000,
    0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000,
    0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0452, 0x042d, 0x0403, 0x0000,
    0x046b, 0x0000, 0x0000, 0x0444, 0x0480, 0x0000, 0x0000, 0x0000, 0x0456, 0x0436, 0x047e, 0x045d,
    0x0491, 0x0000, 0x083c, 0x0000, 0x0000, 0x046f, 0x042c,
];

const TT_PLATFORM_APPLE_UNICODE: u16 = 0;
const TT_PLATFORM_MACINTOSH: u16 = 1;
const TT_PLATFORM_MICROSOFT: u16 = 3;
const TT_MAC_ID_SIMPLIFIED_CHINESE: u16 = 25;

struct NameRecord<'a> {
    platform_id: u16,
    encoding_id: u16,
    language_id: u16,
    name_id: u16,
    string: &'a [u8],
}

fn be16(d: &[u8], o: usize) -> Option<u16> {
    d.get(o..o + 2).map(|b| u16::from_be_bytes([b[0], b[1]]))
}

fn name_records(table: &[u8]) -> Vec<NameRecord<'_>> {
    let mut out = Vec::new();
    let (Some(count), Some(storage)) = (be16(table, 2), be16(table, 4)) else {
        return out;
    };
    for i in 0..count as usize {
        let r = 6 + i * 12;
        let (Some(p), Some(e), Some(l), Some(n), Some(len), Some(off)) = (
            be16(table, r),
            be16(table, r + 2),
            be16(table, r + 4),
            be16(table, r + 6),
            be16(table, r + 8),
            be16(table, r + 10),
        ) else {
            break;
        };
        let start = storage as usize + off as usize;
        let Some(string) = table.get(start..start + len as usize) else {
            continue;
        };
        out.push(NameRecord {
            platform_id: p,
            encoding_id: e,
            language_id: l,
            name_id: n,
            string,
        });
    }
    out
}

fn mac_code_page(r: &NameRecord) -> *mut sys::CPTABLEINFO {
    let id = if r.encoding_id == TT_MAC_ID_SIMPLIFIED_CHINESE {
        8
    } else {
        r.encoding_id
    };
    unsafe { sys::get_cptable(10000 + id) }
}

fn mac_langid(id: u16) -> Option<u16> {
    MAC_LANGID_TABLE.get(id as usize).copied()
}

/// match_name_table_language
fn match_language(r: &NameRecord, lang: u16) -> i64 {
    let mut res: i64 = 0;
    let name_lang = match r.platform_id {
        TT_PLATFORM_MICROSOFT => {
            res += 5;
            match r.encoding_id {
                0 | 1 => r.language_id, /* TT_MS_ID_SYMBOL_CS, TT_MS_ID_UNICODE_CS */
                _ => return 0,
            }
        }
        TT_PLATFORM_MACINTOSH => {
            if mac_code_page(r).is_null() {
                return 0;
            }
            match mac_langid(r.language_id) {
                Some(l) => l,
                None => return 0,
            }
        }
        TT_PLATFORM_APPLE_UNICODE => {
            res += 2;
            match r.encoding_id {
                0 | 2 | 3 => match mac_langid(r.language_id) {
                    Some(l) => l,
                    None => return 0,
                },
                _ => return 0,
            }
        }
        _ => return 0,
    };
    if name_lang == lang {
        res += 30;
    } else if sys::primarylangid(name_lang) == sys::primarylangid(lang) {
        res += 20;
    } else if name_lang == ENGLISH {
        res += 10;
    } else if lang == NEUTRAL {
        res += 5 * (0x100000 - name_lang as i64);
    }
    res
}

/// copy_name_table_string
fn copy_string(r: &NameRecord) -> Option<Vec<u16>> {
    match r.platform_id {
        TT_PLATFORM_APPLE_UNICODE | TT_PLATFORM_MICROSOFT => Some(
            r.string
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_be_bytes(*c))
                .collect(),
        ),
        TT_PLATFORM_MACINTOSH => {
            let cp = mac_code_page(r);
            if cp.is_null() {
                return None;
            }
            Some(mbtowc(cp, r.string))
        }
        _ => None,
    }
}

pub(crate) fn mbtowc(cp: *mut sys::CPTABLEINFO, s: &[u8]) -> Vec<u16> {
    let mut out = vec![0u16; s.len() + 1];
    let n = unsafe {
        sys::win32u_mbtowc(
            cp,
            out.as_mut_ptr(),
            out.len() as u32,
            s.as_ptr() as *const _,
            s.len() as u32,
        )
    };
    out.truncate(n as usize);
    out
}

/// towstr: an ANSI string to UTF-16 with the ANSI code page.
pub fn towstr(s: &str) -> Vec<u16> {
    let bytes: Vec<u8> = s.chars().map(|c| c as u32 as u8).collect();
    mbtowc(std::ptr::addr_of_mut!(sys::ansi_cp), &bytes)
}

/// get_face_name: the best name record for a name id and language.
pub fn face_name_w(face: &SfntFace, name_id: u16, lang: u16) -> Option<Vec<u16>> {
    let table = face.table(b"name")?;
    let records = name_records(table);
    let mut best: Option<(i64, usize)> = None;
    for (i, r) in records.iter().enumerate() {
        if r.name_id != name_id {
            continue;
        }
        let res = match_language(r, lang);
        if res > best.map(|b| b.0).unwrap_or(0) {
            best = Some((res, i));
        }
    }
    let (_, i) = best?;
    let s = copy_string(&records[i])?;
    ftrace!(
        "name {} found platform {} lang {:04x} {}",
        name_id,
        records[i].platform_id,
        records[i].language_id,
        String::from_utf16_lossy(&s)
    );
    Some(s)
}

/// The name as a Rust string, decoded without code page tables (for logic, not output).
pub fn face_name(face: &SfntFace, name_id: u16, lang: u16) -> Option<String> {
    let table = face.table(b"name")?;
    let records = name_records(table);
    let best = records
        .iter()
        .filter(|r| {
            r.name_id == name_id
                && (r.platform_id == TT_PLATFORM_MICROSOFT
                    || r.platform_id == TT_PLATFORM_APPLE_UNICODE)
        })
        .max_by_key(|r| {
            (r.language_id == lang) as u8 * 2 + (r.platform_id == TT_PLATFORM_MICROSOFT) as u8
        })
        .map(|r| {
            String::from_utf16_lossy(
                &r.string
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_be_bytes(*c))
                    .collect::<Vec<_>>(),
            )
        });
    best.or_else(|| {
        records
            .iter()
            .find(|r| {
                r.name_id == name_id && r.platform_id == TT_PLATFORM_MACINTOSH && r.encoding_id == 0
            })
            .map(|r| r.string.iter().map(|&b| b as char).collect())
    })
}

/// A malloc'ed, NUL-terminated copy that win32u may free().
pub fn to_malloc_w(s: &[u16]) -> *mut u16 {
    unsafe {
        let p = sys::malloc((s.len() + 1) * 2) as *mut u16;
        if !p.is_null() {
            std::ptr::copy_nonoverlapping(s.as_ptr(), p, s.len());
            *p.add(s.len()) = 0;
        }
        p
    }
}

pub fn with_nul(s: &[u16]) -> Vec<u16> {
    let mut v = s.to_vec();
    v.push(0);
    v
}

/// Length of a NUL-terminated UTF-16 string.
///
/// # Safety
///
/// `p` must be NULL or point to a NUL-terminated UTF-16 string.
pub unsafe fn wstrlen(p: *const u16) -> usize {
    if p.is_null() {
        return 0;
    }
    let mut n = 0;
    while *p.add(n) != 0 {
        n += 1;
    }
    n
}

pub fn eq_ignore_case(a: &[u16], b: &[u16]) -> bool {
    let fold = |c: u16| {
        char::from_u32(c as u32)
            .map(|ch| ch.to_lowercase().next().unwrap_or(ch) as u32)
            .unwrap_or(c as u32)
    };
    a.len() == b.len() && a.iter().zip(b).all(|(&x, &y)| fold(x) == fold(y))
}
