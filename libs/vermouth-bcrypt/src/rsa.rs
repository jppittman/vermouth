//! RSA with PKCS#1 v1.5, PSS and OAEP (RFC 8017), on num-bigint-dig.
//!
//! Hand-rolled rather than the `rsa` crate because bcrypt (and its tests)
//! need 512-bit keys and raw component import/export that `rsa` 0.10
//! deliberately refuses. Private operations use RSA blinding.

use num_bigint_dig::{BigUint, ModInverse, RandBigInt, RandPrime};
use num_integer::Integer;
use num_traits::{One, Zero};

use crate::util::*;

#[derive(Clone)]
pub struct RsaPub {
    pub n: BigUint,
    pub e: BigUint,
}

#[derive(Clone)]
pub struct RsaPriv {
    pub n: BigUint,
    pub e: BigUint,
    pub d: BigUint,
    pub p: BigUint,
    pub q: BigUint,
}

impl RsaPriv {
    /// From e, p, q (CNG private blobs carry no d): d = e^-1 mod (p-1)(q-1),
    /// as GnuTLS computes it.
    pub fn from_epq(e: BigUint, p: BigUint, q: BigUint) -> Result<RsaPriv> {
        let one = BigUint::one();
        if p <= one || q <= one || e.is_zero() {
            return Err(STATUS_INTERNAL_ERROR);
        }
        let phi = (&p - &one) * (&q - &one);
        let d = invert(&e, &phi).ok_or(STATUS_INTERNAL_ERROR)?;
        Ok(RsaPriv {
            n: &p * &q,
            e,
            d,
            p,
            q,
        })
    }

    pub fn generate(bits: usize) -> Result<RsaPriv> {
        if bits < 16 {
            return Err(STATUS_INTERNAL_ERROR);
        }
        let mut rng = rng();
        let e = BigUint::from(65537u32);
        loop {
            let p = rng.gen_prime(bits - bits / 2);
            let q = rng.gen_prime(bits / 2);
            if p == q || (&p * &q).bits() != bits {
                continue;
            }
            if let Ok(k) = RsaPriv::from_epq(e.clone(), p, q) {
                return Ok(k);
            }
        }
    }

    pub fn public(&self) -> RsaPub {
        RsaPub {
            n: self.n.clone(),
            e: self.e.clone(),
        }
    }

    pub fn dp(&self) -> BigUint {
        &self.d % (&self.p - BigUint::one())
    }

    pub fn dq(&self) -> BigUint {
        &self.d % (&self.q - BigUint::one())
    }

    /// CRT coefficient q^-1 mod p.
    pub fn qinv(&self) -> BigUint {
        invert(&self.q, &self.p).unwrap_or_default()
    }

    fn k(&self) -> usize {
        self.n.bits().div_ceil(8)
    }

    /// m^d mod n, blinded: (m * r^e)^d * r^-1.
    fn private_op(&self, m: &BigUint) -> Result<BigUint> {
        if m >= &self.n {
            return Err(STATUS_INTERNAL_ERROR);
        }
        let mut rng = rng();
        let (r, r_inv) = loop {
            let r = rng.gen_biguint_below(&self.n);
            if r.is_zero() {
                continue;
            }
            if let Some(inv) = invert(&r, &self.n) {
                break (r, inv);
            }
        };
        let blinded = (m * r.modpow(&self.e, &self.n)) % &self.n;
        let s = blinded.modpow(&self.d, &self.n);
        Ok((s * r_inv) % &self.n)
    }

    pub fn sign_pkcs1(&self, hash: Option<Hash>, digest: &[u8]) -> Result<Vec<u8>> {
        let k = self.k();
        let em = pkcs1_sign_em(k, hash, digest)?;
        let s = self.private_op(&from_be(&em))?;
        to_fixed(&s, k).ok_or(STATUS_INTERNAL_ERROR)
    }

    pub fn sign_pss(&self, hash: Hash, digest: &[u8], salt_len: usize) -> Result<Vec<u8>> {
        let mod_bits = self.n.bits();
        let mut salt = vec![0u8; salt_len];
        random_bytes(&mut salt);
        let em = pss_encode(hash, digest, &salt, mod_bits - 1)?;
        let s = self.private_op(&from_be(&em))?;
        to_fixed(&s, self.k()).ok_or(STATUS_INTERNAL_ERROR)
    }

    pub fn decrypt_pkcs1(&self, c: &[u8]) -> Result<Vec<u8>> {
        let k = self.k();
        let em = to_fixed(&self.private_op(&from_be(c))?, k).ok_or(STATUS_INTERNAL_ERROR)?;
        if em.len() < 11 || em[0] != 0 || em[1] != 2 {
            return Err(STATUS_INTERNAL_ERROR);
        }
        let sep = em[2..]
            .iter()
            .position(|&b| b == 0)
            .ok_or(STATUS_INTERNAL_ERROR)?
            + 2;
        if sep < 10 {
            return Err(STATUS_INTERNAL_ERROR);
        }
        Ok(em[sep + 1..].to_vec())
    }

