//! Six digits from an authenticator app on the phone, next to the password (TOTP,
//! RFC 6238). Works offline, only the clocks have to agree.

use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha1::Sha1;

const STEP_S: u64 = 30;
/// The clocks may be this many steps apart, and typing takes a moment.
const TOLERANCE: u64 = 1;
const BASE32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// Unlike a password it has to be kept readable, because the digits are computed
/// from it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SecondFactor {
    secret: [u8; 20],
    /// The latest step that was used. Whoever watched cannot use the digits again.
    #[serde(default)]
    used: u64,
}

impl SecondFactor {
    pub fn new(secret: [u8; 20]) -> Self {
        Self { secret, used: 0 }
    }

    /// For typing into an app that cannot scan.
    pub fn text(&self) -> String {
        // 20 bytes are exactly 32 letters of 5 bits.
        let bit = |i: usize| self.secret[i / 8] >> (7 - i % 8) & 1;
        let letter = |n: usize| (0..5).fold(0, |value, i| value << 1 | bit(n * 5 + i));
        (0..32)
            .map(|n| char::from(BASE32[usize::from(letter(n))]))
            .collect()
    }

    /// What the QR code says.
    pub fn address(&self, user: &str) -> String {
        let user: String = user
            .bytes()
            .map(|b| match b {
                b if b.is_ascii_alphanumeric() => char::from(b).to_string(),
                b => format!("%{b:02X}"),
            })
            .collect();
        format!(
            "otpauth://totp/OpenLaser:{user}?secret={}&issuer=OpenLaser",
            self.text()
        )
    }

    fn digits(&self, step: u64) -> String {
        let mut mac =
            Hmac::<Sha1>::new_from_slice(&self.secret).expect("an HMAC takes keys of any length");
        mac.update(&step.to_be_bytes());
        let hash = mac.finalize().into_bytes();
        let at = usize::from(hash[19] & 15);
        let number = u32::from_be_bytes([hash[at], hash[at + 1], hash[at + 2], hash[at + 3]]);
        format!("{:06}", (number & 0x7fff_ffff) % 1_000_000)
    }

    /// `now_s` counts from 1970. The same digits work only once.
    pub fn accept(&mut self, typed: &str, now_s: u64) -> bool {
        let typed: String = typed.chars().filter(|c| !c.is_whitespace()).collect();
        let now = now_s / STEP_S;
        let steps = now.saturating_sub(TOLERANCE)..=now + TOLERANCE;
        let mut steps = steps.filter(|step| *step > self.used);
        match steps.find(|step| self.digits(*step) == typed) {
            Some(step) => {
                self.used = step;
                true
            }
            None => false,
        }
    }

    #[cfg(test)]
    pub fn digits_at(&self, now_s: u64) -> String {
        self.digits(now_s / STEP_S)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The last six of the eight digits from RFC 6238, appendix B.
    #[test]
    fn digits_are_those_of_every_authenticator_app() {
        let factor = SecondFactor::new(*b"12345678901234567890");
        for (now_s, digits) in [
            (59, "287082"),
            (1_111_111_109, "081804"),
            (1_234_567_890, "005924"),
            (20_000_000_000, "353130"),
        ] {
            assert_eq!(factor.digits_at(now_s), digits);
        }
        assert_eq!(factor.text(), "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");
        assert_eq!(
            factor.address("Jörg B"),
            "otpauth://totp/OpenLaser:J%C3%B6rg%20B?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&issuer=OpenLaser"
        );
    }

    #[test]
    fn digits_work_once_and_only_for_a_moment() {
        let mut factor = SecondFactor::new([7; 20]);
        let now = 1_800_000_000;
        let digits = factor.digits_at(now);
        assert!(!factor.accept("", now));
        assert!(!factor.accept(&digits, now + 90));
        assert!(!factor.accept(&digits, now - 90));
        let spaced = format!("{} {}", &digits[..3], &digits[3..]);
        assert!(factor.accept(&spaced, now + 30), "a slow typist");
        assert!(!factor.accept(&digits, now + 30), "watched");
        let next = factor.digits_at(now + 30);
        assert!(factor.accept(&next, now + 30));
    }
}
