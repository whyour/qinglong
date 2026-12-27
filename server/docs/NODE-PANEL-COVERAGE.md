# Node 面板替换清单

基线为 `origin/develop` 的 `eb86d3907f1218dbf5811b68cbba511747e1b30e`。本表按显式 HTTP 方法和路径计数。15 个 Express 模块共注册 163 条，包含运行时成对注册的 dashboard successes 和 failures。Express 自动处理的 HEAD、挂在入口的静态文件、SockJS、gRPC 及映射到同一套处理器的 /open 别名单列。

## 2026-12-17 复核

**尚未全量迁移。** 本次核对 `origin/develop` 的 `f32c3a8f2` 与实验分支 `8f0a129d6`，两者共同基线为 `eb86d3907`。此后 develop 的四次提交没有改变 `back/` 和 `shell/`。实验分支还包含为混合运行和回退增加的 Node 代码。实验开关保持关闭，不能直接删除镜像内的 Node。

两棵树分别运行 `route-inventory.cjs`，15 个 Express 模块注册的 163 组方法和路径一致。独立 Rust 入口另行探测，158 条匿名请求被拒绝，5 条进入公开处理或参数校验。鉴权中间件也能在业务分发前拒绝请求，不能用这一结果推断处理器完整。下方累计的 160 条成功样本和 3 条退役响应来自不同阶段、不同入口。没有在本次启动的同一二进制上重放所有带权限的读写、副作用和回切。

| Node 路径或服务 | Rust 落点（相对 `server/src`） | 仍需区分的行为 |
| --- | --- | --- |
| `loaders`、http、health、user、open、sock | `main.rs`、`bootstrap.rs`、`http.rs`、`panel.rs`、`panel/account.rs`、`panel/account/applications.rs`、`panel/health.rs`、`panel/realtime/sockjs.rs`、`panel/realtime.rs` | 独立开关下 HTTP 与调度同进程。健康检查沿用 grpc 字段。旧卷须已迁移，启动不会替代任意版本的 Node 数据迁移 |
| `cron/scheduling`、schedule、grpc、cron | `panel/scheduler.rs`、`panel/scheduler/durable.rs`、`panel/scheduler/handoff.rs`、`panel/scheduler/production.rs`、`panel/scheduler/spool.rs`、`panel/scheduler/control/plans.rs` | 原生周期、系统、开机、一次性调度有对应实现。独立运行无需常驻 Node gRPC，混合接管与回退仍要验证原服务 |
| `cron/execution`、`cron/settlement`、`cron/history`、`cron/identity` | `panel/scheduler/control.rs`、`panel/scheduler/manual.rs`、`panel/scheduler/queue.rs`、`panel/scheduler/execution.rs`、`panel/executor.rs`、`panel/scheduler/stop.rs`、`panel/receipts.rs`、`panel/receipts/settlement.rs` | 保留授权前持久化、单实例和回执去重。无可信回执时保留未知状态。独立监护进程已使用 Rust 异常报告器，旧模式保留 Node 回退 |
| `cron/queries`、`cron/compatibility`、cronView、metrics、log、retention | `panel/scheduler/control/queries.rs`、`panel/scheduler/control/views.rs`、`panel/scheduler/control/history.rs`、`panel/scheduler/control/status/legacy.rs`、`panel/operations/dashboard.rs`、`panel/scheduler/diagnostics.rs`、`panel/scripts/logs.rs`、`panel/data/retention.rs` | 保留旧状态和查询投影。旧客户端、别名、实时流、冲突回执和清理并发仍要按行为验证 |
| config、env、script、scriptHistory、notify | `panel/data/config.rs`、`panel/data/envs.rs`、`panel/scripts.rs`、`panel/scripts/runner.rs`、`panel/scripts/edit/versions.rs`、`panel/account/notifications.rs`、`panel/account/notifications/providers.rs` | 本次对齐 Server 酱 Max 密钥的单行规则。脚本钩子、预加载和复杂命令仍保留原解释器与包装器 |
| subscription、sshKey、dependence、system | `panel/operations/subscriptions.rs`、`panel/operations/subscriptions/worker.rs`、`panel/operations/system/settings.rs`、`panel/operations/dependencies.rs`、`panel/operations/dependencies/worker.rs`、`panel/operations/system.rs`、`panel/upgrade/` | 已接入私有仓库和强制级联删除，仍使用 ql、Git 和 OpenSSH。全局 SSH 设置写入不能证明启动时能重建全部 SSH 配置。旧包校验、源码依赖修复和包管理仍会调用 Node 或 pnpm |

