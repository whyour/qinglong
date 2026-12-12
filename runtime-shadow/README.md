# Rust 面板实验

从仓库根目录构建，使用已经初始化的实验数据库和同目录的 `keyv.sqlite`。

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

密码核验、动态码校验、HS384 签发和设备令牌撤销选择只挂在私有 socket。Node 在账号写入队列内核对签名和撤销位置，再持久化原始记录。双因素重放标记随成功签发的会话一起写入。签发服务不可用或密钥不匹配时，登录返回 503，原挑战可重试。为兼容历史导入，超过 256 条设备记录或 32 KiB 私有请求的撤销选择仍由 Node 执行。

安装仓库的 Node 依赖后可执行差分。使用另一份已安装依赖、位于 `eb86d3907` 的工作树，设置 `QL_PANEL_BASELINE_ROOT` 指向该目录。测试会创建临时账号和 SQLite 数据。可以用 `QL_SHADOW_BIN` 指定已构建的二进制。

```sh
TS_NODE_PROJECT=back/tsconfig.json node -r ts-node/register/transpile-only --test --test-concurrency=1 runtime-shadow/*.test.cjs
```

独立 HTTP 模式支持单设备注销、修改用户名密码，以及生成双因素绑定 URI、激活和关闭验证。密码修改保留已有双因素设置，写入 Node 可识别的 scrypt 散列并撤销所有设备会话。在隔离实验数据上由 Rust 独占账户写入，混合实例仍由 Node 持有写入队列。两份数据库沿用面板的 SQLite 回滚日志设置；原生写入会在同一事务内重新核对令牌并更新 Keyv 和 Auths 恢复记录。检测到 WAL 等无法保证两文件原子提交的模式时，写请求返回错误并保留存量数据。现阶段已接入 gzip 和 deflate 的 JSON 和表单解析。绑定密钥兼容 otplib 的标准 Base32、新旧密钥长度和 SHA-1 短密钥处理；空密钥或非法 Base32 不可用于激活。畸形 JSON 的 V8 错误正文、历史非标准表单和实时连接失效需单独验收。

## 逐接口验收

将 `QL_PANEL_BASELINE_ROOT` 指向已按基线锁文件安装依赖的独立 develop 检出。以下命令启动独立 Node 基线进程、混合面板和回环 Rust 服务。所有断言通过后，会为基线的每条业务路由记录混合模式的匿名拒绝结果和原生 Rust 实测过的响应状态码。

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
