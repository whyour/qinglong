#!/usr/bin/env python3
# _*_ coding:utf-8 _*_
import base64
import hashlib
import hmac
import json
import os
import re
import threading
import time
import urllib.parse
import smtplib
import subprocess
from typing import Optional
from email.mime.text import MIMEText
from email.header import Header
from email.utils import formataddr

import requests

# 单次 HTTP 请求的默认超时（秒），避免推送服务无响应时永久阻塞
REQUEST_TIMEOUT = 10
# 等待推送线程结束的最长时间（秒），超时后跳过并继续退出
NOTIFY_JOIN_TIMEOUT = 30

# 原先的 print 函数和主线程的锁
_print = print
mutex = threading.Lock()


# 定义新的 print 函数
def print(text, *args, **kw):
    """
    使输出有序进行，不出现多线程同一时间输出导致错乱的问题。
    """
    with mutex:
        _print(text, *args, **kw)


# 通知服务
# fmt: off
push_config = {
    'HITOKOTO': True,                  # 启用一言（随机句子）

    'BARK_PUSH': '',                    # bark IP 或设备码，例：https://api.day.app/DxHcxxxxxRxxxxxxcm/
    'BARK_ARCHIVE': '',                 # bark 推送是否存档
    'BARK_GROUP': '',                   # bark 推送分组
    'BARK_SOUND': '',                   # bark 推送声音
    'BARK_ICON': '',                    # bark 推送图标
    'BARK_LEVEL': '',                   # bark 推送时效性
    'BARK_URL': '',                     # bark 推送跳转URL

    'CONSOLE': False,                    # 控制台输出

    'DD_BOT_SECRET': '',                # 钉钉机器人的 DD_BOT_SECRET
    'DD_BOT_TOKEN': '',                 # 钉钉机器人的 DD_BOT_TOKEN

    'FSKEY': '',                        # 飞书机器人的 FSKEY
    'FSSECRET': '',                     # 飞书机器人的 FSSECRET，对应安全设置里的签名校验密钥

    'GOBOT_URL': '',                    # go-cqhttp
                                        # 推送到个人QQ：http://127.0.0.1/send_private_msg
                                        # 群：http://127.0.0.1/send_group_msg
    'GOBOT_QQ': '',                     # go-cqhttp 的推送群或用户
                                        # GOBOT_URL 设置 /send_private_msg 时填入 user_id=个人QQ
                                        #               /send_group_msg   时填入 group_id=QQ群
    'GOBOT_TOKEN': '',                  # go-cqhttp 的 access_token

    'GOTIFY_URL': '',                   # gotify地址,如https://push.example.de:8080
    'GOTIFY_TOKEN': '',                 # gotify的消息应用token
    'GOTIFY_PRIORITY': 0,               # 推送消息优先级,默认为0

    'IGOT_PUSH_KEY': '',                # iGot 聚合推送的 IGOT_PUSH_KEY

    'PUSH_KEY': '',                     # server 酱的 PUSH_KEY，兼容旧版、Turbo 版、Server酱³ 与 Server酱 Max

    'DEER_KEY': '',                     # PushDeer 的 PUSHDEER_KEY
    'DEER_URL': '',                     # PushDeer 的 PUSHDEER_URL

    'CHAT_URL': '',                     # synology chat url
    'CHAT_TOKEN': '',                   # synology chat token

    'PUSH_PLUS_TOKEN': '',              # pushplus 推送的用户令牌
    'PUSH_PLUS_USER': '',               # pushplus 推送的群组编码
    'PUSH_PLUS_TEMPLATE': 'html',       # pushplus 发送模板，支持html,txt,json,markdown,cloudMonitor,jenkins,route,pay
    'PUSH_PLUS_CHANNEL': 'wechat',      # pushplus 发送渠道，支持wechat,webhook,cp,mail,sms
    'PUSH_PLUS_WEBHOOK': '',            # pushplus webhook编码，可在pushplus公众号上扩展配置出更多渠道
    'PUSH_PLUS_CALLBACKURL': '',        # pushplus 发送结果回调地址，会把推送最终结果通知到这个地址上
    'PUSH_PLUS_TO': '',                 # pushplus 好友令牌，微信公众号渠道填写好友令牌，企业微信渠道填写企业微信用户id

    'WE_PLUS_BOT_TOKEN': '',            # 微加机器人的用户令牌
    'WE_PLUS_BOT_RECEIVER': '',         # 微加机器人的消息接收者
    'WE_PLUS_BOT_VERSION': 'pro',          # 微加机器人的调用版本

    'QMSG_KEY': '',                     # qmsg 酱的 QMSG_KEY
    'QMSG_TYPE': '',                    # qmsg 酱的 QMSG_TYPE

    'QYWX_ORIGIN': '',                  # 企业微信代理地址

    'QYWX_AM': '',                      # 企业微信应用

    'QYWX_KEY': '',                     # 企业微信机器人

    'TG_BOT_TOKEN': '',                 # tg 机器人的 TG_BOT_TOKEN，例：1234567890:ABCdefGHIjklMNOpqrsTUVwxyz
    'TG_USER_ID': '',                   # tg 机器人的 TG_USER_ID，例：1234567890
    'TG_API_HOST': '',                  # tg 代理 api
    'TG_PROXY_AUTH': '',                # tg 代理认证参数
    'TG_PROXY_HOST': '',                # tg 机器人的 TG_PROXY_HOST
    'TG_PROXY_PORT': '',                # tg 机器人的 TG_PROXY_PORT

    'AIBOTK_KEY': '',                   # 智能微秘书 个人中心的apikey 文档地址：http://wechat.aibotk.com/docs/about
    'AIBOTK_TYPE': '',                  # 智能微秘书 发送目标 room 或 contact
    'AIBOTK_NAME': '',                  # 智能微秘书  发送群名 或者好友昵称和type要对应好

    'SMTP_SERVER': '',                  # SMTP 发送邮件服务器，形如 smtp.exmail.qq.com:465
    'SMTP_SSL': 'false',                # SMTP 发送邮件服务器是否使用 SSL，填写 true 或 false
    'SMTP_EMAIL': '',                   # SMTP 发件邮箱
    'SMTP_EMAIL_TO': '',                # SMTP 收件邮箱，多个分号分隔，默认发给发件邮箱
    'SMTP_PASSWORD': '',                # SMTP 登录密码，也可能为特殊口令，视具体邮件服务商说明而定
    'SMTP_NAME': '',                    # SMTP 收发件人姓名，可随意填写

    'PUSHME_KEY': '',                   # PushMe 的 PUSHME_KEY
    'PUSHME_URL': '',                   # PushMe 的 PUSHME_URL

    'CHRONOCAT_QQ': '',                 # qq号
    'CHRONOCAT_TOKEN': '',              # CHRONOCAT 的token
    'CHRONOCAT_URL': '',                # CHRONOCAT的url地址

    'WEBHOOK_URL': '',                  # 自定义通知 请求地址
    'WEBHOOK_BODY': '',                 # 自定义通知 请求体
    'WEBHOOK_HEADERS': '',              # 自定义通知 请求头
    'WEBHOOK_METHOD': '',               # 自定义通知 请求方法
    'WEBHOOK_CONTENT_TYPE': '',         # 自定义通知 content-type

    'NTFY_URL': '',                     # ntfy地址,如https://ntfy.sh
    'NTFY_TOPIC': '',                   # ntfy的消息应用topic
    'NTFY_PRIORITY':'3',                # 推送消息优先级,默认为3
    'NTFY_TOKEN': '',                   # 推送token,可选
    'NTFY_USERNAME': '',                # 推送用户名称,可选
    'NTFY_PASSWORD': '',                # 推送用户密码,可选
    'NTFY_ACTIONS': '',                 # 推送用户动作,可选

    ### 方式一：标准发送（更强大）
    #### 官方文档: https://wxpusher.zjiecode.com/docs/
    #### 管理后台: https://wxpusher.zjiecode.com/admin/
    'WXPUSHER_APP_TOKEN': '',           # wxpusher 的 appToken 官方文档: https://wxpusher.zjiecode.com/docs/ 管理后台: https://wxpusher.zjiecode.com/admin/
    'WXPUSHER_TOPIC_IDS': '',           # wxpusher 的 主题ID，多个用英文分号;分隔 topic_ids 与 uids 至少配置一个才行
    'WXPUSHER_UIDS': '',                # wxpusher 的 用户ID，多个用英文分号;分隔 topic_ids 与 uids 至少配置一个才行
    ### 方式二：极简发送（最简单，简单好用，一键配置，更推荐） 
    #### wxPusher 的 SPT（极简推送），扫码获取 https://wxpusher.zjiecode.com/docs/#/?id=spt
    #### 多个用英文逗号,分隔，最多10个；与上面的 appToken 方式二选一即可
    'WXPUSHER_SPT_LIST': '',            # wxpusher 的 SPT（极简推送），多个用英文逗号,分隔，最多10个 官方文档: https://wxpusher.zjiecode.com/docs/#/?id=spt

    'OPENILINK_APP_TOKEN': '',          # OpeniLink 的 app_token，在 OpeniLink Hub 后台安装 App 后获取 官方文档: https://openilink.com/docs/hub/apps
    'OPENILINK_HUB_URL': '',            # OpeniLink Hub 地址，默认为 https://hub.openilink.com，自建 Hub 时填写自己的地址
    'OPENILINK_CONTEXT_TOKEN': '',      # OpeniLink 的 context_token，用于标识消息会话上下文，可从消息事件中获取

  # WPUSH 官方文档: https://wpush.cn/docs
  'WPUSH_APIKEY': '',  # WPUSH 的 API Key，在 https://wpush.cn/settings 获取
  'WPUSH_CHANNEL': 'wechat',  # 推送渠道，支持 wechat/app/sms/mail/webhook/dingtalk/feishu/wechat_work/clawbot/qqbot
  'WPUSH_TOPIC_CODE': '',  # 可选，Topic 广播编码

    'OPUSH_KEY': '',                    # Opush 的推送 key 或完整推送地址，例：https://opu.sh/XXXXXXXX 官方文档: https://opu.sh/docs
    'OPUSH_GROUP': '',                  # Opush 推送消息的分组，可选
    'OPUSH_LEVEL': '',                  # Opush 推送消息的级别：active、timeSensitive、passive、critical
    'OPUSH_URL': '',                    # Opush 点击通知跳转的 URL，可选
    'MEOWPUSH_KEY': '',                 # 喵Push 推送密钥：https://docs.meowpush.com/zh/developer/connect/
    'MEOWPUSH_GROUP': '',               # 可选，通知分组，最多 64 个字符
    'MEOWPUSH_LEVEL': '',               # 可选，passive、active（默认）或 time-sensitive
    'MEOWPUSH_URL': '',                 # 可选，点击通知打开的完整链接，支持自定义协议
}
# fmt: on

