use std::ops::{Deref, DerefMut};

use automater_json::{JsonDeserialize, JsonSerialize};

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct IpcJson<T>(pub(crate) T);

impl<T> IpcJson<T> {
    pub(crate) fn into_inner(self) -> T {
        self.0
    }
}

impl<T> From<T> for IpcJson<T> {
    fn from(value: T) -> Self {
        Self(value)
    }
}

impl<T> Deref for IpcJson<T> {
    type Target = T;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> DerefMut for IpcJson<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

pub(crate) fn serialize_json<T: JsonSerialize, S: serde::Serializer>(
    value: &T,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let s = automater_json::to_string(value).map_err(serde::ser::Error::custom)?;
    let v: serde_json::Value = serde_json::from_str(&s).map_err(serde::ser::Error::custom)?;
    serde::Serialize::serialize(&v, serializer)
}

pub(crate) fn deserialize_json<'de, T: JsonDeserialize, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<T, D::Error> {
    let v: serde_json::Value = serde::Deserialize::deserialize(deserializer)?;
    let s = serde_json::to_string(&v).map_err(serde::de::Error::custom)?;
    automater_json::from_str(&s).map_err(serde::de::Error::custom)
}

impl<T: JsonSerialize> serde::Serialize for IpcJson<T> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serialize_json(&self.0, serializer)
    }
}

impl<'de, T: JsonDeserialize> serde::Deserialize<'de> for IpcJson<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserialize_json(deserializer).map(Self)
    }
}

pub(crate) fn to_automater_value<T: serde::Serialize + ?Sized>(
    value: &T,
) -> Result<automater_json::Value, String> {
    let s = serde_json::to_string(value).map_err(|e| e.to_string())?;
    automater_json::from_str(&s).map_err(|e| e.to_string())
}

pub(crate) fn from_automater_value<T: serde::de::DeserializeOwned>(
    value: &automater_json::Value,
) -> Result<T, String> {
    let s = automater_json::to_string(value).map_err(|e| e.to_string())?;
    serde_json::from_str(&s).map_err(|e| e.to_string())
}
