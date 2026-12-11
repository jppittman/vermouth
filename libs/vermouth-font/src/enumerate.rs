//! Adding fonts to win32u's face list: AddFontToList, unix_face_create and
//! the system font enumeration (CoreText on macOS, font directories elsewhere).

use crate::consts::*;
use crate::face::{FontData, SfntFace};
use crate::fnt::FntFace;
use crate::names::{eq_ignore_case, face_name_w, towstr, with_nul};
use crate::sys::{self, opentype_name, FONTSIGNATURE};
use std::ffi::{c_void, CStr, CString};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

static mut SYSTEM_LCID: u32 = 0x409;

pub fn init_system_lcid() {
    unsafe { SYSTEM_LCID = sys::vermouth_font_system_lcid() };
}

pub fn system_langid() -> u16 {
    unsafe { SYSTEM_LCID as u16 }
}

struct UnixFace {
    scalable: bool,
    num_faces: u32,
    family_name: Option<Vec<u16>>,
    second_name: Option<Vec<u16>>,
    style_name: Option<Vec<u16>>,
    full_name: Option<Vec<u16>>,
    ntm_flags: u32,
    weight: u32,
    font_version: u32,
    fs: FONTSIGNATURE,
    size: sys::bitmap_font_size,
}

#[derive(Default)]
struct FamilyNamesData {
    primary_langid: u16,
    family_name: Option<opentype_name>,
    second_name: Option<opentype_name>,
    primary_seen: bool,
    english_seen: bool,
}

unsafe extern "C" fn search_family_names_callback(
    langid: u16,
    name: *mut opentype_name,
    user: *mut c_void,
) -> i32 {
    let data = &mut *(user as *mut FamilyNamesData);
    let name = *name;
    let english = sys::makelangid(LANG_ENGLISH, SUBLANG_DEFAULT);
    if langid == english {
        data.english_seen = true;
        if data.primary_langid == langid {
            data.primary_seen = true;
        }
        if data.family_name.is_none() {
            data.family_name = Some(name);
        } else if data.primary_langid != langid {
            data.second_name = Some(name);
        }
    } else if data.primary_langid == langid {
        data.primary_seen = true;
        if data.family_name.is_some() {
            data.second_name = data.family_name;
        }
        data.family_name = Some(name);
    } else if data.second_name.is_none() {
        data.second_name = Some(name);
    }
    (data.family_name.is_some()
        && data.second_name.is_some()
        && data.primary_seen
        && data.english_seen) as i32
}

#[derive(Default)]
struct FaceNameData {
    primary_langid: u16,
    face_name: Option<opentype_name>,
}

unsafe extern "C" fn search_face_name_callback(
    langid: u16,
    name: *mut opentype_name,
    user: *mut c_void,
) -> i32 {
    let data = &mut *(user as *mut FaceNameData);
    if langid == data.primary_langid
        || (langid == sys::makelangid(LANG_ENGLISH, SUBLANG_DEFAULT) && data.face_name.is_none())
    {
        data.face_name = Some(*name);
    }
    (langid == data.primary_langid) as i32
}

/// decode_opentype_name. A missing name decodes to an empty string, like
/// the C code; only an unknown code page gives None.
fn decode_opentype_name(name: Option<opentype_name>) -> Option<Vec<u16>> {
    let name = name.unwrap_or(opentype_name {
        codepage: 0,
        length: 0,
        bytes: std::ptr::null(),
    });
    let bytes: &[u8] = if name.bytes.is_null() {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(name.bytes as *const u8, name.length as usize) }
    };
    let mut out: Vec<u16> = if name.codepage == 0 {
        bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes(*c))
            .collect()
    } else {
        let cp = unsafe { sys::get_cptable(name.codepage as u16) };
        if cp.is_null() {
            return None;
        }
        crate::names::mbtowc(cp, bytes)
    };
    if out.len() >= 511 {
        fwarn!("Truncated font name {}", String::from_utf16_lossy(&out));
        out.truncate(511);
    }
    Some(out)
}

