# 非 Docker 安装与升级

3.0.0 起，面板服务由 Rust 运行。Node.js 继续运行 JS、TS 脚本及工具。新用户请按已安装的版本阅读旧版说明或 [Rust 安装](#rust-安装)。

<a id="legacy"></a>

## 旧版 Node 服务（至 2.25.x）

在空目录执行 `npm i @whyour/qinglong@2.25.0` 可安装旧版。设置 `QL_DIR` 为安装目录，`QL_DATA_DIR` 为以 `/data` 结尾的绝对持久化数据路径。
如需隔离 Python，请在启动进程的环境中显式设置 `PYTHON_VENV_DIR`（绝对路径或相对 `QL_DIR` 的路径），例如 `export PYTHON_VENV_DIR=/srv/qinglong/.venv`。未设置时保留现有 Python prefix 行为。

- `qinglong`（`shell/start.sh`）安装系统依赖和 Node 工具，并安装 Python requests，然后调用公共启动脚本。
- `npm run start:simple`（`shell/start-simplify.sh`）使用已准备的 Node、pm2、nginx、jq 等依赖，不安装系统包、全局 npm 包或 requests；显式指定的 venv 不存在时仍会创建。请先在 venv 中安装 requests 和任务所需依赖。
- 两种启动方式均保留已有 `.env`；使用 venv 时清除继承的 `PYTHONPATH`/`PYTHONUSERBASE`，依赖查询、安装和卸载使用该 venv 的 Python。

配置完成后用 `./node_modules/.bin/qinglong` 启动。该模式需具备现有启动流程所要求的 nginx 配置和 pm2 服务权限。生产环境设置变量应通过 systemd 的 `Environment` 或相应进程配置完成。已有系统 Python 依赖不自动迁移至 venv，需在 venv 中重新安装。

## Rust 安装

本候选版为 `3.0.0-rc.2`，请使用隔离数据副本验证。开发分支的 `3.0.0` 版本号更高，请勿从开发版降级。公开发布前请使用同一提交的 CI 产物，npm 的 `rc` 标签可能指向旧版。安装 CI 生成的私有多平台包时，须将 `QL_NPM_ARCHIVE` 指向匹配的本地归档。切换 npm 安装仍会拒绝降级和同版本不同内容的替换。

本候选版发布后，在全新前缀安装指定版本。Linux 的 CPU 和 libc 由安装脚本识别。npm 包固定对应的 GitHub Release 归档和校验值，安装时只下载本平台文件。网络受限时可以设置 `QL_NPM_ARCHIVE` 为同一构建的本地归档绝对路径，仍会核对长度和摘要。不要配置 `--ignore-scripts`。

**下载中断时**，请先保留原服务和数据目录。已发布的 `3.0.0-rc.1` 使用整包下载，可通过上面的 `QL_NPM_ARCHIVE` 离线安装。支持分段下载的安装器会在可写的 npm 缓存中保留已完成的分段。使用同一用户、同一缓存和相同的包版本重新执行安装命令即可续传。若服务器不支持分段，安装器会改为整包下载。

未发布的版本请使用本次 CI 的 `qinglong-npm-<commit>` 安装包和匹配的 `release-upgrades-<commit>` 归档，或直接使用 `npm-candidates-<commit>` 中对应平台的离线包。核对仓库、提交和工作流，执行 `sha256sum -c SHA256SUMS`。安装候选包时将下面的 npm 安装命令换为 `npm install --prefix "$CANDIDATE" --offline --omit=dev --no-audit --no-fund "$ARCHIVE"`，其中 ARCHIVE 指向已校验的 .tgz。

使用专用普通用户和短的、可写的独立 npm 前缀。需要 Linux、Bash、Node（遵循归档的 Node 和 libc 最低版本）、npm、Python 3（含 sqlite3）、jq、curl 和常用系统命令。脚本按需准备 pnpm、ts-node、Python 依赖及 Git 等。保留现有的绝对路径 `PNPM_HOME`、`NODE_PATH`、`PYTHON_VENV_DIR`、时区和代理配置。旧安装里的相对 venv 先改成外部绝对路径。候选包不安装系统软件，不修改主机服务。

### npm 12 安装脚本授权

npm 12 默认可能拦截青龙的 `postinstall`。即使显示添加包成功，也要检查是否存在运行时。在安装前缀目录中执行下列命令。若使用了 `--prefix "$CANDIDATE"`，先进入 `"$CANDIDATE"`。如果脚本已执行且运行时就绪，请跳过授权和重建。

```sh
npm install-scripts ls
# 核对包来源、版本和 postinstall 后，仅授权本次安装的青龙
npm install-scripts approve @whyour/qinglong
npm rebuild @whyour/qinglong --foreground-scripts
test -x node_modules/@whyour/qinglong/runtime/static/build/qinglong-runtime-shadow
```

授权记录保存在安装前缀的 `package.json`。换版本或新建前缀时需重新核对。离线安装时，重建仍需保留前面设置的 `QL_NPM_ARCHIVE`。升级前确认运行时就绪，再停服切换。

### 新装

3.0.0-rc.2 发布后，在空目录执行以下命令。数据默认保存在 `$HOME/ql/data`，如需自定义，启动前设置以 `/data` 结尾的绝对路径 `QL_DATA_DIR`，确保父目录存在。不要将数据放入 node_modules。重启、升级和回切时请使用相同用户和数据目录。

```sh
npm i @whyour/qinglong@3.0.0-rc.2
# npm 12 若拦截安装脚本，请先按上节授权并重建
./node_modules/.bin/qinglong
```

允许该包自己的 postinstall 脚本运行。安装时校验归档、平台、文件清单、构建来源和原生探针。失败请保留原安装。首次启动在包根目录初始化 `.env`。环境变量优先。未配置 JWT 密钥时保留外部数据目录中的 `.panel-jwt`，不要遗失或公开它。前台进程通过 exec 运行 Rust，使用现有反向代理和服务管理器监管该进程。支持 `npm --prefix node_modules/@whyour/qinglong run start:simple`、`ql` 和 `task`。脚本仍使用 Node、Python 和 Bash。仅接管内置计时器，外部系统 crond 需要单独迁移，禁止双开调度。

### 从已安装的 Node npm 包冷切换并回切

离线激活按上游版本的 SemVer 优先级比较，包含预发布标识，忽略构建元数据。允许同版本从 Node 切换至 Rust。两个 Rust 包上游版本相同且归档摘要不同时，无法从提交哈希证明新旧顺序，默认拒绝激活。升级请使用更高的上游版本，降级须使用原安装的匹配回退凭据。如果已通过面板在线更新，比较时同时检查实际激活的版本，回切时核对原目录的激活记录。新前缀不得包含已激活的在线更新。保留新目录中的 `.previous.json`。工具会核对两个安装目录、数据目录、包清单和后端入口的摘要。不要在原目录重装，即使版本号相同。版本检查失败不会复制配置、写入回退凭据或切换 current。

1. 按以下示例把新包装到全新前缀，**不要启动**。保留原服务的 `QL_DATA_DIR` 并显式导出，切换工具不会猜测旧数据目录。

```sh
export HOME_QL="$HOME/ql"
export QL_DATA_DIR="/srv/qinglong/data"  # 换成原有外部数据目录
CANDIDATE="$HOME_QL/r1"
npm install --prefix "$CANDIDATE" @whyour/qinglong@3.0.0-rc.2
NEW="$CANDIDATE/node_modules/@whyour/qinglong"
test -x "$NEW/runtime/static/build/qinglong-runtime-shadow"
```

记录原有服务命令和环境。停止提交，等任务、订阅和依赖队列完成，停止旧服务及其自动重启，排除其他主机和外部调度。独占并备份完整的外部数据目录、旧 `.env`、密钥和脚本依赖。切换工具检查本机可见的进程与数据库状态，不能代替停服。

2. 用 `current` 符号链接保存实际软件包根目录。首次从旧安装切换时创建此链接。每次启动前从链接解析真实路径，重设 `QL_DIR` 和 `PATH`，避免指向其他版本。仅对首次停服接管设置 `QL_RUST_NODE_TAKEOVER=offline`，普通重启去掉该变量。

```sh
# OLD 为原有 @whyour/qinglong 包目录，不是 npm 前缀
CURRENT="$HOME_QL/current"
ln -s "$OLD" "$CURRENT"
python3 -I "$NEW/switch.py" activate "$CURRENT"
export QL_DIR="$(readlink -f "$CURRENT")"
export PATH="$CANDIDATE/node_modules/.bin:$PATH"
QL_RUST_NODE_TAKEOVER=offline "$QL_DIR/shell/start.sh"
```

3. 检查 `/api/health` 中的版本和提交，核对登录、任务、环境变量及脚本。旧版 2.24 未带默认 TypeScript 项目，保留脚本目录已有的 `tsconfig.json`。旧版未显式设置 JWT 密钥时需要重新登录。跨版本使用同一外部数据库，启动可能新增表、字段并迁移执行历史。切换链接不会恢复旧数据库快照。
4. 回切时先停止新请求、自动重启和 Rust 前台服务，确认数据目录独占。用实际运行过的 Rust 包排空，成功后再切回记录中的原安装。

```sh
"$NEW/shell/start.sh" drain &&
  python3 -I "$NEW/switch.py" rollback "$CURRENT"
```

5. 确认链接已指向原包，恢复原服务的 `QL_DIR`、`PATH` 和启动方式。禁止绕过排空直接启动 Node，旧版本无法消费 Rust 队列。遇到处理中或未确认的任务、数据库占用、配置差异、未完成恢复等情况，先核对并在原运行时恢复。失败时不要删除锁、清空队列或并行启动两个面板。首次迁移未完成且无法排空时，保留现场并在独立目录核对停服备份，再决定是否从备份恢复。回切后重新升级须再次停服并显式接管。

### 构建与复测

在干净工作树使用已校验的 Rust 平台升级归档、同名 `.json` 及来自可信 CI 的固定 SHA-256。打包机不运行目标架构二进制。

```sh
npm --prefix cli ci --include=dev
npm --prefix cli run build
node scripts/npm-panel/pack.cjs "$BUNDLE" "$PINNED_SHA256" "$OUTPUT"
```

在隔离的临时 Linux 环境用 npm 分别安装历史包和候选包到两个干净前缀，均启用安装脚本。不要使用生产前缀或真实数据。测试占用回环端口 15990 和 15991，直接运行旧包的生产入口 `static/build/app.js`，无需启动系统 PM2 或 nginx。每个旧版本单独运行一次。

```sh
QL_NPM_TEST_ISOLATED=1 python3 test/npm-panel/acceptance.py "$LEGACY_PREFIX" "$CANDIDATE"
```
