# Rust 面板实验

从仓库根目录构建，使用已建表的实验数据库和同目录的 `keyv.sqlite`。

```sh
cargo build --release --locked --manifest-path runtime-shadow/Cargo.toml
```

## 独立 HTTP 和混合面板

启动时给 Rust 注入实验面板当前有效的 `JWT_SECRET`。独立 HTTP 模式绑定回环地址，传 0 时由系统分配端口，启动后输出监听地址。设置与面板一致的 `QlBaseUrl`、`DeployEnv`、`QL_DIR` 可对照公开前端配置。已实现的接口见[替换清单](NODE-PANEL-COVERAGE.md)。

```sh
runtime-shadow/target/release/qinglong-runtime-shadow --http "$QL_DATA_DIR/db/database.sqlite" 0
```

混合模式使用私有 Unix socket。启动 Rust 后，在 Node 实验实例上显式设置 `NODE_ENV=production`，并将输出的路径设为 `QL_EXPERIMENTAL_RUST_HTTP_SOCKET`。重启 Rust 会生成新的私有目录，需要同步 Node 的 socket 配置。

```sh
runtime-shadow/target/release/qinglong-runtime-shadow --panel "$QL_DATA_DIR/db/database.sqlite"
```

私有 socket 提供密码核验、动态码校验、HS384 签发、设备令牌撤销选择和按来源退避。密码登录和双因素登录共享 Rust 的退避记录。管理端清空重试计数时同步清空该记录，连接中断时请求返回 503。Node 在账号写入队列内核对签名和撤销位置，再持久化原始记录。双因素重放标记随成功签发的会话一起写入。签发服务不可用或密钥不匹配时，登录返回 503，原挑战可重试。为兼容历史导入，超过 256 条设备记录或 32 KiB 私有请求的撤销选择仍由 Node 执行。

安装仓库的 Node 依赖后可执行差分。使用另一份已安装依赖、位于 `eb86d3907` 的工作树，设置 `QL_PANEL_BASELINE_ROOT` 指向该目录。测试会创建临时账号和 SQLite 数据。可以用 `QL_SHADOW_BIN` 指定已构建的二进制。

```sh
TS_NODE_PROJECT=back/tsconfig.json node -r ts-node/register/transpile-only --test --test-concurrency=1 runtime-shadow/*.test.cjs
```

独立 HTTP 模式支持单设备注销、修改用户名密码，以及生成双因素绑定 URI、激活和关闭验证。密码修改保留已有双因素设置，写入 Node 可识别的 scrypt 散列并撤销所有设备会话。在隔离实验数据上由 Rust 独占账户写入，混合实例仍由 Node 持有写入队列。两份数据库沿用面板的 SQLite 回滚日志设置；原生写入会在同一事务内重新核对令牌并更新 Keyv 和 Auths 恢复记录。检测到 WAL 等无法保证两文件原子提交的模式时，写请求返回错误并保留存量数据。现阶段已接入 gzip 和 deflate 的 JSON 和表单解析。绑定密钥兼容 otplib 的标准 Base32、新旧密钥长度和 SHA-1 短密钥处理；空密钥或非法 Base32 不可用于激活。畸形 JSON 的 V8 错误正文、历史非标准表单和实时连接失效需单独验收。

公开的 `PUT /api/user/init` 只允许默认账户完成首次设置。请求体上限为 16 KiB，按客户端来源执行每 15 分钟 20 次的限制，数据库写锁内再次检查账户状态。并发初始化只有一个请求能设置密码。来源解析支持 `QL_TRUST_PROXY` 的布尔值、跳数、loopback、linklocal、uniquelocal、标准 IP 地址和 CIDR。无法识别的代理配置在首次设置时返回 503。

原生 `PUT/DELETE /api/user/ip-blacklist` 可增删黑名单。成功响应后可切回 develop，Node 登录读取相同的封禁记录。

独立 HTTP 支持 `POST /api/user/login` 和 `PUT /api/user/two-factor/login`。两个入口分别限制每个来源 15 分钟内 100 次和 20 次请求，共享失败退避。每个入口最多记录一万个活跃来源，容量满时新来源返回 503。窗口和退避均为进程内状态。初始化、改密和登录共用一个密码计算名额。验证后在写锁内重新获取凭据、黑名单和挑战，使用同一事务写入会话、动态码使用记录、恢复副本和登录日志。默认会话期限为普通登录 20 天、双因素登录 60 天，可用 `JWT_EXPIRES_IN` 覆盖。

地址查询使用项目 ip2region 的两个离线数据文件。默认目录为 `$QL_DIR/node_modules/ip2region/data`，部署在其他位置时设置 `QL_IP_REGION_DIR`。读取失败会产生空地址。未配置通知渠道时保留原版发送失败的审计记录。已配置渠道时原生登录返回 503，须留在 Node 入口。登录日志和通知日志分别保留最近 100 条和 200 条。

`GET/HEAD /open/crons/views` 接受 crons 和 crons:read 权限。`GET/HEAD /open/system/notify-log` 的应用访问仅限内置 system 应用且须有 system 权限。每次请求检查 Keyv 内实际令牌、有效期和权限。其余开放路径仍在 Node。

## 逐接口验收

将 `QL_PANEL_BASELINE_ROOT` 指向已按基线锁文件安装依赖的独立 develop 检出。以下命令启动独立 Node 基线进程、混合面板和回环 Rust 服务。所有断言通过后，会为基线的每条业务路由记录混合与原生的匿名拒绝结果、原生响应状态码和通过断言的业务成功样本。原生验收要求 HTTP 200、业务码 200、结果非 false，且受保护路径必须与基线的未登录响应一致。账户写入另行核对 SQLite 副本和会话效果。

```sh
node runtime-shadow/migration-gate.cjs /tmp/panel-routes.json --require-native
```

退出码 2 表示报告已生成，仍有路由缺少原生成功样本。测试本身失败时退出码为 1。完整切换还须单独验证写入、副作用、恢复、长连接和服务退出。

## 私有任务查询

```sh
runtime-shadow/target/release/qinglong-runtime-shadow "$QL_DATA_DIR/db/database.sqlite"
```

启动后第一行是套接字路径。复制到下列命令的 SOCKET，分别查询任务视图和指定日志路径的任务。响应含任务命令，套接字仅供本地对照工具使用。

```sh
curl --unix-socket "$SOCKET" http://localhost/api/crons/views
curl --unix-socket "$SOCKET" --get --data-urlencode 'log_path=example/task.log' http://localhost/api/crons/detail
```

使用 Ctrl-C 或 SIGTERM 停止。每次启动都会分配新的私有目录，正常退出时自动清理。并行查询上限为 4，超过时返回 HTTP 503。

安装仓库的 Node 依赖并构建上述二进制后，可运行同库对照。测试自行创建临时数据库，启动 develop 的 Express 任务路由和 Rust 服务，验证空结果、排序、字段类型、更新可见性、删除和写请求拒绝。

```sh
TS_NODE_PROJECT=back/tsconfig.json node -r ts-node/register/transpile-only --test runtime-shadow/contract.test.cjs
```

该模式覆盖两个任务查询。带用户会话的接口使用上面的面板模式。
