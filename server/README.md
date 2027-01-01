# 青龙 Rust 服务

容器默认由 `qinglong-server` 作为 PID 1 独立提供 HTTP、鉴权、调度、执行监护与升级。Node.js、TypeScript、Python 和 Bash 用于用户任务。切回旧 Node 面板请先按手册离线排空积压，再换回原镜像或原 npm 安装目录。

[镜像构建与 Python 版本](../deploy/docker/README.md) · [离线切换与数据卷注意事项](docs/operations.md)

## 从源码开发

在仓库根目录安装前端依赖后运行 `pnpm start`。前端继续使用 Umi Max。开发面板要求本机有可用的 Linux Docker 引擎，支持 macOS 上的 Linux 容器。构建器只读挂载 `server/`，用 Rust 1.90 和 Cargo.lock 编译当前源码。面板只读挂载本次编译的可执行文件，脚本、工具链以外的运行依赖和静态页面来自固定摘要的 Debian 预览镜像。用 8000 端口查看本地前端改动。后端只发布到 127.0.0.1，默认 5700，可通过 `BACK_PORT` 修改。两个进程依次优先使用启动环境、`.env.local`、`.env` 中的值。改端口后需重新运行 `pnpm start`。

- `pnpm start:back` 单独监听后端源码变化，`pnpm panel` 启动一次。首次编译期间前端 API 可能暂不可用。容器退出后保留启动日志中标明的工作树专属数据卷，重启沿用。仓库的 `data/` 不会自动导入。
- `pnpm build:back` 编译 release。Linux 已有 Cargo 时用本机工具链，产物在 `server/target/release/`。其他情况用 Docker，产物在 `.tmp/rust-dev/target/release/`。可设置 `QL_RUST_BUILD=native` 或 `docker` 选择构建与验证方式。开发服务始终使用容器构建的 debug 版本。
- `qinglong-back` 的 Vercel 项目仍要求分发旧版 `static/build`。仅在 `VERCEL=1` 且未指定原生或容器构建时，`pnpm build:back` 调用旧版编译命令。此入口不会将 Rust 二进制作为静态文件公开。
- `pnpm test:runtime` 在临时数据目录验证鉴权、环境变量及重启。运行 `pnpm benchmark:execution -- --runs=10 --output=execution-baseline.json` 验证 Rust 监护进程、日志和退出回执。原生运行要求 Python 3、Node.js 和 Bash。新基准的 CPU 包括子进程，不与旧 Node 观察器的父进程 CPU 直接对比。
## Node 历史对照

首次运行 `pnpm test:setup`，将旧版锁文件对应的依赖安装在 `.tmp/node-reference/`，不写入应用的 node_modules。之后 `pnpm test` 运行后端与前端测试。用 `npm run build:cli` 和 `npm run test:legacy-cli` 验证旧 CLI 接口与启动器，用 `pnpm benchmark:execution:legacy` 复测旧观察器。要执行单项契约测试，可设置绝对路径 `QL_SHADOW_BIN` 后运行 `pnpm test:contract --test server/tests/contracts/scheduler-contract.test.cjs`。

这些命令和旧静态托管的 `build:back:legacy` 通过 `scripts/node-reference.sh` 读取清理前的固定提交 `58171befd`，校验目录树后在临时目录使用当前已跟踪文件、示例配置和已安装的依赖。测试结束后自动删除。普通 Rust 构建与运行无需此提交。浅克隆在本地先执行 `git fetch --no-tags origin 58171befdb09be9cfb838441c9bd8c4caf77e055`。GitHub Actions 和 Vercel 缺少对象时只向临时仓库取该提交。

历史源码包含向 Rust 过渡期间的修改。正式版回切验收使用原版 2.25.0 镜像或已保留的 npm 安装，不使用测试快照。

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
- 新旧镜像的容器不能同时拥有同一卷的调度权。切换步骤和限制见[运行手册](docs/operations.md)及[镜像验收说明](acceptance/README.md)。[历史迁移清单](docs/NODE-PANEL-COVERAGE.md)记录了各阶段的验证范围。