fn fontsig_for_charset(charset: u8) -> u32 {
    match charset {
        ANSI_CHARSET => FS_LATIN1,
        EASTEUROPE_CHARSET => FS_LATIN2,
        RUSSIAN_CHARSET => FS_CYRILLIC,
        GREEK_CHARSET => FS_GREEK,
        TURKISH_CHARSET => FS_TURKISH,
        HEBREW_CHARSET => FS_HEBREW,
        ARABIC_CHARSET => FS_ARABIC,
        BALTIC_CHARSET => FS_BALTIC,
        VIETNAMESE_CHARSET => FS_VIETNAMESE,
        THAI_CHARSET => FS_THAI,
        SHIFTJIS_CHARSET => FS_JISJAPAN,
        GB2312_CHARSET => FS_CHINESESIMP,
        HANGEUL_CHARSET => FS_WANSUNG,
        CHINESEBIG5_CHARSET => FS_CHINESETRAD,
        JOHAB_CHARSET => FS_JOHAB,
        SYMBOL_CHARSET => FS_SYMBOL,
        _ => 0,
    }
}

/// get_fontsig for a bitmap face.
pub fn fnt_fontsig(f: &FntFace) -> FONTSIGNATURE {
    let mut fs = FONTSIGNATURE::default();
    fs.fsCsb[0] = fontsig_for_charset(f.header.charset);
    if fs.fsCsb[0] == 0 && f.encoding() == crate::face::Encoding::AppleRoman {
        fs.fsCsb[0] |= FS_LATIN1;
    }
    fs
}

/// get_fontsig for an sfnt face.
pub fn sfnt_fontsig(f: &SfntFace) -> FONTSIGNATURE {
    use crate::face::Encoding;
    let mut fs = FONTSIGNATURE::default();
    if let Some(os2) = &f.os2 {
        fs.fsUsb = os2.ul_unicode_range;
        if os2.version == 0 {
            fs.fsCsb[0] = if os2.us_first_char_index >= 0xf000 && os2.us_first_char_index < 0xf100 {
                FS_SYMBOL
            } else {
                FS_LATIN1
            };
        } else {
            fs.fsCsb = os2.ul_code_page_range;
        }
    }
    if fs.fsCsb[0] == 0 {
        if f.has_charmap_encoding(Encoding::Unicode) || f.has_charmap_encoding(Encoding::AppleRoman)
        {
            fs.fsCsb[0] |= FS_LATIN1;
        }
        if f.has_charmap_encoding(Encoding::MsSymbol) {
            fs.fsCsb[0] |= FS_SYMBOL;
        }
    }
    fs
}

/// get_ntm_flags for a bitmap face.
pub fn fnt_ntm_flags(f: &FntFace) -> u32 {
    let mut flags = 0;
    if f.header.italic != 0 {
        flags |= NTM_ITALIC;
    }
    if f.header.weight >= 800 || f.header.weight as u32 > FW_NORMAL {
        flags |= NTM_BOLD;
    }
    if flags == 0 {
        flags = NTM_REGULAR;
    }
    flags
}

/// get_ntm_flags for an sfnt face.
pub fn sfnt_ntm_flags(f: &SfntFace) -> u32 {
    let (italic, bold) = f.style_flags();
    let mut flags = 0;
    if italic {
        flags |= NTM_ITALIC;
    }
    if bold {
        flags |= NTM_BOLD;
    }
    if flags == 0 {
        flags = NTM_REGULAR;
    }
    if f.table(b"CFF ").is_some() {
        flags |= NTM_PS_OPENTYPE;
    }
    flags
}

/// get_bitmap_size
pub fn fnt_bitmap_size(f: &FntFace) -> sys::bitmap_font_size {
    let mut size = sys::bitmap_font_size {
        height: f.size.height as i32,
        width: f.size.width as i32,
        size: f.size.size as i32,
        x_ppem: f.size.x_ppem as i32,
        y_ppem: f.size.y_ppem as i32,
        internal_leading: f.header.internal_leading as i32,
    };
    let h = &f.header;
    if h.external_leading > 0 && size.height == (h.pixel_height + h.external_leading) as i32 {
        size.height = h.pixel_height as i32;
    }
    size
}

