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

pub(super) fn write_value(value: &Value, out: &mut Vec<u8>) {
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
            // Most objects (including every ordinary task row) have no
            // array-index keys. Keep insertion order without a temporary Vec.
            if object.keys().any(|key| array_index(key).is_some()) {
                let mut entries: Vec<_> = object.iter().collect();
                entries.sort_by_key(|(key, _)| array_index(key).unwrap_or(u32::MAX));
                write_fields(entries.into_iter(), out);
            } else {
                write_fields(object.iter(), out);
            }
            out.push(b'}');
        }
        _ => serde_json::to_writer(out, value).expect("writing JSON primitives into Vec"),
    }
}

fn write_fields<'a>(fields: impl Iterator<Item = (&'a String, &'a Value)>, out: &mut Vec<u8>) {
    for (i, (key, item)) in fields.enumerate() {
        if i != 0 {
            out.push(b',');
        }
        serde_json::to_writer(&mut *out, key).expect("writing a string into Vec");
        out.push(b':');
        write_value(item, out);
    }
}

#[test]
fn express_property_order_preserves_response_bytes() {
    let doc = serde_json::json!({
        "z": {"name":"中文","id":7,"labels":[]}, "x": {},
        "10": true, "02": false, "2": null, "4294967295": 0, "0": "first"
    });
    assert_eq!(
        encode(&doc),
        r#"{"0":"first","2":null,"10":true,"z":{"name":"中文","id":7,"labels":[]},"x":{},"02":false,"4294967295":0}"#.as_bytes()
    );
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
