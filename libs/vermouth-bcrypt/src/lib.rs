//! vermouth-bcrypt: the bcrypt unix-call backend in Rust, replacing GnuTLS.
//!
//! dlls/bcrypt/unixlib.c routes each `enum key_funcs` call to the
//! `vermouth_bcrypt_*` function of the same name. Arguments are the same
//! parameter structs gnutls.c receives (bcrypt_internal.h, via bindgen);
//! WoW64 callers are thunked to the 64-bit layout before they reach us.
//!
//! Backend state lives behind `key->private[0]` as a boxed Rust value:
//! a `sym::Cipher` for symmetric keys and an `asym::Keys` for asymmetric
//! ones. All unsafe code is in this file.

mod asym;
mod dl;
mod ecc;
mod rsa;
mod sym;
mod sys;
mod util;

use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;

use crate::sys::key;
use crate::util::*;

/// Runs an entry point, turning a panic into STATUS_INTERNAL_ERROR rather
/// than unwinding into C.
fn guard(f: impl FnOnce() -> Result<()>) -> NTSTATUS {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(())) => STATUS_SUCCESS,
        Ok(Err(status)) => status,
        Err(_) => STATUS_INTERNAL_ERROR,
    }
}

macro_rules! entry {
    ($name:ident, |$args:ident| $body:expr) => {
        /// A bcrypt unix-call entry point (see dlls/bcrypt/unixlib.c).
        ///
        /// # Safety
        ///
        /// `args` must point to the parameter struct bcrypt_internal.h
        /// defines for this call, with valid key and buffer pointers.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name($args: *mut c_void) -> NTSTATUS {
            #[allow(unused_unsafe)]
            guard(|| unsafe { $body })
        }
    };
}

/// A byte slice from a C pointer and length; NULL or zero length is empty.
unsafe fn slice<'a>(p: *const u8, len: usize) -> &'a [u8] {
    if p.is_null() || len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(p, len) }
    }
}

unsafe fn slice_mut<'a>(p: *mut u8, len: usize) -> &'a mut [u8] {
    if p.is_null() || len == 0 {
        &mut []
    } else {
        unsafe { std::slice::from_raw_parts_mut(p, len) }
    }
}

/// A NUL-terminated UTF-16 string, or None for NULL.
unsafe fn wide(p: *const u16) -> Option<Vec<u16>> {
    if p.is_null() {
        return None;
    }
    let mut v = Vec::new();
    let mut i = 0;
    loop {
        let c = unsafe { *p.add(i) };
        if c == 0 {
            return Some(v);
        }
        v.push(c);
        i += 1;
    }
}

/// The backend object owned by `key->private[0]`.
unsafe fn state<'a, T>(key: *mut key) -> Option<&'a mut T> {
    unsafe { ((*key).private[0] as *mut T).as_mut() }
}

unsafe fn take_state<T>(key: *mut key) -> Option<Box<T>> {
    unsafe {
        let p = (*key).private[0] as *mut T;
        (*key).private[0] = 0;
        (!p.is_null()).then(|| Box::from_raw(p))
    }
}

unsafe fn set_state<T>(key: *mut key, v: Box<T>) {
    unsafe {
        drop(take_state::<T>(key));
        (*key).private[0] = Box::into_raw(v) as u64;
    }
}

/* symmetric keys */

/// gnutls.c init_cipher_handle: the key's cipher, created on first use.
unsafe fn cipher<'a>(key: *mut key) -> Result<&'a mut sym::Cipher> {
    unsafe {
        if state::<sym::Cipher>(key).is_none() {
            let s = &(*key).u.s;
            let secret = slice(s.secret, s.secret_len as usize);
            let iv = (!s.vector.is_null()).then(|| slice(s.vector, s.vector_len as usize));
            set_state(
                key,
                Box::new(sym::Cipher::new((*key).alg_id, s.mode, secret, iv)?),
            );
        }
        Ok(state::<sym::Cipher>(key).unwrap())
    }
}

entry!(vermouth_bcrypt_process_attach, |_args| Ok(()));
entry!(vermouth_bcrypt_process_detach, |_args| Ok(()));

entry!(vermouth_bcrypt_key_symmetric_vector_reset, |args| {
    drop(take_state::<sym::Cipher>(args as *mut key));
    Ok(())
});