fn unix_face_create(data: &[u8], face_index: u32, flags: u32) -> Option<UnixFace> {
    let mut face_count = 0u32;
    let mut ttc = std::ptr::null();
    let mut tt_name = std::ptr::null();
    let mut version = 0u32;
    let mut fs = FONTSIGNATURE::default();
    let mut ntm_flags = 0u32;
    let mut weight = 0u32;
    let (ptr, len) = (data.as_ptr() as *const c_void, data.len());

    let face = if unsafe {
        sys::opentype_get_ttc_sfnt_v1(ptr, len, face_index, &mut face_count, &mut ttc) != 0
            && sys::opentype_get_tt_name_v0(ptr, len, ttc, &mut tt_name) != 0
            && sys::opentype_get_properties(
                ptr,
                len,
                ttc,
                &mut version,
                &mut fs,
                &mut ntm_flags,
                &mut weight,
            ) != 0
    } {
        let primary = system_langid();
        let mut family = FamilyNamesData {
            primary_langid: primary,
            ..Default::default()
        };
        let mut style = FaceNameData {
            primary_langid: primary,
            ..Default::default()
        };
        let mut full = FaceNameData {
            primary_langid: primary,
            ..Default::default()
        };
        unsafe {
            sys::opentype_enum_family_names(
                tt_name,
                Some(search_family_names_callback),
                &mut family as *mut _ as *mut c_void,
            );
            sys::opentype_enum_style_names(
                tt_name,
                Some(search_face_name_callback),
                &mut style as *mut _ as *mut c_void,
            );
            sys::opentype_enum_full_names(
                tt_name,
                Some(search_face_name_callback),
                &mut full as *mut _ as *mut c_void,
            );
        }
        let mut uf = UnixFace {
            scalable: true,
            num_faces: face_count,
            family_name: decode_opentype_name(family.family_name),
            second_name: decode_opentype_name(family.second_name),
            style_name: decode_opentype_name(style.face_name),
            full_name: decode_opentype_name(full.face_name),
            ntm_flags,
            weight,
            font_version: version,
            fs,
            size: Default::default(),
        };
        ftrace!(
            "parsed font names family_name {:?}, second_name {:?}, full_name {:?}, style_name {:?}",
            uf.family_name.as_deref().map(String::from_utf16_lossy),
            uf.second_name.as_deref().map(String::from_utf16_lossy),
            uf.full_name.as_deref().map(String::from_utf16_lossy),
            uf.style_name.as_deref().map(String::from_utf16_lossy)
        );
        if uf.full_name.is_none() {
            if let (Some(f), Some(s)) = (&uf.family_name, &uf.style_name) {
                let mut n = f.clone();
                n.push(b' ' as u16);
                n.extend_from_slice(s);
                fwarn!(
                    "full name not found, using {} instead",
                    String::from_utf16_lossy(&n)
                );
                uf.full_name = Some(n);
            }
        }
        uf
    } else if let Some(sf) = SfntFace::open(
        unsafe { std::mem::transmute::<&[u8], &'static [u8]>(data) },
        face_index,
    ) {
        /* opentype.c rejected it but it is still an sfnt: take what the face itself says */
        fwarn!("unable to parse font, falling back to the sfnt loader");
        let lang = system_langid();
        let family_for = |lang: u16| {
            face_name_w(&sf, 1, lang).unwrap_or_else(|| towstr(sf.family_name().unwrap_or("")))
        };
        let family = family_for(lang);
        let mut second = Some(family_for(sys::makelangid(LANG_ENGLISH, SUBLANG_DEFAULT)));
        if second.as_ref().is_some_and(|s| eq_ignore_case(&family, s)) {
            second = Some(family_for(sys::makelangid(LANG_NEUTRAL, SUBLANG_NEUTRAL)));
            if second.as_ref().is_some_and(|s| eq_ignore_case(&family, s)) {
                second = None;
            }
        }
        let style = face_name_w(&sf, 2, lang).unwrap_or_else(|| {
            towstr(
                &crate::names::face_name(&sf, 2, crate::names::ENGLISH)
                    .unwrap_or_else(|| "Regular".into()),
            )
        });
        let full = face_name_w(&sf, 4, lang).unwrap_or_else(|| {
            let mut n = family.clone();
            n.push(b' ' as u16);
            n.extend_from_slice(&style);
            n
        });
        let ntm = sfnt_ntm_flags(&sf);
        let num_faces = if data.get(0..4) == Some(b"ttcf") {
            data.get(8..12)
                .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
                .unwrap_or(1)
        } else {
            1
        };
        UnixFace {
            scalable: true,
            num_faces,
            family_name: Some(family),
            second_name: second,
            style_name: Some(style),
            full_name: Some(full),
            ntm_flags: ntm,
            weight: sf.os2.as_ref().map(|o| o.us_weight_class as u32).unwrap_or(
                if ntm & NTM_BOLD != 0 {
                    FW_BOLD
                } else {
                    FW_NORMAL
                },
            ),
            font_version: sf.head.font_revision as u32,
            fs: sfnt_fontsig(&sf),
            size: Default::default(),
        }
    } else {
        let data: &'static [u8] = unsafe { std::mem::transmute::<&[u8], &'static [u8]>(data) };
        let fnt = if flags & ADDFONT_ALLOW_BITMAP != 0 {
            FntFace::open(data, face_index)
        } else {
            None
        };
        let Some(fnt) = fnt else {
            fwarn!("unable to parse font, ignoring it");
            return None;
        };
        fwarn!("unable to parse font, using the bitmap font loader");
        let family = towstr(&fnt.family_name);
        let style = towstr(&fnt.style_name);
        let mut full = family.clone();
        full.push(b' ' as u16);
        full.extend_from_slice(&style);
        fwarn!(
            "full name not found, using {} instead",
            String::from_utf16_lossy(&full)
        );
        let ntm = fnt_ntm_flags(&fnt);
        UnixFace {
            scalable: false,
            num_faces: fnt.num_faces,
            family_name: Some(family),
            second_name: None, /* the English and neutral names are the family name again */
            style_name: Some(style),
            full_name: Some(full),
            ntm_flags: ntm,
            weight: if ntm & NTM_BOLD != 0 {
                FW_BOLD
            } else {
                FW_NORMAL
            },
            font_version: 0,
            fs: fnt_fontsig(&fnt),
            size: fnt_bitmap_size(&fnt),
        }
    };

    /* CROSSOVER HACK - bug 4862: these crash native gdiplus */
    let family = face.family_name.clone().unwrap_or_default();
    let is = |s: &str| family == s.encode_utf16().collect::<Vec<_>>();
    if is("AR PL ZenKai Uni") || is("Samyak Oriya") {
        ftrace!("Skipping {}", String::from_utf16_lossy(&family));
        return None;
    }
    /* Ignore Apple's Symbol font */
    if face.scalable
        && eq_ignore_case(&family, &"symbol".encode_utf16().collect::<Vec<_>>())
        && face.fs.fsCsb[0] & 0x8000_0000 == 0
    {
        ftrace!("Skipping Apple's Symbol font");
        return None;
    }
    Some(face)
}

