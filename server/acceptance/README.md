# 独立面板离线验收

本目录在实验工作树运行。所有容器指定本机 Docker Desktop 的 `desktop-linux`，禁用镜像拉取和容器网络，使用 1 核、1 GiB 内存、零额外交换空间。依赖本机已有 Python 3.10+、Node、Chrome、Playwright、项目依赖、平台匹配的基础镜像和待验收二进制。缺少任何一项时记录为阻塞。不要把已有面板卷、本机配置、凭据或生产备份传给测试。

## 合成历史库迁移

在隔离的 Linux amd64 环境中，从仓库根目录执行下列命令。参数取自已校验且已载入的配套回退镜像。CI 在 Alpine 和 Debian 上运行相同的检查。

```sh
bash server/acceptance/verify-migration.sh "$(jq -er .image rollback/image.json)"
```

测试使用镜像自带的 Node 迁移模块和 Rust 程序，在 UTC 下逐项比较四种历史修复记录，验证不一致的 Keyv 快照会使迁移回滚。夹具包含安装目录里的 `shell/preload`，不挂载已有数据卷。

## 复用已有镜像

每个镜像由一个元数据文件标识。保留 `offline-image.py` 输出的完整记录，包含镜像 ID、平台、字节数、源版本、UI 版本和二进制摘要。测试从 ID 启动并检查实际容器。结果目录必须是新目录。下列命令从项目根目录运行，变量指向已有本地文件。

```sh
a="$PWD/server/acceptance"
export QL_CHROME='/Applications/Google Chrome.app/Contents/MacOS/Google Chrome'
export QL_PLAYWRIGHT="$EXISTING_PLAYWRIGHT_MODULE"
python3 "$a/desktop.py" browser "$NODE_RECORD" "$OUT/browser-node"
python3 "$a/desktop.py" browser "$RUST_RECORD" "$OUT/browser-rust"
python3 "$a/desktop.py" diagnostics "$NODE_RECORD" "$OUT/diagnostics-node"
python3 "$a/desktop.py" diagnostics "$RUST_RECORD" "$OUT/diagnostics-rust"
python3 "$a/desktop.py" pressure "$NODE_RECORD" "$OUT/pressure-node"
python3 "$a/desktop.py" pressure "$RUST_RECORD" "$OUT/pressure-rust"
python3 "$a/desktop.py" migration "$RUST_RECORD" "$OUT/migration" --baseline "$NODE_RECORD"
python3 "$a/legacy-check.py" "$NODE_RECORD" "$RUST_RECORD" > "$OUT/legacy.tap" 2>&1
python3 "$a/idle.py" "$NODE_RECORD" "$RUST_RECORD" > "$OUT/idle.jsonl"
```

逐项执行并保存各项退出状态。出现失败时继续完成独立项目。不得对失败命令使用跳过断言的解释器参数。

- `browser` 让真实 Chrome 通过本机回环和 `docker exec` 访问面板，浏览器阻断第三方请求。测试分组切换浏览器并在内存中保留登录状态。验证初始化、未授权与错误密码、登录、变量新增编辑、JS 和 TS 执行标记、日志渲染下载、已安装 Bash 跳过安装、回环单文件订阅落盘、通知投递及审计、标题设置、退出撤权、500 投递失败和备份还原。恢复必须覆盖已改写的脚本并重新登录。只保存非凭据页面截图。
- `diagnostics` 按 `notification-contract.cjs` 的 POST JSON 约定对两种密码各注入 200 和 500，校验审计和实际请求体。无就绪指针时只请求应用升级，不执行下载。核验业务码 400、失败阶段、面板可用性。浏览器步骤通过后仍会因日志出现 AssertionError 而判整项失败。
- `pressure` 在原 `scheduler-contention.py` 两个窗口之外加测 80、128、160 并发和 4 秒、5.8 秒排他锁。每个窗口后追加 16 个读取。并发上限设为 2，同时提交 8 个阻塞任务，重提一个运行中的任务，再释放、核对每个任务的起止记录和状态，最后新跑第 9 个任务。任何锁内非成功响应都会记录为差异并使本项失败。保留 HTTP 状态和业务码，`503/None` 代表没有 JSON 业务码。
- `migration` 只挂载本轮通过随机标记创建的合成卷。先让 Node 写入，停掉基线进程，再由同一 Rust 镜像接管并冷启动第二次。核对会话、重新登录、任务、环境变量、脚本、设置和 SQLite 完整性。`legacy-check.py` 另从镜像提取并校验 ELF，在基线容器内运行仓库已有的历史数据库差分夹具。它不等于镜像入口升级。
- `idle.py` 按输入顺序串行启动空白容器，初始化、登录并等待 12 秒。记录 30 秒内 cgroup CPU 增量与两端匿名内存均值，包含容器内的 Python 采样进程。不能把匿名内存当作面板 RSS 或容器峰值。

