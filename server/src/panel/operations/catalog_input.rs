//! The field order and optional empty strings follow the develop Joi schemas.
//! Keep the service's package, schedule and path checks after this validation.
use super::body_error;
use serde_json::{Value, json};

#[derive(Clone, Copy)]
enum Field {
    Text,
    Required,
    Number,
    Remark,
    Boolean,
    Object,
    Interval,
    MinimumOne,
}

use Field::*;

const DEPENDENCY: &[(&str, Field)] = &[("name", Required), ("type", Number), ("remark", Remark)];
const UPDATE_DEPENDENCY: &[(&str, Field)] = &[
    ("name", Required),
    ("id", Number),
    ("type", Number),
    ("remark", Remark),
];

fn subscription(body: &mut Value, update: bool) -> Result<(), Value> {
    let mut fields = vec![
        ("type", Required),
        ("schedule", Text),
        ("interval_schedule", if update { Object } else { Interval }),
        ("name", Text),
        ("url", Required),
        ("whitelist", Text),
        ("blacklist", Text),
        ("branch", Text),
        ("dependences", Text),
        ("pull_type", Text),
        ("pull_option", Object),
    ];
    if update {
        fields.push(("schedule_type", Text));
    }
    fields.extend([
        ("extensions", Text),
        ("sub_before", Text),
        ("sub_after", Text),
    ]);
    if !update {
        fields.push(("schedule_type", Required));
    }
    fields.extend([
        ("alias", Required),
        ("proxy", Text),
        ("autoAddCron", Boolean),
        ("autoDelCron", Boolean),
    ]);
    if update {
        fields.push(("id", Number));
    }
    object(body, "", &fields)
}

fn issue(prefix: &str, field: &str, reason: &str) -> Value {
    let key = match (prefix, field) {
        ("", _) => field.to_owned(),
        (_, "") => prefix.to_owned(),
        _ => format!("{prefix}.{field}"),
    };
    let label = if key.is_empty() {
        "value".to_owned()
    } else if !prefix.is_empty() && prefix.bytes().all(|b| b.is_ascii_digit()) {
        format!("[{prefix}]{}", &key[prefix.len()..])
    } else {
        key.clone()
    };
    let escaped = key
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;");
    body_error(&escaped, &format!("\"{label}\" {reason}"))
}

fn object(body: &mut Value, prefix: &str, fields: &[(&str, Field)]) -> Result<(), Value> {
    let values = body
        .as_object_mut()
        .ok_or_else(|| issue(prefix, "", "must be of type object"))?;
    for &(key, kind) in fields {
        let fail = |why| issue(prefix, key, why);
        let required = matches!(kind, Required | Number | MinimumOne);
        let Some(value) = values.get_mut(key) else {
            if required {
                return Err(fail("is required"));
            }
            continue;
        };
        if !required && !matches!(kind, Remark) && (value.is_null() || value == "") {
            continue;
        }
        match kind {
            Required | Text | Remark => {
                if !value.is_string() {
                    return Err(fail("must be a string"));
                }
                if required && value == "" {
                    return Err(fail("is not allowed to be empty"));
                }
            }
            Number | MinimumOne => {
                let n = value
                    .as_f64()
                    .or_else(|| value.as_str()?.trim().parse().ok())
                    .filter(|n| n.is_finite())
                    .ok_or_else(|| fail("must be a number"))?;
                if n.abs() > 9_007_199_254_740_991.0 {
                    return Err(fail("must be a safe number"));
                }
                if matches!(kind, MinimumOne) && n < 1.0 {
                    return Err(fail("must be greater than or equal to 1"));
                }
                if n.fract() == 0.0 {
                    *value = json!(n as i64);
                } else if matches!(kind, MinimumOne) {
                    *value = json!(n);
                }
            }
            Boolean if !value.is_boolean() => {
                let Some(s) = value.as_str() else {
                    return Err(fail("must be a boolean"));
                };
                if !s.eq_ignore_ascii_case("true") && !s.eq_ignore_ascii_case("false") {
                    return Err(fail("must be a boolean"));
                }
                *value = Value::Bool(s.eq_ignore_ascii_case("true"));
            }
            Object if !value.is_object() => return Err(fail("must be of type object")),
            Interval => object(value, key, &[("type", Required), ("value", MinimumOne)])?,
            _ => {}
        }
    }
    if let Some(key) = values
        .keys()
        .find(|k| !fields.iter().any(|(name, _)| *name == k.as_str()))
    {
        return Err(issue(prefix, key, "is not allowed"));
    }
    Ok(())
}

pub(super) fn validate(path: &str, method: &str, body: &mut Value) -> Result<(), Value> {
    match (path, method) {
        ("/api/dependencies", "POST") => {
            let list = body
                .as_array_mut()
                .ok_or_else(|| issue("", "", "must be an array"))?;
            for (i, item) in list.iter_mut().enumerate() {
                object(item, &i.to_string(), DEPENDENCY)?;
            }
            Ok(())
        }
        ("/api/dependencies", "PUT") => object(body, "", UPDATE_DEPENDENCY),
        ("/api/subscriptions", "POST" | "PUT") => subscription(body, method == "PUT"),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_late_invalid_item_reports_its_index_before_dispatch() {
        let mut input = json!([{"name":"first","type":0},{"type":1}]);
        let err = validate("/api/dependencies", "POST", &mut input).unwrap_err();
        assert_eq!(err, body_error("1.name", "\"[1].name\" is required"));
        let mut invalid = json!({"type":"repo","url":"u","alias":"a","interval_schedule":{"type":"hours","value":0}});
        let err = validate("/api/subscriptions", "POST", &mut invalid).unwrap_err();
        assert_eq!(
            err["validation"]["body"]["keys"],
            json!(["interval_schedule.value"])
        );
    }

    #[test]
    fn updates_accept_legacy_intervals_and_coerce_valid_form_fields() {
        let mut input = json!({"type":"repo","url":"u","alias":"a","id":"8","autoAddCron":"False","interval_schedule":{}});
        validate("/api/subscriptions", "PUT", &mut input).unwrap();
        assert_eq!(input["id"], 8);
        assert_eq!(input["autoAddCron"], false);
        let mut batch = json!([{"name":"a","type":"1","remark":""}]);
        validate("/api/dependencies", "POST", &mut batch).unwrap();
        assert_eq!(batch[0]["type"], 1);
    }
}
