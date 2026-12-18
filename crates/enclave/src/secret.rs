use std::fmt;

use serde::Deserialize;
use zeroize::{Zeroize, ZeroizeOnDrop};

pub struct Secret<T: Zeroize>(T);

impl<T: Zeroize> Secret<T> {
    pub fn new(value: T) -> Self {
        Self(value)
    }

    pub fn expose(&self) -> &T {
        &self.0
    }
}

impl<T: Zeroize> Zeroize for Secret<T> {
    fn zeroize(&mut self) {
        self.0.zeroize();
    }
}

impl<T: Zeroize> Drop for Secret<T> {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl<T: Zeroize> ZeroizeOnDrop for Secret<T> {}

impl<T: Zeroize> fmt::Debug for Secret<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(..)")
    }
}

#[derive(Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub name: String,
    pub birth_date: BirthDate,
    pub phone: String,
    #[zeroize(skip)]
    pub carrier: Carrier,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Zeroize)]
#[serde(deny_unknown_fields)]
pub struct BirthDate {
    pub year: u16,
    pub month: u8,
    pub day: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Carrier {
    Skt,
    Kt,
    LgUplus,
    SktMvno,
    KtMvno,
    LgUplusMvno,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_identity() -> Identity {
        Identity {
            name: "인증학부모(가상)".into(),
            birth_date: BirthDate {
                year: 1991,
                month: 4,
                day: 17,
            },
            phone: "01012345678".into(),
            carrier: Carrier::Kt,
        }
    }

    #[test]
    fn debug_hides_every_field() {
        let secret = Secret::new(sample_identity());
        let printed = format!("{secret:?} {secret:#?}");
        assert_eq!(printed, "Secret(..) Secret(..)");
        for field in ["인증학부모", "1991", "0101234", "Kt"] {
            assert!(!printed.contains(field), "{printed}");
        }
    }

    #[test]
    fn zeroize_clears_buffer_and_identity() {
        let mut bytes = Secret::new([0xA5_u8; 32]);
        bytes.zeroize();
        assert_eq!(bytes.expose(), &[0_u8; 32]);

        let mut secret = Secret::new(sample_identity());
        secret.zeroize();
        let cleared = secret.expose();
        assert!(cleared.name.is_empty() && cleared.phone.is_empty());
        assert!(
            cleared.birth_date
                == BirthDate {
                    year: 0,
                    month: 0,
                    day: 0,
                }
        );
    }
}