for k in push_config:
    if os.getenv(k):
        v = os.getenv(k)
        push_config[k] = v


def bark(title: str, content: str) -> Optional[bool]:
    """
    使用 bark 推送消息。
    """
    audit_results = []
    if not push_config.get("BARK_PUSH"):
        return
    print("bark 服务启动")

    if push_config.get("BARK_PUSH").startswith("http"):
        url = f'{push_config.get("BARK_PUSH")}'
    else:
        url = f'https://api.day.app/{push_config.get("BARK_PUSH")}'

    bark_params = {
        "BARK_ARCHIVE": "isArchive",
        "BARK_GROUP": "group",
        "BARK_SOUND": "sound",
        "BARK_ICON": "icon",
        "BARK_LEVEL": "level",
        "BARK_URL": "url",
    }
    data = {
        "title": title,
        "body": content,
    }
    for pair in filter(
        lambda pairs: pairs[0].startswith("BARK_")
        and pairs[0] != "BARK_PUSH"
        and pairs[1]
        and bark_params.get(pairs[0]),
        push_config.items(),
    ):
        data[bark_params.get(pair[0])] = pair[1]
    headers = {"Content-Type": "application/json;charset=utf-8"}
    response = requests.post(
        url=url, data=json.dumps(data), headers=headers, timeout=REQUEST_TIMEOUT
    ).json()

    if response["code"] == 200:
        audit_results.append(True)
        print("bark 推送成功！")
    else:
        audit_results.append(False)
        print("bark 推送失败！")
    return all(audit_results) if audit_results else None


def console(title: str, content: str) -> Optional[bool]:
    """
    使用 控制台 推送消息。
    """
    audit_results = []
    print(f"{title}\n\n{content}")
    return True


def dingding_bot(title: str, content: str) -> Optional[bool]:
    """
    使用 钉钉机器人 推送消息。
    """
    audit_results = []
    if not push_config.get("DD_BOT_SECRET") or not push_config.get("DD_BOT_TOKEN"):
        return
    print("钉钉机器人 服务启动")

    timestamp = str(round(time.time() * 1000))
    secret_enc = push_config.get("DD_BOT_SECRET").encode("utf-8")
    string_to_sign = "{}\n{}".format(timestamp, push_config.get("DD_BOT_SECRET"))
    string_to_sign_enc = string_to_sign.encode("utf-8")
    hmac_code = hmac.new(
        secret_enc, string_to_sign_enc, digestmod=hashlib.sha256
    ).digest()
    sign = urllib.parse.quote_plus(base64.b64encode(hmac_code))
    url = f'https://oapi.dingtalk.com/robot/send?access_token={push_config.get("DD_BOT_TOKEN")}&timestamp={timestamp}&sign={sign}'
    headers = {"Content-Type": "application/json;charset=utf-8"}
    data = {"msgtype": "text", "text": {"content": f"{title}\n\n{content}"}}
    response = requests.post(
        url=url, data=json.dumps(data), headers=headers, timeout=REQUEST_TIMEOUT
    ).json()

    if not response["errcode"]:
        audit_results.append(True)
        print("钉钉机器人 推送成功！")
    else:
        audit_results.append(False)
        print("钉钉机器人 推送失败！")
    return all(audit_results) if audit_results else None


