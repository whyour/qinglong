# 青龙 Rust 服务

`server` 是一个 Cargo 包，构建出一个可执行文件。原目录名 `runtime-shadow` 来自早期与 Node 并行验证的阶段。独立模式由 Rust 同时负责 HTTP 请求和调度，保留任务脚本所需的运行环境。旧调度器交接、回退和只读对照仍有各自的入口。

## 构建和测试

从仓库根目录在隔离的 Linux 环境执行。使用 Rust 1.90 和仓库内的锁文件。发布候选构建还要按流水线注入 `QL_RUST_SOURCE_COMMIT`。

```sh
cargo fmt --manifest-path server/Cargo.toml --all -- --check
cargo test --locked --manifest-path server/Cargo.toml
cargo build --locked --release --manifest-path server/Cargo.toml
printf '%s\n' '{"schedule":"0 * * * * *","after":2208988800000,"count":2}' |
  server/target/release/qinglong-server --cron-slots
```

## 代码导航

| 路径 | 职责 |
| --- | --- |
| [main.rs](src/main.rs)、[lib.rs](src/lib.rs)、[startup.rs](src/startup.rs) | 进程入口、库边界、命令分发和关停 |
| [bootstrap](src/bootstrap.rs)、[credentials](src/credentials.rs) | 启动初始化和凭据 |
| [db](src/db.rs) | SQLite 连接、并发准入、写事务与 [SQL](src/db/sql) |
| [http](src/http.rs) | 监听、探针、静态文件和响应编码 |
| [panel](src/panel.rs) | 路由挂载和通用鉴权。账户、数据、系统管理、脚本和实时消息按领域分目录 |
| [scheduler](src/panel/scheduler.rs)、[executor](src/panel/executor.rs)、[receipts](src/panel/receipts.rs) | 计划与排队、任务启动与监护、退出结算与恢复 |
| [upgrade](src/panel/upgrade.rs)、[compat](src/panel/compat.rs) | 升级包校验与切换、旧调度器协议适配 |
| [tests](tests)、[acceptance](acceptance)、[tools](tools)、[benchmark](benchmark) | 进程级测试和 Node 行为对照、镜像验收、打包及测试工具、样例负载 |

按 Rust 的模块路径组织子模块。新增领域代码优先放在所属模块下，按需导入，尽量只对直接调用方开放。单元测试可以紧邻实现。跨进程和跨版本测试放在独立测试目录。

## 兼容边界

- 镜像入口为 `/ql/bin/qinglong-server`，旧路径 `/ql/bin/qinglong-runtime-shadow` 是同一文件的相对符号链接。源码构建后需更新自己的 `QL_RUST_BIN` 或 `QL_SHADOW_BIN` 路径。
- 升级包继续使用清单键 `build/qinglong-runtime-shadow` 和安装位置 `static/build/qinglong-runtime-shadow`。旧安装器和已有升级槽依赖这个约定。
- 独立容器与回退容器不能同时拥有同一卷的调度权。切换步骤和限制见[运行手册](docs/operations.md)及[镜像验收说明](acceptance/README.md)。[历史迁移清单](docs/NODE-PANEL-COVERAGE.md)记录了各阶段的验证范围。
