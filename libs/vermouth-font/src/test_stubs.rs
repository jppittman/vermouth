//! Stand-ins for the win32u symbols, so unit tests link without Wine.
#![allow(clippy::missing_safety_doc)]
use std::ffi::c_char;

#[no_mangle]
pub extern "C" fn vermouth_font_debug_on(_: i32) -> i32 {
    0
}
#[no_mangle]
pub extern "C" fn vermouth_font_debug(_: i32, _: *const c_char) {}
#[no_mangle]
pub extern "C" fn vermouth_font_system_lcid() -> u32 {
    0x409
}

/* win32u and ntdll symbols the backend calls; tests never reach them */
use crate::sys::*;
use std::ffi::c_void;
#[no_mangle]
pub static mut ansi_cp: CPTABLEINFO = unsafe { std::mem::zeroed() };
#[no_mangle]
pub extern "C" fn get_cptable(_: WORD) -> *mut CPTABLEINFO {
    std::ptr::null_mut()
}
/// Latin-1 stand-in.
#[no_mangle]
pub unsafe extern "C" fn win32u_mbtowc(
    _: *mut CPTABLEINFO,
    dst: *mut WCHAR,
    dstlen: DWORD,
    src: *const c_char,
    srclen: DWORD,
) -> DWORD {
    let n = dstlen.min(srclen);
    for i in 0..n as usize {
        *dst.add(i) = *src.add(i) as u8 as u16;
    }
    n
}
#[no_mangle]
pub unsafe extern "C" fn win32u_wctomb(
    _: *mut CPTABLEINFO,
    dst: *mut c_char,
    dstlen: DWORD,
    src: *const WCHAR,
    srclen: DWORD,
) -> DWORD {
    let n = dstlen.min(srclen);
    for i in 0..n as usize {
        *dst.add(i) = *src.add(i) as u8 as c_char;
    }
    n
}
#[no_mangle]
pub extern "C" fn ntdll_get_unix_file_name(
    _: *const WCHAR,
    _: *mut *mut c_char,
    _: UINT,
) -> NTSTATUS {
    -1
}
#[no_mangle]
pub extern "C" fn ntdll_get_dos_file_name(
    _: *const c_char,
    _: *mut *mut WCHAR,
    _: UINT,
) -> NTSTATUS {
    -1
}
#[no_mangle]
pub extern "C" fn add_gdi_face(
    _: *const WCHAR,
    _: *const WCHAR,
    _: *const WCHAR,
    _: *const WCHAR,
    _: *const WCHAR,
    _: *mut c_void,
    _: SIZE_T,
    _: UINT,
    _: FONTSIGNATURE,
    _: DWORD,
    _: DWORD,
    _: DWORD,
    _: DWORD,
    _: *const bitmap_font_size,
) -> i32 {
    0
}
#[no_mangle]
pub extern "C" fn opentype_get_ttc_sfnt_v1(
    _: *const c_void,
    _: usize,
    _: DWORD,
    _: *mut DWORD,
    _: *mut *const ttc_sfnt_v1,
) -> BOOL {
    0
}
#[no_mangle]
pub extern "C" fn opentype_get_tt_name_v0(
    _: *const c_void,
    _: usize,
    _: *const ttc_sfnt_v1,
    _: *mut *const tt_name_v0,
) -> BOOL {
    0
}
#[no_mangle]
pub extern "C" fn opentype_get_properties(
    _: *const c_void,
    _: usize,
    _: *const ttc_sfnt_v1,
    _: *mut DWORD,
    _: *mut FONTSIGNATURE,
    _: *mut DWORD,
    _: *mut UINT,
) -> BOOL {
    0
}
#[no_mangle]
pub extern "C" fn opentype_enum_family_names(
    _: *const tt_name_v0,
    _: opentype_enum_names_cb,
    _: *mut c_void,
) -> BOOL {
    0
}
#[no_mangle]
pub extern "C" fn opentype_enum_style_names(
    _: *const tt_name_v0,
    _: opentype_enum_names_cb,
    _: *mut c_void,
) -> BOOL {
    0
}
#[no_mangle]
pub extern "C" fn opentype_enum_full_names(
    _: *const tt_name_v0,
    _: opentype_enum_names_cb,
    _: *mut c_void,
) -> BOOL {
    0
}
