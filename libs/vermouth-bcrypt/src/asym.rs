//! Asymmetric keys: generation, CNG/CryptoAPI blob import and export,
//! sign/verify, encrypt/decrypt and secret agreement.
//!
//! The control flow and status codes mirror dlls/bcrypt/gnutls.c function by
//! function, so that the bcrypt PE side sees the same behaviour from either
//! backend. Blob parsing is bounds-checked against the caller's length
//! (gnutls.c trusts bcrypt_main.c's earlier checks).

use num_bigint_dig::BigUint;

use crate::dl::{DhParams, DhPriv, DhPub, DsaPriv, DsaPub};
use crate::ecc::{Curve, EccPriv, EccPub};
use crate::rsa::{RsaPriv, RsaPub};
use crate::sys::{self, alg_id, alg_id::*, ecc_curve_id};
use crate::util::*;

#[derive(Clone)]
pub enum Priv {
    Rsa(RsaPriv),
    Dsa(DsaPriv),
    Dh(DhPriv),
    Ecc(EccPriv),
}

#[derive(Clone)]
pub enum Pub {
    Rsa(RsaPub),
    Dsa(DsaPub),
    Dh(DhPub),
    Ecc(EccPub),
}

impl Priv {
    fn public(&self) -> Pub {
        match self {
            Priv::Rsa(k) => Pub::Rsa(k.public()),
            Priv::Dsa(k) => Pub::Dsa(k.public()),
            Priv::Dh(k) => Pub::Dh(k.public()),
            Priv::Ecc(k) => Pub::Ecc(k.public()),
        }
    }
}

/// What gnutls.c keeps in key->private: a private key, a public key and DH
/// domain parameters, each optional.
#[derive(Default)]
pub struct Keys {
    pub privkey: Option<Priv>,
    pub pubkey: Option<Pub>,
    pub dh_params: Option<DhParams>,
}

/// The key fields the backend reads (struct key_asymmetric).
pub struct KeyInfo {
    pub alg: alg_id,
    pub bitlen: u32,
    pub curve_id: ecc_curve_id,
    pub flags: u32,
    pub dss_seed: [u8; 24],
}

impl KeyInfo {
    fn size(&self) -> usize {
        len_from_bitlen(self.bitlen)
    }
    fn legacy_dsa(&self) -> bool {
        self.flags & sys::KEY_FLAG_LEGACY_DSA_V2 != 0
    }
}

const MAGIC_DSS1: u32 = u32::from_le_bytes(*b"DSS1");
const MAGIC_DSS2: u32 = u32::from_le_bytes(*b"DSS2");
const Q_SIZE: usize = 20;
const DSA_BLOB_HEADER: usize = 52; // BCRYPT_DSA_KEY_BLOB
const RSA_BLOB_HEADER: usize = 24; // BCRYPT_RSAKEY_BLOB
const CAPI_HEADER: usize = 16; // BLOBHEADER + DSSPUBKEY
const DSS_SEED_SIZE: usize = 24;

const _: () = {
    assert!(size_of::<sys::BCRYPT_DSA_KEY_BLOB>() == DSA_BLOB_HEADER);
    assert!(size_of::<sys::BCRYPT_RSAKEY_BLOB>() == RSA_BLOB_HEADER);
    assert!(size_of::<sys::BLOBHEADER>() + size_of::<sys::DSSPUBKEY>() == CAPI_HEADER);
    assert!(size_of::<sys::DSSSEED>() == DSS_SEED_SIZE);
    assert!(size_of::<sys::BCRYPT_ECCKEY_BLOB>() == 8);
    assert!(size_of::<sys::BCRYPT_DH_KEY_BLOB>() == 8);
    assert!(size_of::<sys::BCRYPT_DH_PARAMETER_HEADER>() == 12);
};

fn is_ecc(alg: alg_id) -> bool {
    matches!(
        alg,
        ALG_ID_ECDH
            | ALG_ID_ECDH_P256
            | ALG_ID_ECDH_P384
            | ALG_ID_ECDH_P521
            | ALG_ID_ECDSA
            | ALG_ID_ECDSA_P256
            | ALG_ID_ECDSA_P384
            | ALG_ID_ECDSA_P521
    )
}

