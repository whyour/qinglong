//! Match the environment Joi schemas before starting the writer transaction.
use super::super::{Input, failure, invalid, message, required, unknown};
use super::{Action, Batch, Entry, allowed, reserved, valid_name};
use axum::{
    extract::{FromRequest, Multipart, Request},
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

type Parsed<T> = Result<T, Response>;

fn issue(key: &str, label: &str, reason: &str) -> Response {
    invalid("body", key, format!("\"{label}\" {reason}"))
}

fn number(value: &Value, source: &str, key: &str, label: &str) -> Parsed<f64> {
    let n = match value {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
    .filter(|n| n.is_finite())
    .ok_or_else(|| invalid(source, key, format!("\"{label}\" must be a number")))?;
    if n.abs() > 9_007_199_254_740_991.0 {
        return Err(invalid(
            source,
            key,
            format!("\"{label}\" must be a safe number"),
        ));
    }
    Ok(n)
}

pub(super) fn id(segment: &str) -> Parsed<f64> {
    let decoded = percent_encoding::percent_decode_str(segment).decode_utf8_lossy();
    number(&json!(decoded), "params", "id", "id")
}

fn field(value: &Value, key: &str) -> Parsed<f64> {
    let val = value
        .get(key)
        .ok_or_else(|| issue(key, key, "is required"))?;
    number(val, "body", key, key)
}

fn array<'a>(value: &'a Value, key: &str, empty: bool) -> Parsed<&'a [Value]> {
    let name = if key.is_empty() { "value" } else { key };
    let list = value
        .as_array()
        .ok_or_else(|| issue(key, name, "must be an array"))?;
    if !empty && list.is_empty() {
        return Err(issue(key, name, "does not contain 1 required value(s)"));
    }
    Ok(list)
}

fn ids(value: &Value, key: &str) -> Parsed<Vec<f64>> {
    array(value, key, false)?
        .iter()
        .enumerate()
        .map(|(i, x)| {
            let k = if key.is_empty() {
                i.to_string()
            } else {
                format!("{key}.{i}")
            };
            number(x, "body", &k, &format!("{key}[{i}]"))
        })
        .collect()
}

fn labels(value: &Value, index: Option<usize>, required: bool) -> Parsed<Vec<String>> {
    let (key, label) = index.map_or_else(
        || ("labels".into(), "labels".into()),
        |i| (format!("{i}.labels"), format!("[{i}].labels")),
    );
    let list = value
        .as_array()
        .ok_or_else(|| issue(&key, &label, "must be an array"))?;
    if required && list.is_empty() {
        return Err(issue(&key, &label, "does not contain 1 required value(s)"));
    }
    list.iter()
        .enumerate()
        .map(|(i, v)| {
            let bad = |reason| issue(&format!("{key}.{i}"), &format!("{label}[{i}]"), reason);
            let s = v.as_str().ok_or_else(|| bad("must be a string"))?.trim();
            if s.is_empty() {
                return Err(bad("is not allowed to be empty"));
            }
            Ok(s.to_owned())
        })
        .collect()
}

fn entry(v: &Value, i: usize, upload: bool) -> Parsed<Entry> {
    let bad =
        |key: &str, reason: &str| issue(&format!("{i}.{key}"), &format!("[{i}].{key}"), reason);
    if !v.is_object() {
        return Err(issue(
            &i.to_string(),
            &format!("[{i}]"),
            "must be of type object",
        ));
    }
    let get = |key: &str| {
        let value = v.get(key).ok_or_else(|| bad(key, "is required"))?;
        let s = value.as_str().ok_or_else(|| bad(key, "must be a string"))?;
        if s.is_empty() {
            return Err(bad(key, "is not allowed to be empty"));
        }
        Ok(s.to_owned())
    };
    let value = get("value")?;
    let name = get("name")?;
    if !valid_name(&name) {
        return Err(bad(
            "name",
            &format!(
                "with value \"{name}\" fails to match the required pattern: /^[a-zA-Z_][0-9a-zA-Z_]*$/"
            ),
        ));
    }
    let remarks = match v.get("remarks") {
        None => String::new(),
        Some(Value::Null) if upload => String::new(),
        Some(r) => r
            .as_str()
            .ok_or_else(|| bad("remarks", "must be a string"))?
            .to_owned(),
    };
    let tags = match v.get("labels") {
        None | Some(Value::Null) => vec![],
        Some(list) if upload => {
            serde_json::from_value(list.clone()).map_err(|_| bad("labels", "must be an array"))?
        }
        Some(list) => labels(list, Some(i), false)?,
    };
    if !upload
        && let Some(k) = v
            .as_object()
            .unwrap()
            .keys()
            .find(|key| !["value", "name", "remarks", "labels"].contains(&key.as_str()))
    {
        return Err(bad(k, "is not allowed"));
    }
    Ok(Entry {
        name,
        value,
        remarks,
        labels: tags,
    })
}

fn create(items: &[Value], upload: bool, en: bool) -> Parsed<Action> {
    let rows = items
        .iter()
        .enumerate()
        .map(|(i, v)| entry(v, i, upload))
        .collect::<Parsed<Vec<_>>>()?;
    if rows.iter().any(|e| !allowed(&e.name)) {
        return Err(reserved(en));
    }
    Ok(Action::Create(rows))
}