`loaders/initTask.ts` 的令牌周期之前只有命令行和启动发布。本轮在独立 HTTP 启动时接入按到期时间续签，保留原命令行语义。日志定期清理由 `restore_cleanup` 恢复。Shell 在令牌文件异常时的补发及 UUID 生成仍调用 Node，详见 `shell/api.sh`。后续验收须分别覆盖外部 Git 服务、旧卷升级、回退和磁盘写满时的异常报告，再用同一版本跑完整业务与浏览器套件。

## 历史分阶段记录

以下按当时的开关和验证范围保留。较早阶段的外部监护、启动及路由分工不代表当前独立模式。

| 入口 | Rust 已承担 | 继续由 Node 承担 |
| --- | --- | --- |
| 原生 TCP HTTP | `GET/HEAD /api/user`、`/api/user/ip-blacklist`、`/api/crons/views`、`/api/user/notification`、`/api/apps` 和公开的 `/api/env.js`。支持前缀、ETag、条件请求和中英文鉴权错误 | 独立面板另提供前端静态站点和健康检查，其他上传和下载流仍需验证 |
| 原生账户写入 | `PUT /api/user` 更换用户名密码和清除所有会话，`POST /api/user/logout` 撤销当前设备匹配令牌，双因素 init/active/deactivate 分别完成绑定、激活和停用，状态变化时撤销会话。新增首次账户初始化与 IP 黑名单增删。两份 SQLite 记录使用同一个附加数据库事务更新 | 混合部署的账户写入和已有实时连接的关闭仍由 Node 负责 |
| 实验 Express 入口 | 通过私有 Unix socket 执行上述五条受保护读取，以及规范小写 `/api/` 非公开路径的 HS384 验签、时效、平台、Keyv 会话和撤销检查 | 公共路径、`/open` 应用令牌及范围策略、请求解析、其余业务处理器和写入 |
| 原生登录与审计 | `POST /api/user/login` 和 `PUT /api/user/two-factor/login` 支持来源限流、封禁、旧密码升级、挑战、动态码去重和 HS384 会话。原生读取登录日志和通知日志 | 未知渠道类型仍需保留 Node 入口 |
| 实时会话 | 原生 `/api/ws` 支持 SockJS 握手、WebSocket、XHR 轮询和流、EventSource、文本回显及会话撤销。已对照手动执行脚本的实时输出和撤销，另测订阅执行完成、依赖装卸进度和结果、Node 与 Linux 镜像源完成推送 | 其他系统变更推送、代理及浏览器端到端验收、旧式 iframe 和 JSONP 回退 |
| 环境变量 | 列表及搜索、单条、增删改、移动、置顶、状态、批量改名、标签及 JSON 上传。对照 `Envs` 和 Shell、JS、Python 任务文件 | 进程被强杀或断电后的三份文件一致性恢复、大数据量下的资源上限 |
| 配置 | 读取样例及文件列表、读取和保存配置、受保护文件限制、开放应用范围和旧版接口退役响应 | 真实上游及代理、挂载点和异常文件系统差异 |
| 日志管理 | 目录树、分页和版本检查、分块详情、下载、删除以及旧接口退役响应 | 独立模式另测订阅日志和系统日志。SSE 仍待迁移。定时任务日志见下方专项 |
| 依赖管理 | 11 条方法均有业务对照，含批量新增、修改、重装、取消、刷新与查询、普通及强制删除。单独验证真实包管理器和中断恢复 | 启动时全量重装、外部镜像、Alpine 及多种 Python 来源仍需验证 |
| 存储清理 | 策略、预览、历史和统计清理、按类型移除依赖缓存、按需压缩 SQLite | 同事务重放、清理，无法确认时回滚。自动清理周期仍由 Node 负责 |
| 健康检查 | 自身进程身份、内存和运行时间，双向 TLS 请求调度服务，异常返回 503 | 显式恢复模式等待退出回放、并发设置、计划确认及复核。生产启动及未被探测到的重启仍待覆盖 |
| 调度及结算 | 实验模式在原版调度器上恢复周期计划和并发，原生回放退出回执，更新实例与统计，处理迟到、重复和冲突回执 | 旧恢复实验仍注册到 Node。独立容器启动路径见下方 |
| 原生计时及全局并发 | 按任务 ID 启动 Rust 计时器，复用全局队列、进程身份、启动授权管道与回执。测试跨 Node 争用、补跑、重载和重启续跑 | 可独立运行或与 Rust HTTP 同进程，按 SQLite 变更刷新计划，接入就绪检查。非独立模式保留 Python 和 Node 回退，用户任务依赖不变 |
| 原生任务控制 | 显式开启后支持面板和 Open API 的手动运行、批量停止、单实例停止，复核凭据及执行快照，重启恢复等待和停止请求 | 独立专项验证，默认路由统计未计入。生产交接、旧版无身份进程仍需验证 |
| 原生周期计划 | 显式启用后支持列表、详情、预览、增删改、批量启停、置顶和标签，共 13 条。真实 Node 调度器可通过全量快照撤下和交还周期任务，失败时验证回滚 | 不含生产入口和旧系统计划发布。专项测试未计入默认路由统计 |
| 持久调度实验 | 仅全库模式可选。专用 BusyBox crond 信号和缺失回退、逻辑启动去重、手动及带时间的单次任务、游标重放、撤下与交还时丢失确认 | 带时间的单次任务属于扩展。独立运行时需提供启动标识与进程管理。无回执的外部副作用仍需核对 |
| 容器入口接管 | 默认关闭。核对原系统计划，保留外部条目，持久化调度权并接管 BusyBox。独立启动、健康和恢复不依赖 Node gRPC。另测显式回退、发布中断后重试和正常重启 | 需另装 Rust 二进制。开启 `QL_RUST_PANEL=1` 后由 Rust 直接启动并处理异常回执。只有回退到 Node 时拉起目标 gRPC。未验证物理掉电与多实例 |
| 原生执行记录 | 显式启用后支持实例、触发记录、每日结果、任务日志和列表、状态回执，共 6 条。回执与实例和统计同事务，复测并发重试和重启重放 | 旧版回执存在身份歧义时不认领。错误正文及生产任务调用链待完整对照，专项未计入默认路由统计 |
| 视图与导入 | 原生调度模式另测视图增删改、移动和批量启停，及全库接管下的系统计划导入。视图 ID 与任务 ID 隔离，导入后核对实际触发与统计 | 导入本身不接管系统 crond。启动切换使用独立开关，需排除其他调度源 |
| 脚本 | 目录树、分页搜索、目录版本检查、详情、下载、创建、上传、保存、另存为、历史列表和预览、恢复、重命名、删除、手动执行和停止。生产 Shell 包装器在隔离数据目录下运行，WebSocket 和 XHR 均能收到 `manuallyRunScript` | 兼容旧路径和特殊文件名、上传限制、跨进程写入中断、并发排队、崩溃恢复、日志目录清理和跨平台文件访问。功能限制详见[实验说明](README.md) |
| 通知 | `PUT /api/user/notification` 测试并保存，`PUT /api/system/notify` 和 `PUT /open/system/notify` 发送。登录异步投递，配置与审计沿用 Auths | 其他业务中的通知触发点、脚本内通知库 |
| 头像 | `PUT /api/user/avatar`、`GET/HEAD /api/static/<头像文件名>`，验证跨版本读写、缓存、单段请求、事务失败和会话撤销 | 完整静态站点、其他目录和文件类型 |
| 开放应用写入 | `POST/PUT/DELETE /api/apps`、`PUT /api/apps/:id/reset-secret`，以及受保护的 `GET /api/auth/token` 和公开的 `GET /open/auth/token`。独立命令支持内置应用初始化和系统令牌获取、续签 | 生产启动、Shell 调用和定时续签任务接线 |
| 开放应用读取 | `/open/crons/views` 和 `/open/system/notify-log` 支持已签发应用令牌及现存面板会话。后者的应用令牌仅限具备 system 权限的内置 system 应用 | 其他别名及特殊方法的权限策略 |