/// add_unix_face: returns the number of faces added and the face count of the file.
unsafe fn add_unix_face(
    unix_name: Option<&CStr>,
    file: *const u16,
    data_ptr: *mut c_void,
    data_size: usize,
    face_index: u32,
    flags: u32,
) -> (i32, u32) {
    let temp;
    let data: &[u8] = match unix_name {
        Some(name) => {
            let path = Path::new(std::ffi::OsStr::from_bytes(name.to_bytes()));
            match FontData::temporary(path) {
                Some(d) => {
                    temp = d;
                    temp.bytes()
                }
                None => return (0, 0),
            }
        }
        None => {
            if data_ptr.is_null() {
                return (0, 0);
            }
            std::slice::from_raw_parts(data_ptr as *const u8, data_size)
        }
    };
    let Some(face) = unix_face_create(data, face_index, flags) else {
        return (0, 0);
    };
    let Some(family) = face.family_name.as_ref() else {
        return (0, face.num_faces);
    };
    if family.first() == Some(&(b'.' as u16)) {
        ftrace!(
            "Ignoring {:?} since its family name begins with a dot",
            unix_name
        );
        return (0, 0);
    }
    let family = with_nul(family);
    let second = face.second_name.as_deref().map(with_nul);
    let style = face.style_name.as_deref().map(with_nul);
    let full = face.full_name.as_deref().map(with_nul);
    let p = |v: &Option<Vec<u16>>| v.as_ref().map(|v| v.as_ptr()).unwrap_or(std::ptr::null());
    let size = if face.scalable {
        std::ptr::null()
    } else {
        &face.size as *const _
    };
    let ret = sys::add_gdi_face(
        family.as_ptr(),
        p(&second),
        p(&style),
        p(&full),
        file,
        data_ptr,
        data_size as _,
        face_index,
        face.fs,
        face.ntm_flags,
        face.weight,
        face.font_version,
        flags,
        size,
    );
    ftrace!(
        "fsCsb = {:08x} {:08x}/{:08x} {:08x} {:08x} {:08x}",
        face.fs.fsCsb[0],
        face.fs.fsCsb[1],
        face.fs.fsUsb[0],
        face.fs.fsUsb[1],
        face.fs.fsUsb[2],
        face.fs.fsUsb[3]
    );
    (ret, face.num_faces)
}