/// Curve of a key: fixed by the algorithm, or by curve_id for the generic ones.
fn key_curve(info: &KeyInfo) -> Option<Curve> {
    match info.alg {
        ALG_ID_ECDH_P256 | ALG_ID_ECDSA_P256 => Some(Curve::P256),
        ALG_ID_ECDH_P384 | ALG_ID_ECDSA_P384 => Some(Curve::P384),
        ALG_ID_ECDH_P521 | ALG_ID_ECDSA_P521 => Some(Curve::P521),
        ALG_ID_ECDH | ALG_ID_ECDSA => match info.curve_id {
            ecc_curve_id::ECC_CURVE_P256R1 => Some(Curve::P256),
            ecc_curve_id::ECC_CURVE_P384R1 => Some(Curve::P384),
            ecc_curve_id::ECC_CURVE_P521R1 => Some(Curve::P521),
            ecc_curve_id::ECC_CURVE_NONE => None,
        },
        _ => None,
    }
}

/// Curve for blob import, which only the named-curve algorithms support.
fn import_curve(alg: alg_id) -> Option<Curve> {
    match alg {
        ALG_ID_ECDH_P256 | ALG_ID_ECDSA_P256 => Some(Curve::P256),
        ALG_ID_ECDH_P384 | ALG_ID_ECDSA_P384 => Some(Curve::P384),
        ALG_ID_ECDH_P521 | ALG_ID_ECDSA_P521 => Some(Curve::P521),
        _ => None,
    }
}

fn ecc_magic(alg: alg_id, curve: Curve, private: bool) -> u32 {
    let ecdh = matches!(
        alg,
        ALG_ID_ECDH | ALG_ID_ECDH_P256 | ALG_ID_ECDH_P384 | ALG_ID_ECDH_P521
    );
    match (ecdh, curve, private) {
        (true, Curve::P256, false) => sys::BCRYPT_ECDH_PUBLIC_P256_MAGIC,
        (true, Curve::P384, false) => sys::BCRYPT_ECDH_PUBLIC_P384_MAGIC,
        (true, Curve::P521, false) => sys::BCRYPT_ECDH_PUBLIC_P521_MAGIC,
        (true, Curve::P256, true) => sys::BCRYPT_ECDH_PRIVATE_P256_MAGIC,
        (true, Curve::P384, true) => sys::BCRYPT_ECDH_PRIVATE_P384_MAGIC,
        (true, Curve::P521, true) => sys::BCRYPT_ECDH_PRIVATE_P521_MAGIC,
        (false, Curve::P256, false) => sys::BCRYPT_ECDSA_PUBLIC_P256_MAGIC,
        (false, Curve::P384, false) => sys::BCRYPT_ECDSA_PUBLIC_P384_MAGIC,
        (false, Curve::P521, false) => sys::BCRYPT_ECDSA_PUBLIC_P521_MAGIC,
        (false, Curve::P256, true) => sys::BCRYPT_ECDSA_PRIVATE_P256_MAGIC,
        (false, Curve::P384, true) => sys::BCRYPT_ECDSA_PRIVATE_P384_MAGIC,
        (false, Curve::P521, true) => sys::BCRYPT_ECDSA_PRIVATE_P521_MAGIC,
    }
}

/// A blob under construction.
struct Blob(Vec<u8>);

