//! Use the image's TLS-enabled curl without a shell. URL, headers, messages
//! and credentials go through stdin, never argv or process logs.
use super::{Failure, Sent};
use serde_json::Value;
use std::{
    io::{Read, Write},
    process::{Command, Stdio},
};

#[derive(Default)]
pub(super) struct Transfer(String);

impl Transfer {
    fn option(&mut self, key: &'static str, value: &str) -> Sent<()> {
        if value.contains('\0') {
            return Err(Failure);
        }
        self.0.push_str(key);
        self.0.push_str(" = \"");
        for c in value.chars() {
            match c {
                '\\' => self.0.push_str("\\\\"),
                '"' => self.0.push_str("\\\""),
                '\r' => self.0.push_str("\\r"),
                '\n' => self.0.push_str("\\n"),
                '\t' => self.0.push_str("\\t"),
                _ if c.is_control() => return Err(Failure),
                _ => self.0.push(c),
            }
        }
        self.0.push_str("\"\n");
        Ok(())
    }

    fn run(self, protocols: &str) -> Sent<Vec<u8>> {
        let mut command = Command::new("/usr/bin/curl");
        command.env_clear();
        if let Some(cert) = std::env::var_os("CURL_CA_BUNDLE") {
            command.env("CURL_CA_BUNDLE", cert);
        }
        let mut process = command
            .args([
                "-q",
                "--silent",
                "--globoff",
                "--proto",
                protocols,
                "--connect-timeout",
                "5",
                "--max-time",
                "10",
                "--max-filesize",
                "1048576",
                "--config",
                "-",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| Failure)?;
        let mut bytes = Vec::new();
        // --max-filesize alone does not bound chunked replies on older curl.
        // curl reads the entire configuration before starting its network
        // timeout. Close the writer before waiting for even one response byte.
        let mut input = process.stdin.take().unwrap();
        let written = input.write_all(self.0.as_bytes());
        drop(input);
        let io = written.and_then(|_| {
            process
                .stdout
                .take()
                .unwrap()
                .take(1048581)
                .read_to_end(&mut bytes)
        });
        if io.is_err() || bytes.len() > 1048580 {
            let _ = process.kill();
            let _ = process.wait();
            return Err(Failure);
        }
        if !process.wait().map_err(|_| Failure)?.success() {
            return Err(Failure);
        }
        Ok(bytes)
    }

    pub(super) fn send_mail(
        mut self,
        server: &str,
        auth: &str,
        from: &str,
        to: &[&str],
        mime: &[u8],
    ) -> Sent<()> {
        // Only the MIME body goes into a private temporary file. curl uses
        // stdin for connection options, including the SMTP credentials.
        let mut body = tempfile::NamedTempFile::new().map_err(|_| Failure)?;
        body.write_all(mime).map_err(|_| Failure)?;
        self.option("url", server)?;
        self.option("user", auth)?;
        self.option("mail-from", from)?;
        for recipient in to {
            self.option("mail-rcpt", recipient)?;
        }
        self.option("upload-file", body.path().to_str().ok_or(Failure)?)?;
        self.0.push_str("ssl-reqd\n");
        self.run("=smtp,smtps").map(|_| ())
    }
}

pub(super) struct Http {
    pub url: String,
    pub method: String,
    pub headers: std::collections::BTreeMap<String, String>,
    pub body: Option<String>,
    pub proxy: Option<String>,
}
pub(super) struct Reply {
    pub status: u16,
    pub raw: Vec<u8>,
    pub json: Value,
}
impl Http {
    pub fn post(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            method: "POST".into(),
            headers: Default::default(),
            body: None,
            proxy: None,
        }
    }
    pub fn header(mut self, key: &str, value: impl Into<String>) -> Self {
        self.headers.insert(key.to_ascii_lowercase(), value.into());
        self
    }
    pub fn json(mut self, data: Value) -> Self {
        self.body = Some(data.to_string());
        self.header("content-type", "application/json")
    }
    pub fn form(mut self, data: String) -> Self {
        self.body = Some(data);
        self.header("content-type", "application/x-www-form-urlencoded")
    }
    pub fn send(self) -> Sent<Reply> {
        let mut config = Transfer::default();
        if !matches!(
            self.method.as_str(),
            "GET" | "PUT" | "POST" | "DELETE" | "PATCH" | "HEAD" | "OPTIONS"
        ) || !(self.url.starts_with("https://") || self.url.starts_with("http://"))
            || self.url.chars().any(char::is_control)
        {
            return Err(Failure);
        }
        config.option("url", &self.url)?;
        config.option("request", &self.method)?;
        if self.method == "HEAD" {
            config.0.push_str("head\n");
        }
        if let Some(proxy) = self.proxy {
            config.option("proxy", &proxy)?;
        }
        for key in ["accept", "user-agent", "expect", "content-type"] {
            if !self.headers.contains_key(key) {
                config.option("header", &format!("{key}:"))?;
            }
        }
        for (key, value) in self.headers {
            if matches!(
                key.as_str(),
                "content-length"
                    | "transfer-encoding"
                    | "connection"
                    | "proxy-authorization"
                    | "host"
            ) || axum::http::HeaderName::from_bytes(key.as_bytes()).is_err()
                || axum::http::HeaderValue::from_str(&value).is_err()
            {
                return Err(Failure);
            }
            config.option("header", &format!("{key}: {value}"))?;
        }
        if let Some(data) = self.body {
            config.option("data-raw", &data)?;
        }
        config.option("write-out", "\n%{http_code}")?;
        let mut raw = config.run("=http,https")?;
        let end = raw.len().checked_sub(4).ok_or(Failure)?;
        let status = std::str::from_utf8(&raw[end + 1..])
            .map_err(|_| Failure)?
            .parse()
            .map_err(|_| Failure)?;
        raw.truncate(end);
        let json = serde_json::from_slice(&raw).unwrap_or(Value::Null);
        Ok(Reply { status, raw, json })
    }
}

#[test]
fn options_keep_untrusted_text_in_a_single_argument() {
    let mut config = Transfer::default();
    config
        .option("data-raw", "@file\nurl=\"file:///x\"\\end")
        .unwrap();
    assert_eq!(
        config.0,
        "data-raw = \"@file\\nurl=\\\"file:///x\\\"\\\\end\"\n"
    );
    assert!(config.option("url", "a\0b").is_err());
    assert!(Http::post("file:///etc/hosts").send().is_err());
    assert!(
        Http::post("http://localhost")
            .header("foo", "a\r\nb")
            .send()
            .is_err()
    );
}
