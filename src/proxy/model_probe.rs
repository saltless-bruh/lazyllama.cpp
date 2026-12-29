//! The one field of a request body that the proxy reads: the top-level `model` of a JSON
//! *object* (REQ-PRX-018/AC1). It is kept only when it is a string. An array or object is walked
//! and never built: the strings in it are allocated one at a time and dropped, so the check takes
//! memory in proportion to the longest single string of the body (at most `max_body_bytes`), not
//! to the number of values.
use serde::Deserialize;
use serde::de::{Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use std::fmt;

/// Deserialized through `deserialize_map` so a sequence (`["A"]`) or scalar is an error, which a
/// derived `Deserialize` would not give.
pub(super) struct ModelProbe {
    /// `None`: no `model`. `"model": null` is present and not a string.
    pub(super) model: Option<ModelValue>,
}

impl<'de> Deserialize<'de> for ModelProbe {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = ModelProbe;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<Self::Value, A::Error> {
                let mut model = None;
                while let Some(key) = m.next_key::<String>()? {
                    if key == "model" {
                        model = Some(m.next_value::<ModelValue>()?);
                    } else {
                        m.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(ModelProbe { model })
            }
        }
        d.deserialize_map(V)
    }
}

/// A value of any type, of which only a string is kept. An array or an object is walked, not
/// skipped, so that a number out of range or too deep a nesting in it is still a bad body.
pub(super) struct ModelValue(pub(super) Option<String>);

impl<'de> Deserialize<'de> for ModelValue {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = ModelValue;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_str<E>(self, s: &str) -> Result<Self::Value, E> {
                Ok(ModelValue(Some(s.to_string())))
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(ModelValue(None))
            }
            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(ModelValue(None))
            }
            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(ModelValue(None))
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(ModelValue(None))
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(ModelValue(None))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut s: A) -> Result<Self::Value, A::Error> {
                while s.next_element::<ModelValue>()?.is_some() {}
                Ok(ModelValue(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<Self::Value, A::Error> {
                while m.next_key::<IgnoredAny>()?.is_some() {
                    m.next_value::<ModelValue>()?;
                }
                Ok(ModelValue(None))
            }
        }
        d.deserialize_any(V)
    }
}