impl Blob {
    fn new() -> Blob {
        Blob(Vec::new())
    }
    fn u8(&mut self, v: u8) -> &mut Self {
        self.0.push(v);
        self
    }
    fn u16(&mut self, v: u16) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn u32(&mut self, v: u32) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn bytes(&mut self, v: &[u8]) -> &mut Self {
        self.0.extend_from_slice(v);
        self
    }
    /// An integer in a field of `size` bytes (export_gnutls_datum); returns
    /// the number of bytes written.
    fn int(&mut self, x: &BigUint, size: usize, zero_pad: bool) -> usize {
        let d = datum(x);
        let n = export_size(size, &d, zero_pad);
        let start = self.0.len();
        self.0.resize(start + n, 0);
        export_datum(Some(&mut self.0[start..]), size, &d, zero_pad);
        n
    }
    /// Same, byte-reversed for CryptoAPI blobs.
    fn int_le(&mut self, x: &BigUint, size: usize) {
        let start = self.0.len();
        self.int(x, size, true);
        self.0[start..].reverse();
    }
    fn patch_u32(&mut self, at: usize, v: u32) {
        self.0[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
}

/// Bounds-checked reads from an import blob.
struct Reader<'a> {
    buf: &'a [u8],
}

impl<'a> Reader<'a> {
    fn bytes(&self, off: usize, len: usize) -> Result<&'a [u8]> {
        off.checked_add(len)
            .and_then(|end| self.buf.get(off..end))
            .ok_or(STATUS_INVALID_PARAMETER)
    }
    fn u32(&self, off: usize) -> Result<u32> {
        Ok(u32::from_le_bytes(self.bytes(off, 4)?.try_into().unwrap()))
    }
    fn int(&self, off: usize, len: usize) -> Result<BigUint> {
        Ok(from_be(self.bytes(off, len)?))
    }
    fn int_le(&self, off: usize, len: usize) -> Result<BigUint> {
        Ok(from_le(self.bytes(off, len)?))
    }
}

/// The export result: everything gnutls.c's exporters do with buf/len/ret_len.
pub struct Exported {
    pub data: Vec<u8>,
    /// DH parameter export is the one exporter that reports a short buffer.
    pub strict: bool,
}

pub fn generate(info: &KeyInfo, keys: &mut Keys) -> Result<()> {
    if keys.privkey.is_some() {
        return Err(STATUS_INVALID_HANDLE);
    }
    let bits = info.bitlen as usize;
    let privkey = match info.alg {
        ALG_ID_RSA | ALG_ID_RSA_SIGN => Priv::Rsa(RsaPriv::generate(bits)?),
        ALG_ID_DSA => Priv::Dsa(DsaPriv::generate(bits)?),
        ALG_ID_DH => {
            let params = match &keys.dh_params {
                Some(p) => p.clone(),
                None => DhParams::generate(bits)?,
            };
            let k = DhPriv::generate(params.clone())?;
            keys.dh_params.get_or_insert(params);
            Priv::Dh(k)
        }
        alg if is_ecc(alg) => {
            let curve = key_curve(info).ok_or(STATUS_INVALID_PARAMETER)?;
            Priv::Ecc(EccPriv::generate(curve)?)
        }
        _ => return Err(STATUS_NOT_SUPPORTED),
    };
    keys.pubkey = Some(privkey.public());
    keys.privkey = Some(privkey);
    Ok(())
}

pub fn export(info: &KeyInfo, keys: &Keys, flags: u32) -> Result<Exported> {
    if info.flags & sys::KEY_FLAG_FINALIZED == 0 {
        return Err(STATUS_INVALID_HANDLE);
    }
    let public = flags & sys::KEY_EXPORT_FLAG_PUBLIC != 0;
    let data = match info.alg {
        alg if is_ecc(alg) => export_ecc(info, keys, public)?,
        ALG_ID_RSA | ALG_ID_RSA_SIGN if public => export_rsa_public(info, keys)?,
        ALG_ID_RSA | ALG_ID_RSA_SIGN => {
            export_rsa(info, keys, flags & sys::KEY_EXPORT_FLAG_RSA_FULL != 0)?
        }
        ALG_ID_DSA if public && info.legacy_dsa() => export_dsa_capi(info, keys, true)?,
        ALG_ID_DSA if public => export_dsa_public(info, keys)?,
        ALG_ID_DSA if info.legacy_dsa() => export_dsa_capi(info, keys, false)?,
        ALG_ID_DSA => return Err(STATUS_NOT_IMPLEMENTED),
        ALG_ID_DH if flags & sys::KEY_EXPORT_FLAG_DH_PARAMETERS != 0 => {
            return Ok(Exported {
                data: export_dh_params(info, keys)?,
                strict: true,
            });
        }
        ALG_ID_DH => export_dh(info, keys, public)?,
        _ => return Err(STATUS_NOT_IMPLEMENTED),
    };
    Ok(Exported {
        data,
        strict: false,
    })
}