entry!(vermouth_bcrypt_key_symmetric_set_auth_data, |args| {
    let p = &*(args as *const sys::key_symmetric_set_auth_data_params);
    if p.auth_data.is_null() {
        return Ok(());
    }
    cipher(p.key)?.add_auth(slice(p.auth_data, p.len as usize))
});

entry!(vermouth_bcrypt_key_symmetric_encrypt, |args| {
    let p = &*(args as *const sys::key_symmetric_encrypt_params);
    cipher(p.key)?.encrypt(
        slice(p.input, p.input_len as usize),
        slice_mut(p.output, p.output_len as usize),
    )
});

entry!(vermouth_bcrypt_key_symmetric_decrypt, |args| {
    let p = &*(args as *const sys::key_symmetric_decrypt_params);
    cipher(p.key)?.decrypt(
        slice(p.input, p.input_len as usize),
        slice_mut(p.output, p.output_len as usize),
    )
});

entry!(vermouth_bcrypt_key_symmetric_get_tag, |args| {
    let p = &*(args as *const sys::key_symmetric_get_tag_params);
    cipher(p.key)?.tag(slice_mut(p.tag, p.len as usize))
});

entry!(vermouth_bcrypt_key_symmetric_destroy, |args| {
    drop(take_state::<sym::Cipher>(args as *mut key));
    Ok(())
});

/* asymmetric keys */

unsafe fn info(key: *mut key) -> asym::KeyInfo {
    unsafe {
        let a = &(*key).u.a;
        let mut dss_seed = [0u8; 24];
        ptr::copy_nonoverlapping(
            &a.dss_seed as *const _ as *const u8,
            dss_seed.as_mut_ptr(),
            24,
        );
        asym::KeyInfo {
            alg: (*key).alg_id,
            bitlen: a.bitlen,
            curve_id: a.curve_id,
            flags: a.flags,
            dss_seed,
        }
    }
}

unsafe fn keys<'a>(key: *mut key) -> &'a mut asym::Keys {
    unsafe {
        if state::<asym::Keys>(key).is_none() {
            set_state(key, Box::<asym::Keys>::default());
        }
        state::<asym::Keys>(key).unwrap()
    }
}

/// Reads BCRYPT_{PKCS1,PSS,OAEP}_PADDING_INFO; which one depends on `flags`
/// (bcrypt passes exactly one padding flag).
unsafe fn padding(p: *const c_void, flags: u32) -> asym::Padding {
    let mut pad = asym::Padding {
        present: !p.is_null(),
        alg: None,
        salt: 0,
        label: None,
    };
    if p.is_null() {
        return pad;
    }
    unsafe {
        if flags & sys::BCRYPT_PAD_OAEP != 0 {
            let o = &*(p as *const sys::BCRYPT_OAEP_PADDING_INFO);
            pad.alg = wide(o.pszAlgId);
            pad.label =
                (!o.pbLabel.is_null()).then(|| slice(o.pbLabel, o.cbLabel as usize).to_vec());
        } else if flags & sys::BCRYPT_PAD_PSS != 0 {
            let s = &*(p as *const sys::BCRYPT_PSS_PADDING_INFO);
            pad.alg = wide(s.pszAlgId);
            pad.salt = s.cbSalt;
        } else {
            let k = &*(p as *const sys::BCRYPT_PKCS1_PADDING_INFO);
            pad.alg = wide(k.pszAlgId);
        }
    }
    pad
}

entry!(vermouth_bcrypt_key_asymmetric_generate, |args| {
    let k = args as *mut key;
    asym::generate(&info(k), keys(k))
});

entry!(vermouth_bcrypt_key_asymmetric_export, |args| {
    let p = &*(args as *const sys::key_asymmetric_export_params);
    let out = asym::export(&info(p.key), keys(p.key), p.flags)?;
    let size = out.data.len();
    *p.ret_len = size as u32;
    if (p.len as usize) < size {
        return if out.strict {
            Err(STATUS_BUFFER_TOO_SMALL)
        } else {
            Ok(())
        };
    }
    if !p.buf.is_null() {
        slice_mut(p.buf, size).copy_from_slice(&out.data);
    }
    Ok(())
});

entry!(vermouth_bcrypt_key_asymmetric_import, |args| {
    let p = &*(args as *const sys::key_asymmetric_import_params);
    let mut i = info(p.key);
    let r = asym::import(&mut i, keys(p.key), p.flags, slice(p.buf, p.len as usize));
    if r.is_ok() {
        ptr::copy_nonoverlapping(
            i.dss_seed.as_ptr(),
            &mut (*p.key).u.a.dss_seed as *mut _ as *mut u8,
            24,
        );
    }
    r
});

