use super::{Failure, Sent, Transfer, rfc2047};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;
use std::{env, fs, path::PathBuf};

fn key(s: &str) -> String {
    s.rsplit('@')
        .next()
        .unwrap_or("")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '-')
        .collect::<String>()
        .to_ascii_lowercase()
}

fn server(service: &str) -> Sent<String> {
    // Only resolve SMTP hosts from the installed provider catalog, not the
    // HTTP request. Read it lazily so non-mail panels need no mail files.
    let path = env::var_os("QL_SMTP_SERVICES")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env::var_os("QL_DIR").unwrap_or_else(|| "/ql".into()))
                .join("node_modules/nodemailer/dist/well-known/services.json")
        });
    let services: Value =
        serde_json::from_slice(&fs::read(path).map_err(|_| Failure)?).map_err(|_| Failure)?;
    let wanted = key(service);
    if wanted.is_empty() {
        return Err(Failure);
    }
    for (name, params) in services.as_object().ok_or(Failure)? {
        let matches = |list: &Value| {
            list.as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .any(|v| key(v) == wanted)
        };
        if key(name) != wanted && !matches(&params["aliases"]) && !matches(&params["domains"]) {
            continue;
        }
        let host = params["host"].as_str().ok_or(Failure)?;
        if !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
        {
            return Err(Failure);
        }
        let port = params["port"].as_u64().ok_or(Failure)?;
        let protocol = if params["secure"] == true {
            "smtps"
        } else {
            "smtp"
        };
        return Ok(format!("{protocol}://{host}:{port}"));
    }
    Err(Failure)
}

pub(super) fn send(config: &Value, title: &str, content: &str, en: bool) -> Sent<()> {
    let smtp = server(config["emailService"].as_str().ok_or(Failure)?)?;
    let user = config["emailUser"].as_str().ok_or(Failure)?;
    let password = config["emailPass"].as_str().ok_or(Failure)?;
    let mut to: Vec<_> = config["emailTo"]
        .as_str()
        .unwrap_or("")
        .split([';', '；', ','])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if to.is_empty() {
        to.push(user);
    }
    for address in to.iter().copied().chain([user]) {
        if !address.contains('@')
            || address.contains(['<', '>', ':'])
            || address.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(Failure);
        }
    }
    let from = rfc2047(if en { "QingLong" } else { "青龙快讯" });
    let subject = rfc2047(title);
    let html = STANDARD.encode(content.replace('\n', "<br/>"));
    let mut mime = format!(
        "From: {from} <{user}>\r\nTo: {}\r\nSubject: {subject}\r\nMIME-Version: 1.0\r\nContent-Type: text/html; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n",
        to.join(", ")
    );
    for chunk in html.as_bytes().chunks(76) {
        mime.push_str(std::str::from_utf8(chunk).map_err(|_| Failure)?);
        mime.push_str("\r\n");
    }
    Transfer::default().send_mail(
        &smtp,
        &format!("{user}:{password}"),
        user,
        &to,
        mime.as_bytes(),
    )
}