fn export_ecc(info: &KeyInfo, keys: &Keys, public: bool) -> Result<Vec<u8>> {
    let curve = key_curve(info).ok_or(STATUS_NOT_IMPLEMENTED)?;
    let size = curve.size();
    let (x, y, d) = if public {
        let Some(Pub::Ecc(k)) = &keys.pubkey else {
            return Err(STATUS_INVALID_PARAMETER);
        };
        (&k.x, &k.y, None)
    } else {
        let Some(Priv::Ecc(k)) = &keys.privkey else {
            return Err(STATUS_INVALID_PARAMETER);
        };
        (&k.x, &k.y, Some(&k.d))
    };
    let mut b = Blob::new();
    b.u32(ecc_magic(info.alg, curve, !public)).u32(size as u32);
    b.int(&from_be(x), size, true);
    b.int(&from_be(y), size, true);
    if let Some(d) = d {
        b.int(&from_be(d), size, true);
    }
    Ok(b.0)
}

fn export_rsa_public(info: &KeyInfo, keys: &Keys) -> Result<Vec<u8>> {
    let Some(Pub::Rsa(k)) = &keys.pubkey else {
        return Err(STATUS_INVALID_PARAMETER);
    };
    let size = info.size();
    let mut b = Blob::new();
    b.u32(sys::BCRYPT_RSAPUBLIC_MAGIC)
        .u32(info.bitlen)
        .u32(0)
        .u32(0)
        .u32(0)
        .u32(0);
    let cb_exp = b.int(&k.e, size, false);
    let cb_mod = b.int(&k.n, size, true);
    b.patch_u32(8, cb_exp as u32);
    b.patch_u32(12, cb_mod as u32);
    Ok(b.0)
}

fn export_rsa(info: &KeyInfo, keys: &Keys, full: bool) -> Result<Vec<u8>> {
    let Some(Priv::Rsa(k)) = &keys.privkey else {
        return Err(STATUS_INVALID_PARAMETER);
    };
    let size = info.size();
    let half = size / 2;
    let magic = if full {
        sys::BCRYPT_RSAFULLPRIVATE_MAGIC
    } else {
        sys::BCRYPT_RSAPRIVATE_MAGIC
    };
    let mut b = Blob::new();
    b.u32(magic).u32(info.bitlen).u32(0).u32(0).u32(0).u32(0);
    let cb_exp = b.int(&k.e, size, false);
    let cb_mod = b.int(&k.n, size, true);
    let cb_p = b.int(&k.p, half, true);
    let cb_q = b.int(&k.q, half, true);
    if full {
        b.int(&k.dp(), half, true);
        b.int(&k.dq(), half, true);
        b.int(&k.qinv(), half, true);
        b.int(&k.d, size, true);
    }
    for (at, v) in [(8, cb_exp), (12, cb_mod), (16, cb_p), (20, cb_q)] {
        b.patch_u32(at, v as u32);
    }
    Ok(b.0)
}

fn export_dsa_public(info: &KeyInfo, keys: &Keys) -> Result<Vec<u8>> {
    if info.bitlen > 1024 {
        return Err(STATUS_NOT_IMPLEMENTED);
    }
    let Some(Pub::Dsa(k)) = &keys.pubkey else {
        return Err(STATUS_INVALID_PARAMETER);
    };
    if datum(&k.q).len() > Q_SIZE + 1 {
        return Err(STATUS_INVALID_PARAMETER);
    }
    let size = info.size();
    let mut b = Blob::new();
    b.u32(sys::BCRYPT_DSA_PUBLIC_MAGIC)
        .u32(size as u32)
        .bytes(&[0; 4])
        .bytes(&[0; 20]);
    b.int(&k.q, Q_SIZE, true);
    b.int(&k.p, size, true);
    b.int(&k.g, size, true);
    b.int(&k.y, size, true);
    Ok(b.0)
}

