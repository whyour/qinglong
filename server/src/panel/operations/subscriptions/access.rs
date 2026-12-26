//! Per-pull Git credentials. Hooks and user scripts do not inherit the
//! credential environment. No secrets in CLI arguments, URLs or git remotes.
use super::{Result, Value, string};
use std::{fs::File, io::Write, os::fd::AsRawFd, process::Command};

pub(super) fn ssh_alias(alias: &str) -> String {
    if !alias.ends_with(".config")
        && alias
            .chars()
            .all(|c| c.is_alphanumeric() || "_.+-".contains(c))
    {
        return alias.to_owned();
    }
    let hash = ring::digest::digest(&ring::digest::SHA256, alias.as_bytes());
    format!("~sub_{}", data_encoding::HEXLOWER.encode(hash.as_ref()))
}

fn ssh_parts(doc: &Value) -> Option<(&str, &str, &str)> {
    let (user, remote) = string(doc, "url").split_once('@')?;
    let (host, path) = remote.split_once(':')?;
    let valid = |s: &str| {
        !s.is_empty()
            && !s.starts_with('-')
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
    };
    let proxy = string(doc, "proxy");
    if !valid(host)
        || !valid(user)
        || path.is_empty()
        || path.starts_with('-')
        || proxy.starts_with('-')
        || !proxy
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".:[]-".contains(&b))
    {
        return None;
    }
    Some((user, host, path))
}

pub(super) fn valid(doc: &Value) -> bool {
    let options = &doc["pull_option"];
    match string(doc, "pull_type") {
        "ssh-key" => {
            ssh_parts(doc).is_some()
                && !string(options, "private_key").trim().is_empty()
                && !string(options, "private_key").contains('\0')
        }
        "user-pwd" => {
            let url = string(doc, "url");
            let Ok(uri) = url.parse::<axum::http::Uri>() else {
                return false;
            };
            matches!(uri.scheme_str(), Some("https" | "http"))
                && uri
                    .authority()
                    .is_some_and(|a| !a.as_str().contains(['@', '*', '\\']))
                && !url.contains(['?', '#', '\\'])
                && uri.path() != "/"
                && ["username", "password"].iter().all(|k| {
                    let value = string(options, k);
                    !value.is_empty() && !value.contains(['\0', '\r', '\n'])
                })
        }
        _ => false,
    }
}

pub(super) fn remote(doc: &Value) -> String {
    if doc["type"] == "private-repo"
        && doc["pull_type"] == "ssh-key"
        && let Some((user, _, path)) = ssh_parts(doc)
    {
        return format!("{user}@{}:{path}", ssh_alias(string(doc, "alias")));
    }
    string(doc, "url").to_owned()
}

// Keep anonymous 0600 files open only during the ql child. A killed panel
// cannot leave a key behind in a backup, the scripts tree or a temporary file.
#[derive(Default)]
pub(super) struct Access(Vec<File>);
impl Access {
    fn secret(&mut self, content: &str) -> Result<String> {
        let mut file = tempfile::tempfile()?;
        file.write_all(content.as_bytes())?;
        let path = format!("/proc/{}/fd/{}", std::process::id(), file.as_raw_fd());
        self.0.push(file);
        Ok(path)
    }

