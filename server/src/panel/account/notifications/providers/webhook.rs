use super::{Failure, Http, SecureRandom, Sent, SystemRandom, escape};
use serde_json::{Map, Value};

fn stringify(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Object(_) => "[object Object]".into(),
        Value::Array(values) => values.iter().map(stringify).collect::<Vec<_>>().join(","),
        _ => v.to_string(),
    }
}

pub(super) fn build(config: &Value, title: &str, content: &str) -> Sent<Http> {
    let get = |field: &str| config[field].as_str().unwrap_or("");
    let url = get("webhookUrl");
    let body = get("webhookBody");
    if !url.contains("$title") && !body.contains("$title") {
        return Err(Failure);
    }
    let render = |v: &str| v.replace("$title", title).replace("$content", content);
    let mut request = Http::post(
        url.replace("$title", &escape(title))
            .replace("$content", &escape(content)),
    );
    if let Some(method) = config["webhookMethod"].as_str() {
        request.method = method.to_uppercase();
    }
    for line in get("webhookHeaders").lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        request
            .headers
            .entry(key)
            .and_modify(|s| {
                s.push_str(", ");
                s.push_str(value.trim());
            })
            .or_insert_with(|| value.trim().into());
    }
    if body.is_empty() {
        return Ok(request);
    }
    let kind = get("webhookContentType");
    if kind == "text/plain" {
        request.body = Some(render(body));
        return Ok(request);
    }
    let mut fields = Map::new();
    for line in body.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key
            .rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .next()
            .unwrap_or("");
        if key.is_empty() || fields.contains_key(key) {
            continue;
        }
        let value = render(value.trim());
        fields.insert(
            key.into(),
            serde_json::from_str(&value).unwrap_or(Value::String(value)),
        );
    }
    match kind {
        "application/json" => request = request.json(Value::Object(fields)),
        "application/x-www-form-urlencoded" => {
            // Match the existing parseBody reduce without an initial value:
            // the first entry is the bare key, including for single-field forms.
            let mut keys = fields.iter();
            let mut data = keys.next().ok_or(Failure)?.0.clone();
            for (key, value) in keys {
                data.push_str(&format!("&{key}={}", stringify(value)));
            }
            request.body = Some(data);
        }
        "multipart/form-data" => {
            let mut bytes = [0; 16];
            SystemRandom::new().fill(&mut bytes).map_err(|_| Failure)?;
            let boundary = format!("----qinglong-{}", data_encoding::HEXLOWER.encode(&bytes));
            let mut data = String::new();
            for (key, value) in fields {
                let text = stringify(&value)
                    .replace("\r\n", "\n")
                    .replace('\r', "\n")
                    .replace('\n', "\r\n");
                data.push_str(&format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{key}\"\r\n\r\n{text}\r\n"));
            }
            data.push_str(&format!("--{boundary}--\r\n"));
            request.body = Some(data);
            request = request.header(
                "content-type",
                format!("multipart/form-data; boundary={boundary}"),
            );
        }
        _ => {}
    }
    Ok(request)
}