默认差分套件在 163 条注册方法和路径中记录了 67 条原生业务成功样本，其中 63 条也通过原生未登录拒绝对照，另外 4 条为公开入口。保留该口径，避免将开关不同的结果混在一起。`env.js`、HEAD 和 `/open` 别名不重复计数。

### 独立模式逐项验证

`standalone-contract.test.cjs` 读取默认清单，逐项检查其余 96 条。每条只归一类。95 条受保护接口另与 develop 核对未登录状态和响应体，公开的 `GET /api/system` 由正常请求覆盖。鉴权拒绝、业务码 410 和未实现的 501 均不计业务成功。完整实验步骤见[独立入口回归与验收](README.md)。

| 分类 | 条数 | 证据与限制 |
| --- | ---: | --- |
| `specialist` | 29 | 四套调度专项中，实测 Rust 返回成功并通过所属套件。使用原生调度监听器，未将全部请求再通过 PID 1 重放 |
| `matched` | 62 | 独立面板与 develop 对照成功。含系统管理、账户重置、任务控制、归档互导、重启和恢复别名、并发配置、客户端 IP、依赖、订阅及仪表盘等样本。未穷举输入 |
| `release` | 2 | `PUT /api/system/reload` 的系统升级分支和 `PUT /api/update/system` 均通过独立 PID 1 升级专项。两份离线测试包实测进程切换、失败回退、准备中断和冷启动。缺少对应内存档位及二进制的报告时仍为 `partial` |
| `retired` | 3 | 日志、脚本与配置旧路径的业务码 410、响应体和 HTTP 状态与 develop 一致 |