def feishu_bot(title: str, content: str) -> Optional[bool]:
    """
    使用 飞书机器人 推送消息。
    """
    audit_results = []
    if not push_config.get("FSKEY"):
        return
    print("飞书 服务启动")

    url = f'https://open.feishu.cn/open-apis/bot/v2/hook/{push_config.get("FSKEY")}'
    data = {"msg_type": "text", "content": {"text": f"{title}\n\n{content}"}}

    # Add signature if secret is provided
    # Note: Feishu's signature algorithm uses timestamp+"\n"+secret as the HMAC key
    # and signs an empty message, which differs from typical HMAC usage
    if push_config.get("FSSECRET"):
        timestamp = str(int(time.time()))
        string_to_sign = f'{timestamp}\n{push_config.get("FSSECRET")}'
        hmac_code = hmac.new(
            string_to_sign.encode("utf-8"), digestmod=hashlib.sha256
        ).digest()
        sign = base64.b64encode(hmac_code).decode("utf-8")
        data["timestamp"] = timestamp
        data["sign"] = sign

    response = requests.post(
        url, data=json.dumps(data), timeout=REQUEST_TIMEOUT
    ).json()

    if response.get("StatusCode") == 0 or response.get("code") == 0:
        audit_results.append(True)
        print("飞书 推送成功！")
    else:
        audit_results.append(False)
        print("飞书 推送失败！错误信息如下：\n", response)
    return all(audit_results) if audit_results else None


def go_cqhttp(title: str, content: str) -> Optional[bool]:
    """
    使用 go_cqhttp 推送消息。
    """
    audit_results = []
    if not push_config.get("GOBOT_URL") or not push_config.get("GOBOT_QQ"):
        return
    print("go-cqhttp 服务启动")

    message = urllib.parse.quote(f"标题:{title}\n内容:{content}")
    url = f'{push_config.get("GOBOT_URL")}?access_token={push_config.get("GOBOT_TOKEN")}&{push_config.get("GOBOT_QQ")}&message={message}'
    response = requests.get(url, timeout=REQUEST_TIMEOUT).json()

    if response["status"] == "ok":
        audit_results.append(True)
        print("go-cqhttp 推送成功！")
    else:
        audit_results.append(False)
        print("go-cqhttp 推送失败！")
    return all(audit_results) if audit_results else None


def gotify(title: str, content: str) -> Optional[bool]:
    """
    使用 gotify 推送消息。
    """
    audit_results = []
    if not push_config.get("GOTIFY_URL") or not push_config.get("GOTIFY_TOKEN"):
        return
    print("gotify 服务启动")

    url = f'{push_config.get("GOTIFY_URL")}/message?token={push_config.get("GOTIFY_TOKEN")}'
    data = {
        "title": title,
        "message": content,
        "priority": push_config.get("GOTIFY_PRIORITY"),
    }
    response = requests.post(url, data=data, timeout=REQUEST_TIMEOUT).json()

    if response.get("id"):
        audit_results.append(True)
        print("gotify 推送成功！")
    else:
        audit_results.append(False)
        print("gotify 推送失败！")
    return all(audit_results) if audit_results else None


def iGot(title: str, content: str) -> Optional[bool]:
    """
    使用 iGot 推送消息。
    """
    audit_results = []
    if not push_config.get("IGOT_PUSH_KEY"):
        return
    print("iGot 服务启动")

    url = f'https://push.hellyw.com/{push_config.get("IGOT_PUSH_KEY")}'
    data = {"title": title, "content": content}
    headers = {"Content-Type": "application/x-www-form-urlencoded"}
    response = requests.post(
        url, data=data, headers=headers, timeout=REQUEST_TIMEOUT
    ).json()

    if response["ret"] == 0:
        audit_results.append(True)
        print("iGot 推送成功！")
    else:
        audit_results.append(False)
        print(f'iGot 推送失败！{response["errMsg"]}')
    return all(audit_results) if audit_results else None


def resolve_serverchan_url(raw_key: str) -> str:
    sendkey = (raw_key or "").strip()
    if not sendkey:
        raise ValueError("ServerChan PUSH_KEY 不能为空")
    if sendkey.startswith("scx-"):
        match = re.fullmatch(r"scx-([1-9][0-9]{0,19})-(.+)", sendkey)
        if not match:
            raise ValueError("ServerChan Max PUSH_KEY 格式无效")
        return f"https://{match.group(1)}.max.ft07.com/{sendkey}.send"
    if sendkey.startswith("sctp"):
        match = re.match(r"^sctp([0-9]+)t", sendkey)
        if not match:
            raise ValueError("ServerChan 3 PUSH_KEY 格式无效")
        return f"https://{match.group(1)}.push.ft07.com/send/{sendkey}.send"
    return f"https://sctapi.ftqq.com/{sendkey}.send"


def serverJ(title: str, content: str) -> Optional[bool]:
    """
    通过 serverJ 推送消息。
    """
    audit_results = []
    push_key = (push_config.get("PUSH_KEY") or "").strip()
    if not push_key:
        return
    print("serverJ 服务启动")

    data = {"text": title, "desp": content.replace("\n", "\n\n")}

    try:
        url = resolve_serverchan_url(push_key)
    except ValueError as e:
        print(f"serverJ 推送失败！{e}")
        raise

    response = requests.post(url, data=data, timeout=REQUEST_TIMEOUT).json()

    if response.get("errno") == 0 or response.get("code") == 0:
        audit_results.append(True)
        print("serverJ 推送成功！")
    else:
        audit_results.append(False)
        err_msg = response.get("message") or response.get("errmsg") or response
        print(f"serverJ 推送失败！错误码：{err_msg}")
    return all(audit_results) if audit_results else None


def pushdeer(title: str, content: str) -> Optional[bool]:
    """
    通过PushDeer 推送消息
    """
    audit_results = []
    if not push_config.get("DEER_KEY"):
        return
    print("PushDeer 服务启动")
    data = {
        "text": title,
        "desp": content,
        "type": "markdown",
        "pushkey": push_config.get("DEER_KEY"),
    }
    url = "https://api2.pushdeer.com/message/push"
    if push_config.get("DEER_URL"):
        url = push_config.get("DEER_URL")

    response = requests.post(url, data=data, timeout=REQUEST_TIMEOUT).json()

    if len(response.get("content").get("result")) > 0:
        audit_results.append(True)
        print("PushDeer 推送成功！")
    else:
        audit_results.append(False)
        print("PushDeer 推送失败！错误信息：", response)
    return all(audit_results) if audit_results else None


def chat(title: str, content: str) -> Optional[bool]:
    """
    通过Chat 推送消息
    """
    audit_results = []
    if not push_config.get("CHAT_URL") or not push_config.get("CHAT_TOKEN"):
        return
    print("chat 服务启动")
    data = {"payload": json.dumps({"text": title + "\n" + content})}
    url = push_config.get("CHAT_URL") + push_config.get("CHAT_TOKEN")
    response = requests.post(url, data=data, timeout=REQUEST_TIMEOUT)

    if response.status_code == 200:
        audit_results.append(True)
        print("Chat 推送成功！")
    else:
        audit_results.append(False)
        print("Chat 推送失败！错误信息：", response)
    return all(audit_results) if audit_results else None