    pub fn decrypt_oaep(&self, hash: Hash, label: &[u8], c: &[u8]) -> Result<Vec<u8>> {
        let k = self.k();
        let h_len = hash.size();
        if k < 2 * h_len + 2 {
            return Err(STATUS_INTERNAL_ERROR);
        }
        let em = to_fixed(&self.private_op(&from_be(c))?, k).ok_or(STATUS_INTERNAL_ERROR)?;
        let (seed, db) = em[1..].split_at(h_len);
        let mut seed = seed.to_vec();
        let mut db = db.to_vec();
        xor(&mut seed, &mgf1(hash, &db, h_len)?);
        xor(&mut db, &mgf1(hash, &seed, k - h_len - 1)?);
        let l_hash = hash.digest(&[label])?;
        if em[0] != 0 || db[..h_len] != l_hash[..] {
            return Err(STATUS_INTERNAL_ERROR);
        }
        let rest = &db[h_len..];
        let one = rest
            .iter()
            .position(|&b| b != 0)
            .ok_or(STATUS_INTERNAL_ERROR)?;
        if rest[one] != 1 {
            return Err(STATUS_INTERNAL_ERROR);
        }
        Ok(rest[one + 1..].to_vec())
    }
}

impl RsaPub {
    fn k(&self) -> usize {
        self.n.bits().div_ceil(8)
    }

    fn public_op(&self, s: &[u8]) -> Result<BigUint> {
        let s = from_be(s);
        if s >= self.n {
            return Err(STATUS_INVALID_SIGNATURE);
        }
        Ok(s.modpow(&self.e, &self.n))
    }

    pub fn verify_pkcs1(&self, hash: Option<Hash>, digest: &[u8], sig: &[u8]) -> bool {
        let k = self.k();
        let (Ok(em), Ok(m)) = (pkcs1_sign_em(k, hash, digest), self.public_op(sig)) else {
            return false;
        };
        to_fixed(&m, k).is_some_and(|got| got == em)
    }

    pub fn verify_pss(&self, hash: Hash, digest: &[u8], sig: &[u8], salt_len: usize) -> bool {
        let Ok(m) = self.public_op(sig) else {
            return false;
        };
        pss_verify(hash, digest, &m, self.n.bits() - 1, salt_len)
    }

    pub fn encrypt_pkcs1(&self, msg: &[u8]) -> Result<Vec<u8>> {
        let k = self.k();
        if msg.len() + 11 > k {
            return Err(STATUS_INTERNAL_ERROR);
        }
        let mut em = vec![0u8; k];
        em[1] = 2;
        let ps = &mut em[2..k - msg.len() - 1];
        random_bytes(ps);
        for b in ps.iter_mut() {
            while *b == 0 {
                let mut x = [0u8];
                random_bytes(&mut x);
                *b = x[0];
            }
        }
        em[k - msg.len()..].copy_from_slice(msg);
        let c = from_be(&em).modpow(&self.e, &self.n);
        to_fixed(&c, k).ok_or(STATUS_INTERNAL_ERROR)
    }

    pub fn encrypt_oaep(&self, hash: Hash, label: &[u8], msg: &[u8]) -> Result<Vec<u8>> {
        let k = self.k();
        let h_len = hash.size();
        if k < 2 * h_len + 2 || msg.len() > k - 2 * h_len - 2 {
            return Err(STATUS_INTERNAL_ERROR);
        }
        let mut db = hash.digest(&[label])?;
        db.resize(k - h_len - 1 - msg.len() - 1, 0);
        db.push(1);
        db.extend_from_slice(msg);
        let mut seed = vec![0u8; h_len];
        random_bytes(&mut seed);
        xor(&mut db, &mgf1(hash, &seed, k - h_len - 1)?);
        xor(&mut seed, &mgf1(hash, &db, h_len)?);
        let mut em = vec![0u8];
        em.extend_from_slice(&seed);
        em.extend_from_slice(&db);
        let c = from_be(&em).modpow(&self.e, &self.n);
        to_fixed(&c, k).ok_or(STATUS_INTERNAL_ERROR)
    }
}

pub fn invert(a: &BigUint, m: &BigUint) -> Option<BigUint> {
    if m.is_zero() || !a.gcd(m).is_one() {
        return None;
    }
    a.mod_inverse(m)?.to_biguint()
}

fn xor(dst: &mut [u8], mask: &[u8]) {
    for (d, m) in dst.iter_mut().zip(mask) {
        *d ^= m;
    }
}

fn mgf1(hash: Hash, seed: &[u8], len: usize) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(len + hash.size());
    let mut counter = 0u32;
    while out.len() < len {
        out.extend(hash.digest(&[seed, &counter.to_be_bytes()])?);
        counter += 1;
    }
    out.truncate(len);
    Ok(out)
}