/// AddFontToList
///
/// # Safety
///
/// `dos_name` must be NULL or a NUL-terminated UTF-16 string, and
/// `data_ptr` must be NULL or valid for reads of `data_size` bytes.
pub unsafe fn add_font_to_list(
    dos_name: *const u16,
    unix_name: Option<&CStr>,
    data_ptr: *mut c_void,
    data_size: usize,
    flags: u32,
) -> i32 {
    let mut filename: *mut u16 = std::ptr::null_mut();
    let mut dos_name = dos_name;
    if dos_name.is_null() {
        if let Some(u) = unix_name {
            if sys::ntdll_get_dos_file_name(u.as_ptr(), &mut filename, FILE_OPEN) == 0 {
                dos_name = filename;
            }
        }
    }
    let mut ret = 0;
    let mut face_index = 0u32;
    loop {
        let (added, num_faces) =
            add_unix_face(unix_name, dos_name, data_ptr, data_size, face_index, flags);
        ret += added;
        face_index += 1;
        if num_faces <= face_index {
            break;
        }
    }
    sys::free(filename as *mut c_void);
    ret
}

fn add_font_path(path: &Path, flags: u32) {
    if let Ok(c) = CString::new(path.as_os_str().as_bytes()) {
        ftrace!("font file {}", path.display());
        unsafe { add_font_to_list(std::ptr::null(), Some(&c), std::ptr::null_mut(), 0, flags) };
    }
}

fn is_type1(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        e.eq_ignore_ascii_case("pfa")
            || e.eq_ignore_ascii_case("pfb")
            || e.eq_ignore_ascii_case("afm")
    })
}

