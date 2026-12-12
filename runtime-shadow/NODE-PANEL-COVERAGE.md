# Node 面板替换清单

基线为 `origin/develop` 的 `eb86d3907f1218dbf5811b68cbba511747e1b30e`。本表按显式 HTTP 方法和路径计数。15 个 Express 模块共注册 163 条，包含运行时成对注册的 dashboard successes 和 failures。Express 自动处理的 HEAD、挂在入口的静态文件、SockJS、gRPC 及映射到同一套处理器的 /open 别名单列。

## 当前可执行的接口

| 入口 | Rust 已承担 | 继续由 Node 承担 |
| --- | --- | --- |
| 原生 TCP HTTP | `GET/HEAD /api/user`、`/api/user/ip-blacklist`、`/api/crons/views`、`/api/user/notification`、`/api/apps` 和公开的 `/api/env.js`。支持前缀、ETag、条件请求和中英文鉴权错误 | 完整 UI 静态站点、上传、下载流、健康探针及其余业务路径 |
| 原生账户写入 | `PUT /api/user` 更换用户名密码和清除所有会话，`POST /api/user/logout` 撤销当前设备匹配令牌，双因素 init/active/deactivate 分别完成绑定、激活和停用，状态变化时撤销会话。新增首次账户初始化与 IP 黑名单增删。两份 SQLite 记录使用同一个附加数据库事务更新 | 混合部署的账户写入和已有实时连接的关闭仍由 Node 负责 |
| 实验 Express 入口 | 通过私有 Unix socket 执行上述五条受保护读取，以及规范小写 `/api/` 非公开路径的 HS384 验签、时效、平台、Keyv 会话和撤销检查 | 公共路径、`/open` 应用令牌及范围策略、请求解析、其余业务处理器和写入 |
| 登录与双因素登录 | 在私有 socket 上核验当前账号快照的密码，支持旧明文和 Node scrypt 散列。Rust 执行密码登录和双因素登录共享的来源退避、六位动态码校验、HS384 签发和常规单设备注销的撤销选择 | 登录入口的 HTTP 频率限制、登录时的 IP 封禁检查、双因素挑战、旧密钥解码、重放标记和会话持久化、密码升级、注销写入、登录审计、通知和长连接失效 |

163 个注册方法与路径中，五个查询和八个账户操作已接入原生 HTTP，逐条成功状态见差分报告。`env.js` 在路由模块之外。影子模式的 `crons/detail` 仅用于私有数据库对照。

`route-inventory.cjs` 枚举实际注册的 Express 路由。差分套件对其中 158 条受保护路径逐项核对未登录时的状态、正文和响应头，并另外验证有会话的读写、密码核验、双因素、退出后的撤销，以及 socket 中断返回 503。逐路由的未登录检查仅覆盖鉴权边界，各业务操作的成功响应和副作用仍需分别验收。

本分支延续 `4f93f13a6` 的已提交 HTTP 实验。调度器、日历和执行器的在途改动位于 `codex/antd6-rust-shadow` 工作树。启动和复测命令见[实验说明](README.md)。

## 路由归属

| 模块 | 方法和路径数 | 当前执行方 |
| --- | ---: | --- |
| clientIp | 3 | Node |
| config | 5 | Node |
| cron | 30 | Rust 可接管 GET /api/crons/views，其余 Node |
| dashboard | 11 | Node |
| dependence | 11 | Node |
| env | 14 | Node |
| health | 1 | Node |
| log | 7 | Node |
| open | 6 | Rust 可接管 GET /api/apps，其余 Node |
| retention | 3 | Node |
| script | 15 | Node |
| subscription | 12 | Node |
| system | 26 | Node |
| update | 3 | Node |
| user | 16 | Rust 可接管用户资料、IP 黑名单和通知设置的读取。独立 HTTP 可执行首次初始化、注销、修改用户名密码、双因素绑定、激活、停用，以及黑名单增删。混合模式使用 Node 写入队列 |

## 关停 Node 面板前的验收顺序

1. **身份和授权**。在当前读取之外替换登录、退出、密码变更、两步验证、会话多端撤销、初始化、开放应用令牌及读写范围。对照现有账户、已签发令牌、到期时间、审计、限流和长连接失效。
2. **业务 API**。按下列方法/路径清单验收相同数据库上的状态码、数据、分页、写入和回滚；加入文件编辑、上传、下载、订阅、依赖安装及通知的副作用检查。
3. **连接与生命周期**。替换 Express 静态资源与 env.js、请求限制、路径重写、SockJS 推送、SSE、脚本 gRPC、启动迁移及健康探针。验证旧客户端与 CLI、代理前缀、下载断开和正常关闭。
4. **调度与恢复**。普通周期任务已有实验执行器。还需覆盖系统 crond、开机与一次性任务、人工触发、停止、跨调度源并发和重启时在途任务，且所有控制操作可脱离 Node。
5. **进程退出与资源验收**。关闭 Node HTTP worker、Node 控制主进程、调度 worker 及 PM2 后，在干净和升级数据上分别启动并跑全套 UI、API、gRPC、调度及恢复测试。按 1 vCPU、512 MiB、无 swap、同一份 48 条任务与日志，在基线及候选间重复测量空闲 PSS、cgroup 内存、任务 CPU 时间和启动延迟。用户任务主动启动的 Node 解释器单独核算。兼容性、恢复以及无 Node 面板验证全部通过后再评审合入。

