// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A request that has to be a JSON object. serde's derived structs also read an array, field by field in their
//! order, so `[]` would be a request that leaves every optional field out.

use std::fmt;
use std::marker::PhantomData;

use serde::de::value::MapAccessDeserializer;
use serde::de::{DeserializeOwned, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};

/// A `T` read from a JSON object only.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct FromObject<T>(pub(crate) T);

struct Fields<T>(PhantomData<T>);

impl<'de, T: Deserialize<'de>> Visitor<'de> for Fields<T> {
    type Value = FromObject<T>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON object")
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        T::deserialize(MapAccessDeserializer::new(map)).map(FromObject)
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for FromObject<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_map(Fields(PhantomData))
    }
}

/// A list whose items are all objects, for `#[serde(deserialize_with)]`.
pub(super) fn objects<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    let items = Vec::<FromObject<T>>::deserialize(deserializer)?;
    Ok(items.into_iter().map(|item| item.0).collect())
}

/// A field that is an object or `null`, for `#[serde(default, deserialize_with)]`.
pub(crate) fn object_or_null<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Option::<FromObject<T>>::deserialize(deserializer)?.map(|item| item.0))
}

/// The object in a body.
pub(super) fn object_in<T: DeserializeOwned>(body: &[u8]) -> Result<T, serde_json::Error> {
    serde_json::from_slice::<FromObject<T>>(body).map(|item| item.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Default, PartialEq, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Item {
        #[serde(default)]
        name: Option<String>,
    }

    #[test]
    fn an_array_is_no_object() {
        assert_eq!(object_in::<Item>(b" {} ").ok(), Some(Item::default()));
        let named = object_in::<Item>(br#"{"name": "a"}"#).ok();
        assert_eq!(named.and_then(|i| i.name).as_deref(), Some("a"));
        for body in ["[]", "[\"a\"]", "null", "1", "{\"other\": 1}", "{} {}", ""] {
            assert!(object_in::<Item>(body.as_bytes()).is_err(), "{body}");
        }
    }

    #[test]
    fn a_field_is_an_object_or_null() {
        #[derive(Deserialize)]
        struct Holder {
            #[serde(default, deserialize_with = "object_or_null")]
            item: Option<Item>,
        }
        let read = |body: &str| serde_json::from_str::<Holder>(body).map(|h| h.item);
        assert_eq!(read("{}").ok(), Some(None));
        assert_eq!(read(r#"{"item": null}"#).ok(), Some(None));
        assert_eq!(read(r#"{"item": {}}"#).ok(), Some(Some(Item::default())));
        assert!(read(r#"{"item": []}"#).is_err());
        assert!(read(r#"{"item": ["a"]}"#).is_err());
    }
}