fn export_dsa_capi(info: &KeyInfo, keys: &Keys, public: bool) -> Result<Vec<u8>> {
    if public && info.bitlen > 1024 {
        return Err(STATUS_NOT_IMPLEMENTED);
    }
    let size = info.size();
    let (k, x) = if public {
        match (&keys.pubkey, &keys.privkey) {
            (Some(Pub::Dsa(k)), _) => (k.clone(), None),
            (_, Some(Priv::Dsa(k))) => (k.public(), None),
            _ => return Err(STATUS_INVALID_PARAMETER),
        }
    } else {
        let Some(Priv::Dsa(k)) = &keys.privkey else {
            return Err(STATUS_INVALID_PARAMETER);
        };
        if datum(&k.q).len() > 21 || datum(&k.x).len() > 21 {
            return Err(STATUS_NOT_SUPPORTED);
        }
        (k.public(), Some(k.x.clone()))
    };
    if public && datum(&k.q).len() > Q_SIZE + 1 {
        return Err(STATUS_INVALID_PARAMETER);
    }
    let mut b = Blob::new();
    b.u8(if public {
        sys::PUBLICKEYBLOB
    } else {
        sys::PRIVATEKEYBLOB
    } as u8)
        .u8(2)
        .u16(0)
        .u32(sys::CALG_DSS_SIGN)
        .u32(if public { MAGIC_DSS1 } else { MAGIC_DSS2 })
        .u32(info.bitlen);
    b.int_le(&k.p, size);
    b.int_le(&k.q, Q_SIZE);
    b.int_le(&k.g, size);
    match x {
        Some(x) => b.int_le(&x, Q_SIZE),
        None => b.int_le(&k.y, size),
    }
    b.bytes(&info.dss_seed);
    Ok(b.0)
}

fn export_dh(info: &KeyInfo, keys: &Keys, public: bool) -> Result<Vec<u8>> {
    let size = info.size();
    let mut b = Blob::new();
    if public {
        let Some(Pub::Dh(k)) = &keys.pubkey else {
            return Err(STATUS_INVALID_PARAMETER);
        };
        b.u32(sys::BCRYPT_DH_PUBLIC_MAGIC).u32(size as u32);
        b.int(&k.params.p, size, true);
        b.int(&k.params.g, size, true);
        b.int(&k.y, size, true);
    } else {
        let Some(Priv::Dh(k)) = &keys.privkey else {
            return Err(STATUS_INVALID_PARAMETER);
        };
        b.u32(sys::BCRYPT_DH_PRIVATE_MAGIC).u32(size as u32);
        b.int(&k.params.p, size, true);
        b.int(&k.params.g, size, true);
        b.int(&k.y, size, true);
        b.int(&k.x, size, true);
    }
    Ok(b.0)
}

fn export_dh_params(info: &KeyInfo, keys: &Keys) -> Result<Vec<u8>> {
    let params = keys.dh_params.as_ref().ok_or(STATUS_INVALID_PARAMETER)?;
    let size = info.size();
    let mut b = Blob::new();
    b.u32((12 + size * 2) as u32)
        .u32(sys::BCRYPT_DH_PARAMETERS_MAGIC)
        .u32(size as u32);
    b.int(&params.p, size, true);
    b.int(&params.g, size, true);
    Ok(b.0)
}