## 隔离诊断

```sh
src="$PWD/server/src/panel/operations/system/archive.rs"
python3 "$a/unpack-check.py" "$RUST_RECORD" "$src"
python3 "$a/staged-restore.py" "$RUST_RECORD" "$src"
```

前者单独执行源码中嵌入的解包程序并验证拒绝路径。后者只用于定位故障，使用原镜像 HTTP 导出、外部运行候选解包器到合成容器的暂存目录，再调用原镜像恢复接口。它绕过上传，绝不能计入浏览器恢复通过率。

## 从已有组件离线组装

使用全新临时目录和干净的 `git archive` 快照。不要复制项目工作目录、`.env` 或数据卷。下面的 Node 和前端构建使用本机已有依赖以及基础镜像自带的 TypeScript。用 `docker --context desktop-linux image inspect` 核对基础镜像 ID 和平台。只允许已知来源的本地组件和匹配版本的二进制。

```sh
root="$PWD"
a="$root/server/acceptance"
work=$(mktemp -d)
mkdir -p "$work"/ref "$work"/candidate "$work"/ui
NODE_REF=$(git rev-parse v2.25.0^{commit})
git archive "$NODE_REF" | tar -xf - -C "$work/ref"
git archive "$DEVELOP" | tar -xf - -C "$work/ui"
git archive "$REVISION" | tar -xf - -C "$work/candidate"
cp -cR "$EXISTING_NODE_MODULES" "$work/ui/node_modules"
(cd "$work/ui" && npm_config_offline=true CI=true UMI_TELEMETRY_DISABLED=1 npm run build:front)
mkdir -p "$work/ref/static/build"
docker --context desktop-linux run --rm --network none --pull=never --platform "$PLATFORM" \
  -v "$work/ref/back:/input/back:ro" -v "$work/ref/static/build:/result" \
  --entrypoint tsc "$BASE" --noCheck --rootDir /input/back --outDir /result -p /input/back/tsconfig.json
python3 "$a/offline-image.py" --role node --source "$work/ref" --revision "$NODE_REF" \
  --base "$BASE" --ui "$work/ui/static/dist" --ui-revision "$DEVELOP" --record "$NODE_RECORD"
python3 "$a/offline-image.py" --role rust --source "$work/candidate" --revision "$REVISION" \
  --binary "$BINARY" --sha256 "$BINARY_SHA256" --base "$BASE" \
  --ui "$work/ui/static/dist" --ui-revision "$DEVELOP" --record "$RUST_RECORD"
```

`--role rust` 去掉 PM2、面板服务代码和整套 Node 面板依赖，保留脚本工具、IP 库、邮件服务表等运行所需资源。`--role historical` 专供旧监护器对照，需保留旧的异常回执处理模块和项目依赖。两种模式均要求 ELF 的 `--upgrade-probe` 返回声明的提交，并校验文件 SHA-256。探针无法证明未提交的修改已编入二进制，仍需核对构建来源。镜像通过导出、过滤和导入组装，生成时间和随机隔离标签会改变新构建的 ID。Rust 镜像会应用 server/Dockerfile.health，以 --healthcheck 直接检查面板和调度器。启动期 15 秒内每 5 秒检查，正常运行时每 30 秒检查，连续失败 3 次标为异常。原始导入镜像只作为本次构建的中间层。打包脚本不自动发布或替换任何已有镜像。

## Debian 精简镜像和逐接口验收

离线流程产出的 Rust 镜像是下列组装步骤的输入。基础镜像可能没有 `crontab`，脚本编辑器还需要绝对路径 `QL_EXPERIMENTAL_SCRIPT_TASK`。组装步骤单独联网，从 Debian 已签名的索引获取 cron 软件包，只复制普通权限的命令行程序、版权和版本信息，并准备空的 root 计划目录。不会启动 cron 守护进程。使用本机 Docker Desktop、Python 3.11 或更高版本和专用的合成数据。将 `OUT` 设置为新的验收目录，`REF` 指向已备好的 develop 临时副本，包含项目依赖和空数据目录。

```sh
a="$PWD/server/acceptance"
mkdir -p "$OUT"
python3 "$a/assemble.py" "$RUST_RECORD" "$a/Dockerfile.debian-standalone" "$OUT/final.json"
(
  cd "$REF"
  QL_DIR="$REF" QL_DATA_DIR="$REF/data" QL_PANEL_BASELINE_ROOT="$REF" \
    TS_NODE_PROJECT="$REF/back/tsconfig.json" \
    node -r ts-node/register/transpile-only "$a/../tests/contracts/route-inventory.cjs" "$OUT/routes.json"
)
for test in workflows denials; do
  python3 "$a/standalone.py" "$OUT/final.json" "$test" "$OUT/$test.json" --inventory "$OUT/routes.json"
done
for test in backpressure isolation mixed; do
  python3 "$a/standalone.py" "$OUT/final.json" "$test" "$OUT/$test.json" --memory 256
done
python3 "$a/standalone.py" "$OUT/final.json" switch "$OUT/switch.json" --bundle "$BUNDLE"
```

