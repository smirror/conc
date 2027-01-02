//! Bounded assertions on top-level JSON response fields.
use std::collections::HashSet;
#[cfg(any(test, target_os = "linux"))]
use std::fmt;

#[cfg(any(test, target_os = "linux"))]
use serde::{
    de::{MapAccess, Visitor},
    Deserializer,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Assertion {
    Integer { field: String, min: i64, max: i64 },
    Equal { field: String, value: Value },
    Nonempty { field: String },
}

impl Assertion {
    fn field(&self) -> &str {
        match self {
            Self::Integer { field, .. } | Self::Equal { field, .. } | Self::Nonempty { field } => {
                field
            }
        }
    }

    #[cfg(any(test, target_os = "linux"))]
    fn matches(&self, actual: &Value) -> bool {
        match self {
            Self::Integer { min, max, .. } => {
                actual.as_i64().is_some_and(|n| (*min..=*max).contains(&n))
            }
            Self::Equal { value, .. } => actual == value,
            Self::Nonempty { .. } => actual.as_str().is_some_and(|s| !s.is_empty()),
        }
    }
}

pub(crate) fn valid(rules: &[Assertion]) -> bool {
    if !(1..=12).contains(&rules.len()) {
        return false;
    }
    let mut fields = HashSet::new();
    rules.iter().all(|rule| {
        let field = rule.field();
        (1..=64).contains(&field.len())
            && !field.as_bytes()[0].is_ascii_digit()
            && field
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && fields.insert(field)
            && match rule {
                Assertion::Integer { min, max, .. } => min <= max,
                Assertion::Equal { value, .. } => value.is_boolean() || value.is_number(),
                Assertion::Nonempty { .. } => true,
            }
    })
}

// Visit the object before collecting it into a Value would erase duplicate keys.
#[cfg(any(test, target_os = "linux"))]
struct Response<'a>(&'a [Assertion]);

#[cfg(any(test, target_os = "linux"))]
impl<'de> Visitor<'de> for Response<'_> {
    type Value = bool;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON object")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<bool, M::Error> {
        let mut seen = HashSet::new();
        let mut matched = 0;
        while let Some((field, value)) = map.next_entry::<String, Value>()? {
            if let Some(rule) = self.0.iter().find(|rule| rule.field() == field) {
                if !rule.matches(&value) {
                    return Ok(false);
                }
                matched += 1;
            }
            if !seen.insert(field) {
                return Ok(false);
            }
        }
        Ok(matched == self.0.len())
    }
}

#[cfg(any(test, target_os = "linux"))]
pub(crate) fn accepts(rules: &[Assertion], body: &[u8]) -> bool {
    if body.len() > 65_536 || !valid(rules) {
        return false;
    }
    let mut json = serde_json::Deserializer::from_slice(body);
    matches!(json.deserialize_map(Response(rules)), Ok(true)) && json.end().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn nonempty(field: &str) -> Assertion {
        Assertion::Nonempty {
            field: field.into(),
        }
    }

    #[test]
    fn rules_are_bounded_and_unique() {
        assert!(!valid(&[]));
        let mut rules: Vec<_> = (0..12).map(|i| nonempty(&format!("_a{i}"))).collect();
        assert!(valid(&rules));
        rules.push(nonempty("b"));
        assert!(!valid(&rules));
        assert!(valid(&[nonempty(&"a".repeat(64))]));
        for field in ["", "1a", "a.b", "a-b", "é", &"a".repeat(65)] {
            assert!(!valid(&[nonempty(field)]));
        }
        assert!(!valid(&[
            nonempty("a"),
            Assertion::Equal {
                field: "a".into(),
                value: json!(1)
            }
        ]));
        assert!(!valid(&[Assertion::Integer {
            field: "a".into(),
            min: 1,
            max: 0
        }]));
        for value in [json!(null), json!("a"), json!([]), json!({})] {
            assert!(!valid(&[Assertion::Equal {
                field: "a".into(),
                value
            }]));
        }
        assert!(
            serde_json::from_str::<Assertion>(r#"{"kind":"nonempty","field":"a","extra":1}"#)
                .is_err()
        );
    }

    #[test]
    fn all_constraints_must_match_without_coercion() {
        let rules: Vec<Assertion> = serde_json::from_str(
            r#"[
            {"kind":"integer","field":"a","min":-1,"max":1},
            {"kind":"equal","field":"b","value":true},
            {"kind":"equal","field":"c","value":2.5},
            {"kind":"nonempty","field":"d"}
        ]"#,
        )
        .unwrap();
        let mut object = json!({"a":-1,"b":true,"c":2.5,"d":"x","e":[{}]});
        assert!(accepts(&rules, &serde_json::to_vec(&object).unwrap()));
        object["a"] = json!(1);
        assert!(accepts(&rules, &serde_json::to_vec(&object).unwrap()));
        for (field, value) in [
            ("a", json!(-2)),
            ("a", json!(2)),
            ("a", json!(1.0)),
            ("a", json!("1")),
            ("b", json!(false)),
            ("b", json!(1)),
            ("c", json!("2.5")),
            ("c", json!(2)),
            ("d", json!("")),
            ("d", json!([1])),
        ] {
            let mut changed = object.clone();
            changed[field] = value;
            assert!(!accepts(&rules, &serde_json::to_vec(&changed).unwrap()));
        }
    }

    #[test]
    fn requires_one_bounded_object_with_unique_keys() {
        let rules = [nonempty("a")];
        for body in [
            "",
            "{}",
            "[]",
            "null",
            r#"{"a":"x""#,
            r#"{"a":"x"} {}"#,
            r#"{"a":"x"} !"#,
            r#"{"a":"x","\u0061":"y"}"#,
            r#"{"a":"x","b":1,"b":2}"#,
        ] {
            assert!(!accepts(&rules, body.as_bytes()));
        }
        let mut body = br#"{"a":"x"}"#.to_vec();
        assert!(!accepts(&[], &body));
        body.resize(65_536, b' ');
        assert!(accepts(&rules, &body));
        body.push(b' ');
        assert!(!accepts(&rules, &body));
    }
}
