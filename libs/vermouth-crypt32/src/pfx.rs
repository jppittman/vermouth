//! PFX (PKCS #12) import: the private key and its certificate chain.
//!
//! This mirrors what dlls/crypt32/unixlib.c got from GnuTLS's
//! gnutls_pkcs12_simple_parse(): the first private key in the file, the
//! first certificate whose public key matches it, then that certificate's
//! issuers from the remaining certificates, stopping before a self-signed
//! one. Only RSA keys are supported, as in the C backend.

use p12_keystore::Pkcs12Archive;
use pkcs8::der::Decode;
use x509_parser::extensions::ParsedExtension;
use x509_parser::prelude::*;

const RSA_ENCRYPTION: &str = "1.2.840.113549.1.1.1";

/// Why a PFX blob could not be imported. Every case maps to
/// STATUS_INVALID_PARAMETER at the FFI edge, like the C backend.
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// Bad structure, bad password, MAC mismatch or unsupported encryption.
    Parse,
    /// No private key in the file.
    NoKey,
    /// The key is not RSA.
    NotRsa,
    /// No certificate carries the key's public key.
    NoCert,
}

/// An RSA private key as unsigned big-endian integers without leading zeros.
#[derive(Debug)]
pub struct RsaKey {
    pub n: Vec<u8>,
    pub e: Vec<u8>,
    pub d: Vec<u8>,
    pub p: Vec<u8>,
    pub q: Vec<u8>,
    pub dp: Vec<u8>,
    pub dq: Vec<u8>,
    pub qinv: Vec<u8>,
}

impl RsaKey {
    /// The modulus length in bits.
    pub fn bits(&self) -> u32 {
        match self.n.first() {
            None => 0,
            Some(&top) => (self.n.len() as u32 - 1) * 8 + (8 - top.leading_zeros()),
        }
    }
}

/// An opened PFX: the key and its chain, leaf first, as DER certificates.
#[derive(Debug)]
pub struct Store {
    pub key: RsaKey,
    pub chain: Vec<Vec<u8>>,
}

fn strip(b: &[u8]) -> Vec<u8> {
    let start = b.iter().position(|&x| x != 0).unwrap_or(b.len());
    b[start..].to_vec()
}

/// The parts of a certificate the chain logic needs, owned.
struct Cert {
    der: Vec<u8>,
    subject: (Vec<u8>, String),
    issuer: (Vec<u8>, String),
    aki: Option<Vec<u8>>,
    ski: Option<Vec<u8>>,
    rsa: Option<(Vec<u8>, Vec<u8>)>,
}

impl Cert {
    fn parse(der: &[u8]) -> Option<Cert> {
        let (_, x) = X509Certificate::from_der(der).ok()?;
        let mut aki = None;
        let mut ski = None;
        for ext in x.extensions() {
            match ext.parsed_extension() {
                ParsedExtension::AuthorityKeyIdentifier(a) => {
                    aki = a.key_identifier.as_ref().map(|k| k.0.to_vec())
                }
                ParsedExtension::SubjectKeyIdentifier(k) => ski = Some(k.0.to_vec()),
                _ => {}
            }
        }
        let rsa = match x.public_key().parsed() {
            Ok(x509_parser::public_key::PublicKey::RSA(k)) => {
                Some((strip(k.modulus), strip(k.exponent)))
            }
            _ => None,
        };
        let name = |n: &X509Name| (n.as_raw().to_vec(), n.to_string());
        Some(Cert {
            der: der.to_vec(),
            subject: name(x.subject()),
            issuer: name(x.issuer()),
            aki,
            ski,
            rsa,
        })
    }

    /// GnuTLS's is_issuer(): the names match (byte for byte, or as strings,
    /// which ignores string tags), and if both certificates carry key
    /// identifiers, those match too.
    fn issued_by(&self, issuer: &Cert) -> bool {
        let names = self.issuer.0 == issuer.subject.0
            || (!self.issuer.0.is_empty() && self.issuer.1 == issuer.subject.1);
        names
            && match (&self.aki, &issuer.ski) {
                (Some(a), Some(s)) => a == s,
                _ => true,
            }
    }
}

/// Parses `pfx` with `password` (empty when the caller passed none).
pub fn open(pfx: &[u8], password: &str) -> Result<Store, Error> {
    let archive = Pkcs12Archive::from_pkcs12(pfx, password).map_err(|_| Error::Parse)?;
    let bag = archive.keys.first().ok_or(Error::NoKey)?;
    let info = pkcs8::PrivateKeyInfoRef::from_der(bag.key.as_der()).map_err(|_| Error::Parse)?;
    if info.algorithm.oid.to_string() != RSA_ENCRYPTION {
        return Err(Error::NotRsa);
    }
    let k =
        pkcs1::RsaPrivateKeyRef::from_der(info.private_key.as_bytes()).map_err(|_| Error::Parse)?;
    let key = RsaKey {
        n: strip(k.modulus.as_bytes()),
        e: strip(k.public_exponent.as_bytes()),
        d: strip(k.private_exponent.as_bytes()),
        p: strip(k.prime1.as_bytes()),
        q: strip(k.prime2.as_bytes()),
        dp: strip(k.exponent1.as_bytes()),
        dq: strip(k.exponent2.as_bytes()),
        qinv: strip(k.coefficient.as_bytes()),
    };

    let mut leaf = None;
    let mut extra = Vec::new();
    for bag in &archive.certs {
        let cert = Cert::parse(bag.cert.as_der()).ok_or(Error::Parse)?;
        let matches = cert
            .rsa
            .as_ref()
            .is_some_and(|(n, e)| *n == key.n && *e == key.e);
        if !matches {
            extra.push(cert);
        } else if leaf.is_none() {
            leaf = Some(cert);
        }
    }
    let mut chain = vec![leaf.ok_or(Error::NoCert)?];

    // GnuTLS's make_chain(): take the first remaining issuer of the last
    // link (swap-removing it, then rescanning from the start), skipping
    // self-signed certificates.
    let mut i = 0;
    while i < extra.len() {
        let last = chain.last().expect("chain starts with the leaf");
        if last.issued_by(&extra[i]) && !extra[i].issued_by(&extra[i]) {
            chain.push(extra.swap_remove(i));
            i = 0;
        } else {
            i += 1;
        }
    }

    Ok(Store {
        key,
        chain: chain.into_iter().map(|c| c.der).collect(),
    })
}

