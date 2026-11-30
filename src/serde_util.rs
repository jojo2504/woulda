//! Serde helpers for interned `&'static str` fields (tickers, currencies):
//! written as strings, read back through [`intern`].

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::backtest::config::intern;

/// One interned string. Use with `#[serde(with = "crate::serde_util::interned")]`.
pub(crate) mod interned {
    use super::*;

    pub(crate) fn serialize<S: Serializer>(value: &&'static str, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(value)
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<&'static str, D::Error> {
        Ok(intern(&String::deserialize(d)?))
    }
}

/// A vector of interned strings.
pub(crate) mod interned_vec {
    use super::*;

    pub(crate) fn serialize<S: Serializer>(
        value: &[&'static str],
        s: S,
    ) -> Result<S::Ok, S::Error> {
        value.serialize(s)
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Vec<&'static str>, D::Error> {
        Ok(Vec::<String>::deserialize(d)?
            .iter()
            .map(|t| intern(t))
            .collect())
    }
}

/// A vector of pairs of interned strings.
pub(crate) mod interned_pairs {
    use super::*;

    pub(crate) fn serialize<S: Serializer>(
        value: &[(&'static str, &'static str)],
        s: S,
    ) -> Result<S::Ok, S::Error> {
        value.serialize(s)
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Vec<(&'static str, &'static str)>, D::Error> {
        Ok(Vec::<(String, String)>::deserialize(d)?
            .iter()
            .map(|(a, b)| (intern(a), intern(b)))
            .collect())
    }
}
