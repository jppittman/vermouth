//! Status codes, randomness, big-integer byte encodings and hashes shared by
//! the symmetric and asymmetric halves of the backend.

use num_bigint_dig::BigUint;
use rand::SeedableRng;
use rand::rngs::StdRng;

#[allow(clippy::upper_case_acronyms, reason = "the Windows type name")]
pub type NTSTATUS = u32;

pub const STATUS_SUCCESS: NTSTATUS = 0;
pub const STATUS_NOT_IMPLEMENTED: NTSTATUS = 0xC000_0002;
pub const STATUS_INVALID_HANDLE: NTSTATUS = 0xC000_0008;
pub const STATUS_INVALID_PARAMETER: NTSTATUS = 0xC000_000D;
pub const STATUS_BUFFER_TOO_SMALL: NTSTATUS = 0xC000_0023;
pub const STATUS_NOT_SUPPORTED: NTSTATUS = 0xC000_00BB;
pub const STATUS_INTERNAL_ERROR: NTSTATUS = 0xC000_00E5;
pub const STATUS_INVALID_SIGNATURE: NTSTATUS = 0xC000_A000;

/// Results inside the backend: the error is the NTSTATUS handed back to bcrypt.
pub type Result<T> = std::result::Result<T, NTSTATUS>;

/// Fills `buf` from the OS entropy source.
pub fn random_bytes(buf: &mut [u8]) {
    getrandom::fill(buf).expect("OS random number generator failed");
}

/// A CSPRNG seeded from the OS, for prime generation and nonces.
pub fn rng() -> StdRng {
    StdRng::from_os_rng()
}

/// The bytes GnuTLS hands out for an integer: minimal big-endian, with a
/// leading zero byte when the top bit is set. Blob sizes in bcrypt are
/// computed from this form, so we reproduce it exactly.
pub fn datum(x: &BigUint) -> Vec<u8> {
    let mut v = x.to_bytes_be();
    if v.is_empty() {
        v.push(0);
    }
    if v[0] & 0x80 != 0 {
        v.insert(0, 0);
    }
    v
}

/// Port of gnutls.c's export_gnutls_datum: the size of `d` written into a
/// field of `buflen` bytes, dropping a sign byte and optionally left-padding
/// with zeros. Writes to `out` when given (which must hold the returned size).
pub fn export_size(buflen: usize, d: &[u8], zero_pad: bool) -> usize {
    export_datum(None, buflen, d, zero_pad)
}

pub fn export_datum(out: Option<&mut [u8]>, buflen: usize, d: &[u8], zero_pad: bool) -> usize {
    let mut src = d;
    if src.len() == buflen + 1 {
        src = &src[1..];
    }
    // GnuTLS asserts here; keep the low-order bytes instead of crashing.
    if src.len() > buflen {
        src = &src[src.len() - buflen..];
    }
    let size = if zero_pad { buflen } else { src.len() };
    if let Some(out) = out {
        let off = size - src.len();
        out[..off].fill(0);
        out[off..size].copy_from_slice(src);
    }
    size
}

/// Integer to exactly `len` big-endian bytes, or None if it doesn't fit.
pub fn to_fixed(x: &BigUint, len: usize) -> Option<Vec<u8>> {
    let b = x.to_bytes_be();
    let b: &[u8] = if b == [0] { &[] } else { &b };
    if b.len() > len {
        return None;
    }
    let mut v = vec![0u8; len - b.len()];
    v.extend_from_slice(b);
    Some(v)
}

pub fn from_be(b: &[u8]) -> BigUint {
    BigUint::from_bytes_be(b)
}

/// Same, but from little-endian bytes (CryptoAPI blobs).
pub fn from_le(b: &[u8]) -> BigUint {
    BigUint::from_bytes_le(b)
}