/// Little-endian copy of `src` into `dst`, zero-padded; false if it doesn't fit.
fn put_le(dst: &mut [u8], src: &[u8]) -> bool {
    if src.len() > dst.len() {
        return false;
    }
    dst.fill(0);
    for (d, s) in dst.iter_mut().zip(src.iter().rev()) {
        *d = *s;
    }
    true
}

/// Size of the PRIVATEKEYBLOB body after the BLOBHEADER and RSAPUBKEY.
pub fn blob_body_size(bits: u32) -> usize {
    (bits * 9 / 16) as usize
}

/// Fills a PRIVATEKEYBLOB body: modulus, p, q, dp, dq, qinv, d, each
/// little-endian at the fixed CAPI width. `out` must be
/// blob_body_size(bits) long. False if a component doesn't fit.
pub fn write_blob_body(key: &RsaKey, out: &mut [u8]) -> bool {
    let bits = key.bits() as usize;
    let (full, half) = (bits / 8, bits / 16);
    let parts: [(&[u8], usize); 7] = [
        (&key.n, full),
        (&key.p, half),
        (&key.q, half),
        (&key.dp, half),
        (&key.dq, half),
        (&key.qinv, half),
        (&key.d, full),
    ];
    let mut off = 0;
    for (src, len) in parts {
        let Some(dst) = out.get_mut(off..off + len) else {
            return false;
        };
        if !put_le(dst, src) {
            return false;
        }
        off += len;
    }
    true
}

/// The public exponent as a u32, as RSAPUBKEY.pubexp holds it.
pub fn pubexp(key: &RsaKey) -> Option<u32> {
    if key.e.len() > 4 {
        return None;
    }
    Some(key.e.iter().fold(0, |acc, &b| (acc << 8) | u32::from(b)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The PFX from dlls/crypt32/tests/store.c (no password, RC2-40 + 3DES).
    fn store_pfx() -> Vec<u8> {
        test_pfx("dlls/crypt32/tests/store.c")
    }

    pub(crate) fn test_pfx(file: &str) -> Vec<u8> {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../").to_string() + file;
        let src = std::fs::read_to_string(path).unwrap();
        let start = src.find("pfxdata[] =").unwrap();
        let end = start + src[start..].find("};").unwrap();
        src[start..end]
            .split("0x")
            .skip(1)
            .map(|h| u8::from_str_radix(&h[..2], 16).unwrap())
            .collect()
    }

    #[test]
    fn opens_test_pfx() {
        for file in [
            "dlls/crypt32/tests/store.c",
            "dlls/secur32/tests/schannel.c",
            "dlls/winhttp/tests/winhttp.c",
        ] {
            let s = open(&test_pfx(file), "").unwrap_or_else(|e| panic!("{file}: {e:?}"));
            assert_eq!(s.chain.len(), 1, "{file}");
            assert!(s.key.bits() >= 512, "{file}");
            assert_eq!(pubexp(&s.key), Some(65537));
            let mut body = vec![0; blob_body_size(s.key.bits())];
            assert!(write_blob_body(&s.key, &mut body));
            // The blob starts with the modulus, little-endian.
            assert_eq!(
                body[..s.key.n.len()]
                    .iter()
                    .rev()
                    .copied()
                    .collect::<Vec<_>>(),
                s.key.n
            );
        }
    }

    /// openssl-made PFXs (tests/data): a 1024-bit leaf, its intermediate,
    /// a self-signed root and an unrelated self-signed certificate, under a
    /// non-ASCII password. The chain is leaf then intermediate; the root is
    /// left out as GnuTLS left it out.
    #[test]
    fn builds_chain() {
        let data = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/");
        let read = |f: &str| std::fs::read(format!("{data}{f}")).unwrap();
        for file in ["chain-aes.pfx", "chain-3des.pfx"] {
            let s = open(&read(file), "p\u{e4}ssword").unwrap_or_else(|e| panic!("{file}: {e:?}"));
            assert_eq!(s.chain, vec![read("leaf.der"), read("int.der")], "{file}");
            assert_eq!(s.key.bits(), 1024);
            assert_eq!(blob_body_size(1024), 576);
            assert_eq!(open(&read(file), "password").unwrap_err(), Error::Parse);
        }
    }

    #[test]
    fn wrong_password_fails() {
        assert_eq!(open(&store_pfx(), "nope").unwrap_err(), Error::Parse);
    }

    #[test]
    fn garbage_fails() {
        assert_eq!(open(b"\x30\x03\x02\x01\x03", "").unwrap_err(), Error::Parse);
        assert_eq!(open(&[], "").unwrap_err(), Error::Parse);
    }
}