def pushplus_bot(title: str, content: str) -> Optional[bool]:
    """
    通过 pushplus 推送消息。
    """
    audit_results = []
    if not push_config.get("PUSH_PLUS_TOKEN"):
        return
    print("PUSHPLUS 服务启动")

    url = "https://www.pushplus.plus/send"
    data = {
        "token": push_config.get("PUSH_PLUS_TOKEN"),
        "title": title,
        "content": content,
        "topic": push_config.get("PUSH_PLUS_USER"),
        "template": push_config.get("PUSH_PLUS_TEMPLATE"),
        "channel": push_config.get("PUSH_PLUS_CHANNEL"),
        "webhook": push_config.get("PUSH_PLUS_WEBHOOK"),
        "callbackUrl": push_config.get("PUSH_PLUS_CALLBACKURL"),
        "to": push_config.get("PUSH_PLUS_TO"),
    }
    body = json.dumps(data).encode(encoding="utf-8")
    headers = {"Content-Type": "application/json"}
    response = requests.post(
        url=url, data=body, headers=headers, timeout=REQUEST_TIMEOUT
    ).json()

    code = response["code"]
    if code == 200:
        audit_results.append(True)
        print("PUSHPLUS 推送请求成功，可根据流水号查询推送结果:" + response["data"])
        audit_results.append(True)
        print(
            "注意：请求成功并不代表推送成功，如未收到消息，请到pushplus官网使用流水号查询推送最终结果"
        )
    elif code == 900 or code == 903 or code == 905 or code == 999:
        print(response["msg"])

    else:
        url_old = "http://pushplus.hxtrip.com/send"
        headers["Accept"] = "application/json"
        response = requests.post(
            url=url_old, data=body, headers=headers, timeout=REQUEST_TIMEOUT
        ).json()

        if response["code"] == 200:
            audit_results.append(True)
            print("PUSHPLUS(hxtrip) 推送成功！")

        else:
            audit_results.append(False)
            print("PUSHPLUS 推送失败！")
    return all(audit_results) if audit_results else None


def weplus_bot(title: str, content: str) -> Optional[bool]:
    """
    通过 微加机器人 推送消息。
    """
    audit_results = []
    if not push_config.get("WE_PLUS_BOT_TOKEN"):
        return
    print("微加机器人 服务启动")

    template = "txt"
    if len(content) > 800:
        template = "html"

    url = "https://www.weplusbot.com/send"
    data = {
        "token": push_config.get("WE_PLUS_BOT_TOKEN"),
        "title": title,
        "content": content,
        "template": template,
        "receiver": push_config.get("WE_PLUS_BOT_RECEIVER"),
        "version": push_config.get("WE_PLUS_BOT_VERSION"),
    }
    body = json.dumps(data).encode(encoding="utf-8")
    headers = {"Content-Type": "application/json"}
    response = requests.post(
        url=url, data=body, headers=headers, timeout=REQUEST_TIMEOUT
    ).json()

    if response["code"] == 200:
        audit_results.append(True)
        print("微加机器人 推送成功！")
    else:
        audit_results.append(False)
        print("微加机器人 推送失败！")
    return all(audit_results) if audit_results else None


def qmsg_bot(title: str, content: str) -> Optional[bool]:
    """
    使用 qmsg 推送消息。
    """
    audit_results = []
    if not push_config.get("QMSG_KEY") or not push_config.get("QMSG_TYPE"):
        return
    print("qmsg 服务启动")

    url = f'https://qmsg.zendee.cn/{push_config.get("QMSG_TYPE")}/{push_config.get("QMSG_KEY")}'
    payload = {"msg": f'{title}\n\n{content.replace("----", "-")}'.encode("utf-8")}
    response = requests.post(
        url=url, params=payload, timeout=REQUEST_TIMEOUT
    ).json()

    if response["code"] == 0:
        audit_results.append(True)
        print("qmsg 推送成功！")
    else:
        audit_results.append(False)
        print(f'qmsg 推送失败！{response["reason"]}')
    return all(audit_results) if audit_results else None


def wecom_app(title: str, content: str) -> Optional[bool]:
    """
    通过 企业微信 APP 推送消息。
    """
    audit_results = []
    if not push_config.get("QYWX_AM"):
        return
    QYWX_AM_AY = re.split(",", push_config.get("QYWX_AM"))
    if 4 < len(QYWX_AM_AY) > 5:
        print("QYWX_AM 设置错误!!")
        return
    print("企业微信 APP 服务启动")

    corpid = QYWX_AM_AY[0]
    corpsecret = QYWX_AM_AY[1]
    touser = QYWX_AM_AY[2]
    agentid = QYWX_AM_AY[3]
    try:
        media_id = QYWX_AM_AY[4]
    except IndexError:
        media_id = ""
    wx = WeCom(corpid, corpsecret, agentid)
    # 如果没有配置 media_id 默认就以 text 方式发送
    if not media_id:
        message = title + "\n\n" + content
        response = wx.send_text(message, touser)
    else:
        response = wx.send_mpnews(title, content, media_id, touser)

    if response == "ok":
        audit_results.append(True)
        print("企业微信推送成功！")
    else:
        audit_results.append(False)
        print("企业微信推送失败！错误信息如下：\n", response)
    return all(audit_results) if audit_results else None


class WeCom:
    def __init__(self, corpid, corpsecret, agentid):
        self.CORPID = corpid
        self.CORPSECRET = corpsecret
        self.AGENTID = agentid
        self.ORIGIN = "https://qyapi.weixin.qq.com"
        if push_config.get("QYWX_ORIGIN"):
            self.ORIGIN = push_config.get("QYWX_ORIGIN")

    def get_access_token(self):
        url = f"{self.ORIGIN}/cgi-bin/gettoken"
        values = {
            "corpid": self.CORPID,
            "corpsecret": self.CORPSECRET,
        }
        req = requests.post(url, params=values, timeout=REQUEST_TIMEOUT)
        data = json.loads(req.text)
        return data["access_token"]

    def send_text(self, message, touser="@all"):
        send_url = (
            f"{self.ORIGIN}/cgi-bin/message/send?access_token={self.get_access_token()}"
        )
        send_values = {
            "touser": touser,
            "msgtype": "text",
            "agentid": self.AGENTID,
            "text": {"content": message},
            "safe": "0",
        }
        send_msges = bytes(json.dumps(send_values), "utf-8")
        respone = requests.post(
            send_url, send_msges, timeout=REQUEST_TIMEOUT
        )
        respone = respone.json()
        return respone["errmsg"]

    def send_mpnews(self, title, message, media_id, touser="@all"):
        send_url = (
            f"{self.ORIGIN}/cgi-bin/message/send?access_token={self.get_access_token()}"
        )
        send_values = {
            "touser": touser,
            "msgtype": "mpnews",
            "agentid": self.AGENTID,
            "mpnews": {
                "articles": [
                    {
                        "title": title,
                        "thumb_media_id": media_id,
                        "author": "Author",
                        "content_source_url": "",
                        "content": message.replace("\n", "<br/>"),
                        "digest": message,
                    }
                ]
            },
        }
        send_msges = bytes(json.dumps(send_values), "utf-8")
        respone = requests.post(
            send_url, send_msges, timeout=REQUEST_TIMEOUT
        )
        respone = respone.json()
        return respone["errmsg"]


def wecom_bot(title: str, content: str) -> Optional[bool]:
    """
    通过 企业微信机器人 推送消息。
    """
    audit_results = []
    if not push_config.get("QYWX_KEY"):
        return
    print("企业微信机器人服务启动")

    origin = "https://qyapi.weixin.qq.com"
    if push_config.get("QYWX_ORIGIN"):
        origin = push_config.get("QYWX_ORIGIN")

    url = f"{origin}/cgi-bin/webhook/send?key={push_config.get('QYWX_KEY')}"
    headers = {"Content-Type": "application/json;charset=utf-8"}
    data = {"msgtype": "text", "text": {"content": f"{title}\n\n{content}"}}
    response = requests.post(
        url=url, data=json.dumps(data), headers=headers, timeout=REQUEST_TIMEOUT
    ).json()

    if response["errcode"] == 0:
        audit_results.append(True)
        print("企业微信机器人推送成功！")
    else:
        audit_results.append(False)
        print("企业微信机器人推送失败！")
    return all(audit_results) if audit_results else None


