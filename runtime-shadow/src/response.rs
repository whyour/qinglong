use axum::{
    http::header,
    response::{IntoResponse, Response},
};
use serde_json::Value;

/// Public API bytes match Express JSON.stringify before either server computes an ETag.
pub(super) struct PanelJson(pub Value);

fn array_index(key: &str) -> Option<u32> {
    let index: u32 = key.parse().ok()?;
    (index != u32::MAX && index.to_string() == key).then_some(index)
}

fn write_value(value: &Value, out: &mut Vec<u8>) {
    match value {
        Value::Number(n) => {
            let mut buffer = ryu_js::Buffer::new();
            let text = match n.as_f64() {
                Some(f) if f.is_finite() => buffer.format(f),
                _ => "null",
            };
            out.extend_from_slice(text.as_bytes());
        }
        Value::Array(items) => {
            out.push(b'[');
            for (i, item) in items.iter().enumerate() {
                if i != 0 {
                    out.push(b',');
                }
                write_value(item, out);
            }
            out.push(b']');
        }
        Value::Object(object) => {
            out.push(b'{');
            let mut entries: Vec<_> = object.iter().collect();
            // Array-index property names precede other keys, which keep insertion order.
            entries.sort_by_key(|(key, _)| array_index(key).unwrap_or(u32::MAX));
            for (i, (key, item)) in entries.into_iter().enumerate() {
                if i != 0 {
                    out.push(b',');
                }
                serde_json::to_writer(&mut *out, key).expect("writing a string into Vec");
                out.push(b':');
                write_value(item, out);
            }
            out.push(b'}');
        }
        _ => serde_json::to_writer(out, value).expect("writing JSON primitives into Vec"),
    }
}

pub(super) fn encode(value: &Value) -> Vec<u8> {
    let mut body = Vec::new();
    write_value(value, &mut body);
    body
}

impl IntoResponse for PanelJson {
    fn into_response(self) -> Response {
        let body = encode(&self.0);
        ([(header::CONTENT_TYPE, "application/json")], body).into_response()
    }
}