    pub(super) fn configure(&mut self, doc: &Value, cmd: &mut Command) -> Result<()> {
        if doc["type"] != "private-repo" {
            return Ok(());
        }
        if !valid(doc) {
            return Err("invalid private subscription".into());
        }
        cmd.env("GIT_TERMINAL_PROMPT", "0");
        let options = &doc["pull_option"];
        if doc["pull_type"] == "ssh-key" {
            let (_, host, _) = ssh_parts(doc).ok_or("invalid SSH host")?;
            let alias = ssh_alias(string(doc, "alias"));
            let key = self.secret(&format!("{}\n", string(options, "private_key").trim_end()))?;
            let host = if host == "github.com" {
                "ssh.github.com\n    Port 443"
            } else {
                host
            };
            let mut config = format!(
                "Host {alias}\n    HostName {host}\n    IdentityFile {key}\n    IdentitiesOnly yes\n    BatchMode yes\n    StrictHostKeyChecking yes\n"
            );
            let proxy = string(doc, "proxy");
            if !proxy.is_empty() {
                config.push_str(&format!("    ProxyCommand nc -x {proxy} %h %p\n"))
            }
            let config = self.secret(&config)?;
            cmd.env("GIT_SSH_COMMAND", format!("ssh -F {config}"));
        } else {
            let secret = self.secret(&format!(
                "username={}\npassword={}\n\n",
                string(options, "username"),
                string(options, "password")
            ))?;
            let url = string(doc, "url");
            // Reset inherited helpers. Only the configured origin and path may
            // request the credential. Git's store/erase calls are read-only.
            cmd.env("GIT_CONFIG_COUNT", "3")
                .env("GIT_CONFIG_KEY_0", "credential.helper")
                .env("GIT_CONFIG_VALUE_0", "")
                .env("GIT_CONFIG_KEY_1", "credential.useHttpPath")
                .env("GIT_CONFIG_VALUE_1", "true")
                .env("GIT_CONFIG_KEY_2", format!("credential.{url}.helper"))
                .env(
                    "GIT_CONFIG_VALUE_2",
                    format!("!f() {{ if test \"$1\" = get; then cat {secret}; fi; }}; f"),
                );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn ssh_trust_and_keys_are_scoped_to_the_pull() -> Result<()> {
        let doc = json!({
            "type": "private-repo", "alias": "project", "pull_type": "ssh-key",
            "url": "git@github.com:team/project.git",
            "pull_option": {"private_key": "fixture-key"}
        });
        let mut cmd = Command::new("ql");
        let mut access = Access::default();
        access.configure(&doc, &mut cmd)?;
        let ssh = cmd
            .get_envs()
            .find(|(name, _)| *name == "GIT_SSH_COMMAND")
            .and_then(|(_, v)| v?.to_str())
            .unwrap();
        let path = ssh.strip_prefix("ssh -F ").unwrap();
        let config = std::fs::read_to_string(path)?;
        assert_eq!(remote(&doc), "git@project:team/project.git");
        assert!(config.contains("HostName ssh.github.com\n    Port 443"));
        assert!(config.contains("StrictHostKeyChecking yes"));
        assert!(config.contains("BatchMode yes"));
        assert!(!config.contains("fixture-key"));
        let key = config
            .lines()
            .find_map(|l| l.trim().strip_prefix("IdentityFile "))
            .unwrap();
        assert_eq!(std::fs::read_to_string(key)?, "fixture-key\n");
        // Keep an independent reference to each inode so it cannot be recycled.
        // Another test can reuse a closed descriptor number immediately.
        use std::os::unix::fs::MetadataExt;
        let originals = [(path, File::open(path)?), (key, File::open(key)?)];
        drop(access);
        let _replacement = tempfile::tempfile()?;
        for (slot, original) in originals {
            let expected = original.metadata()?;
            match std::fs::metadata(slot) {
                Ok(current) => assert_ne!(
                    (current.dev(), current.ino()),
                    (expected.dev(), expected.ino()),
                    "credential descriptor still open"
                ),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    #[test]
    fn private_arguments_are_scoped() -> Result<()> {
        let mut doc = json!({"type":"private-repo","alias":"nested/job","pull_type":"ssh-key","url":"git@example.org:owner/job.git","pull_option":{"private_key":"test-key"}});
        assert!(valid(&doc));
        assert!(remote(&doc).starts_with("git@~sub_"));
        assert_eq!(ssh_alias("test.1"), "test.1");
        assert!(ssh_alias("x.config").starts_with("~sub_"));
        doc["proxy"] = json!("host\nHost *");
        assert!(!valid(&doc));
        doc = json!({"type":"private-repo","pull_type":"user-pwd","url":"https://example.org/owner/job.git","pull_option":{"username":"user","password":"secret:/'@"}});
        let mut cmd = Command::new("ql");
        let mut access = Access::default();
        access.configure(&doc, &mut cmd)?;
        assert!(!format!("{cmd:?}").contains("secret:"));
        doc["url"] = json!("https://bad@host/user/test");
        assert!(!valid(&doc));
        doc["url"] = json!("https://host/user/test");
        doc["pull_option"]["password"] = json!("key\nhost=other");
        assert!(!valid(&doc));
        Ok(())
    }
}