/// EMSA-PKCS1-v1_5. With no hash (bcrypt's NULL pszAlgId) the digest is
/// signed bare, like GnuTLS's TLS1 RSA mode.
fn pkcs1_sign_em(k: usize, hash: Option<Hash>, digest: &[u8]) -> Result<Vec<u8>> {
    let prefix = hash.map(Hash::digest_info_prefix).unwrap_or(&[]);
    let t_len = prefix.len() + digest.len();
    if t_len + 11 > k {
        return Err(STATUS_INTERNAL_ERROR);
    }
    let mut em = vec![0xffu8; k];
    em[0] = 0;
    em[1] = 1;
    em[k - t_len - 1] = 0;
    em[k - t_len..k - digest.len()].copy_from_slice(prefix);
    em[k - digest.len()..].copy_from_slice(digest);
    Ok(em)
}

fn pss_encode(hash: Hash, digest: &[u8], salt: &[u8], em_bits: usize) -> Result<Vec<u8>> {
    let h_len = hash.size();
    let em_len = em_bits.div_ceil(8);
    if digest.len() != h_len || em_len < h_len + salt.len() + 2 {
        return Err(STATUS_INTERNAL_ERROR);
    }
    let h = hash.digest(&[&[0u8; 8], digest, salt])?;
    let mut db = vec![0u8; em_len - salt.len() - h_len - 2];
    db.push(1);
    db.extend_from_slice(salt);
    xor(&mut db, &mgf1(hash, &h, em_len - h_len - 1)?);
    db[0] &= 0xff >> (8 * em_len - em_bits);
    let mut em = db;
    em.extend_from_slice(&h);
    em.push(0xbc);
    Ok(em)
}

fn pss_verify(hash: Hash, digest: &[u8], m: &BigUint, em_bits: usize, salt_len: usize) -> bool {
    let h_len = hash.size();
    let em_len = em_bits.div_ceil(8);
    if digest.len() != h_len || em_len < h_len + salt_len + 2 {
        return false;
    }
    let Some(em) = to_fixed(m, em_len) else {
        return false;
    };
    if em[em_len - 1] != 0xbc {
        return false;
    }
    let top_mask = !(0xffu8 >> (8 * em_len - em_bits));
    let (masked_db, rest) = em.split_at(em_len - h_len - 1);
    let h = &rest[..h_len];
    if masked_db[0] & top_mask != 0 {
        return false;
    }
    let Ok(mask) = mgf1(hash, h, masked_db.len()) else {
        return false;
    };
    let mut db = masked_db.to_vec();
    xor(&mut db, &mask);
    db[0] &= !top_mask;
    let ps_len = em_len - h_len - salt_len - 2;
    if db[..ps_len].iter().any(|&b| b != 0) || db[ps_len] != 1 {
        return false;
    }
    let salt = &db[db.len() - salt_len..];
    hash.digest(&[&[0u8; 8], digest, salt])
        .is_ok_and(|h2| h2 == h)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> RsaPriv {
        RsaPriv::generate(512).unwrap()
    }

    #[test]
    fn generated_key_is_consistent() {
        let k = key();
        assert_eq!(k.n.bits(), 512);
        assert_eq!(&k.p * &k.q, k.n);
        assert_eq!((&k.qinv() * &k.q) % &k.p, BigUint::one());
        let m = BigUint::from(12345u32);
        assert_eq!(k.private_op(&m.modpow(&k.e, &k.n)).unwrap(), m);
    }

    #[test]
    fn pkcs1_sign_verify() {
        let k = key();
        let digest = Hash::Sha1.digest(&[b"hello"]).unwrap();
        let sig = k.sign_pkcs1(Some(Hash::Sha1), &digest).unwrap();
        assert!(k.public().verify_pkcs1(Some(Hash::Sha1), &digest, &sig));
        assert!(!k.public().verify_pkcs1(Some(Hash::Sha256), &digest, &sig));
        let raw = k.sign_pkcs1(None, &digest).unwrap();
        assert!(k.public().verify_pkcs1(None, &digest, &raw));
    }

    #[test]
    fn pss_sign_verify() {
        let k = RsaPriv::generate(1024).unwrap();
        let digest = Hash::Sha256.digest(&[b"hello"]).unwrap();
        let sig = k.sign_pss(Hash::Sha256, &digest, 32).unwrap();
        assert!(k.public().verify_pss(Hash::Sha256, &digest, &sig, 32));
        assert!(!k.public().verify_pss(Hash::Sha256, &digest, &sig, 31));
    }

    #[test]
    fn encrypt_decrypt() {
        let k = key();
        let c = k.public().encrypt_pkcs1(b"secret").unwrap();
        assert_eq!(k.decrypt_pkcs1(&c).unwrap(), b"secret");
        let c = k
            .public()
            .encrypt_oaep(Hash::Sha1, b"label", b"secret")
            .unwrap();
        assert_eq!(k.decrypt_oaep(Hash::Sha1, b"label", &c).unwrap(), b"secret");
        assert!(k.decrypt_oaep(Hash::Sha1, b"other", &c).is_err());
    }
}