def telegram_bot(title: str, content: str) -> Optional[bool]:
    """
    使用 telegram 机器人 推送消息。
    """
    audit_results = []
    if not push_config.get("TG_BOT_TOKEN") or not push_config.get("TG_USER_ID"):
        return
    print("tg 服务启动")

    if push_config.get("TG_API_HOST"):
        url = f"{push_config.get('TG_API_HOST')}/bot{push_config.get('TG_BOT_TOKEN')}/sendMessage"
    else:
        url = (
            f"https://api.telegram.org/bot{push_config.get('TG_BOT_TOKEN')}/sendMessage"
        )
    headers = {"Content-Type": "application/x-www-form-urlencoded"}
    payload = {
        "chat_id": str(push_config.get("TG_USER_ID")),
        "text": f"{title}\n\n{content}",
        "disable_web_page_preview": "true",
    }
    proxies = None
    if push_config.get("TG_PROXY_HOST") and push_config.get("TG_PROXY_PORT"):
        if push_config.get("TG_PROXY_AUTH") is not None and "@" not in push_config.get(
            "TG_PROXY_HOST"
        ):
            push_config["TG_PROXY_HOST"] = (
                push_config.get("TG_PROXY_AUTH")
                + "@"
                + push_config.get("TG_PROXY_HOST")
            )
        proxyStr = "http://{}:{}".format(
            push_config.get("TG_PROXY_HOST"), push_config.get("TG_PROXY_PORT")
        )
        proxies = {"http": proxyStr, "https": proxyStr}
    response = requests.post(
        url=url,
        headers=headers,
        params=payload,
        proxies=proxies,
        timeout=REQUEST_TIMEOUT,
    ).json()

    if response["ok"]:
        audit_results.append(True)
        print("tg 推送成功！")
    else:
        audit_results.append(False)
        print("tg 推送失败！")
    return all(audit_results) if audit_results else None


def aibotk(title: str, content: str) -> Optional[bool]:
    """
    使用 智能微秘书 推送消息。
    """
    audit_results = []
    if (
        not push_config.get("AIBOTK_KEY")
        or not push_config.get("AIBOTK_TYPE")
        or not push_config.get("AIBOTK_NAME")
    ):
        return
    print("智能微秘书 服务启动")

    if push_config.get("AIBOTK_TYPE") == "room":
        url = "https://api-bot.aibotk.com/openapi/v1/chat/room"
        data = {
            "apiKey": push_config.get("AIBOTK_KEY"),
            "roomName": push_config.get("AIBOTK_NAME"),
            "message": {"type": 1, "content": f"【青龙快讯】\n\n{title}\n{content}"},
        }
    else:
        url = "https://api-bot.aibotk.com/openapi/v1/chat/contact"
        data = {
            "apiKey": push_config.get("AIBOTK_KEY"),
            "name": push_config.get("AIBOTK_NAME"),
            "message": {"type": 1, "content": f"【青龙快讯】\n\n{title}\n{content}"},
        }
    body = json.dumps(data).encode(encoding="utf-8")
    headers = {"Content-Type": "application/json"}
    response = requests.post(
        url=url, data=body, headers=headers, timeout=REQUEST_TIMEOUT
    ).json()
    print(response)
    if response["code"] == 0:
        audit_results.append(True)
        print("智能微秘书 推送成功！")
    else:
        audit_results.append(False)
        print(f'智能微秘书 推送失败！{response["error"]}')
    return all(audit_results) if audit_results else None


def smtp(title: str, content: str) -> Optional[bool]:
    """
    使用 SMTP 邮件 推送消息。
    """
    audit_results = []
    if (
        not push_config.get("SMTP_SERVER")
        or not push_config.get("SMTP_SSL")
        or not push_config.get("SMTP_EMAIL")
        or not push_config.get("SMTP_PASSWORD")
        or not push_config.get("SMTP_NAME")
    ):
        return
    print("SMTP 邮件 服务启动")

    email_to = push_config.get("SMTP_EMAIL_TO") or push_config.get("SMTP_EMAIL")
    email_to_list = [
        item.strip() for item in re.split(r"[;；]", email_to) if item.strip()
    ]
    message = MIMEText(content, "plain", "utf-8")
    message["From"] = formataddr(
        (
            Header(push_config.get("SMTP_NAME"), "utf-8").encode(),
            push_config.get("SMTP_EMAIL"),
        )
    )
    message["To"] = ",".join(email_to_list)
    message["Subject"] = Header(title, "utf-8")

    try:
        smtp_server = (
            smtplib.SMTP_SSL(push_config.get("SMTP_SERVER"))
            if push_config.get("SMTP_SSL") == "true"
            else smtplib.SMTP(push_config.get("SMTP_SERVER"))
        )
        smtp_server.login(
            push_config.get("SMTP_EMAIL"), push_config.get("SMTP_PASSWORD")
        )
        smtp_server.sendmail(
            push_config.get("SMTP_EMAIL"),
            email_to_list,
            message.as_bytes(),
        )
        smtp_server.close()
        audit_results.append(True)
        print("SMTP 邮件 推送成功！")
    except Exception as e:
        audit_results.append(False)
        print(f"SMTP 邮件 推送失败！{e}")
    return all(audit_results) if audit_results else None


def pushme(title: str, content: str) -> Optional[bool]:
    """
    使用 PushMe 推送消息。
    """
    audit_results = []
    if not push_config.get("PUSHME_KEY"):
        return
    print("PushMe 服务启动")

    url = (
        push_config.get("PUSHME_URL")
        if push_config.get("PUSHME_URL")
        else "https://push.i-i.me/"
    )
    data = {
        "push_key": push_config.get("PUSHME_KEY"),
        "title": title,
        "content": content,
        "date": push_config.get("date") if push_config.get("date") else "",
        "type": push_config.get("type") if push_config.get("type") else "",
    }
    response = requests.post(url, data=data, timeout=REQUEST_TIMEOUT)

    if response.status_code == 200 and response.text == "success":
        audit_results.append(True)
        print("PushMe 推送成功！")
    else:
        audit_results.append(False)
        print(f"PushMe 推送失败！{response.status_code} {response.text}")
    return all(audit_results) if audit_results else None


def chronocat(title: str, content: str) -> Optional[bool]:
    """
    使用 CHRONOCAT 推送消息。
    """
    audit_results = []
    if (
        not push_config.get("CHRONOCAT_URL")
        or not push_config.get("CHRONOCAT_QQ")
        or not push_config.get("CHRONOCAT_TOKEN")
    ):
        return

    print("CHRONOCAT 服务启动")

    user_ids = re.findall(r"user_id=(\d+)", push_config.get("CHRONOCAT_QQ"))
    group_ids = re.findall(r"group_id=(\d+)", push_config.get("CHRONOCAT_QQ"))

    url = f'{push_config.get("CHRONOCAT_URL")}/api/message/send'
    headers = {
        "Content-Type": "application/json",
        "Authorization": f'Bearer {push_config.get("CHRONOCAT_TOKEN")}',
    }

    for chat_type, ids in [(1, user_ids), (2, group_ids)]:
        if not ids:
            continue
        for chat_id in ids:
            data = {
                "peer": {"chatType": chat_type, "peerUin": chat_id},
                "elements": [
                    {
                        "elementType": 1,
                        "textElement": {"content": f"{title}\n\n{content}"},
                    }
                ],
            }
            response = requests.post(
                url, headers=headers, data=json.dumps(data), timeout=REQUEST_TIMEOUT
            )
            if response.status_code == 200:
                if chat_type == 1:
                    audit_results.append(True)
                    print(f"QQ个人消息:{ids}推送成功！")
                else:
                    audit_results.append(True)
                    print(f"QQ群消息:{ids}推送成功！")
            else:
                if chat_type == 1:
                    audit_results.append(False)
                    print(f"QQ个人消息:{ids}推送失败！")
                else:
                    audit_results.append(False)
                    print(f"QQ群消息:{ids}推送失败！")
    return all(audit_results) if audit_results else None


