//! Match the Joi request schemas for /apps and /auth/token before opening
//! either database or the cross-process lock.
use super::Action;
use crate::PanelJson;
use axum::{
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Map, Value, json};

fn invalid(source: &str, key: &str, message: String) -> Response {
    let escaped = key
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;");
    (
        StatusCode::BAD_REQUEST,
        PanelJson(json!({
            "statusCode":400,"error":"Bad Request","message":"Validation failed",
            "validation":{(source):{"source":source,"keys":[escaped],"message":message}}
        })),
    )
        .into_response()
}

fn unknown(source: &str, fields: &Map<String, Value>, names: &[&str]) -> Result<(), Response> {
    if let Some(key) = fields.keys().find(|key| !names.contains(&key.as_str())) {
        return Err(invalid(source, key, format!("\"{key}\" is not allowed")));
    }
    Ok(())
}

fn number(value: &Value, source: &str, key: &str, label: &str) -> Result<f64, Response> {
    let n = match value {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
    .filter(|n| n.is_finite())
    .ok_or_else(|| invalid(source, key, format!("\"{label}\" must be a number")))?;
    if n.abs() > 9_007_199_254_740_991. {
        return Err(invalid(
            source,
            key,
            format!("\"{label}\" must be a safe number"),
        ));
    }
    Ok(n)
}

pub(super) fn reset(id: &str) -> Result<Action, Response> {
    number(&json!(id), "params", "id", "id").map(Action::Reset)
}

fn string<'a>(
    value: &'a Value,
    source: &str,
    key: &str,
    label: &str,
    allow_empty: bool,
) -> Result<&'a str, Response> {
    let text = value
        .as_str()
        .ok_or_else(|| invalid(source, key, format!("\"{label}\" must be a string")))?;
    if !allow_empty && text.is_empty() {
        return Err(invalid(
            source,
            key,
            format!("\"{label}\" is not allowed to be empty"),
        ));
    }
    Ok(text)
}

pub(super) fn change(method: Method, body: Value) -> Result<Action, Response> {
    let bad = |key: &str, msg: &str| invalid("body", key, msg.into());
    if method == Method::DELETE {
        let list = body
            .as_array()
            .ok_or_else(|| bad("", r#""value" must be an array"#))?;
        if list.is_empty() {
            return Err(bad("", r#""value" does not contain 1 required value(s)"#));
        }
        return list
            .iter()
            .enumerate()
            .map(|(i, v)| number(v, "body", &i.to_string(), &format!("[{i}]")))
            .collect::<Result<Vec<_>, _>>()
            .map(Action::Remove);
    }
    let fields = body
        .as_object()
        .ok_or_else(|| bad("", r#""value" must be of type object"#))?;
    let create = method == Method::POST;
    if let Some(name) = fields.get("name")
        && string(name, "body", "name", "name", true)? == "system"
        && create
    {
        return Err(bad("name", r#""name" contains an invalid value"#));
    }
    if let Some(scopes) = fields.get("scopes") {
        let scopes = scopes
            .as_array()
            .ok_or_else(|| bad("scopes", r#""scopes" must be an array"#))?;
        if create && scopes.is_empty() {
            return Err(bad(
                "scopes",
                r#""scopes" does not contain 1 required value(s)"#,
            ));
        }
        for (i, scope) in scopes.iter().enumerate() {
            let key = format!("scopes.{i}");
            if string(scope, "body", &key, &format!("scopes[{i}]"), false)? == "apps" {
                return Err(invalid(
                    "body",
                    &key,
                    format!("\"scopes[{i}]\" contains an invalid value"),
                ));
            }
        }
    }
    if create {
        unknown("body", fields, &["name", "scopes"])?;
        Ok(Action::Create(body))
    } else {
        let id = fields
            .get("id")
            .ok_or_else(|| bad("id", r#""id" is required"#))?;
        let id = number(id, "body", "id", "id")?;
        unknown("body", fields, &["name", "scopes", "id"])?;
        Ok(Action::Update(id, body))
    }
}

pub(super) fn credentials(query: &str) -> Result<Action, Response> {
    let mut fields = Map::new();
    for (key, value) in form_urlencoded::parse(query.as_bytes()).take(1000) {
        let name = key.split_once('[').map_or(key.as_ref(), |(name, _)| name);
        if name == "__proto__" {
            continue;
        }
        let v = if name != key || fields.contains_key(name) {
            Value::Null
        } else {
            json!(value)
        };
        fields.insert(name.to_owned(), v);
    }
    let get = |key: &str| -> Result<String, Response> {
        let value = fields
            .get(key)
            .ok_or_else(|| invalid("query", key, format!("\"{key}\" is required")))?;
        Ok(string(value, "query", key, key, false)?.to_owned())
    };
    let action = Action::Issue(get("client_id")?, get("client_secret")?);
    unknown("query", &fields, &["client_id", "client_secret"])?;
    Ok(action)
}