pub fn import(info: &mut KeyInfo, keys: &mut Keys, flags: u32, buf: &[u8]) -> Result<()> {
    let r = Reader { buf };
    let public = flags & sys::KEY_IMPORT_FLAG_PUBLIC != 0;
    let privkey = match info.alg {
        alg if is_ecc(alg) => {
            let curve = import_curve(alg).ok_or(STATUS_NOT_IMPLEMENTED)?;
            let n = r.u32(4)? as usize;
            let x = r.bytes(8, n)?;
            let y = r.bytes(8 + n, n)?;
            if public {
                keys.pubkey = Some(Pub::Ecc(EccPub::new(curve, x, y)?));
                return Ok(());
            }
            Priv::Ecc(EccPriv::new(curve, x, y, r.bytes(8 + 2 * n, n)?)?)
        }
        ALG_ID_RSA | ALG_ID_RSA_SIGN => {
            let cb_exp = r.u32(8)? as usize;
            let cb_mod = r.u32(12)? as usize;
            let e = r.int(RSA_BLOB_HEADER, cb_exp)?;
            let n = r.int(RSA_BLOB_HEADER + cb_exp, cb_mod)?;
            if public {
                if n.bits() == 0 {
                    return Err(STATUS_INTERNAL_ERROR);
                }
                keys.pubkey = Some(Pub::Rsa(RsaPub { n, e }));
                return Ok(());
            }
            let cb_p = r.u32(16)? as usize;
            let cb_q = r.u32(20)? as usize;
            let p = r.int(RSA_BLOB_HEADER + cb_exp + cb_mod, cb_p)?;
            let q = r.int(RSA_BLOB_HEADER + cb_exp + cb_mod + cb_p, cb_q)?;
            let mut k = RsaPriv::from_epq(e, p, q)?;
            k.n = n;
            Priv::Rsa(k)
        }
        ALG_ID_DSA if public && info.legacy_dsa() => {
            let size = len_from_bitlen(r.u32(12)?);
            let p = r.int_le(CAPI_HEADER, size)?;
            let q = r.int_le(CAPI_HEADER + size, Q_SIZE)?;
            let g = r.int_le(CAPI_HEADER + size + Q_SIZE, size)?;
            let y = r.int_le(CAPI_HEADER + 2 * size + Q_SIZE, size)?;
            keys.pubkey = Some(Pub::Dsa(DsaPub { p, q, g, y }));
            return Ok(());
        }
        ALG_ID_DSA if public => {
            let n = r.u32(4)? as usize;
            let q = r.int(32, Q_SIZE)?;
            let p = r.int(DSA_BLOB_HEADER, n)?;
            let g = r.int(DSA_BLOB_HEADER + n, n)?;
            let y = r.int(DSA_BLOB_HEADER + 2 * n, n)?;
            keys.pubkey = Some(Pub::Dsa(DsaPub { p, q, g, y }));
            return Ok(());
        }
        ALG_ID_DSA if info.legacy_dsa() => {
            let size = len_from_bitlen(r.u32(12)?);
            if size > 128 {
                return Err(STATUS_NOT_SUPPORTED);
            }
            let p = r.int_le(CAPI_HEADER, size)?;
            let q = r.int_le(CAPI_HEADER + size, Q_SIZE)?;
            let g = r.int_le(CAPI_HEADER + size + Q_SIZE, size)?;
            let x = r.int_le(CAPI_HEADER + 2 * size + Q_SIZE, Q_SIZE)?;
            let seed = r.bytes(CAPI_HEADER + 2 * size + 2 * Q_SIZE, DSS_SEED_SIZE)?;
            let k = DsaPriv::from_pqgx(p, q, g, x)?;
            info.dss_seed.copy_from_slice(seed);
            Priv::Dsa(k)
        }
        ALG_ID_DSA => return Err(STATUS_NOT_IMPLEMENTED),
        ALG_ID_DH if flags & sys::KEY_IMPORT_FLAG_DH_PARAMETERS != 0 => {
            let n = r.u32(8)? as usize;
            keys.dh_params = Some(DhParams {
                p: r.int(12, n)?,
                g: r.int(12 + n, n)?,
            });
            return Ok(());
        }
        ALG_ID_DH => {
            let n = r.u32(4)? as usize;
            let params = DhParams {
                p: r.int(8, n)?,
                g: r.int(8 + n, n)?,
            };
            let y = r.int(8 + 2 * n, n)?;
            keys.dh_params = Some(params.clone());
            if public {
                keys.pubkey = Some(Pub::Dh(DhPub { params, y }));
                return Ok(());
            }
            let x = r.int(8 + 3 * n, n)?;
            Priv::Dh(DhPriv { params, y, x })
        }
        _ => return Err(STATUS_NOT_IMPLEMENTED),
    };
    keys.pubkey = Some(privkey.public());
    keys.privkey = Some(privkey);
    Ok(())
}

/// Padding info as passed to sign/verify/encrypt/decrypt, already read out
/// of the caller's structure. `alg` is the pszAlgId string, if non-NULL.
pub struct Padding {
    pub present: bool,
    pub alg: Option<Vec<u16>>,
    pub salt: u32,
    pub label: Option<Vec<u8>>,
}

fn hash_of(id: &[u16]) -> Result<Hash> {
    Hash::from_id(id).ok_or(STATUS_NOT_SUPPORTED)
}

