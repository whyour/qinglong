use super::{
    Failure, Sent,
    transport::{Http, Reply, Transfer},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use ring::{
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};

mod mail;
mod meowpush;
mod webhook;

// Keep this list aligned with NotificationService.modeMap (which includes
// several names not in the legacy TypeScript enum).
pub(super) const MODES: &[&str] = &[
    "gotify",
    "goCqHttpBot",
    "serverChan",
    "pushDeer",
    "chat",
    "bark",
    "telegramBot",
    "dingtalkBot",
    "weWorkBot",
    "weWorkApp",
    "aibotk",
    "iGot",
    "pushPlus",
    "wePlusBot",
    "email",
    "pushMe",
    "webhook",
    "lark",
    "chronocat",
    "ntfy",
    "wxPusherBot",
    "wxPusherSpt",
    "openiLink",
    "wpush",
    "opush",
    "meowpush",
];

pub(super) fn escape(s: &str) -> String {
    const COMPONENT: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'_')
        .remove(b'.')
        .remove(b'!')
        .remove(b'~')
        .remove(b'*')
        .remove(b'\'')
        .remove(b'(')
        .remove(b')');
    percent_encoding::utf8_percent_encode(s, COMPONENT).to_string()
}

fn sign(key: &str, data: &str) -> String {
    STANDARD.encode(
        hmac::sign(
            &hmac::Key::new(hmac::HMAC_SHA256, key.as_bytes()),
            data.as_bytes(),
        )
        .as_ref(),
    )
}

fn server_chan(key: &str) -> Sent<String> {
    let key = key.trim();
    if key.is_empty() {
        return Err(Failure);
    }
    if let Some(s) = key.strip_prefix("scx-") {
        let (id, rest) = s.split_once('-').ok_or(Failure)?;
        if id.is_empty()
            || id.len() > 20
            || id.starts_with('0')
            || !id.bytes().all(|b| b.is_ascii_digit())
            || rest.is_empty()
            // Match the single-line suffix in develop's ServerChan Max regex.
            || rest.contains(['\r','\n','\u{2028}','\u{2029}'])
        {
            return Err(Failure);
        }
        return Ok(format!("https://{id}.max.ft07.com/{key}.send"));
    }
    if let Some(s) = key.strip_prefix("sctp") {
        let (id, _) = s.split_once('t').ok_or(Failure)?;
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Failure);
        }
        return Ok(format!("https://{id}.push.ft07.com/send/{key}.send"));
    }
    Ok(format!("https://sctapi.ftqq.com/{key}.send"))
}

fn split(s: &str, sep: char) -> Vec<&str> {
    s.split(sep)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}

fn we_work(config: &Value, title: &str, body: &str, en: bool) -> Sent<Http> {
    let origin = config["weWorkOrigin"]
        .as_str()
        .unwrap_or("https://qyapi.weixin.qq.com");
    let parts = config["weWorkAppKey"]
        .as_str()
        .ok_or(Failure)?
        .split(',')
        .collect::<Vec<_>>();
    let [corp, secret, user, agent, more @ ..] = parts.as_slice() else {
        return Err(Failure);
    };
    let token = Http::post(format!("{origin}/cgi-bin/gettoken"))
        .json(json!({"corpid":corp,"corpsecret":secret}))
        .send()?;
    let token = token.json["access_token"].as_str().ok_or(Failure)?;
    let mut data = json!({"touser":user,"agentid":agent,"safe":"0"});
    let options = match more.first().copied().unwrap_or("1") {
        "0" => {
            json!({
                "msgtype": "textcard",
                "textcard": {"title": title,
                "description": body,
                "url": "https://github.com/whyour/qinglong",
                "btntxt": if en{"More"}else{"更多"}}
            })
        }
        "1" => json!({"msgtype":"text","text":{"content":format!("{title}\n\n{body}")}}),
        thumb => {
            json!({
                "msgtype": "mpnews",
                "mpnews": {"articles": [{"title": title,
                "thumb_media_id": thumb,
                "author": if en{"Smart Assistant"}else{"智能助手"},
                "content_source_url": "",
                "content": body.replace('\n',"<br/>"),
                "digest": body}]}
            })
        }
    };
    data.as_object_mut()
        .unwrap()
        .extend(options.as_object().unwrap().clone());
    Ok(Http::post(format!(
        "{origin}/cgi-bin/message/send?access_token={token}"
    ))
    .json(data))
}

fn rfc2047(s: &str) -> String {
    format!("=?UTF-8?B?{}?=", STANDARD.encode(s))
}