/// freetype_load_fonts
pub fn load_system_fonts() {
    #[cfg(target_os = "macos")]
    {
        for path in coretext::font_files() {
            add_font_path(&path, ADDFONT_EXTERNAL_FONT);
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let mut dirs: Vec<std::path::PathBuf> = Vec::new();
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        match std::env::var_os("XDG_DATA_HOME") {
            Some(d) => dirs.push(Path::new(&d).join("fonts")),
            None => dirs.extend(home.as_ref().map(|h| h.join(".local/share/fonts"))),
        }
        dirs.extend(home.as_ref().map(|h| h.join(".fonts")));
        let data_dirs =
            std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
        dirs.extend(
            data_dirs
                .split(':')
                .filter(|s| !s.is_empty())
                .map(|d| Path::new(d).join("fonts")),
        );
        let mut seen = std::collections::HashSet::new();
        for dir in dirs {
            scan_dir(&dir, &mut seen, 0);
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn scan_dir(dir: &Path, seen: &mut std::collections::HashSet<std::path::PathBuf>, depth: u32) {
    let Ok(canon) = dir.canonicalize() else {
        return;
    };
    if depth > 16 || !seen.insert(canon) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for p in paths {
        if p.is_dir() {
            scan_dir(&p, seen, depth + 1);
        } else if !is_type1(&p) {
            add_font_path(&p, ADDFONT_EXTERNAL_FONT);
        }
    }
}

#[cfg(target_os = "macos")]
mod coretext {
    //! load_mac_fonts: every font file CoreText knows, without Type 1 files.
    use std::ffi::c_void;
    use std::path::PathBuf;

    type CFTypeRef = *const c_void;
    type CFIndex = isize;
    #[repr(C)]
    struct CFDictionaryCallBacks([usize; 6]);

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFBooleanTrue: CFTypeRef;
        static kCFTypeDictionaryKeyCallBacks: CFDictionaryCallBacks;
        static kCFTypeDictionaryValueCallBacks: CFDictionaryCallBacks;
        fn CFDictionaryCreate(
            alloc: CFTypeRef,
            keys: *const CFTypeRef,
            values: *const CFTypeRef,
            n: CFIndex,
            kcb: *const CFDictionaryCallBacks,
            vcb: *const CFDictionaryCallBacks,
        ) -> CFTypeRef;
        fn CFArrayGetCount(a: CFTypeRef) -> CFIndex;
        fn CFArrayGetValueAtIndex(a: CFTypeRef, i: CFIndex) -> CFTypeRef;
        fn CFURLGetFileSystemRepresentation(
            url: CFTypeRef,
            resolve: u8,
            buf: *mut u8,
            len: CFIndex,
        ) -> u8;
        fn CFRelease(o: CFTypeRef);
    }
    #[link(name = "CoreText", kind = "framework")]
    extern "C" {
        static kCTFontCollectionRemoveDuplicatesOption: CFTypeRef;
        static kCTFontURLAttribute: CFTypeRef;
        fn CTFontCollectionCreateFromAvailableFonts(options: CFTypeRef) -> CFTypeRef;
        fn CTFontCollectionCreateMatchingFontDescriptors(c: CFTypeRef) -> CFTypeRef;
        fn CTFontDescriptorCopyAttribute(d: CFTypeRef, attr: CFTypeRef) -> CFTypeRef;
    }

    pub fn font_files() -> Vec<PathBuf> {
        let mut out = std::collections::BTreeSet::new();
        unsafe {
            let key = kCTFontCollectionRemoveDuplicatesOption;
            let value = kCFBooleanTrue;
            let options = CFDictionaryCreate(
                std::ptr::null(),
                &key,
                &value,
                1,
                &kCFTypeDictionaryKeyCallBacks,
                &kCFTypeDictionaryValueCallBacks,
            );
            let col = CTFontCollectionCreateFromAvailableFonts(options);
            if !options.is_null() {
                CFRelease(options);
            }
            if col.is_null() {
                fwarn!("CTFontCollectionCreateFromAvailableFonts failed");
                return Vec::new();
            }
            let descs = CTFontCollectionCreateMatchingFontDescriptors(col);
            CFRelease(col);
            if descs.is_null() {
                fwarn!("CTFontCollectionCreateMatchingFontDescriptors failed");
                return Vec::new();
            }
            let mut buf = vec![0u8; 4096];
            for i in 0..CFArrayGetCount(descs) {
                let url = CTFontDescriptorCopyAttribute(
                    CFArrayGetValueAtIndex(descs, i),
                    kCTFontURLAttribute,
                );
                if url.is_null() {
                    continue;
                }
                if CFURLGetFileSystemRepresentation(url, 1, buf.as_mut_ptr(), buf.len() as CFIndex)
                    != 0
                {
                    let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
                    use std::os::unix::ffi::OsStrExt;
                    let p = PathBuf::from(std::ffi::OsStr::from_bytes(&buf[..len]));
                    if !super::is_type1(&p) {
                        out.insert(p);
                    }
                }
                CFRelease(url);
            }
            CFRelease(descs);
        }
        out.into_iter().collect()
    }
}