fn signature_length(alg: alg_id) -> Option<usize> {
    match alg {
        ALG_ID_ECDSA_P256 => Some(64),
        ALG_ID_ECDSA_P384 => Some(96),
        ALG_ID_ECDSA_P521 => Some(132),
        ALG_ID_DSA => Some(40),
        _ => None,
    }
}

pub enum Signed {
    /// Only the size was asked for (NULL output).
    Size(u32),
    Signature(Vec<u8>),
}

pub fn sign(
    info: &KeyInfo,
    keys: &Keys,
    pad: &Padding,
    flags: u32,
    input: &[u8],
    want_output: bool,
) -> Result<Signed> {
    let ecdsa = matches!(
        info.alg,
        ALG_ID_ECDSA_P256 | ALG_ID_ECDSA_P384 | ALG_ID_ECDSA_P521
    );
    let mut hash = None;
    let mut pss_salt = None;
    if ecdsa {
        let h = Hash::from_len(input.len()).ok_or(STATUS_INVALID_PARAMETER)?;
        if flags == sys::BCRYPT_PAD_PKCS1
            && let Some(id) = &pad.alg
            && Hash::from_id(id) != Some(h)
        {
            return Err(STATUS_INVALID_PARAMETER);
        }
    } else if info.alg == ALG_ID_DSA {
        if input.len() != 20 {
            return Err(STATUS_INVALID_PARAMETER);
        }
    } else if flags == sys::BCRYPT_PAD_PKCS1 {
        if !pad.present {
            return Err(STATUS_INVALID_PARAMETER);
        }
        hash = pad.alg.as_deref().map(hash_of).transpose()?;
    } else if flags == sys::BCRYPT_PAD_PSS {
        let Some(id) = pad.alg.as_deref().filter(|_| pad.present) else {
            return Err(STATUS_INVALID_PARAMETER);
        };
        if !matches!(info.alg, ALG_ID_RSA | ALG_ID_RSA_SIGN) {
            return Err(STATUS_NOT_SUPPORTED);
        }
        hash = Some(hash_of(id)?);
        pss_salt = Some(pad.salt as usize);
    } else if flags == 0 {
        return Err(STATUS_INVALID_PARAMETER);
    } else {
        return Err(STATUS_NOT_IMPLEMENTED);
    }

    if !want_output {
        return Ok(Signed::Size(info.size() as u32));
    }
    let privkey = keys.privkey.as_ref().ok_or(STATUS_INVALID_PARAMETER)?;

    let sig = match privkey {
        Priv::Rsa(k) => match pss_salt {
            Some(salt) => k.sign_pss(hash.unwrap(), input, salt)?,
            None => k.sign_pkcs1(hash, input)?,
        },
        Priv::Ecc(k) => k.sign(input)?,
        Priv::Dsa(k) => {
            let (r, s) = k.sign(input)?;
            let mut v = to_fixed(&r, Q_SIZE).ok_or(STATUS_INTERNAL_ERROR)?;
            v.extend(to_fixed(&s, Q_SIZE).ok_or(STATUS_INTERNAL_ERROR)?);
            v
        }
        Priv::Dh(_) => return Err(STATUS_INTERNAL_ERROR),
    };

    match info.alg {
        ALG_ID_RSA | ALG_ID_RSA_SIGN => Ok(Signed::Signature(sig)),
        alg => {
            let want = signature_length(alg).ok_or(STATUS_INTERNAL_ERROR)?;
            if sig.len() != want {
                return Err(STATUS_INTERNAL_ERROR);
            }
            Ok(Signed::Signature(sig))
        }
    }
}

