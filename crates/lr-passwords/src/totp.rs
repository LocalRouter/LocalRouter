//! One-time codes (RFC 6238), from the seeds password managers keep.

use hmac::{Hmac, Mac};
use sha1::Sha1;
use sha2::{Sha256, Sha512};
use url::Url;
use zeroize::Zeroizing;

use crate::{Error, Result, SecretField};

#[derive(Debug, PartialEq, Eq)]
enum Algorithm {
    Sha1,
    Sha256,
    Sha512,
}

struct Seed {
    key: Zeroizing<Vec<u8>>,
    algorithm: Algorithm,
    digits: u32,
    period: u64,
    steam: bool,
}

/// A code and for how many seconds it stays valid.
pub struct Code {
    pub code: SecretField,
    pub valid_for: u64,
}

pub fn code(seed: &SecretField, unix_time: u64) -> Result<Code> {
    let seed = parse(seed.expose_to_redact())
        .ok_or_else(|| Error::Failed("The seed of the one-time codes is not valid".into()))?;
    let counter = (unix_time / seed.period).to_be_bytes();
    macro_rules! mac {
        ($hash:ty) => {{
            let mut mac = Hmac::<$hash>::new_from_slice(&seed.key).expect("any length");
            mac.update(&counter);
            mac.finalize().into_bytes().to_vec()
        }};
    }
    let mac = match seed.algorithm {
        Algorithm::Sha1 => mac!(Sha1),
        Algorithm::Sha256 => mac!(Sha256),
        Algorithm::Sha512 => mac!(Sha512),
    };
    let at = usize::from(mac[mac.len() - 1] & 0xf);
    let number = u32::from_be_bytes(mac[at..at + 4].try_into().expect("4 bytes")) & 0x7fff_ffff;
    let code = if seed.steam {
        const LETTERS: &[u8] = b"23456789BCDFGHJKMNPQRTVWXY";
        let mut rest = number as usize;
        (0..5)
            .map(|_| {
                let letter = LETTERS[rest % LETTERS.len()];
                rest /= LETTERS.len();
                letter as char
            })
            .collect()
    } else {
        let digits = seed.digits as usize;
        format!("{:0digits$}", u64::from(number) % 10u64.pow(seed.digits))
    };
    Ok(Code {
        code: SecretField::new(code),
        valid_for: seed.period - unix_time % seed.period,
    })
}

fn parse(text: &str) -> Option<Seed> {
    let text = text.trim();
    let mut seed = Seed {
        key: Zeroizing::new(Vec::new()),
        algorithm: Algorithm::Sha1,
        digits: 6,
        period: 30,
        steam: false,
    };
    let lower = text.to_ascii_lowercase();
    if lower.starts_with("steam://") {
        seed.steam = true;
        seed.key = base32(&text["steam://".len()..])?;
    } else if lower.starts_with("otpauth://") {
        let url = Url::parse(text).ok()?;
        if !url.host_str()?.eq_ignore_ascii_case("totp") {
            return None;
        }
        for (name, value) in url.query_pairs() {
            match name.to_ascii_lowercase().as_str() {
                "secret" => seed.key = base32(&value)?,
                "digits" => seed.digits = value.parse().ok()?,
                "period" => seed.period = value.parse().ok()?,
                "algorithm" => {
                    seed.algorithm = match value.to_ascii_uppercase().replace('-', "").as_str() {
                        "SHA1" => Algorithm::Sha1,
                        "SHA256" => Algorithm::Sha256,
                        "SHA512" => Algorithm::Sha512,
                        _ => return None,
                    }
                }
                "encoder" if value.eq_ignore_ascii_case("steam") => seed.steam = true,
                _ => {}
            }
        }
    } else {
        seed.key = base32(text)?;
    }
    let valid = !seed.key.is_empty() && (1..=10).contains(&seed.digits) && seed.period > 0;
    valid.then_some(seed)
}

/// RFC 4648, as people write it down: any case, spaces, no padding.
fn base32(text: &str) -> Option<Zeroizing<Vec<u8>>> {
    let mut out = Zeroizing::new(Vec::new());
    let (mut buffer, mut bits) = (0u32, 0);
    for c in text.chars() {
        let value = match c.to_ascii_uppercase() {
            c @ 'A'..='Z' => c as u32 - 'A' as u32,
            c @ '2'..='7' => c as u32 - '2' as u32 + 26,
            ' ' | '-' | '=' => continue,
            _ => return None,
        };
        buffer = (buffer << 5) | value;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seed: &str, time: u64) -> String {
        let code = code(&SecretField::new(seed), time).unwrap();
        code.code.expose_to_redact().to_string()
    }

    /// The test vectors of RFC 6238.
    #[test]
    fn codes_of_the_standard() {
        let sha1 = "otpauth://totp/x?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&digits=8";
        assert_eq!(at(sha1, 59), "94287082");
        assert_eq!(at(sha1, 1_111_111_109), "07081804");
        assert_eq!(at(sha1, 20_000_000_000), "65353130");
        let sha256 = "otpauth://totp/x?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQGEZA&digits=8&algorithm=SHA256";
        assert_eq!(at(sha256, 59), "46119246");
        let sha512 = "otpauth://totp/x?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQGEZDGNA&digits=8&algorithm=SHA512";
        assert_eq!(at(sha512, 59), "90693936");
    }

    #[test]
    fn seeds_as_people_keep_them() {
        let plain = at("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ", 59);
        assert_eq!(plain, "287082");
        assert_eq!(at("gezd gnbv gy3t qojq gezd gnbv gy3t qojq", 59), plain);
        assert_eq!(at("steam://GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ", 59).len(), 5);
        let left = code(&SecretField::new("GEZDGNBV"), 59).unwrap().valid_for;
        assert_eq!(left, 1);
        for bad in [
            "",
            "not base32!",
            "otpauth://hotp/x?secret=GEZDGNBV",
            "otpauth://totp/x?secret=GEZDGNBV&period=0",
            "otpauth://totp/x?secret=GEZDGNBV&digits=40",
        ] {
            assert!(code(&SecretField::new(bad), 0).is_err(), "{bad}");
        }
    }
}