def ntfy(title: str, content: str) -> Optional[bool]:
    """
    通过 Ntfy 推送消息
    """

    audit_results = []
    def encode_rfc2047(text: str) -> str:
        """将文本编码为符合 RFC 2047 标准的格式"""
        encoded_bytes = base64.b64encode(text.encode("utf-8"))
        encoded_str = encoded_bytes.decode("utf-8")
        return f"=?utf-8?B?{encoded_str}?="

    if not push_config.get("NTFY_TOPIC"):
        return
    print("ntfy 服务启动")
    priority = "3"
    if not push_config.get("NTFY_PRIORITY"):
        print("ntfy 服务的NTFY_PRIORITY 未设置!!默认设置为3")
    else:
        priority = push_config.get("NTFY_PRIORITY")

    # 使用 RFC 2047 编码 title
    encoded_title = encode_rfc2047(title)

    data = content.encode(encoding="utf-8")
    headers = {"Title": encoded_title, "Priority": priority, "Icon": "https://qn.whyour.cn/logo.png"}  # 使用编码后的 title
    if push_config.get("NTFY_TOKEN"):
        headers['Authorization'] = "Bearer " + push_config.get("NTFY_TOKEN")
    elif push_config.get("NTFY_USERNAME") and push_config.get("NTFY_PASSWORD"):
        authStr = push_config.get("NTFY_USERNAME") + ":" + push_config.get("NTFY_PASSWORD")
        headers['Authorization'] = "Basic " + base64.b64encode(authStr.encode('utf-8')).decode('utf-8')
    if push_config.get("NTFY_ACTIONS"):
        headers['Actions'] = encode_rfc2047(push_config.get("NTFY_ACTIONS"))

    url = push_config.get("NTFY_URL") + "/" + push_config.get("NTFY_TOPIC")
    response = requests.post(
        url, data=data, headers=headers, timeout=REQUEST_TIMEOUT
    )
    if response.status_code == 200:  # 使用 response.status_code 进行检查
        audit_results.append(True)
        print("Ntfy 推送成功！")
    else:
        audit_results.append(False)
        print("Ntfy 推送失败！错误信息：", response.text)
    return all(audit_results) if audit_results else None


def wxpusher_bot(title: str, content: str) -> Optional[bool]:
    """
    通过 wxpusher 推送消息。
    支持的环境变量:
    - WXPUSHER_APP_TOKEN: appToken
    - WXPUSHER_TOPIC_IDS: 主题ID, 多个用英文分号;分隔
    - WXPUSHER_UIDS: 用户ID, 多个用英文分号;分隔
    """
    audit_results = []
    if not push_config.get("WXPUSHER_APP_TOKEN"):
        return

    url = "https://wxpusher.zjiecode.com/api/send/message"

    # 处理topic_ids和uids，将分号分隔的字符串转为数组
    topic_ids = []
    if push_config.get("WXPUSHER_TOPIC_IDS"):
        topic_ids = [
            int(id.strip())
            for id in push_config.get("WXPUSHER_TOPIC_IDS").split(";")
            if id.strip()
        ]

    uids = []
    if push_config.get("WXPUSHER_UIDS"):
        uids = [
            uid.strip()
            for uid in push_config.get("WXPUSHER_UIDS").split(";")
            if uid.strip()
        ]

    # topic_ids uids 至少有一个
    if not topic_ids and not uids:
        print("wxpusher 服务的 WXPUSHER_TOPIC_IDS 和 WXPUSHER_UIDS 至少设置一个!!")
        return

    print("wxpusher 服务启动")

    data = {
        "appToken": push_config.get("WXPUSHER_APP_TOKEN"),
        "content": f"<h1>{title}</h1><br/><div style='white-space: pre-wrap;'>{content}</div>",
        "summary": title,
        "contentType": 2,
        "topicIds": topic_ids,
        "uids": uids,
        "verifyPayType": 0,
    }

    headers = {"Content-Type": "application/json"}
    response = requests.post(
        url=url, json=data, headers=headers, timeout=REQUEST_TIMEOUT
    ).json()

    if response.get("code") == 1000:
        audit_results.append(True)
        print("wxpusher 推送成功！")
    else:
        audit_results.append(False)
        print(f"wxpusher 推送失败！错误信息：{response.get('msg')}")
    return all(audit_results) if audit_results else None


def wxpusher_spt(title: str, content: str) -> Optional[bool]:
    """
    通过 wxpusher 极简推送（SPT）推送消息。
    支持的环境变量:
    - WXPUSHER_SPT_LIST: SPT, 多个用英文逗号,分隔, 最多10个
    """
    audit_results = []
    if not push_config.get("WXPUSHER_SPT_LIST"):
        return

    # 处理 SPT，将逗号分隔的字符串转为数组
    spts = [
        spt.strip()
        for spt in push_config.get("WXPUSHER_SPT_LIST").split(",")
        if spt.strip()
    ]

    if not spts:
        print("wxpusher 服务的 WXPUSHER_SPT_LIST 不能为空!!")
        return
    if len(spts) > 10:
        print("wxpusher 服务的 WXPUSHER_SPT_LIST 最多支持 10 个!!")
        return

    print("wxpusher SPT 服务启动")

    url = "https://wxpusher.zjiecode.com/api/send/message/simple-push"

    data = {
        "content": f"<h1>{title}</h1><br/><div style='white-space: pre-wrap;'>{content}</div>",
        "summary": title,
        "contentType": 2,
    }
    # 单个 SPT 用 spt，多个用 sptList
    if len(spts) == 1:
        data["spt"] = spts[0]
    else:
        data["sptList"] = spts

    headers = {"Content-Type": "application/json"}
    response = requests.post(
        url=url, json=data, headers=headers, timeout=REQUEST_TIMEOUT
    ).json()

    if response.get("code") == 1000:
        audit_results.append(True)
        print("wxpusher SPT 推送成功！")
    else:
        audit_results.append(False)
        print(f"wxpusher SPT 推送失败！错误信息：{response.get('msg')}")
    return all(audit_results) if audit_results else None



def wpush(title: str, content: str) -> Optional[bool]:
    """
    通过 WPUSH 推送消息。
    官方文档: https://wpush.cn/docs
    """
    audit_results = []
    if not push_config.get("WPUSH_APIKEY"):
        return

    print("WPUSH 服务启动")

    url = "https://api.wpush.cn/api/v1/send"
    data = {
        "apikey": push_config.get("WPUSH_APIKEY"),
        "title": title,
        "content": content,
        "channel": push_config.get("WPUSH_CHANNEL") or "wechat",
    }
    if push_config.get("WPUSH_TOPIC_CODE"):
        data["topic_code"] = push_config.get("WPUSH_TOPIC_CODE")

    headers = {"Content-Type": "application/json"}
    response = requests.post(
        url=url, json=data, headers=headers, timeout=REQUEST_TIMEOUT
    ).json()

    if response.get("code") == 0:
        audit_results.append(True)
        print("WPUSH 推送成功！")
    else:
        audit_results.append(False)
        print(f'WPUSH 推送失败！错误信息：{response.get("message") or response}')
    return all(audit_results) if audit_results else None