fn first_peer(s: &str) -> Option<(u8, &str)> {
    for (kind, prefix) in [(1, "user_id="), (2, "group_id=")] {
        for (start, _) in s.match_indices(prefix) {
            let pos = start + prefix.len();
            let id = s[pos..].split(|c: char| !c.is_ascii_digit()).next()?;
            if !id.is_empty() {
                return Some((kind, id));
            }
        }
    }
    None
}

pub(super) fn deliver(config: &Value, title: &str, body: &str, en: bool) -> Sent<bool> {
    let mode = config["type"].as_str().unwrap_or("");
    let get = |key: &str| config[key].as_str().unwrap_or("");
    let or = |key: &str, default: &'static str| {
        config[key]
            .as_str()
            .filter(|x| !x.is_empty())
            .unwrap_or(default)
    };
    let text = || format!("{title}\n\n{body}");
    let now = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
    };
    let request = match mode {
        "gotify" => {
            let priority = config.get("gotifyPriority").map_or("1".into(), |n| {
                n.as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| n.to_string())
            });
            Http::post(format!(
                "{}/message?token={}",
                get("gotifyUrl"),
                get("gotifyToken")
            ))
            .form(format!(
                "title={}&message={}&priority={priority}",
                escape(title),
                escape(body)
            ))
        }
        "goCqHttpBot" => Http::post(format!(
            "{}?{}",
            get("goCqHttpBotUrl"),
            get("goCqHttpBotQq")
        ))
        .header(
            "authorization",
            format!("Bearer {}", get("goCqHttpBotToken")),
        )
        .json(json!({"message":format!("{title}\n{body}")})),
        "serverChan" => Http::post(server_chan(get("serverChanKey"))?).form(format!(
            "title={}&desp={}",
            escape(title),
            escape(body)
        )),
        "pushDeer" => {
            Http::post(or("pushDeerUrl", "https://api2.pushdeer.com/message/push")).form(format!(
                "pushkey={}&text={}&desp={}&type=markdown",
                get("pushDeerKey"),
                escape(title),
                escape(body)
            ))
        }
        "chat" => Http::post(get("synologyChatUrl"))
            .form(format!("payload={{\"text\":\"{title}\n{body}\"}}")),
        "bark" => {
            let base = get("barkPush");
            let url = if base.starts_with("http") {
                base.into()
            } else {
                format!("https://api.day.app/{base}")
            };
            let mut data = json!({"title":title,"body":body});
            for (key, field) in [
                ("icon", "barkIcon"),
                ("sound", "barkSound"),
                ("group", "barkGroup"),
                ("isArchive", "barkArchive"),
                ("level", "barkLevel"),
                ("url", "barkUrl"),
            ] {
                data[key] = config.get(field).cloned().unwrap_or(json!(""));
            }
            Http::post(url).json(data)
        }
        "telegramBot" => {
            let mut post = Http::post(format!(
                "{}/bot{}/sendMessage",
                or("telegramBotApiHost", "https://api.telegram.org"),
                get("telegramBotToken")
            ))
            .form(format!(
                "chat_id={}&text={}&disable_web_page_preview=true",
                get("telegramBotUserId"),
                text()
            ));
            let host = get("telegramBotProxyHost");
            let port = config["telegramBotProxyPort"]
                .as_u64()
                .map(|n| n.to_string())
                .unwrap_or_else(|| get("telegramBotProxyPort").into());
            if !host.is_empty() && !port.is_empty() {
                let auth = get("telegramBotProxyAuth");
                let auth = if auth.is_empty() {
                    String::new()
                } else {
                    format!("{auth}@")
                };
                post.proxy = Some(format!("http://{auth}{host}:{port}"));
            }
            post
        }
        "dingtalkBot" | "weWorkBot" => {
            let url = if mode == "weWorkBot" {
                format!(
                    "{}/cgi-bin/webhook/send?key={}",
                    config["weWorkOrigin"]
                        .as_str()
                        .unwrap_or("https://qyapi.weixin.qq.com"),
                    get("weWorkBotKey")
                )
            } else {
                let mut url = format!(
                    "https://oapi.dingtalk.com/robot/send?access_token={}",
                    get("dingtalkBotToken")
                );
                let secret = get("dingtalkBotSecret");
                if !secret.is_empty() {
                    let ts = now();
                    let signature = escape(&sign(secret, &format!("{ts}\n{secret}")));
                    url.push_str(&format!("&timestamp={ts}&sign={signature}"));
                }
                url
            };
            Http::post(url).json(json!({"msgtype":"text","text":{"content":format!(" {}",text())}}))
        }
        "weWorkApp" => we_work(config, title, body, en)?,
        "aibotk" => {
            let kind = get("aibotkType");
            let field = match kind {
                "room" => "roomName",
                "contact" => "name",
                _ => return Err(Failure),
            };
            let heading = if en { "QingLong" } else { "青龙快讯" };
            Http::post(format!("https://api-bot.aibotk.com/openapi/v1/chat/{kind}")).json(json!({
                "apiKey": get("aibotkKey"),
                (field): get("aibotkName"),
                "message": {"type": 1,
                "content": format!("【{heading}】\n\n{title}\n{body}")}
            }))
        }
        "iGot" => Http::post(format!(
            "https://push.hellyw.com/{}",
            get("iGotPushKey").to_lowercase()
        ))
        .form(format!("title={title}&content={body}")),
        "pushPlus" => Http::post("https://www.pushplus.plus/send").json(json!({
            "token": get("pushPlusToken"),
            "title": title,
            "content": body.replace(['\n','\r'],"<br>"),
            "topic": get("pushPlusUser"),
            "template": or("pushPlusTemplate","html"),
            "channel": or("pushplusChannel","wechat"),
            "webhook": get("pushplusWebhook"),
            "callbackUrl": get("pushplusCallbackUrl"),
            "to": get("pushplusTo")
        })),
        "wePlusBot" => {
            let html = body.encode_utf16().count() > 800;
            Http::post("https://www.weplusbot.com/send").json(json!({
                "token": get("wePlusBotToken"),
                "title": title,
                "template": if html{"html"}else{"txt"},
                "content": if html{body.replace(['\n','\r'],"<br>")}else{body.into()},
                "receiver": get("wePlusBotReceiver"),
                "version": or("wePlusBotVersion","pro")
            }))
        }
        "email" => return mail::send(config, title, body, en).map(|_| true),
        "pushMe" => Http::post(or("pushMeUrl", "https://push.i-i.me/")).json(json!({
            "push_key": get("pushMeKey"),
            "title": title,
            "content": body
        })),
        "webhook" => webhook::build(config, title, body)?,
        "lark" => {
            let key = get("larkKey");
            let url = if key.starts_with("http") {
                key.into()
            } else {
                format!("https://open.feishu.cn/open-apis/bot/v2/hook/{key}")
            };
            let mut data = json!({"msg_type":"text","content":{"text":text()}});
            let secret = get("larkSecret");
            if !secret.is_empty() {
                let timestamp = (now() / 1000).to_string();
                data["timestamp"] = json!(timestamp);
                data["sign"] = json!(sign(&format!("{timestamp}\n{secret}"), ""));
            }
            Http::post(url).json(data)
        }
        "chronocat" => {
            // develop returns immediately on the first delivery.
            let Some((kind, id)) = first_peer(get("chronocatQQ")) else {
                return Ok(false);
            };
            Http::post(format!("{}/api/message/send", get("chronocatURL")))
                .header("authorization", format!("Bearer {}", get("chronocatToken")))
                .json(json!({
                    "peer": {"chatType": kind,
                    "peerUin": id},
                    "elements": [{"elementType": 1,
                    "textElement": {"content": text()}}]
                }))
        }
        "ntfy" => {
            let mut post = Http::post(format!(
                "{}/{}",
                or("ntfyUrl", "https://ntfy.sh"),
                get("ntfyTopic")
            ))
            .header("title", rfc2047(title))
            .header("priority", or("ntfyPriority", "3"))
            .header("icon", "https://qn.whyour.cn/logo.png");
            let token = get("ntfyToken");
            if !token.is_empty() {
                post = post.header("authorization", format!("Bearer {token}"));
            } else if !get("ntfyUsername").is_empty() && !get("ntfyPassword").is_empty() {
                post = post.header(
                    "authorization",
                    format!(
                        "Basic {}",
                        STANDARD.encode(format!("{}:{}", get("ntfyUsername"), get("ntfyPassword")))
                    ),
                );
            }
            if !get("ntfyActions").is_empty() {
                post = post.header("actions", rfc2047(get("ntfyActions")));
            }
            post.body = Some(body.into());
            post
        }
        "wxPusherBot" | "wxPusherSpt" => {
            let mut data = json!({
                "content": format!("<h1>{title}</h1><br/><div style='white-space: pre-wrap;'>{body}</div>"),
                "summary": title,
                "contentType": 2
            });
            let suffix = if mode == "wxPusherSpt" {
                let list = split(get("wxPusherSptList"), ',');
                match list.len() {
                    1 => data["spt"] = json!(list[0]),
                    2..=10 => data["sptList"] = json!(list),
                    _ => return Err(Failure),
                }
                "/simple-push"
            } else {
                let topics = split(get("wxPusherBotTopicIds"), ';');
                let users = split(get("wxPusherBotUids"), ';');
                if topics.is_empty() && users.is_empty() {
                    return Err(Failure);
                }
                data["appToken"] = json!(get("wxPusherBotAppToken"));
                data["topicIds"] = json!(
                    topics
                        .iter()
                        .map(|s| s.parse::<i64>().ok())
                        .collect::<Vec<_>>()
                );
                data["uids"] = json!(users);
                data["verifyPayType"] = json!(0);
                ""
            };
            Http::post(format!(
                "https://wxpusher.zjiecode.com/api/send/message{suffix}"
            ))
            .json(data)
        }
        "openiLink" => {
            let mut data = json!({"type":"text","content":text()});
            if !get("openiLinkContextToken").is_empty() {
                data["context_token"] = json!(get("openiLinkContextToken"));
            }
            Http::post(format!(
                "{}/bot/v1/message/send",
                or("openiLinkHubUrl", "https://hub.openilink.com").trim_end_matches('/')
            ))
            .header(
                "authorization",
                format!("Bearer {}", get("openiLinkAppToken")),
            )
            .json(data)
        }
        "wpush" => {
            let mut data = json!({
                "apikey": get("wpushApiKey"),
                "title": title,
                "content": body,
                "channel": or("wpushChannel","wechat")
            });
            if !get("wpushTopicCode").is_empty() {
                data["topic_code"] = json!(get("wpushTopicCode"));
            }
            Http::post("https://api.wpush.cn/api/v1/send").json(data)
        }
        "meowpush" => {
            // As in NotificationService.testNotify, a rejected payload or delivery
            // is a negative probe. Saving must keep the previous settings and
            // return the existing code 400 response, not a database failure.
            return Ok(meowpush::request(config, title, body)
                .and_then(Http::send)
                .is_ok_and(|reply| meowpush::accepted(&reply)));
        }
        "opush" => {
            let key = get("opushKey");
            let url = if key.starts_with("http") {
                key.into()
            } else {
                format!("https://opu.sh/{key}")
            };
            let mut data = json!({"title":title,"body":body});
            for (key, field) in [
                ("group", "opushGroup"),
                ("level", "opushLevel"),
                ("url", "opushUrl"),
            ] {
                if !get(field).is_empty() {
                    data[key] = json!(get(field));
                }
            }
            Http::post(url).json(data)
        }
        _ => return Ok(false),
    };
    if accepted(mode, &request.send()?) {
        Ok(true)
    } else {
        Err(Failure)
    }
}