跨套件去重后，67 + 29 + 62 + 2 = 160 条有业务成功对照或专项样本，另有 3 条已下线。默认入口和独立入口的证据分开统计。真实任务副作用、开放应用授权、正式发布包、跨版本数据迁移和整套浏览器流程仍需单独验收。

`route-inventory.cjs` 枚举实际注册的 Express 路由。差分套件对其中 158 条受保护路径逐项核对未登录时的状态、正文和响应头，并另外验证有会话的读写、密码核验、双因素、退出后的撤销，以及 socket 中断返回 503。逐路由的未登录检查仅覆盖鉴权边界，各业务操作的成功响应和副作用仍需分别验收。

`codex/rust-panel-http` 现已在同一二进制中接入原生计时器、全局队列、任务控制、周期计划管理、执行历史、日志、状态回执、任务视图及导入。启动和复测命令见[实验说明](README.md)。

## 2026-12-13 方案复核

**建议继续完整迁移，按功能切换写入所有权，保留现有 UI 和脚本接口。** 本轮对照基线为 `eb86d3907`。现阶段不可替换生产入口。原生 HTTP 与调度可以同进程运行，整套生产运行时尚未通过验收。

### 旧数据可以说明什么

| 历史场景 | 结果 | 对方案的影响 |
| --- | --- | --- |
| 精简持久化调度器，旧基线 `027b8faa`，同一 C 状态机与监督器，6 轮中位数 | Rust 控制进程空闲 PSS 2.61 MiB，容器空闲 9.02 MiB。Go 分别为 9.82 和 12.57 MiB。批次 CPU 为 Rust 1.803 秒，Go 1.737 秒 | 进程、容器和完整面板是三种口径。不能把 2.61 MiB 当作面板目标，也没有足够依据用 Go 重写已迁移模块 |
| 仅替换报时，保留整套 Node，6 轮，每轮 48 项 | 脚本启动 P95 中位数为 Node 9.840 秒、Rust 10.865 秒、Go 10.304 秒。Go 与 Rust 的逐轮差值中位数和两组中位数之差方向相反 | 仅替换计时器未解决执行队列和进程启动成本 |
| 独立调度进程，保留 Node HTTP、控制进程和脚本接口，1 核 512 MiB，3 轮中位数 | Node → Rust 容器空闲 205.75 → 161.32 MiB，批次 CPU 22.99 → 7.11 秒，脚本启动 P95 22.84 → 6.78 秒。容器到健康 3.08 → 6.11 秒 | 拆开容器冷启动、服务就绪和任务启动。后续定位启动等待、迁移、日历装载和就绪探针耗时。上述差值不能外推为完整迁移收益 |