def meowpush(title: str, content: str) -> Optional[bool]:
    """使用喵Push 推送密钥发送通知。"""
    key = (push_config.get("MEOWPUSH_KEY") or "").strip()
    if not key:
        return None
    body = content.strip() or title.strip()
    if not key.startswith("mp") or not body:
        print("喵Push 推送密钥未以 mp 开头或正文为空")
        return False
    data = {"key": key, "body": body[:4000]}
    fields = [push_config.get(k, "") for k in ("MEOWPUSH_GROUP", "MEOWPUSH_LEVEL", "MEOWPUSH_URL")]
    if not all(isinstance(field, str) for field in fields):
        print("喵Push 可选参数必须是字符串")
        return False
    group, level, url = (field.strip() for field in fields)
    if len(group) > 64:
        print("喵Push 通知分组不得超过 64 个字符")
        return False
    if group:
        data["group"] = group
    if level:
        if level not in ("passive", "active", "time-sensitive"):
            print("喵Push 通知级别无效")
            return False
        data["level"] = level
    if url:
        try:
            parsed = urllib.parse.urlsplit(url)
            if (len(url) > 2048 or re.search(r"\s", url) or not parsed.scheme
                    or (parsed.scheme in ("http", "https") and not parsed.hostname)):
                return False
            # Accessing port also validates that it is in range.
            _ = parsed.port
        except ValueError:
            return False
        data["url"] = url
    if title:
        data["title"] = title[:256]
    response = requests.post(
        "https://send.meowpush.com/", json=data,
        timeout=REQUEST_TIMEOUT, allow_redirects=False,
    )
    if 200 <= response.status_code < 300:
        result = response.json()
        if (isinstance(result, dict) and type(result.get("accepted")) is int
                and result["accepted"] > 0 and type(result.get("failed")) is int
                and result["failed"] == 0):
            print("喵Push 通知已受理")
            return True
    print("喵Push 通知未能全部受理")
    return False


def opush(title: str, content: str) -> Optional[bool]:
    """
    通过 Opush 推送消息。
    官方文档: https://opu.sh/docs
    """
    audit_results = []
    if not push_config.get("OPUSH_KEY"):
        return
    print("Opush 服务启动")

    key = push_config.get("OPUSH_KEY")
    url = key if key.startswith("http") else f"https://opu.sh/{key}"
    data = {"title": title, "body": content}
    for env, field in (
        ("OPUSH_GROUP", "group"),
        ("OPUSH_LEVEL", "level"),
        ("OPUSH_URL", "url"),
    ):
        if push_config.get(env):
            data[field] = push_config.get(env)

    response = requests.post(url=url, json=data, timeout=REQUEST_TIMEOUT).json()

    if response.get("code") == 200:
        audit_results.append(True)
        print("Opush 推送成功！")
    else:
        audit_results.append(False)
        print(f'Opush 推送失败！错误信息：{response.get("message") or response}')
    return all(audit_results) if audit_results else None


def openilink(title: str, content: str) -> Optional[bool]:
    """
    通过 OpeniLink 推送消息。
    支持的环境变量:
    - OPENILINK_APP_TOKEN: 在 OpeniLink Hub 后台安装 App 后获取的 app_token
    - OPENILINK_HUB_URL: OpeniLink Hub 地址，默认为 https://hub.openilink.com
    - OPENILINK_CONTEXT_TOKEN: 消息会话上下文 token，可从消息事件中获取
    """
    audit_results = []
    if not push_config.get("OPENILINK_APP_TOKEN"):
        return

    print("OpeniLink 服务启动")

    base_url = (
        push_config.get("OPENILINK_HUB_URL", "").rstrip("/")
        or "https://hub.openilink.com"
    )
    url = f"{base_url}/bot/v1/message/send"
    headers = {
        "Content-Type": "application/json",
        "Authorization": f'Bearer {push_config.get("OPENILINK_APP_TOKEN")}',
    }
    data = {
        "type": "text",
        "content": f"{title}\n\n{content}",
    }
    if push_config.get("OPENILINK_CONTEXT_TOKEN"):
        data["context_token"] = push_config.get("OPENILINK_CONTEXT_TOKEN")

    response = requests.post(
        url=url, json=data, headers=headers, timeout=REQUEST_TIMEOUT
    ).json()

    if response.get("ok"):
        audit_results.append(True)
        print("OpeniLink 推送成功！")
    else:
        audit_results.append(False)
        print(f'OpeniLink 推送失败！错误信息：{response.get("error")}')
    return all(audit_results) if audit_results else None


def parse_headers(headers):
    if not headers:
        return {}

    parsed = {}
    lines = headers.split("\n")

    for line in lines:
        i = line.find(":")
        if i == -1:
            continue

        key = line[:i].strip().lower()
        val = line[i + 1 :].strip()
        parsed[key] = parsed.get(key, "") + ", " + val if key in parsed else val

    return parsed


def parse_string(input_string, value_format_fn=None):
    matches = {}
    pattern = r"(\w+):\s*((?:(?!\n\w+:).)*)"
    regex = re.compile(pattern)
    for match in regex.finditer(input_string):
        key, value = match.group(1).strip(), match.group(2).strip()
        try:
            value = value_format_fn(value) if value_format_fn else value
            json_value = json.loads(value)
            matches[key] = json_value
        except:
            matches[key] = value
    return matches


def parse_body(body, content_type, value_format_fn=None):
    if not body or content_type == "text/plain":
        return value_format_fn(body) if value_format_fn and body else body

    parsed = parse_string(body, value_format_fn)

    if content_type == "application/x-www-form-urlencoded":
        data = urllib.parse.urlencode(parsed, doseq=True)
        return data

    if content_type == "application/json":
        data = json.dumps(parsed)
        return data

    return parsed


def custom_notify(title: str, content: str) -> Optional[bool]:
    """
    通过 自定义通知 推送消息。
    """
    audit_results = []
    if not push_config.get("WEBHOOK_URL") or not push_config.get("WEBHOOK_METHOD"):
        return

    print("自定义通知服务启动")

    WEBHOOK_URL = push_config.get("WEBHOOK_URL")
    WEBHOOK_METHOD = push_config.get("WEBHOOK_METHOD")
    WEBHOOK_CONTENT_TYPE = push_config.get("WEBHOOK_CONTENT_TYPE")
    WEBHOOK_BODY = push_config.get("WEBHOOK_BODY")
    WEBHOOK_HEADERS = push_config.get("WEBHOOK_HEADERS")

    if "$title" not in WEBHOOK_URL and "$title" not in WEBHOOK_BODY:
        print("请求头或者请求体中必须包含 $title 和 $content")
        return

    headers = parse_headers(WEBHOOK_HEADERS)
    body = parse_body(
        WEBHOOK_BODY,
        WEBHOOK_CONTENT_TYPE,
        lambda v: v.replace("$title", title.replace("\n", "\\n")).replace(
            "$content", content.replace("\n", "\\n")
        ),
    )
    formatted_url = WEBHOOK_URL.replace(
        "$title", urllib.parse.quote_plus(title)
    ).replace("$content", urllib.parse.quote_plus(content))
    response = requests.request(
        method=WEBHOOK_METHOD, url=formatted_url, headers=headers, timeout=REQUEST_TIMEOUT, data=body
    )

    if response.status_code == 200:
        audit_results.append(True)
        print("自定义通知推送成功！")
    else:
        audit_results.append(False)
        print(f"自定义通知推送失败！{response.status_code} {response.text}")
    return all(audit_results) if audit_results else None