fn accepted(mode: &str, response: &Reply) -> bool {
    let value = &response.json;
    match mode {
        "gotify" => value["id"].is_number(),
        "goCqHttpBot" => value["retcode"] == 0,
        "serverChan" => value["errno"] == 0 || value["code"] == 0 || value["data"]["errno"] == 0,
        "pushDeer" => match &value["content"]["result"] {
            Value::Array(a) => !a.is_empty(),
            Value::String(s) => !s.is_empty(),
            _ => false,
        },
        "chat" => value["success"] == true,
        "telegramBot" | "openiLink" => value["ok"] == true,
        "dingtalkBot" | "weWorkBot" | "weWorkApp" => value["errcode"] == 0,
        "iGot" => value["ret"] == 0,
        "aibotk" | "wpush" => value["code"] == 0,
        "bark" | "pushPlus" | "wePlusBot" | "opush" => value["code"] == 200,
        "wxPusherBot" | "wxPusherSpt" => value["code"] == 1000,
        "pushMe" => response.raw == b"success",
        "ntfy" | "chronocat" => response.status == 200,
        "webhook" => (200..210).contains(&response.status),
        "lark" => value["StatusCode"] == 0 || value["code"] == 0,
        _ => false,
    }
}

#[test]
fn server_chan_routes() {
    assert_eq!(
        server_chan(" scx-11-x ").unwrap(),
        "https://11.max.ft07.com/scx-11-x.send"
    );
    assert_eq!(
        server_chan("sctp42tkey").unwrap(),
        "https://42.push.ft07.com/send/sctp42tkey.send"
    );
    assert_eq!(
        server_chan("key").unwrap(),
        "https://sctapi.ftqq.com/key.send"
    );
    for bad in [
        "",
        "scx-0-key",
        "scx-1-",
        "sctpbad",
        "scx-2-x\nsecret",
        "scx-2-x\ry",
        "scx-2-x\u{2028}y",
        "scx-2-x\u{2029}y",
        "scx-123456789012345678901-key",
        "sctpbad.FTQQ.COM",
        "scx-bad.FT07.COM",
    ] {
        let Err(error) = server_chan(bad) else {
            panic!("invalid ServerChan key accepted")
        };
        let message = format!("{error:?}").to_ascii_lowercase();
        assert!(!message.contains("ft07.com") && !message.contains("ftqq.com"));
        assert!(bad.is_empty() || !message.contains(&bad.to_ascii_lowercase()));
    }
}