pub fn verify(
    info: &KeyInfo,
    keys: &Keys,
    pad: &Padding,
    flags: u32,
    hash: &[u8],
    sig: &[u8],
) -> Result<()> {
    let pubkey = keys.pubkey.as_ref();
    let ok = match info.alg {
        ALG_ID_ECDSA_P256 | ALG_ID_ECDSA_P384 | ALG_ID_ECDSA_P521 => {
            if !matches!(hash.len(), 20 | 32 | 48) {
                return Err(STATUS_INVALID_SIGNATURE);
            }
            let Some(Pub::Ecc(k)) = pubkey else {
                return Err(STATUS_INVALID_SIGNATURE);
            };
            k.verify(hash, sig)
        }
        ALG_ID_RSA | ALG_ID_RSA_SIGN => {
            if flags & sys::BCRYPT_PAD_PKCS1 != 0 {
                if !pad.present {
                    return Err(STATUS_INVALID_PARAMETER);
                }
                let h = pad.alg.as_deref().map(hash_of).transpose()?;
                let Some(Pub::Rsa(k)) = pubkey else {
                    return Err(STATUS_INVALID_SIGNATURE);
                };
                k.verify_pkcs1(h, hash, sig)
            } else if flags & sys::BCRYPT_PAD_PSS != 0 {
                if !pad.present {
                    return Err(STATUS_INVALID_PARAMETER);
                }
                let id = pad.alg.as_deref().ok_or(STATUS_INVALID_SIGNATURE)?;
                let h = hash_of(id)?;
                let Some(Pub::Rsa(k)) = pubkey else {
                    return Err(STATUS_INVALID_SIGNATURE);
                };
                k.verify_pss(h, hash, sig, pad.salt as usize)
            } else {
                return Err(STATUS_INVALID_PARAMETER);
            }
        }
        ALG_ID_DSA => {
            if hash.len() != 20 {
                return Err(STATUS_INVALID_PARAMETER);
            }
            let Some(Pub::Dsa(k)) = pubkey else {
                return Err(STATUS_INVALID_SIGNATURE);
            };
            let (r, s) = sig.split_at(sig.len() / 2);
            k.verify(hash, &from_be(r), &from_be(s))
        }
        _ => return Err(STATUS_NOT_IMPLEMENTED),
    };
    if ok {
        Ok(())
    } else {
        Err(STATUS_INVALID_SIGNATURE)
    }
}

pub fn encrypt(
    info: &KeyInfo,
    keys: &Keys,
    pad: &Padding,
    flags: u32,
    input: &[u8],
) -> Result<Vec<u8>> {
    let Some(pubkey) = &keys.pubkey else {
        return Err(STATUS_INVALID_HANDLE);
    };
    let oaep = if info.alg == ALG_ID_RSA && flags & sys::BCRYPT_PAD_OAEP != 0 {
        let (true, Some(id), Some(label)) = (pad.present, &pad.alg, &pad.label) else {
            return Err(STATUS_INVALID_PARAMETER);
        };
        Some((hash_of(id)?, label.as_slice()))
    } else {
        None
    };
    let Pub::Rsa(k) = pubkey else {
        return Err(STATUS_INTERNAL_ERROR);
    };
    match oaep {
        Some((h, label)) => k.encrypt_oaep(h, label, input),
        None => k.encrypt_pkcs1(input),
    }
}

pub fn decrypt(
    info: &KeyInfo,
    keys: &Keys,
    pad: &Padding,
    flags: u32,
    input: &[u8],
) -> Result<Vec<u8>> {
    let oaep = if info.alg == ALG_ID_RSA && flags & sys::BCRYPT_PAD_OAEP != 0 {
        let (true, Some(id)) = (pad.present, &pad.alg) else {
            return Err(STATUS_INVALID_PARAMETER);
        };
        Some((hash_of(id)?, pad.label.clone().unwrap_or_default()))
    } else {
        None
    };
    let Some(Priv::Rsa(k)) = &keys.privkey else {
        return Err(STATUS_INTERNAL_ERROR);
    };
    match oaep {
        Some((h, label)) => k.decrypt_oaep(h, &label, input),
        None => k.decrypt_pkcs1(input),
    }
}

/// The raw agreed secret as an integer datum.
pub fn derive(privkey: &Keys, pubkey: &Keys) -> Result<Vec<u8>> {
    match (&privkey.privkey, &pubkey.pubkey) {
        (Some(Priv::Ecc(a)), Some(Pub::Ecc(b))) => Ok(datum(&from_be(&a.derive(b)?))),
        (Some(Priv::Dh(a)), Some(Pub::Dh(b))) => Ok(datum(&a.derive(b)?)),
        _ => Err(STATUS_INTERNAL_ERROR),
    }
}

pub fn duplicate(orig: &Keys) -> Keys {
    Keys {
        privkey: orig.privkey.clone(),
        pubkey: orig.pubkey.clone(),
        dh_params: None,
    }
}
