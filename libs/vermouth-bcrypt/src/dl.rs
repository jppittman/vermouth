//! Discrete-log primitives: DSA (FIPS 186) and finite-field Diffie-Hellman.

use num_bigint_dig::{BigUint, RandBigInt, RandPrime, prime::probably_prime};
use num_traits::{One, Zero};

use crate::rsa::invert;
use crate::util::*;

#[derive(Clone)]
pub struct DsaPub {
    pub p: BigUint,
    pub q: BigUint,
    pub g: BigUint,
    pub y: BigUint,
}

#[derive(Clone)]
pub struct DsaPriv {
    pub p: BigUint,
    pub q: BigUint,
    pub g: BigUint,
    pub y: BigUint,
    pub x: BigUint,
}

/// Subgroup size GnuTLS uses for a given modulus size.
fn subgroup_bits(bits: usize) -> usize {
    match bits {
        0..=1024 => 160,
        1025..=2048 => 224,
        _ => 256,
    }
}

/// Domain parameters (p, q, g) with |p| = `bits`, q | p-1.
fn generate_pqg(bits: usize) -> Result<(BigUint, BigUint, BigUint)> {
    let n = subgroup_bits(bits);
    if bits <= n + 1 {
        return Err(STATUS_INTERNAL_ERROR);
    }
    let mut rng = rng();
    let one = BigUint::one();
    let q = rng.gen_prime(n);
    let two_q = &q << 1;
    let p = loop {
        let x = rng.gen_biguint(bits) | (&one << (bits - 1));
        let c = &x % &two_q;
        let p = x - c + &one;
        if p.bits() == bits && probably_prime(&p, 20) {
            break p;
        }
    };
    let e = (&p - &one) / &q;
    let mut h = BigUint::from(2u32);
    let g = loop {
        let g = h.modpow(&e, &p);
        if g > one {
            break g;
        }
        h += &one;
    };
    Ok((p, q, g))
}

/// Random x in [1, q-1].
fn random_below(q: &BigUint) -> BigUint {
    let mut rng = rng();
    loop {
        let x = rng.gen_biguint_below(q);
        if !x.is_zero() {
            return x;
        }
    }
}

/// Leftmost min(|q|, |hash|) bits of the hash as an integer (FIPS 186-4 4.6).
fn hash_to_int(hash: &[u8], q: &BigUint) -> BigUint {
    let z = from_be(hash);
    let (hb, qb) = (hash.len() * 8, q.bits());
    if hb > qb { z >> (hb - qb) } else { z }
}

impl DsaPriv {
    pub fn generate(bits: usize) -> Result<DsaPriv> {
        let (p, q, g) = generate_pqg(bits)?;
        let x = random_below(&q);
        let y = g.modpow(&x, &p);
        Ok(DsaPriv { p, q, g, y, x })
    }

    /// GnuTLS recomputes y = g^x mod p when a private key arrives without it.
    pub fn from_pqgx(p: BigUint, q: BigUint, g: BigUint, x: BigUint) -> Result<DsaPriv> {
        if p.is_zero() || q.is_zero() {
            return Err(STATUS_INTERNAL_ERROR);
        }
        let y = g.modpow(&x, &p);
        Ok(DsaPriv { p, q, g, y, x })
    }

    pub fn public(&self) -> DsaPub {
        DsaPub {
            p: self.p.clone(),
            q: self.q.clone(),
            g: self.g.clone(),
            y: self.y.clone(),
        }
    }

    pub fn sign(&self, hash: &[u8]) -> Result<(BigUint, BigUint)> {
        let z = hash_to_int(hash, &self.q);
        loop {
            let k = random_below(&self.q);
            let r = self.g.modpow(&k, &self.p) % &self.q;
            if r.is_zero() {
                continue;
            }
            let k_inv = invert(&k, &self.q).ok_or(STATUS_INTERNAL_ERROR)?;
            let s = (k_inv * ((&z + &self.x * &r) % &self.q)) % &self.q;
            if !s.is_zero() {
                return Ok((r, s));
            }
        }
    }
}

impl DsaPub {
    pub fn verify(&self, hash: &[u8], r: &BigUint, s: &BigUint) -> bool {
        if r.is_zero() || s.is_zero() || r >= &self.q || s >= &self.q || self.p.is_zero() {
            return false;
        }
        let Some(w) = invert(s, &self.q) else {
            return false;
        };
        let z = hash_to_int(hash, &self.q);
        let u1 = (z * &w) % &self.q;
        let u2 = (r * &w) % &self.q;
        let v = ((self.g.modpow(&u1, &self.p) * self.y.modpow(&u2, &self.p)) % &self.p) % &self.q;
        &v == r
    }
}

#[derive(Clone)]
pub struct DhParams {
    pub p: BigUint,
    pub g: BigUint,
}

#[derive(Clone)]
pub struct DhPub {
    pub params: DhParams,
    pub y: BigUint,
}

#[derive(Clone)]
pub struct DhPriv {
    pub params: DhParams,
    pub y: BigUint,
    pub x: BigUint,
}

impl DhParams {
    pub fn generate(bits: usize) -> Result<DhParams> {
        let (p, _q, g) = generate_pqg(bits)?;
        Ok(DhParams { p, g })
    }
}

impl DhPriv {
    /// A key pair in the given group. Without the subgroup order we pick x
    /// with twice the subgroup strength, below p - 1.
    pub fn generate(params: DhParams) -> Result<DhPriv> {
        let one = BigUint::one();
        if params.p <= BigUint::from(3u32) {
            return Err(STATUS_INTERNAL_ERROR);
        }
        let pm1 = &params.p - &one;
        let x_bits = (2 * subgroup_bits(params.p.bits())).min(params.p.bits() - 1);
        let mut rng = rng();
        let x = loop {
            let x = rng.gen_biguint(x_bits);
            if x > one && x < pm1 {
                break x;
            }
        };
        let y = params.g.modpow(&x, &params.p);
        Ok(DhPriv { params, y, x })
    }

    pub fn public(&self) -> DhPub {
        DhPub {
            params: self.params.clone(),
            y: self.y.clone(),
        }
    }

    /// Raw shared secret y_peer^x mod p, rejecting degenerate peer values.
    pub fn derive(&self, peer: &DhPub) -> Result<BigUint> {
        let p = &self.params.p;
        let one = BigUint::one();
        if &peer.params.p != p || peer.y <= one || peer.y >= p - &one {
            return Err(STATUS_INTERNAL_ERROR);
        }
        Ok(peer.y.modpow(&self.x, p))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dsa_sign_verify() {
        let k = DsaPriv::generate(512).unwrap();
        assert_eq!(k.p.bits(), 512);
        assert_eq!(k.q.bits(), 160);
        let h = Hash::Sha1.digest(&[b"msg"]).unwrap();
        let (r, s) = k.sign(&h).unwrap();
        assert!(k.public().verify(&h, &r, &s));
        let h2 = Hash::Sha1.digest(&[b"other"]).unwrap();
        assert!(!k.public().verify(&h2, &r, &s));
    }

    #[test]
    fn dh_agreement() {
        let params = DhParams::generate(512).unwrap();
        let a = DhPriv::generate(params.clone()).unwrap();
        let b = DhPriv::generate(params).unwrap();
        assert_eq!(
            a.derive(&b.public()).unwrap(),
            b.derive(&a.public()).unwrap()
        );
    }
}