每一项独占一个新容器和匿名卷，结束时清理。容器内通过 HTTP 发起操作。工作流核对数据库、文件、进程、收件记录和重启后的状态。三个旧文件接口保留业务码 410。未授权测试另外统计。升级相关的四个方法还要通过切换和公网测试核对。切换测试只接受与镜像同一实验版本、附带 `.json` 校验文件的可信合成包。用活动槽位、运行时健康报告和文件摘要核实切换，以兼容 Rosetta 环境。

`backpressure` 每个请求只发一次，记录 HTTP 状态、首轮 P99 和实际持锁时间。短锁要求全部成功，9.2 秒长锁要求触发原有的 8 秒保护，随后 32 个请求全部恢复。写入 37 条任务后，另将 120 并发的不同页码、搜索、混合查询及每页 51、100、200、500 条的大页请求与串行结果逐字节比对，包含 ETag。`isolation` 只在合成卷里模拟令牌撤销，核对并发条件请求和撤销后的响应。`mixed` 在独占锁与解锁之间交替，验证读写和健康状态。

只有下列测试需要额外的公网访问。公共源测试通过面板更新 Debian 软件源索引，安装、使用并卸载测试依赖。全新镜像没有 APT 索引。官方升级测试会在容器内尝试下载和应用指定渠道的正式包。发布内容缺少原生元数据、哈希不匹配或未成功切换时，保留失败结果，禁止用合成包结果代替。

```sh
python3 "$a/standalone.py" "$OUT/final.json" sources "$OUT/sources.json" --online
for branch in develop master; do
  python3 "$a/standalone.py" "$OUT/final.json" official "$OUT/official-$branch.json" --online --branch "$branch"
done
```

### 任务列表过载和原生升级校验

独立面板仅在鉴权后合并同时存在的请求，按数据库、会话和终端隔离。两名读取者都有工作时，相同筛选和排序的相邻页共享计数及有序取数，每页至多 50 条时每组最多 8 页、100 条。每页 51 至 500 条时仅合并相邻两页，超过 500 条保留原路径。仅带页码、每页条数和搜索词的首页查询在每页不超过 12 条、词长不超过 256 字节时可共享一次计数扫描，每组最多 8 个词。批次开始读库后只接收已存在的相同搜索词。每个请求独立返回对应正文并计算 ETag，读取完成后再次核对会话。最多 512 个请求、64 组、2 个执行名额。不可合并的组超出上限或 8 秒保护触发时仍返回 503。至少 32 个列表请求同时在途时，前 2 秒内 SQLite 忙等待的单次休眠上限降至 4 毫秒。空闲时不轮询。

官方 develop 和 master 的升级包由 `deploy/docker/rust-candidate.hcl` 的 `upgrade` 目标和 `deploy/docker/Dockerfile` 的 `pack` 阶段 生成。单独导出二进制不代表平台验收通过。打包时要在对应目标镜像执行原生探针，归档后再解包核实并运行一次。发布器要求所有 11 个目标的记录都含有合规的 `rustUpgrade`，并将该字段写到索引的平台条目。旧索引仍按原有校验流程处理。索引摘要用于一致性校验，不能替代可信的发布来源。

在 `ready` 状态，`backendSha256` 保持 Node 安装器的 app.js 摘要语义，`nativeSha256` 对应候选 Rust 可执行文件。应用前重新核对暂存元数据。切换成功后，`completed.backendSha256` 和健康检查的 `build.backendSha256` 都应等于暂存的 `nativeSha256`。

## 订阅双向交接

在隔离的 x64 Docker 测试环境执行，使用原版 Node 2.25 镜像 ID 与同一流水线验收的 Rust 镜像 ID。脚本仅使用独立命名卷和回环文件源。通过强杀、未提交写事务的进程异常退出模拟崩溃，不能代替物理断电测试。

```sh
python3 server/acceptance/verify-subscription-recovery.py "$NODE_IMAGE_ID" "$RUST_IMAGE_ID"
```

覆盖旧版并发池满载、未领取订阅恢复、结果未知隔离、拒绝旧确认、阻止提前回切、单次跨期补跑以及同卷 Rust、Node、Rust 连续调度。检测失败时不要将合成数据卷替换为业务卷。
