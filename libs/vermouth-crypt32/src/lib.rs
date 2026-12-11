//! vermouth-crypt32: crypt32's unix-call backend in Rust, replacing GnuTLS
//! (PFX import) and the C root certificate loader.
//!
//! dlls/crypt32/unixlib.c routes each `enum unix_funcs` call to the
//! `vermouth_crypt32_*` function of the same name. Arguments are the
//! parameter structs from crypt32_private.h (via bindgen). WoW64 callers are
//! thunked to the 64-bit layout before they reach us.
//!
//! An open PFX is a `Box<pfx::Store>` whose address is the
//! `cert_store_data_t` handle. All unsafe code is in this file.

mod pfx;
mod roots;
mod sys;

use std::collections::VecDeque;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Mutex;

use crate::sys::*;

#[allow(clippy::upper_case_acronyms)]
type NTSTATUS = i32;
const STATUS_SUCCESS: NTSTATUS = 0;
const STATUS_NO_MORE_ENTRIES: NTSTATUS = 0x8000_001a_u32 as i32;
const STATUS_BUFFER_TOO_SMALL: NTSTATUS = 0xc000_0023_u32 as i32;
const STATUS_INVALID_PARAMETER: NTSTATUS = 0xc000_000d_u32 as i32;
const STATUS_INTERNAL_ERROR: NTSTATUS = 0xc000_00e5_u32 as i32;

const RSA_MAGIC_KEY: u32 = u32::from_le_bytes(*b"RSA2");

/// Runs an entry point, turning a panic into STATUS_INTERNAL_ERROR rather
/// than unwinding into C.
fn guard(f: impl FnOnce() -> NTSTATUS) -> NTSTATUS {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(STATUS_INTERNAL_ERROR)
}

macro_rules! entry {
    ($name:ident, |$args:ident: $ty:ty| $body:expr) => {
        /// A crypt32 unix-call entry point (see dlls/crypt32/unixlib.c).
        ///
        /// # Safety
        ///
        /// `args` must point to the parameter struct crypt32_private.h
        /// defines for this call, with valid buffer pointers.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name(args: *mut c_void) -> NTSTATUS {
            #[allow(unused_unsafe)]
            guard(|| unsafe {
                let $args = &mut *(args as *mut $ty);
                $body
            })
        }
    };
}

/// A NUL-terminated UTF-16 string, or None for NULL.
unsafe fn wide(p: *const u16) -> Option<String> {
    if p.is_null() {
        return None;
    }
    let mut len = 0;
    while unsafe { *p.add(len) } != 0 {
        len += 1;
    }
    Some(String::from_utf16_lossy(unsafe {
        std::slice::from_raw_parts(p, len)
    }))
}

/// Writes `size` to `*buf_size` and reports whether `buf` can hold it.
unsafe fn check_buf(buf: *mut c_void, buf_size: *mut u32, size: usize) -> bool {
    let fits = !buf.is_null() && unsafe { *buf_size } as usize >= size;
    if !fits {
        unsafe { *buf_size = size as u32 };
    }
    fits
}

unsafe fn store<'a>(data: cert_store_data_t) -> &'a pfx::Store {
    unsafe { &*(data as usize as *const pfx::Store) }
}

/// Nothing to set up: there is no library to load.
#[unsafe(no_mangle)]
pub extern "C" fn vermouth_crypt32_process_attach(_args: *mut c_void) -> NTSTATUS {
    STATUS_SUCCESS
}

#[unsafe(no_mangle)]
pub extern "C" fn vermouth_crypt32_process_detach(_args: *mut c_void) -> NTSTATUS {
    STATUS_SUCCESS
}

entry!(
    vermouth_crypt32_open_cert_store,
    |p: open_cert_store_params| {
        let blob = &*p.pfx;
        let data = if blob.pbData.is_null() {
            &[][..]
        } else {
            std::slice::from_raw_parts(blob.pbData, blob.cbData as usize)
        };
        let password = wide(p.password).unwrap_or_default();
        match pfx::open(data, &password) {
            Ok(s) => {
                *p.data_ret = Box::into_raw(Box::new(s)) as usize as cert_store_data_t;
                STATUS_SUCCESS
            }
            Err(_) => STATUS_INVALID_PARAMETER,
        }
    }
);

entry!(
    vermouth_crypt32_import_store_key,
    |p: import_store_key_params| {
        let key = &store(p.data).key;
        let bits = key.bits();
        let head = size_of::<BLOBHEADER>() + size_of::<RSAPUBKEY>();
        let body = pfx::blob_body_size(bits);
        if !check_buf(p.buf, p.buf_size, head + body) {
            return STATUS_BUFFER_TOO_SMALL;
        }
        let Some(pubexp) = pfx::pubexp(key) else {
            return STATUS_INVALID_PARAMETER;
        };
        let out = std::slice::from_raw_parts_mut(p.buf as *mut u8, head + body);
        if !pfx::write_blob_body(key, &mut out[head..]) {
            return STATUS_INVALID_PARAMETER;
        }
        let hdr = p.buf as *mut BLOBHEADER;
        hdr.write_unaligned(BLOBHEADER {
            bType: PRIVATEKEYBLOB as u8,
            bVersion: CUR_BLOB_VERSION as u8,
            reserved: 0,
            aiKeyAlg: CALG_RSA_KEYX,
        });
        (hdr.add(1) as *mut RSAPUBKEY).write_unaligned(RSAPUBKEY {
            magic: RSA_MAGIC_KEY,
            bitlen: bits,
            pubexp,
        });
        STATUS_SUCCESS
    }
);

entry!(
    vermouth_crypt32_import_store_cert,
    |p: import_store_cert_params| {
        let Some(cert) = store(p.data).chain.get(p.index as usize) else {
            return STATUS_NO_MORE_ENTRIES;
        };
        if !check_buf(p.buf, p.buf_size, cert.len()) {
            return STATUS_BUFFER_TOO_SMALL;
        }
        std::ptr::copy_nonoverlapping(cert.as_ptr(), p.buf as *mut u8, cert.len());
        STATUS_SUCCESS
    }
);

entry!(
    vermouth_crypt32_close_cert_store,
    |p: close_cert_store_params| {
        if p.data != 0 {
            drop(Box::from_raw(p.data as usize as *mut pfx::Store));
        }
        STATUS_SUCCESS
    }
);

/// Root certificates not yet handed out; loaded on the first call.
static ROOTS: Mutex<Option<VecDeque<Vec<u8>>>> = Mutex::new(None);

entry!(
    vermouth_crypt32_enum_root_certs,
    |p: enum_root_certs_params| {
        let mut roots = ROOTS.lock().unwrap_or_else(|e| e.into_inner());
        let roots = roots.get_or_insert_with(roots::load);
        let Some(cert) = roots.front() else {
            return STATUS_NO_MORE_ENTRIES;
        };
        // Like the C backend: report the size, and hand the certificate over
        // (removing it) only if it fits. Success either way.
        *p.needed = cert.len() as u32;
        if cert.len() <= p.size as usize {
            std::ptr::copy_nonoverlapping(cert.as_ptr(), p.buffer as *mut u8, cert.len());
            roots.pop_front();
        }
        STATUS_SUCCESS
    }
);