pub fn len_from_bitlen(bitlen: u32) -> usize {
    (bitlen as usize).div_ceil(8)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hash {
    Md2,
    Md5,
    Sha1,
    Sha256,
    Sha384,
    Sha512,
}

impl Hash {
    /// BCrypt algorithm identifier (BCRYPT_SHA256_ALGORITHM, ...) to hash,
    /// matching gnutls.c's get_digest_from_id (exact, case-sensitive).
    pub fn from_id(id: &[u16]) -> Option<Hash> {
        let s = String::from_utf16(id).ok()?;
        Some(match s.as_str() {
            "SHA1" => Hash::Sha1,
            "SHA256" => Hash::Sha256,
            "SHA384" => Hash::Sha384,
            "SHA512" => Hash::Sha512,
            "MD2" => Hash::Md2,
            "MD5" => Hash::Md5,
            _ => return None,
        })
    }

    /// The hash GnuTLS infers from an ECDSA/DSA prehash length.
    pub fn from_len(len: usize) -> Option<Hash> {
        Some(match len {
            20 => Hash::Sha1,
            32 => Hash::Sha256,
            48 => Hash::Sha384,
            64 => Hash::Sha512,
            _ => return None,
        })
    }

    pub fn size(self) -> usize {
        match self {
            Hash::Md2 | Hash::Md5 => 16,
            Hash::Sha1 => 20,
            Hash::Sha256 => 32,
            Hash::Sha384 => 48,
            Hash::Sha512 => 64,
        }
    }

    /// Hash of the concatenation of `parts`. MD2 has no maintained Rust
    /// implementation; it is only ever needed as a PKCS#1 prefix.
    pub fn digest(self, parts: &[&[u8]]) -> Result<Vec<u8>> {
        use sha2::Digest;
        fn run<D: Digest>(parts: &[&[u8]]) -> Vec<u8> {
            let mut h = D::new();
            for p in parts {
                h.update(p);
            }
            h.finalize().to_vec()
        }
        Ok(match self {
            Hash::Md2 => return Err(STATUS_INTERNAL_ERROR),
            Hash::Md5 => run::<md5::Md5>(parts),
            Hash::Sha1 => run::<sha1::Sha1>(parts),
            Hash::Sha256 => run::<sha2::Sha256>(parts),
            Hash::Sha384 => run::<sha2::Sha384>(parts),
            Hash::Sha512 => run::<sha2::Sha512>(parts),
        })
    }

    /// DER DigestInfo prefix for PKCS#1 v1.5 signatures.
    pub fn digest_info_prefix(self) -> &'static [u8] {
        match self {
            Hash::Md2 => &[
                0x30, 0x20, 0x30, 0x0c, 0x06, 0x08, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x02, 0x02,
                0x05, 0x00, 0x04, 0x10,
            ],
            Hash::Md5 => &[
                0x30, 0x20, 0x30, 0x0c, 0x06, 0x08, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x02, 0x05,
                0x05, 0x00, 0x04, 0x10,
            ],
            Hash::Sha1 => &[
                0x30, 0x21, 0x30, 0x09, 0x06, 0x05, 0x2b, 0x0e, 0x03, 0x02, 0x1a, 0x05, 0x00, 0x04,
                0x14,
            ],
            Hash::Sha256 => &[
                0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02,
                0x01, 0x05, 0x00, 0x04, 0x20,
            ],
            Hash::Sha384 => &[
                0x30, 0x41, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02,
                0x02, 0x05, 0x00, 0x04, 0x30,
            ],
            Hash::Sha512 => &[
                0x30, 0x51, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02,
                0x03, 0x05, 0x00, 0x04, 0x40,
            ],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn datum_matches_gnutls_lz_form() {
        assert_eq!(datum(&BigUint::from(65537u32)), vec![1, 0, 1]);
        assert_eq!(datum(&BigUint::from(0x80u32)), vec![0, 0x80]);
        assert_eq!(datum(&BigUint::from(0u32)), vec![0]);
    }

    #[test]
    fn export_strips_sign_byte_and_pads() {
        let mut out = [0xffu8; 4];
        assert_eq!(
            export_datum(Some(&mut out), 4, &[0, 0x80, 1, 2, 3], true),
            4
        );
        assert_eq!(out, [0x80, 1, 2, 3]);
        assert_eq!(export_datum(Some(&mut out), 4, &[7], true), 4);
        assert_eq!(out, [0, 0, 0, 7]);
        assert_eq!(export_size(256, &[1, 0, 1], false), 3);
    }

    #[test]
    fn known_digests() {
        let d = Hash::Sha256.digest(&[b"a", b"bc"]).unwrap();
        assert_eq!(d[..4], [0xba, 0x78, 0x16, 0xbf]);
        assert_eq!(
            Hash::Md5.digest(&[b"abc"]).unwrap()[..4],
            [0x90, 0x01, 0x50, 0x98]
        );
    }
}