pub(super) fn change(mut request: Request, en: bool) -> Parsed<Action> {
    let Input(body) = request
        .extensions_mut()
        .remove::<Input>()
        .ok_or_else(failure)?;
    let endpoint = request
        .uri()
        .path()
        .split_once("/envs")
        .ok_or_else(failure)?
        .1;
    let method = request.method();
    if endpoint.is_empty() && method == Method::POST {
        let list = array(&body, "", true)?;
        if list.is_empty() {
            return Err(crate::PanelJson(
                json!({"code":400,"message":if en{"Invalid parameter"}else{"参数不正确"}}),
            )
            .into_response());
        }
        return create(list, false, en);
    }
    if let Some(op) = match endpoint {
        "" if method == Method::DELETE => Some(Batch::Delete),
        "/enable" => Some(Batch::Enable),
        "/disable" => Some(Batch::Disable),
        "/pin" => Some(Batch::Pin),
        "/unpin" => Some(Batch::Unpin),
        _ => None,
    } {
        return Ok(Action::Batch(ids(&body, "")?, op));
    }
    if !body.is_object() {
        return Err(issue("", "value", "must be of type object"));
    }
    match endpoint {
        "/labels" | "/name" => {
            let list = body.get("ids").ok_or_else(|| {
                if endpoint == "/name" {
                    failure()
                } else {
                    issue("ids", "ids", "is required")
                }
            })?;
            let ids = ids(list, "ids")?;
            if endpoint == "/name" {
                let name = required(&body, "body", "name")?;
                unknown(&body, "body", &["ids", "name"])?;
                if !allowed(name) {
                    return Err(reserved(en));
                }
                Ok(Action::Batch(ids, Batch::Rename(name.into())))
            } else {
                let list = body
                    .get("labels")
                    .ok_or_else(|| issue("labels", "labels", "is required"))?;
                let labels = labels(list, None, true)?;
                unknown(&body, "body", &["ids", "labels"])?;
                Ok(Action::Labels(ids, labels, method == Method::POST))
            }
        }
        "" => {
            let value = required(&body, "body", "value")?;
            let name = required(&body, "body", "name")?;
            let remarks = match body.get("remarks") {
                None => None,
                Some(Value::Null) => Some(String::new()),
                Some(r) => Some(
                    r.as_str()
                        .ok_or_else(|| issue("remarks", "remarks", "must be a string"))?
                        .to_owned(),
                ),
            };
            let id = field(&body, "id")?;
            let tags = match body.get("labels") {
                None => None,
                Some(Value::Null) => Some(vec![]),
                Some(list) => Some(labels(list, None, false)?),
            };
            unknown(&body, "body", &["id", "value", "name", "remarks", "labels"])?;
            if !allowed(name) {
                return Err(reserved(en));
            }
            Ok(Action::Update {
                id,
                name: name.into(),
                value: value.into(),
                remarks,
                labels: tags,
            })
        }
        _ => {
            let row = id(endpoint
                .trim_start_matches('/')
                .split('/')
                .next()
                .unwrap_or(""))?;
            let from = field(&body, "fromIndex")?;
            let to = field(&body, "toIndex")?;
            unknown(&body, "body", &["fromIndex", "toIndex"])?;
            if to < 0. || to.fract() != 0. {
                return Err(failure());
            }
            Ok(Action::Move(row, from, to as usize))
        }
    }
}

pub(super) async fn upload(req: Request, en: bool) -> Parsed<Action> {
    let bad = move || {
        message(
            StatusCode::BAD_REQUEST,
            if en {
                "Invalid parameter"
            } else {
                "参数错误"
            },
        )
    };
    let mut fields = Multipart::from_request(req, &()).await.map_err(|_| bad())?;
    let mut bytes = None;
    while let Some(mut field) = fields.next_field().await.map_err(|_| failure())? {
        if field.file_name().is_none() {
            continue;
        }
        if field.name() != Some("env") || bytes.is_some() {
            return Err(failure());
        }
        let mut data = Vec::new();
        while let Some(chunk) = field.chunk().await.map_err(|_| failure())? {
            if data.len() + chunk.len() > 5 * 1024 * 1024 {
                return Err(failure());
            }
            data.extend_from_slice(&chunk);
        }
        bytes = Some(data);
    }
    let bytes = bytes.ok_or_else(bad)?;
    tokio::task::spawn_blocking(move||{
        let parsed:Value=serde_json::from_str(&String::from_utf8_lossy(&bytes)).map_err(|_|bad())?;
        let items=match parsed{Value::Array(rows)=>rows,one=>vec![one]};
        if items.is_empty()||items.iter().any(|v|!v["name"].as_str().is_some_and(valid_name)||!v["value"].as_str().is_some_and(|s|!s.is_empty())){
            return Err(crate::PanelJson(json!({"code":400,"message":if en{"Each entry must have name and value, see export format"}else{"每条数据 name 或者 value 字段不能为空，参考导出文件格式"}})).into_response())
        }
        create(&items,true,en)
    }).await.map_err(|_|failure())?
}
