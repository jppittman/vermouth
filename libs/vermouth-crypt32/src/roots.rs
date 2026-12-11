//! The host's trusted root certificates, for crypt32's Root store.
//!
//! On macOS these come from the system, admin and user trust settings. On
//! every platform, if that found nothing, the first of the well-known CA
//! bundle locations that yields a certificate is used: a PEM file, or a
//! directory of them (one level deep).

use std::collections::VecDeque;
use std::fs;
use std::path::Path;

const KNOWN_LOCATIONS: &[&str] = &[
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/ssl/certs",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/usr/share/ca-certificates/ca-bundle.crt",
    "/usr/local/share/certs/",
    "/etc/sfw/openssl/certs",
    "/etc/security/cacerts", // Android
];

/// Loads every root certificate, DER-encoded, in the order crypt32 gets them.
pub fn load() -> VecDeque<Vec<u8>> {
    let mut certs = VecDeque::new();
    #[cfg(target_os = "macos")]
    load_macos(&mut certs);
    for loc in KNOWN_LOCATIONS {
        if !certs.is_empty() {
            break;
        }
        import_path(Path::new(loc), true, &mut certs);
    }
    certs
}

#[cfg(target_os = "macos")]
fn load_macos(certs: &mut VecDeque<Vec<u8>>) {
    use security_framework::trust_settings::{Domain, TrustSettings};
    for domain in [Domain::System, Domain::Admin, Domain::User] {
        let Ok(iter) = TrustSettings::new(domain).iter() else {
            continue;
        };
        for cert in iter {
            certs.push_back(cert.to_der());
        }
    }
}

fn import_path(path: &Path, allow_dir: bool, certs: &mut VecDeque<Vec<u8>>) {
    let Ok(meta) = fs::metadata(path) else {
        return;
    };
    if meta.is_file() {
        if let Ok(data) = fs::read(path) {
            certs.extend(pem_certs(&data));
        }
    } else if meta.is_dir() && allow_dir {
        let Ok(dir) = fs::read_dir(path) else {
            return;
        };
        for entry in dir.flatten() {
            import_path(&entry.path(), false, certs);
        }
    }
}

/// Every CERTIFICATE block in a PEM file that decodes, in order.
pub fn pem_certs(data: &[u8]) -> Vec<Vec<u8>> {
    const HEADER: &[u8] = b"-----BEGIN CERTIFICATE-----";
    const TRAILER: &[u8] = b"-----END CERTIFICATE-----";
    let mut out = Vec::new();
    let mut body: Option<Vec<u8>> = None;
    for line in data.split(|&b| b == b'\n') {
        if line.starts_with(HEADER) {
            body = Some(Vec::new());
        } else if line.starts_with(TRAILER) {
            if let Some(cert) = body.take().as_deref().and_then(base64) {
                out.push(cert);
            }
        } else if let Some(b) = body.as_mut() {
            b.extend_from_slice(line);
        }
    }
    out
}

enum Sym {
    Value(u8),
    Pad,
    Space,
}

fn sym(c: u8) -> Option<Sym> {
    Some(match c {
        b'A'..=b'Z' => Sym::Value(c - b'A'),
        b'a'..=b'z' => Sym::Value(c - b'a' + 26),
        b'0'..=b'9' => Sym::Value(c - b'0' + 52),
        b'+' => Sym::Value(62),
        b'/' => Sym::Value(63),
        b'=' => Sym::Pad,
        b' ' | b'\t' | b'\r' | b'\n' => Sym::Space,
        _ => return None,
    })
}

/// Base64 as the C backend decoded it: whitespace anywhere, padding
/// optional, nothing but padding once it starts, and padding after a whole
/// quantum ends the input. None if invalid or empty.
pub fn base64(s: &[u8]) -> Option<Vec<u8>> {
    // Validate, as the C code's first pass did.
    let (mut valid, mut padded) = (0usize, false);
    for &c in s {
        let d = sym(c)?;
        match d {
            Sym::Space => continue,
            Sym::Value(_) if padded => return None,
            Sym::Pad if valid % 4 == 0 => break,
            _ => {}
        }
        valid += 1;
        if let Sym::Pad = d {
            padded = true;
            if valid % 4 == 0 {
                break;
            }
        }
    }
    if valid % 4 != 0 && padded {
        return None;
    }

    // Decode everything before the first padding character.
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut n) = (0u32, 0usize);
    for &c in s {
        match sym(c) {
            Some(Sym::Value(v)) => {
                acc = (acc << 6) | u32::from(v);
                n += 1;
                if n % 4 == 0 {
                    out.extend_from_slice(&acc.to_be_bytes()[1..]);
                    acc = 0;
                }
            }
            Some(Sym::Space) => {}
            _ => break,
        }
    }
    match n % 4 {
        0 => {}
        // A lone sextet carries no whole byte; C kept its six bits as one.
        1 => out.push((acc << 2) as u8),
        2 => out.push((acc >> 4) as u8),
        _ => out.extend_from_slice(&((acc >> 2) as u16).to_be_bytes()),
    }
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_c() {
        assert_eq!(base64(b"TWFu").unwrap(), b"Man");
        assert_eq!(base64(b"TWE=").unwrap(), b"Ma");
        assert_eq!(base64(b"TWE").unwrap(), b"Ma");
        assert_eq!(base64(b"TQ==").unwrap(), b"M");
        assert_eq!(base64(b"TQ").unwrap(), b"M");
        assert_eq!(base64(b"TW\r\nFu\n").unwrap(), b"Man");
        assert_eq!(base64(b"TQ=a"), None);
        assert_eq!(base64(b"TWE*"), None);
        assert_eq!(base64(b"TWE==").unwrap(), b"Ma");
        assert_eq!(base64(b"TWFu=junk!").unwrap(), b"Man");
        assert_eq!(base64(b""), None);
    }

    #[test]
    fn pem_blocks() {
        let pem = b"junk\n-----BEGIN CERTIFICATE-----\nTWFu\n-----END CERTIFICATE-----\n\
            -----BEGIN CERTIFICATE-----\r\n!!\r\n-----END CERTIFICATE-----\r\n\
            -----BEGIN CERTIFICATE-----\nTQ==\n-----END CERTIFICATE-----\n";
        assert_eq!(pem_certs(pem), vec![b"Man".to_vec(), b"M".to_vec()]);
    }

    #[test]
    fn loads_host_roots() {
        // The build machines carry a CA bundle; an empty result would mean
        // crypt32 sees no roots at all.
        if Path::new(KNOWN_LOCATIONS[0]).exists() {
            let roots = load();
            assert!(!roots.is_empty());
            assert!(roots.iter().all(|c| c[0] == 0x30));
        }
    }
}