三组来自不同版本和实验范围，仅在同一行内比较。最终复测还要分别报告二进制压缩前后字节数、依赖和离线地址库、镜像各层及完整镜像大小。保留执行用户脚本所需的 Node、Python 和 Shell。

### 架构调整和优先级

| 优先级 | 复核发现 | 建议、验证和回切条件 |
| --- | --- | --- |
| P0 | 混合入口仍有常驻 Node、重复验签和跨进程通信。已增加 Rust 独立入口和当前结构的空库初始化，旧版本迁移仍需 Node | 补齐启动迁移和执行器的生产接线，隔离任务监督进程。HTTP、CLI 和 gRPC 调用同一套授权、入队、停止和恢复逻辑。保留私有 socket 供对照，退出生产常驻路径 |
| P0 | 账户同时存在 Keyv 和 Auths，应用还涉及 token.json。两个版本并行写可能覆盖撤销结果 | 同一数据目录只允许一个版本负责写入。切换先停止接收写入并排空，再核对两个库、日志模式和在途租约。回滚日志模式下使用 ATTACH 事务。WAL、损坏记录和版本不符应阻止切换，不在线重置用户数据。应用更新已对照跨进程锁、文件权限、原子替换和失败重试。实验接口通过后还须验证生产入口与系统任务调度 |
| P0 | 25 类通知已通过隔离接收器的 33 组请求对照。上传和静态读取已验证。未知通知配置会阻止原生登录，进程被强杀可能丢失在途通知或遗留未引用文件 | 切换前检查渠道类型、curl 协议和邮件目录。补齐投递中断恢复、孤立文件处理、其他业务路径的读写权限及业务推送端的撤销检查。禁止测试实发 |
| P0 | 仅靠 HTTP 2xx 或登录前的 401 不能证明业务可用。接口清单也不含 gRPC、SockJS、SSE 和文件流 | 每条方法和路径同时验证业务值、权限、落库和外部副作用。别名、前缀、旧客户端和 streaming 分开验收。健康检查须验证实际监听和 gRPC 可用性。切换失败时先停 Rust 写入，再用原版读回会话、任务和日志 |
| P0 | 已覆盖周期、一次性、开机和系统计划样本，多实例和无回执的副作用仍需验证 | 统一周期、手动、一次性、开机和系统任务的租约、并发、取消与补跑。启动授权前持久化身份，退出结果和统计一并提交。缺少可信执行证据保留 unknown。对入队、启动授权、停止及结算各阶段注入中断，核对执行次数及回切 |
| P1 | 在小机器上并行 scrypt、整体缓冲响应、重复读取地址库都会抬高峰值 | 此次已串行化原生密码计算，限制各来源窗口容量并按偏移读取地址库。静态文件、备份和日志下载应绕开当前会整包读取以计算 ETag 的 HTTP 适配器，使用分块输出、背压和断开取消。监测密码队列、SQLite 等锁和进程峰值，再决定连接复用 |
| P1 | 前端升级已经进入 develop，替换后端无需再改变交互 | 保留 Max 和 Ant Design 6，复用同一静态产物。上线前以原来的桌面与移动端浏览器用例重跑初始化、认证、设置、文件、任务与实时日志，并单独核对资源路径、语言、代理前缀和缓存 |


