use super::{Failure, Http, Reply, Sent};
use serde_json::{Value, json};

// This is the device's deep link, never the destination of the HTTP request.
fn valid_link(link: &str) -> bool {
    let Some((scheme, rest)) = link.split_once(':') else {
        return false;
    };
    if link.chars().count() > 2048
        || link.chars().any(|c| c.is_whitespace() || c.is_control())
        || !scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        || !scheme.bytes().all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(&b))
    {
        return false;
    }
    let web = matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https" | "ftp" | "ws" | "wss");
    let Some(rest) = rest.strip_prefix("//") else {
        return !web;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return !web;
    }
    let address = authority.rsplit('@').next().unwrap_or("");
    let (host, port) = if let Some(ip) = address.strip_prefix('[') {
        let Some((ip, suffix)) = ip.split_once(']') else {
            return false;
        };
        if ip.parse::<std::net::Ipv6Addr>().is_err() || !(suffix.is_empty() || suffix.starts_with(':')) {
            return false;
        }
        (ip, suffix.strip_prefix(':').unwrap_or(""))
    } else {
        if address.contains(['[', ']']) {
            return false;
        }
        address.split_once(':').unwrap_or((address, ""))
    };
    !host.is_empty()
        && !host.contains(['<', '>', '^', '|', '\\'])
        && (port.is_empty() || (port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok()))
}

pub(super) fn request(config: &Value, title: &str, content: &str) -> Sent<Http> {
    let field = |key: &str| match config.get(key) {
        None => Ok(""),
        Some(value) => value.as_str().map(str::trim).ok_or(Failure),
    };
    let key = field("meowpushKey")?;
    let group = field("meowpushGroup")?;
    let level = field("meowpushLevel")?;
    let url = field("meowpushUrl")?;
    let body = match content.trim() {
        "" => title.trim(),
        text => text,
    };
    if !key.starts_with("mp")
        || body.is_empty()
        || group.chars().count() > 64
        || !matches!(level, "" | "passive" | "active" | "time-sensitive")
        || (!url.is_empty() && !valid_link(url))
    {
        return Err(Failure);
    }
    let mut data = json!({"key":key, "body":body.chars().take(4000).collect::<String>()});
    if !title.is_empty() {
        data["title"] = json!(title.chars().take(256).collect::<String>());
    }
    for (name, value) in [("url", url), ("group", group), ("level", level)] {
        if !value.is_empty() {
            data[name] = json!(value);
        }
    }
    Ok(Http::post("https://send.meowpush.com/").json(data))
}

pub(super) fn accepted(reply: &Reply) -> bool {
    (200..300).contains(&reply.status)
        && reply.json["accepted"].as_u64().is_some_and(|n| n > 0)
        && reply.json["failed"].as_u64() == Some(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_matches_script_limits_and_preserves_device_links() {
        let mut cfg = json!({"meowpushKey":" mp-test ","meowpushGroup":"  "});
        let read = |r: Http| serde_json::from_str::<Value>(&r.body.unwrap()).unwrap();
        let r = request(&cfg, " 通知 ", " ").unwrap();
        assert_eq!(r.url, "https://send.meowpush.com/");
        assert_eq!(read(r), json!({"key":"mp-test","title":" 通知 ","body":"通知"}));
        let link = format!("app:{}", "🐈".repeat(2044));
        cfg["meowpushUrl"] = json!(link);
        cfg["meowpushGroup"] = json!("🐈".repeat(64));
        let data = read(request(&cfg, &"🐈".repeat(257), &"🐈".repeat(4001)).unwrap());
        assert_eq!(data["title"], "🐈".repeat(256));
        assert_eq!(data["body"], "🐈".repeat(4000));
        assert_eq!(data["url"], link);
        assert!(!valid_link(&(link + "a")));
        assert!(valid_link("myapp://task/1"));
        assert!(valid_link("https://[::1]:8080/a"));
        for invalid in ["/relative", "https://", "//example.org", "app://bad path", "https://host:65536"] {
            assert!(!valid_link(invalid));
        }
        for (key, value) in [
            ("meowpushGroup", json!("🐈".repeat(65))),
            ("meowpushLevel", json!("critical")),
            ("meowpushKey", json!("invalid")),
            ("meowpushUrl", Value::Null),
        ] {
            let mut invalid = cfg.clone();
            invalid[key] = value;
            assert!(request(&invalid, "t", "b").is_err());
            invalid["type"] = json!("meowpush");
            assert!(!super::super::deliver(&invalid, "t", "b", false).unwrap());
        }
    }

    #[test]
    fn every_device_must_succeed() {
        let check = |status, json| accepted(&Reply { status, json, raw: Vec::new() });
        assert!(check(200, json!({"accepted":2,"failed":0})));
        assert!(!check(400, json!({"accepted":1,"failed":0})));
        for value in [
            json!({"accepted":1,"failed":1}), json!({"accepted":1}),
            json!({"accepted":0,"failed":0}), json!({"accepted":"1","failed":0}),
            json!({"accepted":1,"failed":false}), Value::Null,
        ] {
            assert!(!check(200, value));
        }
    }
}
