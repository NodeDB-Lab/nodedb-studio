//! What a record edit changes, and whether the schema accepts it.

use std::collections::HashMap;

use nodedb_types::{NdbDateTime, Value};

use crate::models::records::json::{
    compact, decimal_text, from_json, normalize, parse_object, pretty,
};
use crate::models::schema::{FieldType, SchemaField};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    Added,
    Removed,
    Modified,
}

impl ChangeKind {
    pub fn label(self) -> &'static str {
        match self {
            ChangeKind::Added => "Added",
            ChangeKind::Removed => "Removed",
            ChangeKind::Modified => "Modified",
        }
    }
}

/// One top-level field that differs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldChange {
    pub field: String,
    pub kind: ChangeKind,
    /// The stored value as text. `None` when the field is new.
    pub before: Option<String>,
    /// The proposed value as text. `None` when the field is removed.
    pub after: Option<String>,
}

fn entries(value: &Value) -> HashMap<&String, &Value> {
    match value {
        Value::Object(map) => map.iter().collect(),
        _ => HashMap::new(),
    }
}

/// The top-level fields that differ between `stored` and `draft`, schema
/// fields first. Values compare as the server stores them.
pub fn changes(stored: &Value, draft: &Value, fields: &[SchemaField]) -> Vec<FieldChange> {
    let stored = normalize(stored, fields);
    let draft = normalize(draft, fields);
    let (a, b) = (entries(&stored), entries(&draft));
    let mut names: Vec<&String> = a.keys().chain(b.keys()).copied().collect();
    names.sort();
    names.dedup();
    names.sort_by_key(|n| {
        fields
            .iter()
            .position(|f| &f.name == *n)
            .unwrap_or(usize::MAX)
    });
    let one = |v: &Value| compact(v, &[]);
    names
        .into_iter()
        .filter_map(|name| match (a.get(name), b.get(name)) {
            (Some(x), Some(y)) if one(x) == one(y) => None,
            (Some(x), Some(y)) => Some(FieldChange {
                field: name.clone(),
                kind: ChangeKind::Modified,
                before: Some(one(x)),
                after: Some(one(y)),
            }),
            (None, Some(y)) => Some(FieldChange {
                field: name.clone(),
                kind: ChangeKind::Added,
                before: None,
                after: Some(one(y)),
            }),
            (Some(x), None) => Some(FieldChange {
                field: name.clone(),
                kind: ChangeKind::Removed,
                before: Some(one(x)),
                after: None,
            }),
            (None, None) => None,
        })
        .collect()
}

/// One reason the schema rejects a record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    pub field: String,
    pub message: String,
}

fn type_error(ty: &FieldType, v: &Value) -> Option<String> {
    let bad = |want: &str| Some(format!("must be {want}"));
    match (ty, v) {
        (_, Value::Null) => None,
        (FieldType::String { max }, Value::String(s)) => max
            .filter(|m| s.chars().count() > *m as usize)
            .map(|m| format!("must be at most {m} characters")),
        (FieldType::String { .. }, _) => bad("a string"),
        (FieldType::Uuid, Value::String(_) | Value::Uuid(_)) => None,
        (FieldType::Uuid, _) => bad("a UUID"),
        (FieldType::Int64, Value::Integer(_)) => None,
        (FieldType::Int64, _) => bad("an integer"),
        (FieldType::Float64, Value::Float(_) | Value::Integer(_)) => None,
        (FieldType::Float64, _) => bad("a number"),
        (FieldType::Decimal { precision, scale }, Value::String(s)) => {
            let Some(text) = decimal_text(s, None) else {
                return bad("a decimal number");
            };
            // A bare DECIMAL has no limit. DECIMAL(p,s) holds s places and
            // p - s integer digits, as the server's typmod does.
            let (Some(p), Some(sc)) = (precision, scale) else {
                return None;
            };
            let digits = text.trim_start_matches('-');
            let (int, frac) = digits.split_once('.').unwrap_or((digits, ""));
            let int = int.trim_start_matches('0').len();
            if frac.len() > usize::from(*sc) || int > usize::from(p.saturating_sub(*sc)) {
                Some(format!("must fit decimal({p},{sc})"))
            } else {
                None
            }
        }
        (FieldType::Decimal { .. }, _) => bad("a decimal number"),
        (FieldType::Bool, Value::Bool(_)) => None,
        (FieldType::Bool, _) => bad("true or false"),
        (FieldType::Timestamp | FieldType::Datetime, Value::DateTime(_)) => None,
        (FieldType::Timestamp | FieldType::Datetime, _) => {
            bad("an ISO 8601 time, like 2026-06-13T12:41:02Z")
        }
        (FieldType::Object, Value::Object(_)) => None,
        (FieldType::Object, _) => bad("an object"),
        (FieldType::Array, Value::Array(_)) => None,
        (FieldType::Array, _) => bad("an array"),
        (FieldType::Json, _) => None,
        (FieldType::Vector { .. } | FieldType::Bytes, _) => None,
        (FieldType::Geometry { .. }, Value::Object(_) | Value::Geometry(_)) => None,
        (FieldType::Geometry { .. }, _) => bad("a GeoJSON geometry"),
    }
}

