//! Wine debug channel output (the `font` channel), through a C shim because
//! Wine's debug macros are C preprocessor code.

use crate::sys;
use std::ffi::CString;

pub const FIXME: i32 = 0;
pub const ERR: i32 = 1;
pub const WARN: i32 = 2;
pub const TRACE: i32 = 3;

pub fn enabled(level: i32) -> bool {
    unsafe { sys::vermouth_font_debug_on(level) != 0 }
}

pub fn emit(level: i32, msg: String) {
    let msg = CString::new(msg.replace('\0', "\\0")).unwrap_or_default();
    unsafe { sys::vermouth_font_debug(level, msg.as_ptr()) }
}

macro_rules! ftrace {
    ($($arg:tt)*) => { if $crate::debug::enabled($crate::debug::TRACE) { $crate::debug::emit($crate::debug::TRACE, format!($($arg)*)) } };
}
macro_rules! fwarn {
    ($($arg:tt)*) => { if $crate::debug::enabled($crate::debug::WARN) { $crate::debug::emit($crate::debug::WARN, format!($($arg)*)) } };
}
macro_rules! ffixme {
    ($($arg:tt)*) => { if $crate::debug::enabled($crate::debug::FIXME) { $crate::debug::emit($crate::debug::FIXME, format!($($arg)*)) } };
}
macro_rules! ferr {
    ($($arg:tt)*) => { if $crate::debug::enabled($crate::debug::ERR) { $crate::debug::emit($crate::debug::ERR, format!($($arg)*)) } };
}
#[allow(unused_imports)]
pub(crate) use {ferr, ffixme, ftrace, fwarn};