entry!(vermouth_bcrypt_key_asymmetric_sign, |args| {
    let p = &*(args as *const sys::key_asymmetric_sign_params);
    let pad = padding(p.padding, p.flags);
    let input = slice(p.input, p.input_len as usize);
    match asym::sign(
        &info(p.key),
        keys(p.key),
        &pad,
        p.flags,
        input,
        !p.output.is_null(),
    )? {
        asym::Signed::Size(n) => *p.ret_len = n,
        asym::Signed::Signature(sig) => {
            *p.ret_len = sig.len() as u32;
            if (p.output_len as usize) < sig.len() {
                return Err(STATUS_BUFFER_TOO_SMALL);
            }
            slice_mut(p.output, sig.len()).copy_from_slice(&sig);
        }
    }
    Ok(())
});

entry!(vermouth_bcrypt_key_asymmetric_verify, |args| {
    let p = &*(args as *const sys::key_asymmetric_verify_params);
    let pad = padding(p.padding, p.flags);
    asym::verify(
        &info(p.key),
        keys(p.key),
        &pad,
        p.flags,
        slice(p.hash, p.hash_len as usize),
        slice(p.signature, p.signature_len as usize),
    )
});

entry!(vermouth_bcrypt_key_asymmetric_encrypt, |args| {
    let p = &*(args as *const sys::key_asymmetric_encrypt_params);
    let i = info(p.key);
    let k = keys(p.key);
    if k.pubkey.is_none() {
        return Err(STATUS_INVALID_HANDLE);
    }
    if i.alg == sys::alg_id::ALG_ID_RSA {
        let size = len_from_bitlen(i.bitlen);
        if p.output.is_null() || size > p.output_len as usize {
            *p.ret_len = size as u32;
            return if p.output.is_null() {
                Ok(())
            } else {
                Err(STATUS_BUFFER_TOO_SMALL)
            };
        }
    }
    let pad = padding(p.padding, p.flags);
    let out = asym::encrypt(&i, k, &pad, p.flags, slice(p.input, p.input_len as usize))?;
    *p.ret_len = out.len() as u32;
    if p.output_len as usize >= out.len() {
        slice_mut(p.output, out.len()).copy_from_slice(&out);
        Ok(())
    } else if p.output_len == 0 {
        Ok(())
    } else {
        Err(STATUS_BUFFER_TOO_SMALL)
    }
});

entry!(vermouth_bcrypt_key_asymmetric_decrypt, |args| {
    let p = &*(args as *const sys::key_asymmetric_decrypt_params);
    let pad = padding(p.padding, p.flags);
    let out = asym::decrypt(
        &info(p.key),
        keys(p.key),
        &pad,
        p.flags,
        slice(p.input, p.input_len as usize),
    )?;
    *p.ret_len = out.len() as u32;
    if p.output_len as usize >= out.len() {
        slice_mut(p.output, out.len()).copy_from_slice(&out);
        Ok(())
    } else if !p.output.is_null() {
        Err(STATUS_BUFFER_TOO_SMALL)
    } else {
        Ok(())
    }
});

entry!(vermouth_bcrypt_key_asymmetric_duplicate, |args| {
    let p = &*(args as *const sys::key_asymmetric_duplicate_params);
    let copy = asym::duplicate(keys(p.key_orig));
    set_state(p.key_copy, Box::new(copy));
    Ok(())
});

entry!(vermouth_bcrypt_key_asymmetric_destroy, |args| {
    drop(take_state::<asym::Keys>(args as *mut key));
    Ok(())
});

entry!(vermouth_bcrypt_key_asymmetric_derive_key, |args| {
    let p = &*(args as *const sys::key_asymmetric_derive_key_params);
    let secret = asym::derive(keys(p.privkey), keys(p.pubkey))?;
    let size = len_from_bitlen((*p.privkey).u.a.bitlen);
    let n = export_size(size, &secret, true);
    *p.ret_len = n as u32;
    if !p.output.is_null() {
        if (p.output_len as usize) < n {
            return Err(STATUS_BUFFER_TOO_SMALL);
        }
        export_datum(Some(slice_mut(p.output, n)), n, &secret, true);
    }
    Ok(())
});