/// What a schema that enforces its fields rejects: a missing required
/// field, a wrong type, a field it does not declare. A flexible collection
/// accepts anything, so it passes `enforced: false`.
pub fn violations(enforced: bool, fields: &[SchemaField], value: &Value) -> Vec<Violation> {
    if !enforced {
        return Vec::new();
    }
    let value = normalize(value, fields);
    let map = entries(&value);
    let mut out = Vec::new();
    for f in fields {
        match map.get(&f.name) {
            None | Some(Value::Null) if f.required => out.push(Violation {
                field: f.name.clone(),
                message: "is required".to_string(),
            }),
            Some(v) => {
                if let Some(message) = type_error(&f.ty, v) {
                    out.push(Violation {
                        field: f.name.clone(),
                        message,
                    });
                }
            }
            None => {}
        }
    }
    let mut unknown: Vec<&&String> = map
        .keys()
        .filter(|k| !fields.iter().any(|f| &f.name == **k))
        .collect();
    unknown.sort();
    for k in unknown {
        out.push(Violation {
            field: (*k).clone(),
            message: "is not in the schema".to_string(),
        });
    }
    out
}

/// What a form input holds for `field`, as text.
pub fn input_text(value: Option<&Value>, ty: &FieldType) -> String {
    match (value, ty) {
        (None | Some(Value::Null), _) => String::new(),
        (Some(Value::String(s)), _) => s.clone(),
        (Some(Value::DateTime(t)), _) => crate::models::records::json::iso(t),
        (Some(v @ (Value::Object(_) | Value::Array(_))), _) => pretty(v, &[]),
        (Some(v), _) => compact(v, &[]),
    }
}

/// What the form input of `field` shows: the text as typed while it still
/// means `value`, else `value`. Writing the stored form back between two keys
/// turns `15` into `1.05`, because `1` is stored as `1.0`.
pub fn shown_text(typed: Option<&str>, value: &str, field: &SchemaField) -> String {
    let means_value = |typed: &&str| {
        let fields = std::slice::from_ref(field);
        set_field("{}", fields, &field.name, typed)
            .and_then(|text| parse_object(&text, fields))
            .is_ok_and(|record| {
                input_text(entries(&record).get(&field.name).copied(), &field.ty) == value
            })
    };
    typed.filter(means_value).unwrap_or(value).to_string()
}

