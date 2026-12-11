//! Symmetric ciphers with GnuTLS cipher-handle semantics.
//!
//! bcrypt drives a handle much like gnutls_cipher_hd_t: it is created lazily
//! from the key's secret and IV, keeps chaining state across calls (CBC
//! feeds blocks one at a time, ECB is CBC with a zero IV reset after every
//! block), and is dropped on vector reset. GCM gets its AAD, then the whole
//! message in one call, then the tag.

use aes::cipher::{Array, BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use aes::{Aes128, Aes192, Aes256};
use des::TdesEde3;
use ghash::GHash;
use ghash::universal_hash::UniversalHash;

use crate::sys::{alg_id, chain_mode};
use crate::util::*;

enum Block {
    Aes128(Aes128),
    Aes192(Aes192),
    Aes256(Aes256),
    Tdes(TdesEde3),
}

impl Block {
    fn size(&self) -> usize {
        match self {
            Block::Tdes(_) => 8,
            _ => 16,
        }
    }

    fn encrypt(&self, b: &mut [u8]) {
        match self {
            Block::Aes128(c) => c.encrypt_block(b.try_into().unwrap()),
            Block::Aes192(c) => c.encrypt_block(b.try_into().unwrap()),
            Block::Aes256(c) => c.encrypt_block(b.try_into().unwrap()),
            Block::Tdes(c) => c.encrypt_block(b.try_into().unwrap()),
        }
    }

    fn decrypt(&self, b: &mut [u8]) {
        match self {
            Block::Aes128(c) => c.decrypt_block(b.try_into().unwrap()),
            Block::Aes192(c) => c.decrypt_block(b.try_into().unwrap()),
            Block::Aes256(c) => c.decrypt_block(b.try_into().unwrap()),
            Block::Tdes(c) => c.decrypt_block(b.try_into().unwrap()),
        }
    }

    fn aes(secret: &[u8]) -> Option<Block> {
        Some(match secret.len() {
            16 => Block::Aes128(Aes128::new_from_slice(secret).ok()?),
            24 => Block::Aes192(Aes192::new_from_slice(secret).ok()?),
            32 => Block::Aes256(Aes256::new_from_slice(secret).ok()?),
            _ => return None,
        })
    }
}

enum Mode {
    /// Also used for ECB, which bcrypt emulates with a per-block zero IV.
    Cbc { iv: Vec<u8> },
    /// AES-CFB8, as GnuTLS implements BCRYPT_CHAIN_MODE_CFB.
    Cfb8 { reg: Vec<u8> },
    Gcm {
        j0: [u8; 16],
        counter: u32,
        ghash: GHash,
        aad_len: u64,
        text_len: u64,
        tag: Option<[u8; 16]>,
    },
}

pub struct Cipher {
    block: Block,
    mode: Mode,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Cbc,
    Cfb8,
    Gcm,
}

impl Cipher {
    /// gnutls.c get_gnutls_cipher + gnutls_cipher_init. `iv` is None when the
    /// key has no vector, which GnuTLS treats as all-zero.
    pub fn new(alg: alg_id, mode: chain_mode, secret: &[u8], iv: Option<&[u8]>) -> Result<Cipher> {
        use chain_mode::*;
        let (block, kind) = match alg {
            alg_id::ALG_ID_3DES => match mode {
                CHAIN_MODE_CBC if secret.len() == 24 => (
                    Block::Tdes(
                        TdesEde3::new_from_slice(secret).map_err(|_| STATUS_INTERNAL_ERROR)?,
                    ),
                    Kind::Cbc,
                ),
                CHAIN_MODE_CBC => return Err(STATUS_INTERNAL_ERROR),
                _ => return Err(STATUS_NOT_SUPPORTED),
            },
            alg_id::ALG_ID_AES => {
                let kind = match mode {
                    CHAIN_MODE_GCM if secret.len() == 16 || secret.len() == 32 => Kind::Gcm,
                    CHAIN_MODE_ECB | CHAIN_MODE_CBC => Kind::Cbc,
                    CHAIN_MODE_CFB => Kind::Cfb8,
                    _ => return Err(STATUS_NOT_SUPPORTED),
                };
                (Block::aes(secret).ok_or(STATUS_NOT_SUPPORTED)?, kind)
            }
            _ => return Err(STATUS_NOT_SUPPORTED),
        };

        let bs = block.size();
        let mode = match kind {
            Kind::Cbc | Kind::Cfb8 => {
                let iv = match iv {
                    Some(v) if v.len() == bs => v.to_vec(),
                    Some(_) => return Err(STATUS_INTERNAL_ERROR),
                    None => vec![0; bs],
                };
                if kind == Kind::Cbc {
                    Mode::Cbc { iv }
                } else {
                    Mode::Cfb8 { reg: iv }
                }
            }
            Kind::Gcm => {
                // GnuTLS only accepts the standard 96-bit GCM nonce.
                let nonce = match iv {
                    Some(v) if v.len() == 12 => v,
                    _ => return Err(STATUS_INTERNAL_ERROR),
                };
                let mut h = [0u8; 16];
                block.encrypt(&mut h);
                let mut j0 = [0u8; 16];
                j0[..12].copy_from_slice(nonce);
                j0[15] = 1;
                Mode::Gcm {
                    j0,
                    counter: 1,
                    ghash: GHash::new(&Array::from(h)),
                    aad_len: 0,
                    text_len: 0,
                    tag: None,
                }
            }
        };
        Ok(Cipher { block, mode })
    }

    pub fn add_auth(&mut self, aad: &[u8]) -> Result<()> {
        match &mut self.mode {
            Mode::Gcm {
                ghash,
                aad_len,
                text_len: 0,
                ..
            } => {
                ghash.update_padded(aad);
                *aad_len += aad.len() as u64;
                Ok(())
            }
            _ => Err(STATUS_INTERNAL_ERROR),
        }
    }

    pub fn encrypt(&mut self, input: &[u8], output: &mut [u8]) -> Result<()> {
        self.crypt(input, output, true)
    }

    pub fn decrypt(&mut self, input: &[u8], output: &mut [u8]) -> Result<()> {
        self.crypt(input, output, false)
    }

    fn crypt(&mut self, input: &[u8], output: &mut [u8], enc: bool) -> Result<()> {
        if output.len() < input.len() {
            return Err(STATUS_INTERNAL_ERROR);
        }
        let output = &mut output[..input.len()];
        let bs = self.block.size();
        match &mut self.mode {
            Mode::Cbc { iv } => {
                if !input.len().is_multiple_of(bs) {
                    return Err(STATUS_INTERNAL_ERROR);
                }
                for (src, dst) in input.chunks(bs).zip(output.chunks_mut(bs)) {
                    if enc {
                        for i in 0..bs {
                            dst[i] = src[i] ^ iv[i];
                        }
                        self.block.encrypt(dst);
                        iv.copy_from_slice(dst);
                    } else {
                        dst.copy_from_slice(src);
                        self.block.decrypt(dst);
                        for i in 0..bs {
                            dst[i] ^= iv[i];
                        }
                        iv.copy_from_slice(src);
                    }
                }
            }
            Mode::Cfb8 { reg } => {
                let mut ks = vec![0u8; bs];
                for (&c_in, c_out) in input.iter().zip(output.iter_mut()) {
                    ks.copy_from_slice(reg);
                    self.block.encrypt(&mut ks);
                    *c_out = c_in ^ ks[0];
                    let feedback = if enc { *c_out } else { c_in };
                    reg.copy_within(1.., 0);
                    reg[bs - 1] = feedback;
                }
            }
            Mode::Gcm {
                j0,
                counter,
                ghash,
                text_len,
                tag,
                ..
            } => {
                if tag.is_some() {
                    return Err(STATUS_INTERNAL_ERROR);
                }
                if !enc {
                    ghash.update_padded(input);
                }
                for (src, dst) in input.chunks(16).zip(output.chunks_mut(16)) {
                    *counter = counter.wrapping_add(1);
                    let mut ks = *j0;
                    ks[12..].copy_from_slice(&counter.to_be_bytes());
                    self.block.encrypt(&mut ks);
                    for i in 0..src.len() {
                        dst[i] = src[i] ^ ks[i];
                    }
                }
                if enc {
                    ghash.update_padded(output);
                }
                *text_len += input.len() as u64;
            }
        }
        Ok(())
    }

    /// The GCM tag, truncated to `out.len()` (bcrypt allows 12 to 16 bytes).
    pub fn tag(&mut self, out: &mut [u8]) -> Result<()> {
        let block = &self.block;
        let Mode::Gcm {
            j0,
            ghash,
            aad_len,
            text_len,
            tag,
            ..
        } = &mut self.mode
        else {
            return Err(STATUS_INTERNAL_ERROR);
        };
        let t = match tag {
            Some(t) => *t,
            None => {
                let mut lens = [0u8; 16];
                lens[..8].copy_from_slice(&(*aad_len * 8).to_be_bytes());
                lens[8..].copy_from_slice(&(*text_len * 8).to_be_bytes());
                let mut g = ghash.clone();
                g.update_padded(&lens);
                let s = g.finalize();
                let mut ek = *j0;
                block.encrypt(&mut ek);
                let mut t = [0u8; 16];
                for i in 0..16 {
                    t[i] = s[i] ^ ek[i];
                }
                *tag = Some(t);
                t
            }
        };
        if out.len() > 16 {
            return Err(STATUS_INTERNAL_ERROR);
        }
        out.copy_from_slice(&t[..out.len()]);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn aes128_cbc_sp800_38a() {
        let key = hex("2b7e151628aed2a6abf7158809cf4f3c");
        let iv = hex("000102030405060708090a0b0c0d0e0f");
        let pt = hex("6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e51");
        let ct = hex("7649abac8119b246cee98e9b12e9197d5086cb9b507219ee95db113a917678b2");
        let mut c = Cipher::new(
            alg_id::ALG_ID_AES,
            chain_mode::CHAIN_MODE_CBC,
            &key,
            Some(&iv),
        )
        .unwrap();
        let mut out = vec![0; 32];
        // bcrypt feeds one block per call; chaining must carry across calls.
        c.encrypt(&pt[..16], &mut out[..16]).unwrap();
        c.encrypt(&pt[16..], &mut out[16..]).unwrap();
        assert_eq!(out, ct);
        let mut d = Cipher::new(
            alg_id::ALG_ID_AES,
            chain_mode::CHAIN_MODE_CBC,
            &key,
            Some(&iv),
        )
        .unwrap();
        let mut back = vec![0; 32];
        d.decrypt(&ct, &mut back).unwrap();
        assert_eq!(back, pt);
    }

    #[test]
    fn aes128_cfb8_sp800_38a() {
        let key = hex("2b7e151628aed2a6abf7158809cf4f3c");
        let iv = hex("000102030405060708090a0b0c0d0e0f");
        let pt = hex("6bc1bee22e409f96e93d7e117393172aae2d");
        let ct = hex("3b79424c9c0dd436bace9e0ed4586a4f32b9");
        let mut c = Cipher::new(
            alg_id::ALG_ID_AES,
            chain_mode::CHAIN_MODE_CFB,
            &key,
            Some(&iv),
        )
        .unwrap();
        let mut out = vec![0; pt.len()];
        c.encrypt(&pt, &mut out).unwrap();
        assert_eq!(out, ct);
        let mut d = Cipher::new(
            alg_id::ALG_ID_AES,
            chain_mode::CHAIN_MODE_CFB,
            &key,
            Some(&iv),
        )
        .unwrap();
        let mut back = vec![0; pt.len()];
        d.decrypt(&ct, &mut back).unwrap();
        assert_eq!(back, pt);
    }

    #[test]
    fn aes128_gcm_test_case_4() {
        // McGrew & Viega GCM spec, test case 4.
        let key = hex("feffe9928665731c6d6a8f9467308308");
        let iv = hex("cafebabefacedbaddecaf888");
        let pt = hex(
            "d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525b16aedf5aa0de657ba637b39",
        );
        let aad = hex("feedfacedeadbeeffeedfacedeadbeefabaddad2");
        let ct = hex(
            "42831ec2217774244b7221b784d0d49ce3aa212f2c02a4e035c17e2329aca12e21d514b25466931c7d8f6a5aac84aa051ba30b396a0aac973d58e091",
        );
        let tag = hex("5bc94fbc3221a5db94fae95ae7121a47");
        let mut c = Cipher::new(
            alg_id::ALG_ID_AES,
            chain_mode::CHAIN_MODE_GCM,
            &key,
            Some(&iv),
        )
        .unwrap();
        c.add_auth(&aad).unwrap();
        let mut out = vec![0; pt.len()];
        c.encrypt(&pt, &mut out).unwrap();
        assert_eq!(out, ct);
        let mut t = [0u8; 16];
        c.tag(&mut t).unwrap();
        assert_eq!(t.to_vec(), tag);

        let mut d = Cipher::new(
            alg_id::ALG_ID_AES,
            chain_mode::CHAIN_MODE_GCM,
            &key,
            Some(&iv),
        )
        .unwrap();
        d.add_auth(&aad).unwrap();
        let mut back = vec![0; ct.len()];
        d.decrypt(&ct, &mut back).unwrap();
        assert_eq!(back, pt);
        let mut t2 = [0u8; 12];
        d.tag(&mut t2).unwrap();
        assert_eq!(t2.to_vec(), tag[..12]);
    }

    #[test]
    fn tdes_cbc_roundtrip_and_unsupported_modes() {
        let key = hex("0123456789abcdef23456789abcdef01456789abcdef0123");
        let mut c =
            Cipher::new(alg_id::ALG_ID_3DES, chain_mode::CHAIN_MODE_CBC, &key, None).unwrap();
        let pt = *b"8 bytes!16 bytes";
        let mut ct = [0u8; 16];
        c.encrypt(&pt, &mut ct).unwrap();
        let mut d =
            Cipher::new(alg_id::ALG_ID_3DES, chain_mode::CHAIN_MODE_CBC, &key, None).unwrap();
        let mut back = [0u8; 16];
        d.decrypt(&ct, &mut back).unwrap();
        assert_eq!(back, pt);
        assert_eq!(
            Cipher::new(alg_id::ALG_ID_3DES, chain_mode::CHAIN_MODE_ECB, &key, None).err(),
            Some(STATUS_NOT_SUPPORTED)
        );
        assert_eq!(
            Cipher::new(alg_id::ALG_ID_AES, chain_mode::CHAIN_MODE_GCM, &key, None).err(),
            Some(STATUS_NOT_SUPPORTED)
        );
    }
}