## 方法和路径

### clientIp

- GET `/api/system/client-ip/config`、`/api/system/client-ip/diagnose`
- PUT `/api/system/client-ip/config`

### config

- GET `/api/configs/samples`、`/api/configs/files`、`/api/configs/detail`、`/api/configs/:file`
- POST `/api/configs/save`

### cron

- GET `/api/crons/views`、`/api/crons`、`/api/crons/preview`、`/api/crons/detail`、`/api/crons/:id/log`、`/api/crons/import`、`/api/crons/:id`、`/api/crons/:id/daily-results`、`/api/crons/:id/triggers`、`/api/crons/:id/instances`、`/api/crons/:id/logs`
- POST `/api/crons/views`、`/api/crons`、`/api/crons/labels`、`/api/crons/:id/instances/:instanceId/stop`
- PUT `/api/crons/views`、`/api/crons/views/move`、`/api/crons/views/disable`、`/api/crons/views/enable`、`/api/crons/run`、`/api/crons/stop`、`/api/crons/disable`、`/api/crons/enable`、`/api/crons`、`/api/crons/pin`、`/api/crons/unpin`、`/api/crons/status`
- DELETE `/api/crons/views`、`/api/crons/labels`、`/api/crons`

### dashboard

- GET `/api/dashboard/overview`、`/api/dashboard/schedule-anomalies`、`/api/dashboard/successes`、`/api/dashboard/failures`、`/api/dashboard/trend`、`/api/dashboard/top-time`、`/api/dashboard/top-count`、`/api/dashboard/runtime`、`/api/dashboard/labels`、`/api/dashboard/system`
- POST `/api/dashboard/record`

### dependence

- GET `/api/dependencies`、`/api/dependencies/refresh/active`、`/api/dependencies/refresh/:id`、`/api/dependencies/:id`
- POST `/api/dependencies/refresh`、`/api/dependencies`
- PUT `/api/dependencies`、`/api/dependencies/reinstall`、`/api/dependencies/cancel`
- DELETE `/api/dependencies`、`/api/dependencies/force`

### env

- GET `/api/envs`、`/api/envs/:id`
- POST `/api/envs`、`/api/envs/labels`、`/api/envs/upload`
- PUT `/api/envs`、`/api/envs/:id/move`、`/api/envs/disable`、`/api/envs/enable`、`/api/envs/name`、`/api/envs/pin`、`/api/envs/unpin`
- DELETE `/api/envs`、`/api/envs/labels`

### health

- GET `/api/health`

### log

- GET `/api/logs/entries`、`/api/logs`、`/api/logs/detail`、`/api/logs/:file`
- POST `/api/logs/entries/check`、`/api/logs/download`
- DELETE `/api/logs`

### open

- GET `/api/apps`、`/api/auth/token`
- POST `/api/apps`
- PUT `/api/apps`、`/api/apps/:id/reset-secret`
- DELETE `/api/apps`

### retention

- POST `/api/system/storage-retention/preview`、`/api/system/storage-retention/cleanup`
- PUT `/api/system/storage-retention/config`

### script

- GET `/api/scripts/entries`、`/api/scripts`、`/api/scripts/detail`、`/api/scripts/history`、`/api/scripts/history/detail`、`/api/scripts/:file`
- POST `/api/scripts/entries/check`、`/api/scripts`、`/api/scripts/download`
- PUT `/api/scripts/history/restore`、`/api/scripts`、`/api/scripts/run`、`/api/scripts/stop`、`/api/scripts/rename`
- DELETE `/api/scripts`

### subscription

- GET `/api/subscriptions`、`/api/subscriptions/:id/log`、`/api/subscriptions/:id`、`/api/subscriptions/:id/logs`
- POST `/api/subscriptions`
- PUT `/api/subscriptions/run`、`/api/subscriptions/stop`、`/api/subscriptions/disable`、`/api/subscriptions/enable`、`/api/subscriptions`、`/api/subscriptions/status`
- DELETE `/api/subscriptions`

### system

- GET `/api/system`、`/api/system/config`、`/api/system/update-status`、`/api/system/log`、`/api/system/notify-log`
- PUT `/api/system/config/log-remove-frequency`、`/api/system/config/cron-concurrency`、`/api/system/config/dependence-proxy`、`/api/system/config/node-mirror`、`/api/system/config/python-mirror`、`/api/system/config/linux-mirror`、`/api/system/update-check`、`/api/system/update`、`/api/system/reload`、`/api/system/notify`、`/api/system/command-run`、`/api/system/command-stop`、`/api/system/data/export`、`/api/system/data/import`、`/api/system/auth/reset`、`/api/system/config/timezone`、`/api/system/config/lang`、`/api/system/config/panel-title`、`/api/system/config/global-ssh-key`、`/api/system/config/dependence-clean`
- DELETE `/api/system/log`

### update

- PUT `/api/update/reload`、`/api/update/system`、`/api/update/data`

### user

- GET `/api/user`、`/api/user/two-factor/init`、`/api/user/login-log`、`/api/user/ip-blacklist`、`/api/user/notification`
- POST `/api/user/login`、`/api/user/logout`
- PUT `/api/user`、`/api/user/two-factor/active`、`/api/user/two-factor/deactivate`、`/api/user/two-factor/login`、`/api/user/ip-blacklist`、`/api/user/notification`、`/api/user/init`、`/api/user/avatar`
- DELETE `/api/user/ip-blacklist`
