//! NIST P-256/P-384/P-521 ECDSA and ECDH on the RustCrypto curve crates.
//!
//! Keys are kept as fixed-size big-endian coordinates, like the CNG blobs,
//! and turned into curve objects per operation. Prehashes go to the curve
//! crates unpadded: they take the leftmost bits of the order size, and
//! left-padding would shift a short hash on P-521 (521 bits in 66 bytes).

use ecdsa::signature::hazmat::{PrehashSigner, PrehashVerifier};

use crate::util::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Curve {
    P256,
    P384,
    P521,
}

impl Curve {
    /// Bytes per coordinate / scalar (the CNG cbKey).
    pub fn size(self) -> usize {
        match self {
            Curve::P256 => 32,
            Curve::P384 => 48,
            Curve::P521 => 66,
        }
    }
}

#[derive(Clone)]
pub struct EccPub {
    pub curve: Curve,
    pub x: Vec<u8>,
    pub y: Vec<u8>,
}

#[derive(Clone)]
pub struct EccPriv {
    pub curve: Curve,
    pub x: Vec<u8>,
    pub y: Vec<u8>,
    pub d: Vec<u8>,
}

/// Normalizes an imported big-endian value to exactly the curve size.
fn fit(curve: Curve, v: &[u8]) -> Result<Vec<u8>> {
    to_fixed(&from_be(v), curve.size()).ok_or(STATUS_INTERNAL_ERROR)
}

fn sec1(x: &[u8], y: &[u8]) -> Vec<u8> {
    let mut v = vec![4u8];
    v.extend_from_slice(x);
    v.extend_from_slice(y);
    v
}

macro_rules! per_curve {
    ($curve:expr, $c:ident => $body:expr) => {
        match $curve {
            Curve::P256 => {
                use p256 as $c;
                $body
            }
            Curve::P384 => {
                use p384 as $c;
                $body
            }
            Curve::P521 => {
                use p521 as $c;
                $body
            }
        }
    };
}

impl EccPub {
    pub fn new(curve: Curve, x: &[u8], y: &[u8]) -> Result<EccPub> {
        let (x, y) = (fit(curve, x)?, fit(curve, y)?);
        let ok = per_curve!(curve, c => c::PublicKey::from_sec1_bytes(&sec1(&x, &y)).is_ok());
        if !ok {
            return Err(STATUS_INTERNAL_ERROR);
        }
        Ok(EccPub { curve, x, y })
    }

    /// r||s signature check; `sig` halves are big-endian r and s.
    pub fn verify(&self, hash: &[u8], sig: &[u8]) -> bool {
        let n = self.curve.size();
        let (r, s) = sig.split_at(sig.len() / 2);
        let (Some(r), Some(s)) = (to_fixed(&from_be(r), n), to_fixed(&from_be(s), n)) else {
            return false;
        };
        let point = sec1(&self.x, &self.y);
        per_curve!(self.curve, c => {
            let Ok(vk) = c::ecdsa::VerifyingKey::from_sec1_bytes(&point) else { return false };
            let Ok(sig) = c::ecdsa::Signature::from_scalars(
                c::FieldBytes::try_from(&r[..]).unwrap(),
                c::FieldBytes::try_from(&s[..]).unwrap(),
            ) else {
                return false;
            };
            vk.verify_prehash(hash, &sig).is_ok()
        })
    }
}

impl EccPriv {
    pub fn generate(curve: Curve) -> Result<EccPriv> {
        let n = curve.size();
        loop {
            let mut d = vec![0u8; n];
            random_bytes(&mut d);
            if curve == Curve::P521 {
                d[0] &= 1;
            }
            if let Ok(k) = EccPriv::from_d(curve, &d) {
                return Ok(k);
            }
        }
    }

    fn from_d(curve: Curve, d: &[u8]) -> Result<EccPriv> {
        let point: Vec<u8> = per_curve!(curve, c => {
            let sk = c::ecdsa::SigningKey::from_slice(d).map_err(|_| STATUS_INTERNAL_ERROR)?;
            sk.verifying_key().to_sec1_point(false).as_bytes().to_vec()
        });
        let n = curve.size();
        Ok(EccPriv {
            curve,
            x: point[1..1 + n].to_vec(),
            y: point[1 + n..].to_vec(),
            d: d.to_vec(),
        })
    }

    /// Import x, y, d as given (the public point is kept, not recomputed),
    /// rejecting points off the curve and out-of-range scalars.
    pub fn new(curve: Curve, x: &[u8], y: &[u8], d: &[u8]) -> Result<EccPriv> {
        let public = EccPub::new(curve, x, y)?;
        let d = fit(curve, d)?;
        per_curve!(curve, c => {
            c::ecdsa::SigningKey::from_slice(&d).map_err(|_| STATUS_INTERNAL_ERROR)?;
        });
        Ok(EccPriv {
            curve,
            x: public.x,
            y: public.y,
            d,
        })
    }

    pub fn public(&self) -> EccPub {
        EccPub {
            curve: self.curve,
            x: self.x.clone(),
            y: self.y.clone(),
        }
    }

    /// Signature as fixed-size r||s.
    pub fn sign(&self, hash: &[u8]) -> Result<Vec<u8>> {
        per_curve!(self.curve, c => {
            let sk = c::ecdsa::SigningKey::from_slice(&self.d).map_err(|_| STATUS_INTERNAL_ERROR)?;
            let sig: c::ecdsa::Signature = sk.sign_prehash(hash).map_err(|_| STATUS_INTERNAL_ERROR)?;
            Ok(sig.to_bytes().to_vec())
        })
    }

    /// ECDH: the x coordinate of d * Q_peer.
    pub fn derive(&self, peer: &EccPub) -> Result<Vec<u8>> {
        if peer.curve != self.curve {
            return Err(STATUS_INTERNAL_ERROR);
        }
        let point = sec1(&peer.x, &peer.y);
        per_curve!(self.curve, c => {
            let sk = c::SecretKey::from_slice(&self.d).map_err(|_| STATUS_INTERNAL_ERROR)?;
            let pk = c::PublicKey::from_sec1_bytes(&point).map_err(|_| STATUS_INTERNAL_ERROR)?;
            let shared = c::ecdh::diffie_hellman(sk.to_nonzero_scalar(), pk.as_affine());
            Ok(shared.raw_secret_bytes().to_vec())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_verify_all_curves() {
        for curve in [Curve::P256, Curve::P384, Curve::P521] {
            let k = EccPriv::generate(curve).unwrap();
            for hash_len in [20, 32, 48, 64] {
                let h = vec![0x5a; hash_len];
                let sig = k.sign(&h).unwrap();
                assert_eq!(sig.len(), 2 * curve.size());
                assert!(k.public().verify(&h, &sig), "{curve:?} {hash_len}");
                let mut bad = sig.clone();
                bad[3] ^= 1;
                assert!(!k.public().verify(&h, &bad));
            }
        }
    }

    #[test]
    fn ecdh_agreement() {
        for curve in [Curve::P256, Curve::P384, Curve::P521] {
            let a = EccPriv::generate(curve).unwrap();
            let b = EccPriv::generate(curve).unwrap();
            assert_eq!(
                a.derive(&b.public()).unwrap(),
                b.derive(&a.public()).unwrap()
            );
        }
    }

    #[test]
    fn rejects_point_off_curve() {
        let k = EccPriv::generate(Curve::P256).unwrap();
        let mut y = k.y.clone();
        y[31] ^= 1;
        assert!(EccPub::new(Curve::P256, &k.x, &y).is_err());
    }
}