def one() -> str:
    """
    获取一条一言。
    :return:
    """
    url = "https://v1.hitokoto.cn/"
    res = requests.get(url, timeout=REQUEST_TIMEOUT).json()
    return res["hitokoto"] + "    ----" + res["from"]


def add_notify_function():
    notify_function = []
    if push_config.get("BARK_PUSH"):
        notify_function.append(bark)
    if push_config.get("CONSOLE"):
        notify_function.append(console)
    if push_config.get("DD_BOT_TOKEN") and push_config.get("DD_BOT_SECRET"):
        notify_function.append(dingding_bot)
    if push_config.get("FSKEY"):
        notify_function.append(feishu_bot)
    if push_config.get("GOBOT_URL") and push_config.get("GOBOT_QQ"):
        notify_function.append(go_cqhttp)
    if push_config.get("GOTIFY_URL") and push_config.get("GOTIFY_TOKEN"):
        notify_function.append(gotify)
    if push_config.get("IGOT_PUSH_KEY"):
        notify_function.append(iGot)
    if (push_config.get("PUSH_KEY") or "").strip():
        notify_function.append(serverJ)
    if push_config.get("DEER_KEY"):
        notify_function.append(pushdeer)
    if push_config.get("CHAT_URL") and push_config.get("CHAT_TOKEN"):
        notify_function.append(chat)
    if push_config.get("PUSH_PLUS_TOKEN"):
        notify_function.append(pushplus_bot)
    if push_config.get("WE_PLUS_BOT_TOKEN"):
        notify_function.append(weplus_bot)
    if push_config.get("QMSG_KEY") and push_config.get("QMSG_TYPE"):
        notify_function.append(qmsg_bot)
    if push_config.get("QYWX_AM"):
        notify_function.append(wecom_app)
    if push_config.get("QYWX_KEY"):
        notify_function.append(wecom_bot)
    if push_config.get("TG_BOT_TOKEN") and push_config.get("TG_USER_ID"):
        notify_function.append(telegram_bot)
    if (
        push_config.get("AIBOTK_KEY")
        and push_config.get("AIBOTK_TYPE")
        and push_config.get("AIBOTK_NAME")
    ):
        notify_function.append(aibotk)
    if (
        push_config.get("SMTP_SERVER")
        and push_config.get("SMTP_SSL")
        and push_config.get("SMTP_EMAIL")
        and push_config.get("SMTP_PASSWORD")
        and push_config.get("SMTP_NAME")
    ):
        notify_function.append(smtp)
    if push_config.get("PUSHME_KEY"):
        notify_function.append(pushme)
    if (
        push_config.get("CHRONOCAT_URL")
        and push_config.get("CHRONOCAT_QQ")
        and push_config.get("CHRONOCAT_TOKEN")
    ):
        notify_function.append(chronocat)
    if push_config.get("WEBHOOK_URL") and push_config.get("WEBHOOK_METHOD"):
        notify_function.append(custom_notify)
    if push_config.get("NTFY_TOPIC"):
        notify_function.append(ntfy)
    if push_config.get("WXPUSHER_APP_TOKEN") and (
        push_config.get("WXPUSHER_TOPIC_IDS") or push_config.get("WXPUSHER_UIDS")
    ):
        notify_function.append(wxpusher_bot)
    if push_config.get("WXPUSHER_SPT_LIST"):
        notify_function.append(wxpusher_spt)
    if push_config.get("OPENILINK_APP_TOKEN"):
        notify_function.append(openilink)
    if push_config.get("WPUSH_APIKEY"):
        notify_function.append(wpush)
    if push_config.get("OPUSH_KEY"):
        notify_function.append(opush)
    if (push_config.get("MEOWPUSH_KEY") or "").strip():
        notify_function.append(meowpush)
    if not notify_function:
        print(f"无推送渠道，请检查通知变量是否正确")
    return notify_function


def report_notification(channel, title, content, success):
    report_notifications([(channel, success)], title, content)


def report_notifications(results, title, content):
    ql_dir = os.getenv("QL_DIR")
    if not ql_dir or not results:
        return
    payload = [{"title": str(title or "")[:512], "content": str(content or "")[:8192],
               "success": success, "notifyType": channel,
               "scriptName": os.path.basename(__import__("sys").argv[0]), "taskId": os.getenv("ID", "")}
               for channel, success in results]
    code = """const fs=require('node:fs'),path=require('node:path');
const report=require(path.join(process.env.QL_DIR,'shell/preload/notificationAudit.js'));
report(JSON.parse(fs.readFileSync(0,'utf8'))).catch(()=>{});"""
    try:
        # One Node startup/TLS connection per send, with room for cold startup
        # before the reporter's bounded RPC deadline on busy Alpine hosts.
        subprocess.run(["node", "-e", code], input=json.dumps(payload), text=True,
                       capture_output=True, timeout=10)
    except Exception:
        pass  # Audit availability never changes notification delivery.


def audited_notification(mode, title, content, results=None):
    result = None
    try:
        result = mode(title, content)
    except Exception:
        result = False
        print(f"{mode.__name__} 推送失败")
    if results is None:
        report_notification(mode.__name__, title, content, result is True)
    else:
        results.append((mode.__name__, result is True))


def send(title: str, content: str, ignore_default_config: bool = False, **kwargs):
    if kwargs:
        global push_config
        if ignore_default_config:
            push_config = kwargs  # 清空从环境变量获取的配置
        else:
            push_config.update(kwargs)

    if not content:
        print(f"{title} 推送内容为空！")
        return

    # 根据标题跳过一些消息推送，环境变量：SKIP_PUSH_TITLE 用回车分隔
    skipTitle = os.getenv("SKIP_PUSH_TITLE")
    if skipTitle:
        if title in re.split("\n", skipTitle):
            print(f"{title} 在SKIP_PUSH_TITLE环境变量内，跳过推送！")
            return

    hitokoto = push_config.get("HITOKOTO")
    if hitokoto not in [False, "false"]:
        try:
            content += "\n\n" + one()
        except Exception as e:
            # 一言只是附加内容，获取失败时仍需推送正文
            print(f"获取一言失败，本次推送不附带一言：{type(e).__name__}")

    notify_function = add_notify_function()
    results = []
    ts = [
        threading.Thread(
            target=audited_notification,
            args=(mode, title, content, results),
            name=mode.__name__,
            daemon=True,
        )
        for mode in notify_function
    ]
    [t.start() for t in ts]
    for t in ts:
        t.join(timeout=NOTIFY_JOIN_TIMEOUT)
        if t.is_alive():
            results.append((t.name, False))
            print(f"{t.name} 推送超时（>{NOTIFY_JOIN_TIMEOUT}s），已跳过，任务继续结束")
    report_notifications(results, title, content)


def main():
    send("title", "content")


if __name__ == "__main__":
    main()