## 路由归属

| 模块 | 方法和路径数 | 当前执行方 |
| --- | ---: | --- |
| clientIp | 3 | 独立入口读写与诊断均有成功对照 |
| config | 5 | 样例列表、文件列表、详情和保存有成功样本。已下线的 `GET /api/configs/:file` 业务码 410 已对照，不计成功 |
| cron | 30 | 默认验收仅计 GET /api/crons/views。原生调度专项另测计划管理 13 条、执行控制 3 条、历史和日志及回执 6 条、视图写入 6 条和导入 1 条。合计 30 条均有成功样本，尚未覆盖所有异常和生产交接场景 |
| dashboard | 11 | 11 条均有对照样本，含实时队列、资源指标、两类计划审计、异常分页与执行回执。堆统计因分配器不同仅核对单位和范围 |
| dependence | 11 | 11 条均有业务对照。安装和刷新仍有[执行限制](README.md#依赖管理) |
| env | 14 | 14 条均有成功样本。核对 SQLite、排序、标签、导入和三种任务启动文件 |
| health | 1 | 调度器停止、启动、断开和恢复。显式恢复模式另测计划锁、非空及空计划和并发配置 |
| log | 7 | 6 条有成功样本。旧版 `GET /api/logs/:file` 业务码 410 已对照，不计成功 |
| open | 6 | 6 条均有原生成功样本。独立面板按有效期续签系统令牌，混合模式保留 Node 调度 |
| retention | 3 | 策略、预览、清理均有成功样本，待结算场景暂不切换 |
| script | 15 | Rust 有 14 条成功样本。旧版 `GET /api/scripts/:file` 返回业务码 410，已对照，不计成功。两端共用格式 1 的历史归档，切换前仍需验证异常退出和文件系统差异 |
| subscription | 12 | 4 条查询、1 条状态回写与 7 条写入有成功对照。仅覆盖部分参数，新增私有仓库和强制删除路径需要独立验收。见[执行限制](README.md#订阅调度与执行) |
| system | 26 | 默认已验 2 条，独立入口另有 23 条对照样本，含同卷切换后的并发配置。重载另有 1 条原生升级专项。见[系统管理](README.md#系统管理) |
| update | 3 | 普通重启和数据恢复按固定目标执行，系统升级已用离线双版本包验证 |
| user | 16 | 16 条均有原生成功样本。已对照实时连接撤销，仍须验证异常配置和生产代理 |

## 关停 Node 面板前的验收顺序

1. **身份和授权**。补齐开放接口读写范围及历史配置检查，接通系统令牌续签任务。对照现有账户、已签发令牌、到期时间、审计、限流和长连接失效。
2. **业务 API**。按下列方法/路径清单验收相同数据库上的状态码、数据、分页、写入和回滚；加入文件编辑、上传、下载、订阅、依赖安装及通知的副作用检查。
3. **连接与生命周期**。补齐 Express 静态站点、请求限制、路径重写、SockJS 业务推送、日志 SSE、脚本 gRPC、启动迁移及健康探针。验证旧客户端与 CLI、代理前缀、下载断开和正常关闭。
4. **调度与恢复**。继续验证物理掉电、交接事务中两端同时退出、在途监护进程异常及跨调度源并发，验证移除 Node 调度进程后的健康状态。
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
