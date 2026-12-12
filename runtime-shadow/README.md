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

密码核验 IPC 仅挂在私有 socket。Node 在账号变更队列内提交本次请求的口令和已读取的密码快照，Rust 返回匹配状态。签发和写入由持有该快照的 Node 操作完成。Rust 中断时，依赖它的鉴权请求返回 503。

安装仓库的 Node 依赖后可执行差分。使用另一份已安装依赖、位于 `f3364369f` 的工作树，设置 `QL_PANEL_BASELINE_ROOT` 指向该目录。测试会创建临时账号和 SQLite 数据。可以用 `QL_SHADOW_BIN` 指定已构建的二进制。

```sh
TS_NODE_PROJECT=back/tsconfig.json node -r ts-node/register/transpile-only --test --test-concurrency=1 runtime-shadow/*.test.cjs
```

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
