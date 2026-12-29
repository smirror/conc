//! Save-fixture rules shared by offline validation and the Linux recorder.
use serde::{de::IntoDeserializer, Deserialize, Deserializer, Serialize};
use std::num::NonZeroU32;

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
pub(crate) enum Target {
    #[serde(rename = "/data/value")]
    Value,
    #[serde(rename = "/data/attempt")]
    Attempt,
    #[serde(rename = "/data/value.tmp")]
    Temp,
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub(crate) enum Fault {
    Enospc,
    Eio,
    #[serde(rename = "short_write")]
    ShortWrite,
}

// Require JSON strings, not serde's alternate {"Variant": null} syntax.
pub(crate) fn string_enum<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<T, D::Error> {
    T::deserialize(String::deserialize(d)?.into_deserializer())
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Scenario {
    #[serde(deserialize_with = "string_enum")]
    pub target: Target,
    pub nth_write: NonZeroU32,
    #[serde(deserialize_with = "string_enum")]
    pub fault: Fault,
    pub count: NonZeroU32,
}

impl Scenario {
    pub(crate) fn valid(&self) -> bool {
        self.nth_write
            .get()
            .checked_add(self.count.get() - 1)
            .is_some()
    }
}