/// Sets one field from form input text and returns the new editor text.
/// An empty input removes an optional field.
pub fn set_field(
    text: &str,
    fields: &[SchemaField],
    name: &str,
    input: &str,
) -> Result<String, crate::models::records::json::JsonError> {
    let Value::Object(mut map) = parse_object(text, fields)? else {
        return Ok(text.to_string());
    };
    let ty = fields.iter().find(|f| f.name == name).map(|f| f.ty);
    let value = if input.trim().is_empty() {
        None
    } else {
        Some(match ty {
            Some(FieldType::Int64) => input
                .trim()
                .parse::<i64>()
                .map(Value::Integer)
                .unwrap_or_else(|_| Value::String(input.to_string())),
            Some(FieldType::Float64) => input
                .trim()
                .parse::<f64>()
                .ok()
                // JSON has no infinity: `inf` and `1e999` would store null.
                .filter(|n| n.is_finite())
                .map(Value::Float)
                .unwrap_or_else(|| Value::String(input.to_string())),
            Some(FieldType::Bool) => match input.trim() {
                "true" => Value::Bool(true),
                "false" => Value::Bool(false),
                _ => Value::String(input.to_string()),
            },
            Some(FieldType::Timestamp | FieldType::Datetime) => NdbDateTime::parse(input.trim())
                .map(Value::DateTime)
                .unwrap_or_else(|| Value::String(input.to_string())),
            Some(FieldType::Object | FieldType::Array | FieldType::Json) => {
                sonic_rs::from_str::<Value>(input)
                    .map(from_json)
                    .unwrap_or_else(|_| Value::String(input.to_string()))
            }
            Some(FieldType::String { .. } | FieldType::Decimal { .. } | FieldType::Uuid) | None => {
                Value::String(input.to_string())
            }
            Some(FieldType::Vector { .. } | FieldType::Geometry { .. } | FieldType::Bytes) => {
                Value::String(input.to_string())
            }
        })
    };
    match value {
        Some(v) => map.insert(name.to_string(), v),
        None => map.remove(name),
    };
    Ok(pretty(&Value::Object(map), fields))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(name: &str, ty: FieldType, required: bool) -> SchemaField {
        SchemaField {
            name: name.into(),
            ty,
            required,
            reference: None,
            time_key: false,
        }
    }

    fn obj(pairs: Vec<(&str, Value)>) -> Value {
        Value::Object(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
    }

    #[test]
    fn only_differing_fields_change() {
        let a = obj(vec![
            ("status", Value::String("pending".into())),
            ("n", Value::Integer(1)),
        ]);
        let b = obj(vec![
            ("status", Value::String("active".into())),
            ("n", Value::Integer(1)),
        ]);
        let c = changes(&a, &b, &[]);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].field, "status");
        assert_eq!(c[0].kind, ChangeKind::Modified);
        assert_eq!(c[0].before.as_deref(), Some("\"pending\""));
        assert_eq!(c[0].after.as_deref(), Some("\"active\""));
    }

    #[test]
    fn added_and_removed_fields_are_reported() {
        let a = obj(vec![("old", Value::Bool(true))]);
        let b = obj(vec![("new", Value::Bool(true))]);
        let kinds: Vec<ChangeKind> = changes(&a, &b, &[]).iter().map(|c| c.kind).collect();
        assert_eq!(kinds, [ChangeKind::Added, ChangeKind::Removed]);
    }

    #[test]
    fn a_strict_schema_names_each_violation() {
        let fields = [
            f("id", FieldType::String { max: None }, true),
            f(
                "total",
                FieldType::Decimal {
                    precision: Some(10),
                    scale: Some(2),
                },
                true,
            ),
            f("currency", FieldType::String { max: Some(3) }, true),
        ];
        let v = obj(vec![
            ("total", Value::String("12.345".into())),
            ("currency", Value::String("USDX".into())),
            ("extra", Value::Bool(true)),
        ]);
        let found: Vec<(String, String)> = violations(true, &fields, &v)
            .into_iter()
            .map(|x| (x.field, x.message))
            .collect();
        assert!(found.contains(&("id".into(), "is required".into())));
        assert!(
            found
                .iter()
                .any(|(n, m)| n == "total" && m.contains("decimal(10,2)"))
        );
        assert!(
            found
                .iter()
                .any(|(n, m)| n == "currency" && m.contains("at most 3"))
        );
        assert!(found.contains(&("extra".into(), "is not in the schema".into())));
    }

    /// A bare DECIMAL takes any decimal. DECIMAL(p,s) counts integer
    /// digits as p - s, so a leading zero is no digit.
    #[test]
    fn a_decimal_limit_is_the_declared_one_only() {
        let check = |ty: FieldType, text: &str| {
            let fields = [f("d", ty, false)];
            violations(true, &fields, &obj(vec![("d", Value::String(text.into()))]))
        };
        let free = FieldType::Decimal {
            precision: None,
            scale: None,
        };
        for ok in ["3.14159", "12345678901234567890.123456", "-7"] {
            assert!(check(free, ok).is_empty(), "{ok}");
        }
        assert!(!check(free, "abc").is_empty());
        let money = FieldType::Decimal {
            precision: Some(2),
            scale: Some(2),
        };
        assert!(check(money, "0.50").is_empty());
        assert!(!check(money, "1.50").is_empty());
        assert!(!check(money, "0.505").is_empty());
    }

    #[test]
    fn a_flexible_schema_accepts_anything() {
        let fields = [f("id", FieldType::String { max: None }, true)];
        assert!(violations(false, &fields, &obj(vec![("x", Value::Null)])).is_empty());
    }

    /// Types `keys` one at a time into the form input of a field, each after
    /// the text the input shows. Returns the shown text and the record.
    fn type_into(ty: FieldType, keys: &str) -> (String, Value) {
        let fields = [f("x", ty, false)];
        let mut text = "{}".to_string();
        let mut shown = String::new();
        for key in keys.chars() {
            shown.push(key);
            text = set_field(&text, &fields, "x", &shown).expect("edits");
            let record = parse_object(&text, &fields).expect("parses");
            let value = input_text(entries(&record).get(&"x".to_string()).copied(), &ty);
            shown = shown_text(Some(&shown), &value, &fields[0]);
        }
        (shown, parse_object(&text, &fields).expect("parses"))
    }

    #[test]
    fn a_form_input_keeps_what_is_typed() {
        let money = FieldType::Decimal {
            precision: Some(10),
            scale: Some(2),
        };
        let bare = FieldType::Decimal {
            precision: None,
            scale: None,
        };
        for (ty, keys, stored) in [
            (FieldType::Float64, "15", "15.0"),
            (FieldType::Float64, "1.05", "1.05"),
            (FieldType::Float64, "-0.5", "-0.5"),
            (FieldType::Float64, "1e3", "1000.0"),
            (money, "15", "15.00"),
            (money, "12.5", "12.50"),
            (money, ".5", "0.50"),
            (bare, "12.", "12"),
            (bare, "-.5", "-0.5"),
            (bare, "007", "7"),
            (bare, "1.50", "1.50"),
            (FieldType::Int64, "007", "7"),
            (
                FieldType::Timestamp,
                "2026-06-13T12:41:02Z",
                "2026-06-13T12:41:02Z",
            ),
        ] {
            let (shown, record) = type_into(ty, keys);
            assert_eq!(shown, keys, "{ty:?}");
            let value = input_text(entries(&record).get(&"x".to_string()).copied(), &ty);
            assert_eq!(value, stored, "{keys}");
        }
    }

    #[test]
    fn a_value_from_elsewhere_replaces_the_typed_text() {
        let field = f("x", FieldType::Float64, false);
        assert_eq!(shown_text(Some("15"), "15.0", &field), "15");
        assert_eq!(shown_text(Some("15"), "20.0", &field), "20.0");
        assert_eq!(shown_text(None, "15.0", &field), "15.0");
    }

    #[test]
    fn a_number_json_cannot_hold_is_rejected_not_dropped() {
        for keys in ["inf", "1e999"] {
            let (shown, record) = type_into(FieldType::Float64, keys);
            assert_eq!(shown, keys);
            let fields = [f("x", FieldType::Float64, false)];
            assert_eq!(violations(true, &fields, &record).len(), 1, "{keys}");
        }
    }

    #[test]
    fn a_form_edit_rewrites_the_text() {
        let fields = [
            f("n", FieldType::Int64, false),
            f("s", FieldType::String { max: None }, false),
        ];
        let text = "{\"n\": 1, \"s\": \"a\"}";
        let out = set_field(text, &fields, "n", "42").expect("edits");
        assert!(out.contains("\"n\": 42"), "{out}");
        let out = set_field(&out, &fields, "s", "").expect("removes");
        assert!(!out.contains("\"s\""), "{out}");
    }
}
