use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use std::ops::Deref;
use zeroize::Zeroize;

/// A `String` wrapper that zeroizes its contents on drop.
///
/// Used for sensitive material like mnemonics and private keys that should
/// not linger in heap memory after the owning struct is dropped.
///
/// `Debug` prints `[REDACTED]`. `Display` deliberately prints the value: it
/// exists only for the places the UI must show a secret to its owner (the
/// recovery-phrase display, an input's `value` binding), so never route a
/// `ZeroizeString` through a logger or an error message.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ZeroizeString(pub String);

impl Deref for ZeroizeString {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Drop for ZeroizeString {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl fmt::Display for ZeroizeString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for ZeroizeString {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl From<String> for ZeroizeString {
    fn from(s: String) -> Self {
        ZeroizeString(s)
    }
}

impl From<&str> for ZeroizeString {
    fn from(s: &str) -> Self {
        ZeroizeString(s.to_string())
    }
}

impl Serialize for ZeroizeString {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for ZeroizeString {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(ZeroizeString(String::deserialize(deserializer)?))
    }
}

impl fmt::Debug for ZeroizeString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_empty() {
        let s = ZeroizeString::default();
        assert!(s.is_empty());
        assert_eq!(format!("{s:?}"), "[REDACTED]");
    }

    #[test]
    fn conversions_display_and_as_ref() {
        let owned: ZeroizeString = String::from("secret-one").into();
        let borrowed = ZeroizeString::from("secret-two");
        assert_eq!(&*owned, "secret-one");
        assert_eq!(owned.as_ref(), "secret-one");
        assert_eq!(borrowed.to_string(), "secret-two");
        assert_eq!(format!("{owned} {borrowed}"), "secret-one secret-two");
        assert_eq!(owned, ZeroizeString("secret-one".to_string()));
    }

    #[test]
    fn debug_redacts() {
        let s = ZeroizeString::from("nsec-do-not-print");
        let rendered = format!("{:?} {:?} {:?}", s, vec![s.clone()], Some(s.clone()));
        assert!(!rendered.contains("nsec-do-not-print"));
        assert!(rendered.contains("[REDACTED]"));
    }

    #[test]
    fn clone_is_independent_of_original_drop() {
        let original = ZeroizeString::from("a-secret-long-enough-to-allocate-0123456789");
        let clone = original.clone();
        drop(original);
        assert_eq!(&*clone, "a-secret-long-enough-to-allocate-0123456789");
    }

    #[test]
    fn serde_roundtrip_as_plain_string() {
        #[derive(serde::Serialize, serde::Deserialize, Debug, PartialEq)]
        struct Holder {
            secret: ZeroizeString,
            optional: Option<ZeroizeString>,
        }
        let holder = Holder {
            secret: ZeroizeString::from("the-secret"),
            optional: None,
        };
        let json = serde_json::to_string(&holder).unwrap();
        assert_eq!(json, r#"{"secret":"the-secret","optional":null}"#);
        let back: Holder = serde_json::from_str(&json).unwrap();
        assert_eq!(back, holder);
        assert!(!format!("{back:?}").contains("the-secret"));
    }
}
