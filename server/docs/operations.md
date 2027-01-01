# Rust 面板实验

## 旧卷切换前的只读检查

先停止原面板、自动重启和外部调度源，备份完整数据卷。使用待切换的镜像摘要和已有数据目录。此命令仅针对已有面板，在临时目录复制数据库后检查 SQLite、试跑迁移并校验账户快照。临时空间需容纳两库和迁移日志。它不会启动调度或修复原卷，也不能代替交接排空。

```sh
docker run --rm --network none --mount "type=bind,src=$DATA,dst=/input,readonly" \
  --entrypoint /ql/bin/qinglong-server "$IMAGE" --preflight-volume /input
```

仅当整个 `keyv.sqlite` 文件缺失、没有残留缓存日志且主库有唯一已初始化账号时，预检在副本上模拟重建。正式启动会从主库恢复账号并撤销旧登录会话，需重新登录。已有缓存为空、快照缺失或不一致时仍拒绝接管。遇到凭据冲突或日志未结清时，先用原版本核实并恢复一致备份。不要删除日志、重置密码或拼接不同时间的库。如旧卷丢失主库，请从备份恢复，不要当作新卷启动。

排空及未获调度权的实例不会启动 Bot 和 extra.sh。正常容器启动在取得调度权后消费一次启动标记。依赖清理只接受当前版本的卷内标准目录。自定义 Python 前缀和虚拟环境需要单独管理。内置 system 应用支持读取 /open/system/config 和设置 /open/system/config/cron-concurrency，普通应用仍不能调用这两项。

手动调试使用数据卷内 .rust-editor 的硬链接标识临时脚本。进程中断后再次调试同一脚本时，只有锁已释放且两个文件仍为同一 inode 才会回收。用户文件、旧版无标记残留以及独立挂载 scripts 导致无法创建硬链接的情况需要先确认任务已结束，再手工备份和移走冲突文件。不会自动重放调试脚本。

从仓库根目录构建，使用已建表的实验数据库和同目录的 `keyv.sqlite`。

```sh
cargo build --release --locked --manifest-path server/Cargo.toml
```

## 构建、升级与迁移

- 默认 Alpine 开发镜像为 `whyour/qinglong:develop`，Debian 为 `debian-dev`。正式通道使用 `latest` 和 `debian`，并保留版本号标签。两种系统默认带 Python 3.12。Python 3.11 兼容镜像仅在正式通道构建，开发通道不提供 `-311` 标签。发布目标为 Docker Hub 和 GHCR。这是发布配置，首次上线前请以实际仓库摘要为准。
- 应用升级不切换 Python。保留原 3.11 依赖时选用兼容镜像。3.12 使用 `dep_cache/python3.12`，3.11 使用 `dep_cache/python3`。跨小版本需按清单重新安装依赖，尤其是二进制扩展。Node.js 和 pnpm 继续用于用户脚本。
- 旧版 Node 安装迁移到 Rust 需要更换镜像并核对数据卷。Rust 的 GitHub 升级指针为 `upgrade-rust-develop/latest.json` 和 `upgrade-rust-master/latest.json`，正式版本包在 `upgrade-rust-v<版本>`。单独的静态快照分支为 `rust-develop` 和 `rust-master`。保留原 Node 索引、静态分支、仓库安装入口及已发布的 npm 包，不向旧客户端投递原生包。远程 CLI 独立打包。
- PR 与候选分支只读验证。带预发布后缀的版本只构建验收产物，不能推进公开镜像和升级索引。已安装标记为 `3.0.0` 的开发版时，请勿降级到 `3.0.0-rc.0`。使用隔离副本验证 2.25.0 到 RC 的迁移。官方仓库的 develop 和 master 分支推送稳定版本号并通过全部测试后，复核来源提交与镜像清单（develop 11 份，master 22 份），按摘要组装各平台镜像，再发布静态快照和 11 个原生包。只有上传校验通过且分支头仍相同才能推进相应索引。手动工作流支持只验证或单独同步已有静态分支，不会推进镜像标签。
- 跨版本验证优先选同一分支成功的 push，其次检查 develop 和 master。生产分支不自动选取任意实验分支。首轮允许固定的已验收的正式候选运行 51402976415，要求每个工件的剩余有效期均超过 3 小时。仅接受本仓库其他提交且 11 个目标完整的基线，短期镜像过期后优先使用最长保留 90 天的精简基线。若全部过期，维护者可以通过仓库变量 `QL_BASELINE_RUN` 指定已独立验收、有完整工件的成功构建号。基线缺失时中止发布，不得用当前提交与自身对照。

### Rust 预览镜像与启动检查

- 官方原生升级包直连遇到传输停滞时，下载器最多切换一次，使用 GitHub Release API 查找同一发布标签、文件名、大小和 SHA-256 的包。只复用已验证的分段范围和原有截止时间，整包校验通过后才会安装。HTTP 拒绝、证书错误或内容不符均中止。自定义源不切换。已分发的旧下载器不具备此能力，直连不可用时请使用校验过的文件包或切换镜像。
- 预览镜像为 `rust`、`debian-rust` 及相应的 `-311` 标签。并发检查共享一次在途查询。仅当预览索引直连发生指定的网络传输错误时，面板才从 GitHub API 查询 `whyour/qinglong` 的 `upgrade-rust-preview`，校验 `latest.json` 的来源、大小和 SHA-256。证书错误、HTTP 拒绝、内容校验失败时请检查网络或发布状态。不会转入其他分支，也不会使用上次的查询结果。
- 默认监听 `::`，系统不支持时回落到 IPv4。设置 `BIND_HOST` 可指定本机地址或主机名，健康探针使用同一配置。主机名无法解析或没有可绑定的地址时启动失败。离线排空只监听 IPv4 回环地址。
- Cron 月份支持英文缩写及范围，例如 `JUL` 和 `JUN-AUG`。订阅间隔允许不小于 1 的小数，按所选单位换算后舍去不足 1 毫秒的部分。使用私钥订阅前，请先独立核对主机指纹并将主机公钥写入运行用户的 `known_hosts`。
- 启动时优先采用已保存的有效时区，其次采用容器 `TZ`，缺省为 `Asia/Shanghai`。保存不同时区后，请排空运行中的任务再重启面板，使调度器和新任务使用同一时区。重建容器后，面板根据保存的全局 SSH 密钥重建身份文件和 `Include`，保留已有 SSH 配置和主机校验策略。演示模式跳过密钥恢复。
- 系统日志中的 `panel-YYYY-MM-DD-NNNNN.log` 记录面板启停、设置保存和部分恢复或升级检查异常。按本地日期和单文件 20 MiB 轮转，保留七天。自动轮转只清理面板自己命名的日志。
- 首次使用旧数据卷前请整卷备份。启动时，若旧的 `/ql/scripts`、`/ql/log`、`/ql/config` 或 `/ql/db` 文件已不存在，且 `data` 中有对应文件，面板会更新空闲任务命令中的独立绝对路径参数。不会移动文件。请手工核对含 Shell 表达式、路径冲突或仍在执行和排队的任务。切回旧镜像时，已写入数据库的路径会保留。

## 独立容器入口

本分支镜像由 Rust 直接启动。没有混合运行或切回 Node 的环境开关。仓库中的旧脚本和旧实验记录仅供历史对照。

1. 切换前先排空任务，停止旧容器及自动重启、外部调度源，确认数据卷独占，保存数据、配置、密钥和系统计划的一致备份。
2. 在新容器复用原来的 `/ql/data`、时区、端口、基路径及显式设置的 `JWT_SECRET`。没有显式密钥时新镜像会在卷内保存随机密钥，旧登录会话可能需要重新登录。备份该卷时保护好密钥。
3. 直接回切前排空任务，停止 Rust 容器，确认没有其他写入者，以原版镜像和同一卷独占启动。先核对调度、历史记录和外部副作用。不能根据丢失的回执推断外部操作未发生。历史版本限制和异常退出处理见下文。

- 新空卷用 `panel_schema.sql` 创建 develop 的表及迁移记录。已有数据卷要求保留核心业务表、账户和 Keyv 快照，SQLite 使用回滚日志。独立面板和备份恢复共用迁移事务，按 develop 的清单补列、迁移退出冲突、修复历史统计和环境标签。对已清理的统计日期保留空缺。账户快照不一致、缺失、带过期时间，或已登记迁移却丢失关键执行记录表时回滚并拒绝启动。升级前仍需备份整卷，回退不会移除新增列或撤销已提交的数据修复。不支持从任意旧版本直接升级。

### Node 异常退出后的离线接管

仅在独立面板离线接管原版 Node 数据卷时使用，包括回切后再次接管。正常切换应排空任务。发现未结算的 Node 任务时，默认拒绝接管。共享卷、其他主机仍能写入、旧容器可能自动重启或外部调度器仍在运行时，禁止启用离线接管。进程标识只能在当前 PID 命名空间辅助检查，无法证明另一台机器已经停机。

1. 停止旧容器及其自动重启和外部调度源，确认数据卷独占，保存可恢复的一致副本。保留密钥、时区和原任务环境。仅在本次冷启动传入 `QL_RUST_NODE_TAKEOVER=offline`。
2. 候选任务和接管记录在同一个 SQLite 事务中校验并转移。已受理的手动、开机、定时和补偿任务沿用触发 ID。排队任务需有匹配的提交快照或原计划时间，仍受单实例、停用及最大等待规则限制。遇到冲突、未识别的来源、停止请求、无法核验的进程身份或排队任务已有执行证据时，拒绝整批转移。
3. 已运行的任务按退出回执结算。只有可信的未启动证明才能让它再次排队。命令可能已产生外部副作用却缺少退出证据时，保留 `unknown` 并按触发 ID 对账。不要自动补跑。核实调度和执行记录后移除接管开关。
4. 回切使用原版 Node 镜像。按下节的离线步骤交还调度权。无法确认原所有者已停机时保持隔离。不要手工清除所有权标记。

### 有积压或外部计划时换回原版 Node 镜像

2.25 对照镜像在重启时会重建整个系统计划，并可能并发恢复同一任务的多个时间点。有已受理积压时也应使用本节的离线排空流程。Alpine 系统调度有手工计划时须同时保留原来的 `/etc/crontabs` 命名卷。只换镜像会让原 Node 覆盖外部条目。备份数据库不能单独恢复系统计划。

需要保留外部计划时，环境文件中显式设置 `QL_SCHEDULER=system`。通过以下命令指定原系统卷和数据卷。不要使用空卷或其他面板的计划卷。

```sh
QL_HANDOFF_CRONTABS="$CRONTABS_VOLUME" \
  bash server/tools/legacy-handoff.sh "$RUST_ID" "$NODE_ID" "$VOLUME" "$ENV_FILE" "$NAME"
```

脚本在排空前核对两个卷和 BusyBox 命令路径，将仓库的 `legacy-crontab.py` 只读挂载到原 Node 容器。首次发布和每次重新生成计划都从 root 持有的原文件提取外部条目，并与交接记录逐字节核对。遇到未知修改、缺卷、目录不安全或发布结果不符时停止，保留现场核查。保护期间允许查询 `crontab -l` 和面板发布，其他直接改写操作会被拒绝。请勿替换或删除挂载的工具文件。同一容器再次启动时核对容器内首次交接凭据、原调度锁文件和无积压状态。不要将 /run 作为共享卷。该路径仅适用于已验收的 Alpine root 镜像和独占命名卷。另行编排的外部调度源不能同时消费这些计划。

#### 2.23.0 和 2.24.0 以及无需外部计划的回切

旧版会重置排队状态，不能直接消费 Rust 持久队列。正常切换先停止提交并等待执行结束。如果 Rust 已异常退出，使用以下离线交接流程。**先停止原容器及自动重启和其他调度源，确认数据卷独占，备份完整数据卷、配置和密钥。** 禁止在共享卷或滚动更新中使用。

在 Docker 主机上从仓库根目录执行。此脚本用于已有的本地 Docker 命名卷，参数依次为含本轮修复的 Rust 镜像完整 ID、旧版镜像完整 ID、卷名、共用环境文件和未使用的容器名。两个镜像都须在本地。环境文件保留 JWT_SECRET、TZ、QL_SCHEDULER、端口配置和脚本所需环境，使用默认 /ql/data 路径，去掉 QL_RUST_* 实验开关。确保旧容器能读取本仓库的检查脚本。

```sh
QL_HANDOFF_NETWORK=none QL_HANDOFF_CPUS=1 QL_HANDOFF_MEMORY=1g \
  bash server/tools/legacy-handoff.sh "$RUST_ID" "$NODE_ID" "$VOLUME" "$ENV_FILE" "$NAME"
```

- 这是无网验收示例。实际排空会运行用户命令，必须保留其运行环境。脚本默认使用 bridge 网络，不发布端口。可用 QL_HANDOFF_NETWORK 指定已有网络、QL_HANDOFF_PUBLISH 指定旧面板端口映射。特殊挂载、网络或权限请在原部署编排中使用下面的两个阶段。不要把需要联网的任务放进断网环境执行。
- 第一步只在原 Rust 镜像中设置 `QL_RUST_NODE_TAKEOVER=offline` 和 `QL_RUST_LEGACY_DRAIN=1`，使用原入口。调度器会先核对所有权和退出回执，按原触发 ID、并发、单实例和排队过期规则处理已受理的任务。只监听回环地址供脚本回调。不会启动 crond、创建新的开机或补跑任务。交接期间未受理的新时间点遵循停机语义。等待期间不要再提交任务。待处理的依赖、订阅、停止请求或不兼容的定时扩展需先用正常 Rust 环境处理。
- 第二步在第一步成功退出后，原版镜像只读挂载 `server/tools/legacy-node-entry.py` 到 `/opt/ql-legacy-gate.py`，入口为 `python3 -I /opt/ql-legacy-gate.py`。脚本核对调度权已交还、无未完成工作和租约，才会执行原版入口。检查只在启动前持锁，不能阻止其他主机稍后写入。切换脚本输出容器 ID，等待健康检查通过才返回成功。失败时先核对容器和日志，禁止直接并启 Rust。旧容器默认不自动重启。
- 如果已经绕过检查，先停止旧版并独占卷，再用正常 Rust 离线接管。令牌和快照一致且无启动证据的已受理任务才可恢复。不能通过删除所有权标记或手工清空队列来解除拒绝。对没有新账本的旧版残留 PID，只有单实例运行记录唯一且匹配、进程已消失、无冲突时才释放占用并记为 `unknown/restart`。

### 核对中断任务

优先使用自动回执恢复。下列命令使用本轮 Rust 二进制在 Linux 上执行。第一条只读列出可供核对的 `unknown/restart` 记录，不包含命令或日志内容。第二条仅在确认原容器已停止、独占数据卷且已备份后使用。**必须有能对应到这次具体执行的独立退出证据。** 仅有开始日志、进程消失、观察到中断的时间或外部请求已发送，均不足以确定退出码。证据不足时保留未知状态，不重放命令。

```sh
"$QL_RUST_BIN" --interrupted "$DB"
QL_RUST_NODE_TAKEOVER=offline "$QL_RUST_BIN" --interrupted "$DB" resolve \
  "$TRIGGER_ID" "$INSTANCE_ID" "$START_MS" "$EXIT_CODE" "$END_MS" "$EVIDENCE_REF"
```

- DB 为面板 database.sqlite 绝对路径。前三个执行标识来自列表中的 trigger、instance 和 startedMs。退出码为 0 到 255。END_MS 为证据中的 Unix 毫秒时间，须在启动和观察到中断之间。EVIDENCE_REF 为可追溯的非敏感凭证编号，限 1 至 128 个字母、数字或 `-_.:/`。程序检查绑定关系和时间边界，无法代替操作者核实外部凭证的真实性。
- 有未处理回执、停止请求、活跃所有者或矛盾证据时拒绝人工结算。通过后同一事务更新执行、实例和统计，在 RustCronResolutions 记录核对依据。相同决定重复执行不会重复计数。相反的决定会被拒绝。若后续收到冲突的可信回执，保留审计记录并按回执冲突逻辑撤销统计，重新核对。

使用完整本地镜像 ID 在隔离 Docker 主机复测。脚本只使用新建的临时卷与无网容器。分别用两个历史版本替换 NODE_ID。

```sh
python3 server/acceptance/verify-handback.py "$NODE_ID" "$RUST_ID" node
python3 server/acceptance/verify-handback.py "$NODE_ID" "$RUST_ID" system
python3 server/acceptance/verify-interrupted.py "$RUST_ID"
```

### Alpine 系统定时任务跨分钟验收

使用含本分支脚本的 Alpine Node 镜像。独立测试在临时目录启动 BusyBox crond，模拟首个请求阻塞 73 秒并拒绝第二次请求，检查两次提交、一次执行和原始退出码。实际执行仍由调度器检查全局并发和单实例。既有官方镜像内的脚本不随本分支改变。

```sh
docker run --rm --network=none --pull=never --entrypoint /bin/bash -i \
  -e QL_ACCEPTANCE=ql-small-busybox "$PATCHED_NODE_ID" -s \
  < server/acceptance/verify-busybox.sh
```

### 直接换回未修改的 develop 镜像（隔离验收）

直接回切仅用于已排空且无外部系统计划的卷。仅针对已验证的 develop 表结构和启动流程。先停旧实例、禁用自动重启，确认数据卷独占，再在同一个卷上启动另一镜像。两端保持相同的密钥、时区和调度模式。保留切换前的一致备份。正常切换优先排空任务。

- 独立 Rust 在接收首个任务前安装 `cold_node.sql`。系统模式等待原 Node 确认最新系统计划，内置模式等待计划切换记录。原 Node 重新发布后，Rust 只接收能与当前数据库逐条匹配的托管命令。遇到手工改写的命令或未知外部条目，停止并核对计划。
- 手动任务沿用提交快照。可由 BusyBox 执行的排队任务逐个保留原触发 ID 和任务版本，旧镜像领取并发名额时才绑定队列令牌。内置定时任务交给原版恢复流程。已受理的排队时间点与停机补跑策略分别处理，`catchup_seconds=0` 不丢弃已受理的工作。
- 缺少可信退出回执的运行中任务保留 `unknown/restart`，释放对应占用，按触发 ID、日志及业务结果核对。不要自动重放。停止请求未完成、退出凭据待处理、扩展计划或依赖与订阅队列未清空时，先恢复 Rust 核对并排空。原版镜像无法识别全部 Rust 状态。
- 独立面板持有数据卷锁、应用初始化锁和调度锁。Linux 文件租约用于探测已打开的数据库。仅支持单机独占卷。旧镜像可能仍在初始化，不能把健康检查失败当成对方已退出。禁止依赖锁来支持滚动更新、跨主机共享卷或并行写入。
- 用两个镜像的完整本地 ID 在隔离 Docker 环境执行以下命令。脚本仅使用临时数据卷和无网容器。将 `system` 换为 `node` 可验证内置调度。`--direct` 在强杀 Rust 后直接启动旧版。`--backlog` 还在强杀前占满并发名额，跨两个真实分钟积压任务并核对回切前后的 ID、计划时间和脚本启动数。加测双实例时使用 `--overlap`，它会在本次合成卷上分别验证旧版先启动和 Rust 先启动的情形。

```sh
python3 server/acceptance/verify-legacy.py "$NODE_ID" "$RUST_ID" system --direct
python3 server/acceptance/verify-legacy.py "$NODE_ID" "$RUST_ID" system --backlog
python3 server/acceptance/verify-legacy.py "$NODE_ID" "$RUST_ID" system --overlap
```

验收延迟信号、未及时到达的信号、双名额排空和外部计划时使用以下命令。最后一条要求候选目录包含流水线生成的 image.json，SOURCE_COMMIT 取同一工件的完整提交号。

```sh
python3 server/acceptance/verify-legacy.py "$NODE_ID" "$RUST_ID" system --late-pulse --drain
python3 server/acceptance/verify-legacy.py "$NODE_ID" "$RUST_ID" system --missing-pulse --drain
python3 server/acceptance/verify-legacy.py "$NODE_ID" "$RUST_ID" node --drain
python3 server/acceptance/verify-legacy.py "$NODE_ID" "$RUST_ID" system --drain
TARGET_NAME=x64-musl SOURCE_COMMIT="$SHA" python3 server/acceptance/verify-crond.py "$CANDIDATE_DIR" "$NODE_ID"
```

BusyBox 日历在当分钟内等待信号，超过原定 2.5 秒使用日历登记并保留 recovery 来源。仍在同次启动内的这一类排队记录不会阻止下一分钟入队。历史恢复、跨分钟停顿、等待上限和实际启动时的单实例判断继续生效。离线排空仅串行处理同一单实例任务的已受理时间点，保留每条记录的原期限。停机期间尚未受理的时间点继续遵循补跑设置。

新接管的卷默认保留 Node 手动执行 `@once` 后缀的行为。启用过 `QL_RUST_ONCE_AT=1` 或缺少模式记录的旧卷，仍会在有未消费的定时扩展时拒绝回退。

## 历史实验记录

以下为早期测试记录。混合模式、配套回退容器和旧实验开关均不适用于当前镜像。

### 升级启动延迟和并发稳定性

Linux 独立面板在提交运行租约和进程身份后才发送启动许可。原生监护进程使用同一个 Unix 套接字接收许可、返回启动时间，父进程关闭写端后才检查许可内容。保留旧版授权管道和文件描述符 3 的兼容测试。监护进程收到完整授权后才启动命令，继续收养后代、转发日志并发布兼容的摘要文件名与 JSON 回执。冷启动在执行候选程序前重新校验磁盘文件，执行后核对活动文件与当前进程的设备号、inode 和摘要。健康接口复用本进程的可执行文件摘要。独立面板的常规数据库读操作仍共享 4 个执行名额，忙时最多允许 256 个读操作等待。排队和主库等锁共享 8 秒预算，超限返回 503。等待不占用连接或阻塞线程。仅独立 HTTP 入口增加一个 Tokio 工作线程处理网络和子进程通知，调度器仍由主线程持有。队满、等待超时和通道关闭按原因分别计数，在次数为 2 的幂时记录日志。读操作遇到 SQLite 忙或锁超时会返回 503，其他数据库错误仍返回 500。

在 Linux 独立模式下，调度器先取得数据库计时器锁。对支持目录锁和扩展属性的已知本地文件系统，Rust 在空租约目录上持有独占锁，并标记该目录。异常重启仅在标记匹配、内核锁已释放、目录身份未变且仍为空时立即续租。Node 和未标记的旧版租约保留原来的 30 秒过期规则。回退到 Node 前仍须按交接流程排空任务。

健康检查在调度循环、结算和派发之间处理队首连续探针，每次最多 8 条，逐条检查租约、就绪状态和数据库，不缓存成功结果。独立面板收到单个任务的手动启动请求后，可继续接收队首已有的不同任务，空队列最多 6 个，有等待者时最多 4 个，经过 10 毫秒后不再追加。不为凑满批次等待。每次提交都独立复核权限、提交事务和回复。遇到重复 ID、批量请求或其他操作就结束本批，沿用单实例和全局并发规则。

日志目录已知的简单定时命令和可完整解析的字面量任务在绑定租约时也绑定日志文件名。动态命令、旧版空目录记录、特殊日志路径和 ql 命令沿用原来的回调。回执发布尝试取得数据库目录共享锁，最多等待 40 毫秒。收集器仍在事务提交前检查回执集合。若集合变化，先回滚并释放目录锁，再分别等待 2、4 毫秒后重新收集，总共最多尝试三次。前 8 次重新收集和后续次数为 2 的幂时记录 receipt rescan。scheduler retry 表示错误已交给外层调度器处理。提交失败不会在内层重试。持久冲突与其他错误仍进入原有的异常处理流程。多项任务同时完成时，调度器会先取出已经结束的监督进程，再统一结算。

在下文的独立平台包夹具中，给每组新建目录并使用同一目标包。示例对照和长测使用 1 核、256 MiB、禁用 swap、禁用容器外网。负载进程在冷重启时退出，原来的 6 秒重载任务继续执行。

```sh
QL_TEST_NATIVE_ONLY=absent QL_TEST_LOAD_MIB=72 QL_TEST_RESTARTS=6 \
  QL_TEST_SOAK_SECONDS=1800 python3 server/tools/measure-upgrade.py 256 start target
```

- 省略 `QL_TEST_SOAK_SECONDS` 可单独跑升级对照。每个时间戳按 Unix 毫秒记录。`bundle256.json` 的 `slots` 依次为计划、入队、取得执行资格、启动 Bash、完成时间和来源。`scriptMs` 单独记录计划到脚本首行的延迟。按 `stageAt` 和 `applyAt` 分离正常升级与破坏性输入测试。返程使用目标包的安装器。
- `QL_TEST_RESTARTS` 在最后一次普通重启前追加 1 到 100 次容器重启，目标为到点前 200 毫秒发出请求。`restarts.json` 记录 Docker、监听和实际调度时间。监听时间来自容器日志，不代表全部服务已经就绪。测试不会清空宿主页缓存。
- 长测时长按秒设置，为 6 的倍数且在 60 到 14400 之间。在回切后运行监督进程协议测试，再持续发起 16 路并发请求。每 6 秒同时触发 24 个带 SHA-256 校验的任务和 1 个重载任务，并发上限 8。按完整时间窗口核对首末批次、每个计划时间、实际启动和退出记录、日志文件及对应的实例、SQLite 完整性、内存事件与进程身份。HTTP 请求失败不重试。`soak.json` 包括同一 cgroup 中的测试客户端和任务资源，PID 1 的 RSS 单独记录。独立测试卷用完后清理。

锁竞争测试使用单独的空白容器，限制 1 CPU、256 MiB、无交换空间，独立启动并设置 `QL_TEST_NATIVE_ONLY=absent`，使用 `/panel/` 前缀和 `isolated` 测试账号。登录后将测试会话写入 `/ql/data/session`，执行 `python3 scheduler-contention.py`。脚本要求没有任务，检查写事务和回执收集期间能否读列表，再故意持有独占锁并发起 48 路和 16 路请求。分别记录已进入 SQLite 和尚在排队的失败，解锁后重查健康与身份，并检查一次结算、无残留租约和数据库完整性。故障注入独立统计，禁用生产数据卷。

在 Linux x86_64 的 dev 宿主机上，另用 `scheduler-observe.py sample 目录` 采样回滚日志模式下主数据库的写锁。每轮新建独立目录，容器数据挂在该目录的 `data` 下。采样器每隔约 5 毫秒用 `F_GETLK` 查询 SQLite 的 RESERVED 字节，不获取锁。测试结束后把 `data/soak.json` 复制到该目录，创建空文件 `done`，等采样进程退出，再运行 `scheduler-observe.py report 目录`。报告按长测首尾时间筛选，每分钟列出持锁样本占比。该指标无法给出精确的事务次数、单笔事务时长或读取阻塞时长。

独立面板在 4 个读名额内借用只读连接，最多保留 4 个空闲连接。每次仍查询数据库，文件替换、查询失败或未退出事务时不复用原连接。调度器在运行租约提交后逐个核对启动许可，随后按每批最多 64 条合并写入命令启动时间。并发时首次收到时间戳后用 4 毫秒收集相邻回报，完成、停止、探针与定时器均能打断收集。结算之前仍会排空回报。独立调度连接使用 TRUNCATE 回滚日志，保留 EXTRA 同步等级。新任务或结算触发派发时，直接在写事务中复核进程身份，省去事务前的重复探测。队列有等待者时按原 100 毫秒间隔复查，新增任务、到期、取消和完成直接触发检查。

独立 HTTP 面板的 Tokio 阻塞线程上限按可用核数的 4 倍设置，最少 8 条、最多 32 条。任务执行上限仍由面板的任务并发设置决定。Linux glibc 下，1 至 2 核时在创建运行时前尝试将大块分配的 mmap 阈值固定为 128 KiB，每核使用最多两个分配区，避免连续登录后保留大块 scrypt 工作区。设置了 `MALLOC_*`、`GLIBC_TUNABLES` 或 `LD_PRELOAD` 时沿用外部策略。设置只在面板进程中生效，密码参数和子进程环境不变。

对比面板内存时，区分初始化并登录、重启后复用已有会话两种起点。每轮使用独立数据目录和同一份任务脚本。记录初始化前、初始化后、登录后、重启后的 `/proc/1/status`，再启动负载。压测报告按分钟记录面板的匿名页、文件映射页和线程总数，另列进程生命周期峰值 `highWaterKiB`。它包括登录等准备阶段，`maxRssKiB` 只取压测窗口内的采样峰值。容器的匿名内存和 CPU 还包括任务与请求客户端。

任务列表在同一 SQLite 读事务内完成计数和分页。无筛选且默认排序、每页至多 100 条的请求先复制当前页的列，释放读锁后再解析 JSON 和日期。独立面板的主库只读连接遇到写锁时按 1、2、4、8 毫秒退避，持续 250 毫秒后单次最多 32 毫秒。每个读操作从申请名额起计算 8 秒的等待预算，不重放业务查询。手动提交复用固定 SQL 和只读连接，仍在写入前、提交前分别读取当前凭据。默认排序且结果超过四页时，先排任务 ID，再读取当前页完整列，按同一顺序返回。仅复用固定形状的预编译语句，状态、总数和下一次运行时间仍按请求计算。未分页时直接用返回行数作为总数。

### 独立入口回归与验收

在 env-access dev 的独立 `/tmp/ql-rustpanel.*` 目录使用无网络、无额外 swap、单核的测试容器。准备 `build/release`、`deploy/docker/docker-entrypoint.sh`、`server` 和含 UI 的 dev 镜像。另准备 develop 入口 `develop.sh`、编译的 develop 后端 `old-panel`、实验分支后端 `compiled` 与 `extra/node_modules`。以下两个脚本各自创建一次性数据卷，退出后清理容器。记录结果后清理测试目录。

```sh
export QL_DEV_FIXTURE="$PWD"
for mem in 512 1024; do
  bash server/tools/standalone-panel.sh "$mem"
  bash server/tools/standalone-upgrade.sh "$mem"
done
```

前者拦截 PATH 中的 node 和 pm2，检查 PID 1、前端前缀、缓存、gzip、鉴权、健康、强杀后补跑、退出结算及快照冲突拒绝启动。后者在同一卷上经过 develop、Rust、显式回退和正常 Node 重启，核对会话、配置、任务、订阅、撤销、交接表清理和 SQLite 完整性。

在上述规格的测试容器内，沿用下文差分套件的 develop 参考目录、测试依赖、模拟通知及 TLS 环境。每档在单独目录保存观测文件。`QL_TEST_MEMORY` 的值与容器上限一致，单位 MiB。先生成默认清单，再逐套运行实际原生调度测试。最后合并证据并按方法和路径检查余下 96 条。测试中的 Node 是参考服务和测试驱动。独立启动另由上述脚本验证。

```sh
set -eu
export QL_TEST_MEMORY=512
out=$(mktemp -d)
export QL_DEFAULT_REPORT="$out/default.json"
export QL_STANDALONE_REPORT="$out/standalone.json"
TZ=UTC node -r ts-node/register/transpile-only server/tests/contracts/migration-contract.cjs
node server/tests/contracts/migration-gate.cjs "$QL_DEFAULT_REPORT"
for suite in views events plans control; do
  prefix="$out/$suite$QL_TEST_MEMORY"
  QL_CRON_OBSERVATIONS="$prefix.routes" node -r ts-node/register/transpile-only \
    "server/tests/contracts/$suite-contract.test.cjs" > "$prefix.log" 2>&1
done
# 使用下文系统管理小节的容器、回环 TLS 和环境设置
# 先在同一规格下运行原生升级专项，将生成的 JSON 挂载到容器
export QL_RELEASE_REPORT="/work/release$QL_TEST_MEMORY.json"
export QL_REQUIRE_STANDALONE=1
QL_OFFLINE_SYSTEM_TEST=1 node -r ts-node/register/transpile-only server/tests/contracts/standalone-contract.test.cjs
```

检查脚本通过仅表示观测符合当前清单。设置 `QL_REQUIRE_STANDALONE=1` 后，脚本先写报告，有任何局部覆盖、缺少专项证据或未实现的接口就失败。默认 `migration-gate.cjs --require-native` 的严格判定保持独立。分类和边界见[替换清单](NODE-PANEL-COVERAGE.md)。

### 系统管理

只在独立实验入口启用。以下测试改写容器的时区、SSH 配置和包管理器设置。使用 env-access dev 的一次性 Debian 容器，关闭外网，禁止挂载真实配置、密钥和数据卷。完整差分及系统专项需要为 `qn.whyour.cn` 生成带 DNS SAN 的临时证书，将其映射至容器回环地址。证书和私钥分别放在 `/work/version-tls/server.crt` 和 `/work/version-tls/server.key`。设置 `NODE_EXTRA_CA_CERTS` 与 `CURL_CA_BUNDLE` 指向该证书。不要跳过证书校验。每个测试使用新容器，沿用参考目录、Rust 路径及 ts-node 配置。

```sh
export QL_OFFLINE_SYSTEM_TEST=1
export NO_PROXY=qn.whyour.cn,127.0.0.1
export no_proxy="$NO_PROXY"
node -r ts-node/register/transpile-only server/tests/contracts/system-contract.cjs
# 另起容器，无 Node 参考服务，检查同一 PID 重启及数据卷恢复
node -r ts-node/register/transpile-only server/tests/contracts/system-restart.test.cjs
```

- 清理周期写入数据库，立即调用 `ql rmlog` 并在下次启动恢复。时区改写系统文件，设置时区前就已启动的进程可能保留旧的 TZ。SSH 密钥只允许所有者读取，保留主机校验策略。镜像源测试使用实际 pnpm 和 pip 配置，拦截全局重装和 apt 刷新。Linux 源文件在刷新前写入，失败时数据库保留原值。Alpine、Ubuntu、实际联网安装和受限 sudo 环境待验。
- 手动命令按参数调用 `task`，不解释 Shell 管道或重定向。响应直接流式发送，保留 PID、日志路径及落盘内容。只停止当前面板持有的进程组。账户重置通过两库事务保存，凭据和双因素变更撤销会话。测试使用一次性凭据及受控任务。
- 默认归档数据库和上传目录，脚本附带已存在的历史。借助 Python 3 读写 gzip tar。导入请求上限 1 GiB，解包限制 2 GiB 和 5 万项，拒绝链接、特殊文件和越界路径。解包后先放入 `$QL_DIR/.tmp/data`，不会直接覆盖运行中的数据库。
- 普通重启排空 HTTP 和调度后重新执行面板二进制。`type=data` 先复制到同卷暂存目录，检查两份 SQLite、表结构及账户一致性。下次启动在打开数据库之前根据 `.rust-restore-pending/next` 继续未完成的目录切换。仅替换导入包含的目录，旧目录保存在同卷 `.rust-previous-*/previous`。请预留暂存及备份空间，核验后自行处理含敏感信息的旧副本。此流程有意保留未选择的数据。仍需验证真实断电、大归档、任务在途和跨版本数据。
- 版本检查通过 HTTPS 读取约定格式的版本文件。格式 2 平台包由 Rust 工作进程下载和校验，Node 仍参与运行时探测与预启动。普通重启和数据恢复由 Rust 负责。独立入口的 `PUT /api/update/{reload,data,system}` 按路径指定目标，忽略请求体中的目标。

### 格式 2 原生平台包（实验）

在匹配目标架构、libc 的 Linux 主机构建。使用可信的同一次干净检出，先按 CI 运行冻结锁文件安装、`pnpm build:front`、`pnpm build:back:legacy` 和 `pnpm build:info`。另在相同目标镜像环境中把这份源码的 `package.json`、`pnpm-lock.yaml`、`.npmrc` 和 `patches/` 复制到独立生产依赖目录，运行 `pnpm install --prod --frozen-lockfile`。不要复用开发依赖。

```sh
git archive --format=tar HEAD > "$job/source.tar"
export QL_BUNDLE_BASE_IMAGE="$image"
bash server/tools/build-platform-bundle.sh   "$job/source.tar" static "$job/production" "$job/native-output"
```

`job` 是本轮的临时绝对路径，`image` 指向已在 Linux 构建机上的目标镜像。脚本锁定本地镜像 ID，要求单独且不存在的输出目录。构建主机需提供 Git、Cargo、Rust 和 C 工具链。使用 Git 归档的提交号设置编译期身份，在目标容器运行日历探针，将原生文件加入静态清单，复用 `scripts/build-upgrade-bundle.cjs` 校验归档、依赖与 SQLite。脚本校验输入之间的一致性，不能鉴别提供归档者的身份。归档需要来自可信构建，并在分发时独立核验摘要。

仅用于隔离测试。同一提交和平台下，原生包与常规包的文件名相同，必须分开存放和索引。未修改公开发布任务。原生程序放在 `static/build/qinglong-runtime-shadow`。启用 Rust 时，显式的 `QL_RUST_BIN` 和原有的 `bin/qinglong-runtime-shadow` 仍优先。普通 Node 启动不自动切到 Rust。

### 完整包往返验证

在 dev 专属的 `/tmp/ql-rustpanel.*` 目录中，将两个不同提交的构建输出分别放入 `first`、`second`。两个提交都须支持原生安装和带运行时摘要的预检回执。使用本轮可信构建，测试脚本会把第一份源码及其依赖和静态目录作为初始安装。每个输出目录应仅有一份包及其 JSON 记录。

```sh
export QL_DEV_FIXTURE="$PWD"
export QL_BUNDLE_BASE_IMAGE="$image"
bash server/tools/standalone-bundle.sh 512 first second
bash server/tools/standalone-bundle.sh 1024 second first
# 额外验证旧版回执的兼容路径
QL_TEST_LEGACY_RECEIPT=1 bash server/tools/standalone-bundle.sh 512 first second
```

512 MiB 使用容器内回环索引，1 GiB 使用本地文件。两者均禁用容器外网。测试两次损坏输入、重复下载、下载中重启互斥、候选程序预检和两次真实版本切换。核对 PID 1、提交和文件摘要、登录会话、面板配置、入口页面、脚本与样式、gzip、6 秒调度记录、SQLite 完整性及冷重启。默认用例在下载进程退出后，暂时去掉一次性容器内 Node 的执行权限，分别改动预检回执、构造摘要相符的平台错配、混入额外依赖，确认拒绝和清理，再用原包切换。额外的旧回执用例保留 Node 执行权限。测试卷含临时会话，验收后清理专属目录。

独立面板用自身的 `--stage-upgrade` 子进程处理格式 2 平台包。收到任务回执后继续后台执行，复用原安装器的锁、状态与日志。测试检查子进程的可执行文件和参数，损坏下载测试全程取消容器中 Node 的执行权限。旧源码包也由同一工作进程处理，只在安装目录尚未声明格式 2 时选择旧源。先取得静态清单再固定源码提交，使用 curl 和 unzip，缺少依赖时在临时目录调用已安装的 pnpm。格式 2 校验失败不会降级到旧源。

- Rust 根据编译目标选择索引条目。curl 负责 HTTPS 传输，仅允许回环 HTTP，重定向限定 HTTPS。索引上限 1 MiB，归档上限 512 MiB。在线下载边写边算 SHA-256 并核对预期长度。本地离线包在暂存目录保存快照，须由使用方确认来源。
- Rust 逐项读取 gzip 和 tar，最多 20 万项、2 GiB 文件内容。只允许普通文件、目录和源码内的相对链接。延迟创建链接，拒绝重名、特殊文件、越界、损坏尾部及额外数据。清单边读边算摘要，文件索引写入私有临时 SQLite，每个索引的页缓存目标为 768 KiB，关闭时删除。需为临时目录预留磁盘空间。
- 下载进程降低自身 CPU 优先级。在 cgroup v2 中，内存使用达到限额的 7/8 后按条目数和输出字节限制解压突发写入。512 MiB 下每处理 96 项或累计 2 MiB 时检查一次。总用量达到 7/8 后，按 memory.stat 中的 file 减去 shmem、file_dirty、file_writeback 估算干净缓存。扣除干净缓存后，用量低于限额 3/4、介于 3/4 与 7/8、达到 7/8 时，分别将当前时间片补足到 12、35、100 ms。数据缺失或不一致时仍使用 100 ms。大文件按剩余字节预算分段，安装复制也遵守同一预算。复制 90 秒后不再主动等待，保留安装的 300 秒超时和任务原有的防重入策略。
- 打包时记录构建镜像中 Node 的版本、N-API 和可执行文件 SHA-256。发布前仍在镜像里对归档中的 JS 依赖及 SQLite 做实际加载验证。宿主 Node 摘要一致或未安装 Node 时，新包使用 Rust 预检回执。Rust 校验宿主架构、字节序、浮点 ABI、libc 和完整清单，再在空工作目录以受限环境运行候选程序的 `--upgrade-probe`，检查编译提交、平台、SQLite 读写和 2038 年后的调度。安装前重新核对回执摘要、宿主运行时和文件清单。回执中的 Node 信息来自构建机，空 `execPath` 代表宿主没有 Node。此时 JS 脚本和切回 Node 需要另行恢复运行环境。
- 缺少新构建标记，或本地 Node 摘要不一致时，继续用真实 Node 检查 ABI、依赖和旧后端。旧回执由 Rust 对照清单及真实 ABI 复核，在读入 JS 模块前校验暂存内容。仅允许在明确的依赖故障后修复一次，离线时还需显式设置 `QL_UPGRADE_REPAIR_DEPS=1`。Rust 隔离修复目录、核对 pnpm 8.3.1 和锁文件、检查修复后的依赖清单。pnpm 和 JS 探针仍可能使用 Node。
- `QL_TEST_NATIVE_ONLY=blocked` 在下载、安装和重启期间禁止容器内的 Node 执行。`absent` 将容器可写层内的 Node 移出搜索路径。两个包都要包含新构建标记。旧回执用例使用兼容模式，单独执行。支持 256、384、512 和 1024 MiB，每次使用新的临时目录。在 Linux dev 主机运行 `QL_TEST_NATIVE_ONLY=absent python3 server/tools/measure-upgrade.py 256 first second`。采样由容器外部完成，记录 cgroup CPU、匿名内存、文件缓存、PID 1 和升级进程 RSS，并保留逐次计划时间到实际启动的延迟。两次安装和冷重启后核对每个触发 ID。

升级负载测试可为上述命令增加 `QL_TEST_LOAD_MIB=72`。它在同一 cgroup 内持续对指定大小的常驻数据计算 SHA-256，记录哈希轮数和进程 CPU 时间。定时命令每 6 秒处理 96 MiB 哈希并压缩 24 MiB 生成的日志内容，写入一个有界文件并执行 fsync。容器冷重启会结束后台负载，定时命令持续存在。测试分开记录候选包暂存、安装、健康接口相邻成功响应最大间隔和请求失败数。健康探测间隔 100 ms，单次请求超时 500 ms。最大间隔包含探测开销，不等于精确停服时间。对照运行必须使用相同候选包和输入方式，按同一方向对比。

### 架构和清单测试

以 `.github/workflows/build-docker-image.yml` 的升级包矩阵为准。glibc 包含 amd64、arm64、ppc64le、s390x，musl 另含 arm/v6、arm/v7、386。Rust 1.90 官方组件清单未提供 s390x musl 的预编译标准库。支持选择某个包不代表已完成对应平台的构建、动态依赖和运行验收。32 位 musl 1.2 的原生打包启用 `--cfg libc_unstable_musl_v1_2` 以使用 64 位时间接口，交叉编译时需为对应目标设置同样的 rustflags。

在 dev 的全新 `/tmp/ql-native.XXXXXXXX` 目录下运行交叉检查。使用包含 `server` 的实验源码目录、Rust 1.90 和对应标准库、Zig 0.14.1、rust-lld、file、QEMU 用户态模拟器和 Debian 12 交叉运行库。s390x musl 还需匹配的 rust-src 和支持 Cargo `-Zbuild-std` 的工具链。本轮只在一次性环境里为这一实验启用了 `RUSTC_BOOTSTRAP=1`，正式构建还需独立评审。目标名称可作为参数传入，默认处理整个矩阵。

```sh
export QL_DEV_FIXTURE="$PWD" QL_MATRIX_WORK="$PWD/validated"
export CARGO_TARGET_DIR="$PWD/build" QL_SYSROOTS="$PWD/abi/usr"
export QL_RUST_SOURCE_COMMIT="$commit" QL_BUNDLE_BASE_IMAGE="$image"
python3 "$source/server/tools/check-linux-targets.py"
bash "$source/server/tools/validate-linux-http.sh" x86_64-unknown-linux-gnu
```

每个构建运行 SQLite、平台与日历探针。第二个命令按指定目标在断网只读容器内启动完整 HTTP 和原生调度，验证首次初始化、登录、配置、冷重启复用原会话以及 SQLite 完整性。测试使用最小静态页面和真实任务监督脚本，不依赖在主机注册 binfmt。QEMU 主要用于功能检查，设备性能需在相应硬件上测量。压测结束后清理各自临时目录和容器。

32 位 ARM 使用锁文件内的 SQLite 3.50.2。首次建表会经过 `sqlite3ResolveSelfReference`，该版本把字节数组转为需要 8 字节对齐的 `SrcList`。Zig 的对齐检查在 ARM1176 和 Cortex-A7 上都触发了异常。实验打包与交叉编译通过 `sqlite-arm-cc.py` 在私有源码副本中声明 `_Alignas(SrcList)`。适配器仅处理摘要匹配的 SQLite 源，不修改 Cargo 缓存，也不关闭检查。升级 `libsqlite3-sys` 时应核对 [SQLite 上游的结构体对齐实现](https://github.com/sqlite/sqlite/blob/master/src/resolve.c) 并移除此临时适配。直接运行 Cargo 构建 32 位 ARM 目标时需要同样的编译器设置。

### 交叉构建完整 Release 升级包

将 `QL_MATRIX_PROFILE=release` 导出后再执行上述构建，脚本会使用 `cargo build --locked --release`。基础包须是同一提交通过 `build-platform-bundle.sh` 构建且已完成归档验证的 x64 glibc 包。只用可信的构建输入。x64 glibc 本身保留原包，注册的探针摘要必须与原包完全一致。交叉包复用基础包中相同的源码、前端和纯 JS 依赖。实验脚本针对当前锁文件内唯一的 SQLite 原生模块，若依赖布局变化会直接失败。

- 使用对应的 Debian 12 或 Alpine 3.24 镜像。非 x64 目标需在 `QL_MATRIX_RUNTIMES/<升级包目标>` 下放置 Node 可执行文件 `node`、动态加载器及 lib 和 usr/lib。Debian 使用项目 deploy/docker/install-node-debian.sh 所列摘要校验 Node，Alpine 使用官方签名检查对应 CPU 的 nodejs 和运行库。32 位 x86 需内核支持 IA32。
- 传入 @whyour/sqlite3 2.0.0 官方 release 元数据和对应的 N-API 6 归档目录。脚本核对摘要、ELF 位宽、端序、架构、浮点 ABI、libc 和 Rust 探针。先在只读断网容器用真实目标 Node 加载暂存模块，确认 SQLite 读写后生成目标预检信息。打包后核对全清单并再次用目标 Node 实测归档内容。只有两次预检一致才保留产物。
- 将已校验的最终归档解到本轮独立目录，设置 `QL_MATRIX_PAYLOAD` 后验证归档内程序、入口页和监督脚本。模拟器只验证功能。交叉构建记录用于实验，不发布到生产渠道。

```sh
export QL_MATRIX_PROFILE=release QL_MATRIX_ALPINE_IMAGE="$alpine_image"
export QL_MATRIX_RUNTIMES="$PWD/runtimes"
target=aarch64-unknown-linux-gnu
python3 "$source/server/tools/check-linux-targets.py" "$target"
python3 "$source/server/tools/package-matrix.py" "$base_tar" "$sqlite_release" "$bindings" "$PWD/dist" "$target"
slot=$(mktemp -d "$PWD/archive.XXXXXXXX")
tar -xzf "$PWD/dist/qinglong-$commit-linux-arm64-glibc.tar.gz" -C "$slot" --no-same-owner
QL_MATRIX_PAYLOAD="$slot/qinglong" bash "$source/server/tools/validate-linux-http.sh" "$target"
```

在支持 IA32 的 x64 Linux 内核上可以设置 `QL_I686_NATIVE=1`，直接运行 i686 ELF。当前 dev 的 QEMU i386 通过了 SQLite 和日历自检，但 HTTP 服务退出时出现线程本地存储异常。同一程序在内核兼容模式下正常退出。QEMU 环境给服务启动和账号操作分别留出 300 秒，面板本身的超时没有变化。

在 dev 的隔离目录运行 `python3 server/tools/manifest-memory.py`。脚本通过 Cargo 测试构建，在新进程中分别跑旧版内存索引和 SQLite 索引，输出清单大小、相同输入的摘要、三轮峰值 RSS 与耗时。该单项测量只覆盖清单解析和索引创建。整包安装和定时任务验收另按上文执行。

### 原生版本切换

`PUT /api/system/reload` 的 `type=system` 和 `PUT /api/update/system` 使用同一条升级路径。只在独立实验面板启用。旧面板的 CLI 下载、校验及手工升级路径没有改变。

1. Rust 直接按已安装 CLI 的协议获取启动锁与升级锁，核对暂存指针、就绪记录和下载任务。在原构建清单之外，要求清单的 `files` 包含 `build/qinglong-runtime-shadow` 的 SHA-256。发布二进制编译时设置 `QL_RUST_SOURCE_COMMIT` 与清单 `sourceCommit` 一致。支持在面板进程上设置 `QL_RUST_RELEASE_SHA256` 以限定候选摘要。清单校验本身不提供发布者身份认证，只可使用可信包。
2. 下载期间，已安装的 Node 工具执行平台检查、依赖加载、SQLite 读写及预启动。在独立面板记录运行时摘要和回执摘要。安装时 Rust 比对运行时、回执、平台清单、依赖修复记录和锁文件。没有这两个新增字段的旧格式 2 暂存包仍调用已安装的 Node 校验器，最长 300 秒。回执和清单须保存在可信安装目录，不能抵御可重写整套记录的攻击者。
3. 安装根目录须与数据卷分开。在原安装目录的 `.rust-releases/<任务 UUID>.partial` 中逐文件复制并校验文件摘要、权限、相对链接和静态清单，通过后才重命名并复用原数据卷。依赖未变化时链接到原有依赖目录。旧版只带 Node 的包、缺件或校验失败的包不能触发进程切换。
4. 复核会话后，排空 HTTP 和原生调度，原 PID 通过 `exec` 切换版本。候选在打开业务数据库之前校验版本、内嵌提交和正在运行的文件摘要。监听器绑定并通过原生调度健康探针后才原子替换 `.rust-releases/active.json`。启动失败时回到此前确认的版本。冷启动仍用原入口，按指针进入已确认目录。准备阶段的中断在下次启动时标为失败。独占卷后清理该任务的部分副本，容器冷启动还会回收前一个 PID 1 遗留的升级锁。
5. 本路径保留旧目录和原有暂存包。不可直接清除可能被链接复用的依赖。激活指针位于可写安装目录，重新创建容器或换镜像时须另行处理这个目录。切换不回滚数据库结构。尚未验证正式发布链路、跨架构和破坏性 schema 迁移、整机掉电及候选在确认后崩溃时的自动降级。

在上述 dev 专用目录中准备 `base` 和 `base/docker/build-manifest.cjs`。以下命令仅用于生成离线测试包。两份二进制使用相同源码，内嵌不同的 40 位测试标识。测试包包含真实可执行文件、测试首页和占位的 Node 后端文件。脚本由宿主执行，所有面板和故障注入均在一次性断网容器内。

```sh
export QL_DEV_FIXTURE="$PWD"
export CARGO_TARGET_DIR="$PWD/target"
for id in a b; do
  QL_RUST_SOURCE_COMMIT="$(printf '%040d' 0 | tr 0 "$id")" \
    cargo build --release --locked --offline --manifest-path server/Cargo.toml
  cp target/release/qinglong-server "target/release/native-$id"
done
for mem in 512 1024; do
  bash server/tools/standalone-release.sh "$mem"
done
```

严格差分中的 `QL_SHADOW_BIN` 指向 `native-a`。专项逐次检查健康身份、PID 1 可执行文件、原会话和面板配置、回退、准备阶段强杀后的恢复、正常重启、每 3 秒的槽位和退出计数。仅在全部断言通过后写入 `release512.json` 或 `release1024.json`。独立门禁复核内存档位、两份摘要与入口对应关系并要求中断、回退、重开均有证据。

### 同批任务资源对照

在独立回退实验的 dev 目录内，使用 `build/release/qinglong-server` 和编译的 develop 后端。所有回归容器退出后逐次执行 `bash server/tools/standalone-benchmark.sh 512 develop` 与 `bash server/tools/standalone-benchmark.sh 512 native`，也可将 512 换为 1024。结果写入当前 dev 目录，测试结束应清理整个临时目录。

- `benchmark/tasks.json` 及三个解释器脚本沿用先前的 48 项负载。并发上限 4，所有任务同一秒到期。逐条核验计划时间、确定性触发 ID、成功状态、退出码和计数，校验 1,632 行输出的顺序及归一化摘要。
- 容器启动时间含 Docker 启动及 HTTP 探测开销。空闲 PSS 汇总容器中除采样器外的进程，取六次中位数。批次 CPU 读取 cgroup 的 `usage_usec`，减去采样器自身消耗，包含脚本、解释器和监护进程。延迟以脚本输出 START 时间减去计划时间计算，包含队列等待。结果不能直接与不同主机上的最小计时器或其他语言的原型比较。

### 仪表盘与旧版入口验证

在上述隔离容器和参考环境中，完整差分自动运行以下两组测试，也可分别执行。每组创建独立数据卷，测试期间无需连接外部服务。

```sh
QL_OFFLINE_SYSTEM_TEST=1 node -r ts-node/register/transpile-only server/tests/contracts/dashboard-contract.cjs
QL_OFFLINE_SYSTEM_TEST=1 node -r ts-node/register/transpile-only server/tests/contracts/admin-contract.cjs
```

- 运行态检查空队列、非空队列、按等待时间排序及前 25 项、活跃实例。资源接口按 cgroup 限制报告可用 CPU 和内存。Linux GNU 目标用 `mallinfo2` 计算堆分配与保留量，单位 MiB，其他目标暂报 0。它与 V8 堆含义不同，比较整机资源需单独采集进程和容器指标。
- 概览与异常明细在同一读事务内使用计划覆盖区间、切换窗口和实际回执。面板计划复用计时器日历与触发 ID。系统计划按分钟关联，区分切换不确定性与重复回执。异常页每页 25 项，版本变化时重置到首页。测试保留接管后拒绝旧 crond 写入的保护。
- `POST /api/dashboard/record` 沿用已有执行身份与结算事务。检查缺少身份、旧版 ID、重复提交、失败及调度器仍在监管的任务。测试对照响应、执行记录与统计，未覆盖全部时区及跨日边界。
- 并发配置让 Rust 和 develop 调度器先后独占同一卷，核对保存值与非法输入。旧版入口对照真实 Rust 重启、脚本快照恢复与旧会话，develop 端记录 `ql reload` 参数。维护工具的离线测试用模拟面板，不能证明实际发布包已可在独立入口安全切换。

### 启动和演示模式

在独立面板中，启动时按同一个 `QL_RUST_BOOT_ID` 登记一次 `@boot` 和已启用的旧式 `ql repo`、`ql raw` 命令。命中多个条件只提交一次，和手动任务共用全局并发及单实例保护。`@once` 保留自身的截止时间，不提前执行。显式 `@boot` 等待本次启动的软件源恢复和已有依赖队列处理完毕，期间不占执行名额。安装失败仍会结束等待，请核对依赖状态。后续新增安装、手动任务和普通定时任务不受这个等待条件限制。重启会执行匹配旧式规则的命令，迁移前请先核对任务清单。

Docker 和 npm 的面板启动日志使用 `QL_LANG=zh` 或 `QL_LANG=en`。显式启动配置优先，其次使用已加载的语言设置，未指定时沿用面板的系统语言判断。挂载文件尚未读取时只能使用进程环境。日志写入标准错误，标准输出保留供工具读取的监听地址。设置 `LOG_LEVEL=warn` 或 `error` 可以关闭启动信息。HTTP 监听后还需等待调度器初始化和升级确认，演示模式仅启用控制通道。启动耗时从 Rust HTTP 进程开始初始化计时，不含容器拉取和外层脚本。编排仍请使用 `/api/health`。

系统设置的“系统日志”按服务端语言记录面板启动、调度计划变更、任务进程起止、异常与恢复、配置保存、慢请求和 HTTP 5xx。日志语言跟随上面的启动配置，切换浏览器语言不会重写历史记录。任务进程的退出码用于诊断，最终执行结果以任务记录及退出回执为准。离线预检、监护子进程和数据卷验证前的失败请查看控制台。请求只记录白名单方法和模块、状态码、耗时，省略路径参数、查询串和正文。任务只记录编号、运行结果及耗时，不复制命令、输出或环境变量。

默认等级为 `info`。设置 `LOG_LEVEL=debug` 可对普通请求按十分之一采样，健康检查不采样。超过 1 秒的请求记为 `warn`，5xx 优先记为 `error`。面板按天在数据卷的 `syslog` 下轮转，每段最多 20 MiB，写入时只回收面板管理的旧分段，保留最近 7 天。系统日志按约 25 ms 合并写入，空闲时不轮询。最多暂存 256 条，过载时记录省略数量。强制中止时尚未写盘的日志可能丢失，不影响调度事务和任务退出回执。

Docker 可将普通文件只读挂载至 `/ql/.env`。支持 DeployEnv、CORS_ORIGIN、BIND_HOST、QlBaseUrl、JWT_SECRET、JWT_EXPIRES_IN、QL_TRUST_PROXY、QL_LANG、LOG_LEVEL、TZ 和七牛配置。容器显式变量优先。端口通过容器变量 QlPort 指定。历史 config.sh 仍是可执行的受信任配置。

空卷首次启动可在 `/ql/data/config/auth.json` 预置仅含 username、password 的 JSON（最多 16 KiB，禁止空值及 admin/admin）。可只读挂载文件或使用 config 内部的投影链接。保持 config 目录可写。已有账号只认数据库，替换文件不会修改密码。Demo 允许登录后新增环境变量和修改面板标题。

`DeployEnv=demo` 只用于隔离数据卷。它保留数据库独占锁、健康检查、登录和任务编辑，不重置账号，不接管或启动调度，也不接受任务执行、依赖安装或系统命令。编辑会保存，切回普通模式后计划可能生效。演示模式不是安全沙箱，不能用于不受信任的共享环境。

### 依赖管理

在 `QL_RUST_PANEL=1` 下，依赖 API 沿用 `Dependences` 表和原有状态码。登录校验、批量修改及 `RustDependencyQueue` 写入共用事务。包管理命令以参数数组执行，依赖代理从面板配置读取，不运行用户构造的 Shell 命令。包管理器和依赖本身仍能执行安装脚本，实验必须使用隔离数据和可信包。

- 同时只运行一个安装或卸载。重装清空日志并跳过已安装探测。修改、重装或删除正在执行的项会返回 409。取消等待项会撤销入队，取消运行项只终止本进程持有的进程组，等待回收后再响应。普通卸载失败保留记录，强制卸载失败仍删除记录。
- Node 和 Python 共用一个刷新任务。相同类型复用 UUID，类型不同返回 409。最多并行检查 5 项，跳过无法通过包名探测的 Python 来源，使用原 ID、类型、名称、状态和更新时间检查是否可以写回。活动及详情查询设置 `no-store`，仅保留最近 20 个刷新任务。
- Rust 重启后继续处理未领取项。中断的安装、卸载和刷新会标记失败，已取消的项保持取消。文件系统可能已发生变化，需核实实际包状态再决定是否重试。存在未清空的依赖队列时阻止直接交回 Node。每个逻辑启动周期恢复已保存的 Python、Node 和 Linux 软件源，并按 Linux、Python、Node 顺序将已安装和待安装项加入现有队列，先检查再补装。保留原有排队操作，避免重复提交或覆盖卸载。软件源恢复失败会记录告警，需核对实际生效的源及依赖状态。切换前应排空原有队列。
- 在上述 dev 隔离容器中，`dependency-contract.cjs` 随独立模式对照套件执行，含 pip 离线 wheel 安装与卸载、可控进程取消和探测冲突。真实 pnpm 用例使用回环仓库。Debian 用例仅在无网络的一次性 root 容器内运行，使用独立本地 apt 索引，生成只含一个文本文件的测试包。分别在两个全新容器中运行下列命令。

```sh
QL_OFFLINE_PACKAGE_TEST=1 node -r ts-node/register/transpile-only server/tests/contracts/dependency-offline.test.cjs
QL_OFFLINE_PACKAGE_TEST=1 node -r ts-node/register/transpile-only server/tests/contracts/dependency-debian.test.cjs
```

尚未验证外部源、代理链、Alpine、不同 Python 虚拟环境、真实 Git 和工程文件的安装及中断后包管理器的自动修复。独立模式无需 Node 面板进程，执行 pnpm 仍需要 Node 运行时。

### 订阅调度与执行

在 `QL_RUST_PANEL=1` 下，文件、公开仓库与私有仓库订阅使用同一个 Rust 计时器。新增、修改、删除沿用 `scripts.subscriptions.lock` 协调配置写入。登录会话、订阅行、下一次时间和队列的更新在 SQLite 事务内完成。服务直接向 `ql raw` 或 `ql repo` 传入参数及 `SUB_ID`，响应中的 `command` 仅用于显示。订阅前后钩子仍按 Shell 语义执行。需要镜像提供原有的 ql、Shell、Git、Python 等任务依赖。

- `RustSubscriptionClock` 保存每条有效计划的下一次时间。启停和修改在同一事务里撤下或重排。启动时从当前订阅重建计划，停机期间的每个周期不逐次重放。
- `RustSubscriptionQueue` 与普通任务分开限流，并发上限沿用 develop 的在线 CPU 数和 4 两者中的较大值。同一订阅的重复手动执行请求合并。未领取的请求重启后继续执行。停止请求在本进程内终止所持有的进程组并等待子进程回收，数据库记录的 PID 不用于发信号。
- 同一订阅执行期间再次到期时，首个到期时间记入可空列 `pending_due`。后续到期合并，当前拉取和钩子结束后按首次到期时间排队补跑一次。等待领取期间不再累积。停用会清除补跑，停止会取消本次及补跑。这与允许重叠执行的旧版不同，带副作用的钩子需核对执行次数。普通定时任务的单实例规则保持不变。
- 队列的 `started` 为 0 表示未领取，1 表示已领取，重启时未结算的 1 转为 2。此时无法确认上次拉取、文件更新或钩子的结果，拒绝重跑、删除和状态覆盖，阻止直接交回 Node。领取提交与子进程真正启动之间仍有中断窗口，不能据此判断钩子是否已运行。
- 接管旧 Node 卷前必须确认旧容器和相关进程已退出，数据卷独占。旧版排队中且无 PID、已启用、配置有效的订阅会排队一次。运行中、排队但有 PID 或条件不完整的记录进入“待核对”。隔离期间暂停该订阅的计时，不按遗留 PID 发送信号。
- 回切前在正常 Rust 面板的订阅管理里筛选“待核对”，查看日志，对照文件、提交记录及钩子外部结果，确认原进程已退出。选择“核对”并勾选确认。若另有一次已到期的补跑，明确选择保留或放弃。确认不会重放中断的执行，启用的订阅从确认时起恢复计时。禁用的保持禁用。若结果无法判断，请保留隔离，不要强行清空数据库队列。
- 登录面板的 `PUT /api/subscriptions/reconcile` 仅受理单个 `id`、该记录的 `recovery.token`、`reviewed=true` 和布尔值 `runPending`。令牌仅用于识别本次中断，不能代替登录。重复、错配、过期的确认返回 409。未提供开放应用入口。待保留的补跑完成、订阅及依赖队列清空后再按手册离线交回 Node。
- 私有仓库沿用界面中的 SSH 私钥和用户名密码两种配置。HTTPS 使用按仓库作用域匹配的 Git 凭据助手，SSH 使用独立配置和严格主机密钥校验。迁移前请为运行账户预置可信的 known_hosts，GitHub 连接使用 ssh.github.com 的 443 端口。私钥和凭据通过 Linux 匿名文件提供给拉取进程，钩子不继承这些设置。订阅表和授权接口仍包含原始凭据，需保护数据库、备份与访问权限。
- 普通删除保留文件和任务。force=true 预检整批路径，保留其他订阅正在使用的同名、上层和下层目录，拒绝符号链接及活动中的关联任务。事务内删除订阅与关联任务，保留历史执行记录。提交后仍持有订阅锁，核对文件设备号和 inode 后再清理。提交到文件清理之间若进程退出，可能残留文件，需要手工核对。不会重建全局 SSH 配置。
- 在配置好上述参考环境的禁网容器里，可单独运行 `node -r ts-node/register/transpile-only server/tests/contracts/subscription-contract.cjs`。用回环 HTTP 服务验证 develop 下载脚本和两份落盘文件。仓库测试核对 argv，长任务使用可停止的替身。尚未验证外部 Git 服务和自动增删脚本任务。

## 独立 HTTP 和混合面板

启动时给 Rust 注入实验面板当前有效的 `JWT_SECRET`。未启用独立面板开关时，直接运行的 HTTP 模式绑定回环地址，传 0 时由系统分配端口，启动后输出监听地址。设置与面板一致的 `QlBaseUrl`、`DeployEnv`、`QL_DIR` 可对照公开前端配置。已实现的接口见[替换清单](NODE-PANEL-COVERAGE.md)。

```sh
server/target/release/qinglong-server --http "$QL_DATA_DIR/db/database.sqlite" 0
```

独立 HTTP 模式在 `QlBaseUrl` 下提供 `/api/ws`。差分套件使用项目的 `sockjs-client` 连接原版 Node 和 Rust，覆盖 WebSocket、XHR 轮询、XHR 流和 EventSource，原始文本帧测试使用 Node 内置 WebSocket。运行此套件需要提供全局 `WebSocket` 的 Node 版本，dev 使用 Node 24。不要在日志中记录含令牌的连接地址。

连接按设备和签名令牌绑定。每轮只为当时已接入的会话读取一次 Keyv 快照，按令牌与设备复用结果。账户写入后唤醒检查，其他变动按秒检查。读取失败关闭本轮连接。没有连接时停止轮询。HTTP 接收中断保留 5 秒重连窗口，SockJS 空闲 25 秒后，HTTP 发送文本心跳，WebSocket 发送 Ping。后者等待 Pong 超过 10 秒会断开。

小机器实验暂限 256 个会话，每个会话最多排队 16 条、合计 128 KiB，消息上限也为 128 KiB。超出队列预算会关闭该会话。客户端消息只回显给自己。手动执行脚本已接入服务端广播。另测了订阅完成和依赖装卸推送。系统变更推送、旧式 iframe、JSONP、跨代理重连及日志 SSE 仍需验收。这些实验限制和缺口会影响切换，SockJS 也不计入 Express 路由数。

独立 HTTP 模式从数据库同级的上层数据目录找到 `scripts/`，例如 `data/db/database.sqlite` 对应 `data/scripts/`。目前面向 Linux，目录访问需要 `/proc/self/fd`。已对照目录树、分页搜索、版本检查、脚本内容和流式下载。下载与头像共用已打开的文件描述符处理逻辑，分块上限 64 KiB。下载限流为每来源每分钟 600 次，两个别名共享。应用权限 `scripts:read` 包含下载和版本检查，运行及停止需要 `scripts` 或有效面板会话。

脚本写入沿用 `scripts` 应用权限。只读的 `scripts:read` 可查历史和预览。重命名与下载各有每分钟 600 次额度。面板 POST 允许显式指定数据目录下的 `config/`，拦截受保护的配置名称。`/open/scripts` 写入仅限脚本目录。请准备 `scripts/`、`config/`、`bak/` 普通目录，保持和 Node 相同的临时目录及数据目录绝对路径。

历史归档和 `back/shared/scriptHistory.ts` 共用 `script-history/<相对路径 SHA-256>.br`。旧内容存入格式 1 的 Brotli 归档，每个脚本最多 20 版，原文上限 1 MiB，归档解压前后上限分别是 2 MiB 和 8 MiB。总额为 1000 个文件和 32 MiB。保存前先取得脚本锁，再取得归档锁。脚本提交失败时恢复旧归档，提交后才清理超额版本。另存为覆盖已有目标时，先备份源文件，再提交目标和历史，最后核对源文件后删除。保留原有接口行为，直接上传二进制、重命名和删除不会创建新版本，也不会随重命名迁移历史。

`history-contract.cjs` 在同一数据目录交替使用 Node 和 Rust，验证跨版本预览和恢复、外部编辑、并发冲突、权限和损坏归档。普通保存沿用原接口的最后写入规则。恢复及显式 `skipHistory` 需要 `expectedHash`，超限或非文本脚本只能确认当前哈希后跳过历史。

独立 HTTP 还提供 `/api/envs`、`/api/configs` 和对应的 `/open` 路由。应用的 `envs:read`、`configs:read` 只允许查询，写入需要对应完整权限或有效面板会话。文件锁等待结束后再次核对 Keyv 中的会话和权限。配置文件沿用脚本模块的目录边界和配置黑名单。开放应用不能通过文件名或符号链接改写任务钩子。样例仅允许列表中三个名称，通过镜像中的 `/usr/bin/curl` 读取，限 5 秒和 1 MiB，失败后读取 `QL_DIR/sample/`。

使用隔离实验目录时显式设置 `QL_DIR` 和 `QL_DATA_DIR`，两端需要相同的绝对路径和临时目录。准备好可写的 `QL_DIR/shell/preload/` 和 `QL_DATA_DIR/config/`。变量按 `Envs` 的置顶、位置和创建时间排序，同名值以 `&` 连接。仅将启用且允许的名称写进 `env.sh`、`env.js`、`env.py`，置顶和标签操作与 Node 一致，只改数据库。JSON 文件导入使用 `env` 字段，文件大小边界 5 MiB。导入时忽略外部传入的主键、状态和位置。

`data-contract.cjs` 在相同 SQLite 表上分轮回放操作，逐步对照成功响应、重新查询的记录和三份文件的内容。时间比较忽略实际执行时刻。除 UTC 和中国标准时间之外，时区名称可能与 Node 不同。Rust 对整批导入使用单个事务，重复项出现时回滚整批。缺少 `content` 的配置保存保留失败响应并避免创建空文件。文件发布依赖同目录临时文件、硬链接和原子重命名。提交失败时恢复旧文件。进程强杀或断电无法保证 SQLite 与三个文件同时回滚，切换前还要验证启动恢复。不要将两个服务同时接入生产写流量。

手动执行默认关闭。仅在隔离的实验数据上设置 `QL_EXPERIMENTAL_SCRIPT_TASK`，其值为可信 `task` 包装器的绝对路径，同时提供对应的 `QL_DIR` 和 `QL_DATA_DIR`。调用使用独立进程组和参数数组，沿用 `real_time=true`、相对脚本名和 `now`。差分测试复制基线的 `shell/` 到临时目录，使用同一个 `task.sh` 验证输出、撤销与停止。测试运行环境需要 Bash 和现有面板命令行依赖。

切换前仍需解决以下限制。

- 浏览目录不跟随符号链接，旧目录树的语言排序、特殊文件名、部分下载类型和异常响应尚未完全对齐。脚本参数仅接受字母、数字、点、下划线和连字符，每段不能以连字符开头。
- 同名 `.swap` 已存在时返回 409 并保留原文件。并发名额按进程可用并行度设置，下限 4。名额耗尽时返回 503，尚未接入统一排队。仅允许停止本进程登记且名称匹配的任务，提供 PID 时还要匹配 PID。
- 手动任务尚未接入持久化租约，异常退出后不能接管子进程或自动处理遗留临时文件。停止后不会递归删除日志目录。
- 写入和读取共享 4 个并发名额，满载返回 503。multipart 请求总量暂限 50 MiB，文件流使用临时文件。归档和脚本分别原子替换，进程被强制终止或断电时不能保证两个文件作为整体回滚。对不使用锁的外部写入只能做提交前检查。仍需验证旧绝对路径、文件系统差异、异常上传和故障重启。

混合模式使用私有 Unix socket。启动 Rust 后，在 Node 实验实例上显式设置 `NODE_ENV=production`，并将输出的路径设为 `QL_EXPERIMENTAL_RUST_HTTP_SOCKET`。重启 Rust 会生成新的私有目录，需要同步 Node 的 socket 配置。

```sh
server/target/release/qinglong-server --panel "$QL_DATA_DIR/db/database.sqlite"
```

私有 socket 提供密码核验、动态码校验、HS384 签发、设备令牌撤销选择和按来源退避。密码登录和双因素登录共享 Rust 的退避记录。管理端清空重试计数时同步清空该记录，连接中断时请求返回 503。Node 在账号写入队列内核对签名和撤销位置，再持久化原始记录。双因素重放标记随成功签发的会话一起写入。签发服务不可用或密钥不匹配时，登录返回 503，原挑战可重试。为兼容历史导入，超过 256 条设备记录或 32 KiB 私有请求的撤销选择仍由 Node 执行。

安装仓库的 Node 依赖后可执行差分。使用另一份已安装依赖、位于 `eb86d3907` 的工作树，设置 `QL_PANEL_BASELINE_ROOT` 指向该目录。测试会创建临时账号和 SQLite 数据。可以用 `QL_SHADOW_BIN` 指定已构建的二进制。

```sh
TS_NODE_PROJECT=back/tsconfig.json node -r ts-node/register/transpile-only --test --test-concurrency=1 server/tests/contracts/*.test.cjs
```

独立 HTTP 模式支持单设备注销、修改用户名密码，以及生成双因素绑定 URI、激活和关闭验证。密码修改保留已有双因素设置，写入 Node 可识别的 scrypt 散列并撤销所有设备会话。在隔离实验数据上由 Rust 独占账户写入，混合实例仍由 Node 持有写入队列。两份数据库沿用面板的 SQLite 回滚日志设置；原生写入会在同一事务内重新核对令牌并更新 Keyv 和 Auths 恢复记录。检测到 WAL 等无法保证两文件原子提交的模式时，写请求返回错误并保留存量数据。现阶段已接入 gzip 和 deflate 的 JSON 和表单解析。绑定密钥兼容 otplib 的标准 Base32、新旧密钥长度和 SHA-1 短密钥处理；空密钥或非法 Base32 不可用于激活。畸形 JSON 的 V8 错误正文、历史非标准表单和实时连接失效需单独验收。

公开的 `PUT /api/user/init` 只允许默认账户完成首次设置。请求体上限为 16 KiB，按客户端来源执行每 15 分钟 20 次的限制，数据库写锁内再次检查账户状态。并发初始化只有一个请求能设置密码。来源解析支持 `QL_TRUST_PROXY` 的布尔值、跳数、loopback、linklocal、uniquelocal、标准 IP 地址和 CIDR。无法识别的代理配置在首次设置时返回 503。

原生 `PUT/DELETE /api/user/ip-blacklist` 可增删黑名单。成功响应后可切回 develop，Node 登录读取相同的封禁记录。

独立 HTTP 支持 `POST /api/user/login` 和 `PUT /api/user/two-factor/login`。两个入口分别限制每个来源 15 分钟内 100 次和 20 次请求，共享失败退避。每个入口最多记录一万个活跃来源，容量满时新来源返回 503。窗口和退避均为进程内状态。初始化、改密和登录共用一个密码计算名额。验证后在写锁内重新获取凭据、黑名单和挑战，使用同一事务写入会话、动态码使用记录、恢复副本和登录日志。默认会话期限为普通登录 20 天、双因素登录 60 天，可用 `JWT_EXPIRES_IN` 覆盖。

地址查询使用项目 ip2region 的两个离线数据文件。默认目录为 `$QL_DIR/node_modules/ip2region/data`，部署在其他位置时设置 `QL_IP_REGION_DIR`。读取失败会产生空地址。未配置通知渠道时保留原版发送失败的审计记录。已知渠道在登录事务完成后异步发送，无法识别的渠道仍阻止原生登录并返回 503。登录日志和通知日志分别保留最近 100 条和 200 条。

`GET/HEAD /open/crons/views` 接受 crons 和 crons:read 权限。`GET/HEAD /open/system/notify-log` 的应用访问仅限内置 system 应用且须有 system 权限。`PUT /open/system/notify` 允许有 system 范围的应用发送消息。每次请求检查 Keyv 内实际令牌、有效期和权限。应用管理和令牌签发范围见下文，其余业务路径仍在 Node。

### 开放应用和系统令牌

原生监听器支持应用列表、创建、更新、删除、重置密钥和换取令牌。面板管理操作需要有效的面板会话。仅精确匹配的 `/open/auth/token` 允许未登录客户端凭应用密钥换取令牌，`/api/auth/token` 和带尾斜杠的开放路径仍需鉴权。三个路径共用每来源 15 分钟 100 次的计数器，与密码和双因素登录分开。令牌有效期 30 天，保留前 5 个有效令牌，额度满时续期第 5 个。更新权限保留令牌，重置密钥同时清除全部令牌。内置 system 应用不能通过面板修改或删除。

以下命令用于已初始化 Apps、Keyv 表的独立实验数据库。数据库路径应为数据根目录下的 db/database.sqlite。初始化内置应用会补充 dashboard 权限并刷新缓存。获取和续签命令按现有脚本约定将令牌写到标准输出，调用方须避免记录输出。

```sh
bin=server/target/release/qinglong-server
db="$QL_DATA_DIR/db/database.sqlite"
"$bin" --init-apps "$db"
"$bin" --system-token "$db" >/dev/null
"$bin" --system-token "$db" --renew >/dev/null
```

所有应用写入与 Node 共享 `config/.apps-state.lock`。持锁期间每 3 秒更新租约，超过 10 秒未更新可回收。等待锁后先复查面板会话，再在同一回滚日志事务中更新 Apps 和 Keyv。系统令牌文件在事务提交后原子替换，首次权限为 0600，已有文件保留原权限。文件发布失败时命令失败，可再次执行不带 `--renew` 的获取命令，从数据库重建缓存和文件。此命令不会自动注册定时任务。

`application-contract.cjs` 覆盖同一数据库下跨版本签发、撤销、校验错误、系统应用保护、锁等待期间会话失效、缓存写入回滚、文件发布失败和 SIGKILL 后的租约恢复。独立面板在第一次调度前发布系统令牌，按 30 天有效期提前两天续签。重启按库内最长有效期计算等待时间，避免重复签发或反复重启推迟续签。后台刷新失败 60 秒后重试，命令行仍保留显式续签。原有 Shell 在令牌不可读时仍走 Node 兜底。未迁移业务路由的读写授权、非标准历史数据和长连接撤销仍需分别验收。

### 通知与头像

独立 HTTP 在 `PUT /api/user/notification` 先试发再保存。清空配置无需试发。`PUT /api/system/notify` 使用当前配置。配置更新和头像上传均在耗时操作结束后、SQLite 写事务内复核设备会话。若期间退出，延迟写入返回 401。已送达的测试消息无法撤回。

通知使用短时 `/usr/bin/curl` 进程，要求支持 HTTPS、SMTP、SMTPS 和 TLS 验证。配置与凭据走标准输入。SMTP 服务目录默认读 `$QL_DIR/node_modules/nodemailer/dist/well-known/services.json`，可通过 `QL_SMTP_SERVICES` 指向随镜像提供的等价 JSON。原生发送不启动 Node。最多并发 4 个投递，每个请求连接超时 5 秒、总超时 10 秒、响应上限 1 MiB，不跟随重定向。达到并发上限时，主动发送返回 503，后台通知记录失败。登录无需等待投递。进程异常退出时未完成的后台投递没有持久化重试保证。

`PUT /api/user/avatar` 读取 multipart 的单个 avatar 字段，文件最多 5 MiB，整个请求最多 6 MiB，最多并发两次上传。文件写入数据库目录的同级 upload 目录。在更新 Keyv 和恢复副本前完成分块写入，事务提交前发布文件。提交失败会尝试删除新文件，强杀可能遗留未引用文件。保留旧头像供回切使用。`GET/HEAD /api/static/<文件名>` 只读取本目录的常规图片文件，支持缓存验证和单段范围。AVIF 读取沿用基线的 `application/octet-stream`。

### 日志、清理和健康检查

独立监听器的 `/api/logs` 和 `/open/logs` 复用目录版本、文件下载和范围请求处理。分页按文件名倒序，旧树按文件创建时间倒序。详情默认读末尾 256 KiB，单次最多 1 MiB。跟随模式用与 Node 相同的设备号、inode 和最多 4 MiB 原始字节校验游标。游标仅在两端看到同一文件身份时可直接续读，轮转或重写会触发重读。保留 256 个已验证的文件尾位置，最多 30 秒，不缓存日志正文。旧版单文件路径返回业务码 410。

手动清理沿用 `/api/system/storage-retention` 下的 config、preview 和 cleanup。只允许当前面板会话或 `/open` 下具备 system 权限的内置 system 应用。零天表示停用该类清理，执行必须确认 `CLEAN`。按本地日历计算阈值，过期历史、待补统计的关联信息和保留边界在同一事务内更新。目录仅限数据目录中 dep_cache 下的 node 和 python3，拒绝缓存根软链接。缓存清除和可选的 VACUUM 在提交后执行，失败时数据库可能已完成清理，重试前先预览。涉及历史或统计时，先在同一写事务中重放退出回执，再清理过期记录。发现无法确认的回执或回执集合变化时回滚并返回 503。预览不写库，也不消费回执。

`GET /api/health` 使用镜像中的 `/usr/bin/curl`、HTTP/2 和 `config/grpc` 下的客户端证书访问本机 `GRPC_PORT`（默认 5500）。服务名固定为 scheduler，避免递归请求 HTTP。只有收到 SERVING 和成功的 gRPC 结束状态才返回 200。探测结果在进程内复用 100 毫秒。启动时记录 Rust 可执行文件的 SHA-256，构建时可提供 `QL_RUST_SOURCE_COMMIT`。Linux 中 memory.used 和 memory.total 分别表示当前进程的 RSS 和虚拟地址空间字节数，无法直接和 V8 堆比较。普通影子实例仅探测，不接管调度计划。

### 调度恢复实验

仅在隔离副本中使用。数据库需已执行 develop 的迁移。使用同一份配置、时区与数据目录，启动原版 gRPC 调度服务，停止旧面板对计划的写入。以下命令会改写数据库、替换整个调度计划，可能执行已接收但尚未启动的任务。不可在生产面板旁并行开启。

```sh
export QL_DIR=/work/fixture QL_DATA_DIR=/work/fixture/data
export QL_SHADOW_BIN=server/target/release/qinglong-server
"$QL_SHADOW_BIN" --recover-exits "$QL_DATA_DIR/db/database.sqlite"
QL_RUST_SCHEDULER=restore QL_SCHEDULER=node \
  "$QL_SHADOW_BIN" --http "$QL_DATA_DIR/db/database.sqlite" 5700
```

独立回放命令输出扫描文件数 `publications`、待确认的执行数 `unresolved`、重新排队的手动任务数 `requeued` 和延迟回收的文件数 `deferred`。存在待确认执行时以非零退出，已核实的结果仍可提交。以执行 ID 关联时间、退出码或信号。旧格式需有对应观测，带校验的冲突证据会撤销原统计并保留争议记录。停止请求仍在核实子进程时暂缓结算。

独立恢复会检查手动提交的 `.unstarted` 证明。只有监护进程已经退出、证明与进程出生时间和启动标识匹配、命令未开始且未取消，才恢复队列并释放对应租约。已标记重启又缺少证明的死亡进程保留未知结果，取消请求单独结算。不会主动认领活进程。SQLite 提交前不回收文件，Rust 回收者对数据库目录的锁持有至提交后的文件处理结束。回放要求 Linux 上的目录锁与同文件系统原子移动，跨挂载点回收可能延迟。

恢复模式在共享计划锁内检查 gRPC 服务、重放退出回执、读取并发配置和任务规则。使用 `setConcurrency` 与 `addCron(replace=true)`，包括空计划。只有调度器明确指出的无效规则才会从重试中剔除，对应任务不更新保存状态。收到确认、再次检查调度服务及数据库快照后才报告就绪。健康请求检测到断线会触发重新注册。未就绪时每秒重试，恢复后不轮询，未被探针观察到的短暂重启仍有漏检风险。

上述 gRPC 恢复模式下，定时器、实际启动、并发队列、已接收任务续跑仍由 develop 调度器处理。尚未接管系统 crond、开机或一次性计划、活进程认领与生产启动。测试在独立临时目录内启动真实调度器，要求 Linux、Python 3 和上面的 curl 环境。指定下节的基线和 `QL_SHADOW_BIN` 后执行 `node -r ts-node/register/transpile-only server/tests/contracts/scheduler-contract.test.cjs`。

### Rust 原生周期调度实验

独立进程 `--native-scheduler DATABASE IDS` 只接管列出的正整数任务 ID。它会实际执行命令、写入实例和统计。先在隔离副本上停用这些任务的其他定时器，保留任务记录的启用状态。不要同时对同一批任务启用上面的整表 gRPC 注册。单实例锁仅约束使用同一路径的 Rust 计时进程，不会自动取消 Node 或系统 crond 计划。

```sh
export QL_DIR=/work/fixture QL_DATA_DIR=/work/fixture/data
export QL_SHADOW_BIN=server/target/release/qinglong-server
"$QL_SHADOW_BIN" --native-scheduler "$QL_DATA_DIR/db/database.sqlite" 101,102
```

要求 Linux、同一 PID 命名空间、相同的本地时区、已迁移的 SQLite 数据库，以及可用的 task 和 ql。独立模式用当前 Rust 可执行文件监护任务。父进程退出或回执发布失败时，监护进程用触发 ID 和进程身份核对数据库，复用现有退出结算。数据库繁忙时已发布的回执留待恢复。若文件系统与数据库都不可写，不能保证恢复真实退出码。其他模式继续使用 shell/cron-command.py 和 back/shared/managedExit.cjs，用户任务也可能需要 Node。

在禁网临时容器里启动独立面板、创建一个任务后，可运行 python3 server/tools/standalone-exit-contract.py。测试只在数据库副本注入触发记录，覆盖孤儿进程、锁争用、缺少回执目录、身份不符和重复恢复。

- 规则按本地时间编译，最小堆按下个时间点唤醒。保留主规则、附加规则和原有槽位 ID。重启时分别处理已接收的等待任务和补跑窗口内最近一次错过的触发。同一计划时间的重复请求由 SQLite 主键去重。
- 复用 `CronConcurrencyWaiters` 和 `CronConcurrencyLeases`，按历史耗时和等待时间排序，等待满 30 秒后优先。手动、系统和其他调度进程共享额度。识别旧版本未建租约的存活进程及停止请求中的子进程。排队期间重新读取并发限制，满载时由进程统一轮询。空队列不轮询 SQLite。
- 生产独立模式下，全部等待者由当前 Rust 进程管理且剩余名额不足时，每轮至多提前一个可执行的单实例定时任务。先看入队时间和计划时刻，同批有多个可分配名额时再优先考虑上次实际运行时间较长的任务。只剩一个可用名额时，同批沿用原顺序。等待满 30 秒、手动、开机、恢复和允许多实例的任务保留原位置。共享调度和回退仍按原顺序分配。认领时继续执行原有的计划版本、排队过期、停止和单实例重叠检查。
- 启动前先提交进程身份、租约、实例和任务状态，再通过管道授权。提交失败不会执行命令。只结算所选任务中由该实验调度器创建的回执。重启后等待仍存活的监护进程退出，缺少明确结果时保留未知状态。
- 首次加载成功后输出 `ready`。使用 SIGHUP 重新加载同一组 ID，配置不合法时保留上次快照。变更接管范围需重启。SIGTERM 或 SIGINT 停止接收新任务，等待在途命令完成，保留未启动队列供重启恢复。进程的就绪信号独立于 HTTP 的 gRPC 健康探针。

只检查日历可使用 `--cron-slots`，从标准输入逐行读取 JSON，输出毫秒时间戳数组，游标不包含自身。无效规则返回空数组。下例不会打开数据库。

```sh
echo '{"schedule":"0 30 1 * * *","after":1793505599000,"count":3}' | TZ=America/New_York "$QL_SHADOW_BIN" --cron-slots
```

在 dev 的隔离容器里设置下节的基线与 `QL_SHADOW_BIN` 后运行 `node -r ts-node/register/transpile-only server/tests/contracts/timer-contract.test.cjs`。测试会加载 develop 原始调度代码、启动真实监护进程，并在临时目录用可控任务记录实际触发。

在独立 dev 容器先初始化并登录测试账号，把会话写入 `/ql/data/session`，保持任务表为空，使用 `QL_TEST_NATIVE_ONLY=absent` 和 `/panel/` 前缀。运行 `python3 server/tools/scheduler-fairness.py`。测试通过 HTTP 创建任务，用两个手动任务占满并发名额，让两批定时任务跨周期排队，再检查旧批重载任务的排位与启动、退出次数。另测真正重叠时的单实例跳过、已有任务时跳过、允许多实例并发。此测试使用独立数据目录，不和长测复用。

长测在 dev 宿主机上用 `python3 server/tools/scheduler-pressure.py sample 目录 面板宿主机PID` 采样，使用与写锁观察相同的目录和结束标志。运行 `scheduler-soak.py` 后创建 `done`，等采样退出，再用 `python3 server/tools/scheduler-pressure.py report 目录` 对齐每 6 秒一批的调度与 CPU 计数。主线程可运行等待来自 `schedstat`，容器配额限流来自 `cpu.stat`，宿主机与容器的压力分别来自 PSI。计数按采样结束时刻归入对应批次，跨 CPU 累计限流时间可能超过墙钟时间。宿主机压力也包含被测负载，不能单凭压力或观察进程采样间隔判定外部抢占。

### 原生 HTTP 调度与任务控制

仅在隔离 Linux 测试副本上启用。使用已完成迁移的 database.sqlite、keyv.sqlite 和相同的 JWT_SECRET。确保所选计划已从其他调度器撤下。此模式由 Rust HTTP 进程持有数据库旁的计时器锁，不能与独立 Rust 计时器并用。省略环境开关时仍按原来的方式启动面板。

```sh
QL_RUST_SCHEDULER=native QL_RUST_CRON_IDS=101,102 \
  "$QL_SHADOW_BIN" --http "$QL_DATA_DIR/db/database.sqlite" 5701
```

- Linux 标准镜像中，Rust 监护进程仅对已绑定日志且参数可确定的任务尝试直接执行。支持部分普通外部命令、显式解释器和隐式 JS、MJS、Python 脚本，可传拼接引用、转义空格、空字符串和 `--key="a b"` 一类字面量参数。支持可确认的工作目录、隐式脚本的 `now` 与 `--` 参数，并保留原语言预加载器和入口标记。隐式脚本直接带位置参数时，若生成的环境文件非空，仍由包装脚本处理变量清理。隐式 Shell、TypeScript、命令替换、变量展开、管道、任务钩子、超时、无法确认的目录和配置均沿用包装脚本。设置 `QL_RUST_DIRECT=0` 后重启调度器可关闭直启。
- 逗号分隔的 ID 限制了定时器和手动控制的范围。只有明确设置 `QL_RUST_CRON_IDS=all` 才会自动纳入全库新任务。Linux 上监听数据库目录改动，将相邻写入合并后读取一次 SQLite 的 data_version，文件发生变化后先在 2 秒内再核对一次，完整静默窗口后将兜底间隔放宽至 10 秒。若文件系统静默丢失通知，未观测到的外部写入可能延后至下次核对。没有文件监听、计划无效、系统 crond 在运行、订阅或依赖作业活跃时保留 250 毫秒检查。订阅按最近到期时间提前唤醒，定时任务、手动操作、取消和子进程退出保持独立唤醒。检测到外部提交后核对规则和命令，保留未变更的触发游标。计划无效时拒绝新快照，健康检查返回 503，原有任务在出队前仍须匹配数据库。修正后自动恢复。健康响应沿用 `services.grpc` 字段表示调度器就绪，此模式通过进程内请求验证调度循环，无需 Node gRPC 服务。
- 面板与 Open API 分别使用 `/api/crons` 和 `/open/crons`。支持 `PUT /run`、`PUT /stop` 及 `POST /:id/instances/:instanceId/stop`。写入前复核会话或应用的 `crons` 权限。对未接管的 ID 和包含其他执行器在途任务的批量停止返回 409。手动执行允许定时器已禁用的任务，保存提交快照，复核命令、禁用状态、修订和排队令牌，使用同一全局队列。
- 手动执行的 `PUT /api/crons/run` 和 `PUT /open/crons/run` 保留 5 秒调度回复时限。正常提交返回 200。超时发生在最终提交决策之前时，调度器取消本次提交并返回 503。若已进入提交阶段且尚无确定结果，返回 202，`data` 中每项包含 `taskId`、`triggerId` 和 `state: "pending"`。此时请先核对执行记录，避免重复提交。可按对应前缀调用 `GET /api/crons/{taskId}/triggers?ids={triggerId}` 或 `GET /open/crons/{taskId}/triggers?ids={triggerId}`。202 不保证最终提交成功，暂未查到记录也可能是事务尚未完成。客户端断连或代理超时同样需要核对结果。
- 停止请求先落库，按实例、进程出生身份和回执路径验证 Rust 或 Python 监护进程，再使用 Linux pidfd 终止其子进程。依靠监护进程收养孤儿进程并等待退出，保留输出与退出回执。批量重试使用相同的 Idempotency-Key。8 秒内未能确认退出时返回 503，已提交的停止请求继续处理。跨 PID 命名空间、监护进程自身被强杀后的孤儿树、旧版无身份进程不在本轮保证范围内。
- 在 dev 的独立 PID 命名空间中用下节的基线和二进制运行 `node -r ts-node/register/transpile-only server/tests/contracts/control-contract.test.cjs`。测试使用真实监护进程和临时任务，比较 develop 提交结果，核对 HTTP、日志、进程及账本。实验接口单独验收，尚未计入默认面板的全量路由成功数。

### 周期任务管理与调度交接

在上述原生 HTTP 模式下，`/api/crons` 和 `/open/crons` 另有以下 13 条方法和路径组合。读取接受面板会话、`crons` 或 `crons:read`，写入只接受面板会话或 `crons`。ID 选择限制调度和写入，不裁剪面板的全库查询。

| 方法 | 相对路径 | 行为 |
| --- | --- | --- |
| GET | 根路径、`/:id`、`/detail?log_path=...`、`/preview?schedule=...` | 列表和按 ID 详情显示运行、排队状态及下次触发时间。按日志路径查原始记录。预览返回三个时刻和时区 |
| POST、PUT、DELETE | 根路径 | 创建、编辑和批量删除。创建要求 `all`。带脚本、命令、订阅或修订的删除先复核整批条件 |
| PUT | `/enable`、`/disable`、`/pin`、`/unpin` | 批量启停和置顶。启用时重新校验全部生效规则 |
| POST、DELETE | `/labels` | 批量添加和移除标签，保持既有顺序 |

计时器持有者在同一个 SQLite 写事务中更新任务、预备新计时器、校验定时队列并写计划审计。保留未变任务的触发游标。提交成功后立即交换计时器，再回复请求。手动排队项在派发前复核原快照。正在执行的实例仍按原身份结算。数据库回滚可能留下已创建的空日志目录。

默认仍须先撤销其他调度源。仅在独立 dev 副本中测试从运行中的 Node 调度器接管时，可用以下配置。要求 Node 和 Rust 共用数据目录、时区、调度锁及 gRPC 双向 TLS 证书。停止外部写入，排空 Node 任务，确认系统 crond 没有相同计划。保留原 Node 调度服务供交还。

```sh
QL_SCHEDULER=node GRPC_PORT=5500 QL_RUST_CRON_HANDOFF=node \
  QL_RUST_SCHEDULER=native QL_RUST_CRON_IDS=all \
  "$QL_SHADOW_BIN" --http "$QL_DATA_DIR/db/database.sqlite" 5701
```

接管期间持有 develop 的 `crontab.list.scheduler.lock`。预检通过后经 mTLS 提交空的全量快照，收到确认才启动 Rust 计时器。正常退出等待本地子进程结算，按最新数据库交还已启用的周期计划。撤销注册后启动失败也会尝试交还。保留原服务时禁止并行直接调用注册 RPC。未启用持久调度时，锁失效、强杀、断网或 Node 重启后需要人工核对所有权和在途任务，再从数据库恢复单个调度器，不能假设已自动交还。

默认配置仍拒绝新增或启用特殊计划，返回 409。未启用下述开关时，原启动流程和异常退出时的 Node 报告器保持原样。在同一隔离环境执行 `node -r ts-node/register/transpile-only server/tests/contracts/plans-contract.test.cjs`，测试会启动真实 develop gRPC 调度器、Rust 服务和临时任务，退出后销毁副本。

### 持久调度与中断恢复（仅限隔离副本）

在上述原生 HTTP 全库模式下增加 `QL_RUST_DURABLE=1`。启用前先停用旧定时源，或按上节显式接管仍在运行的 Node 调度器。只在实验副本上使用，保留同一份 SQLite 数据、时区和进程命名空间。整个恢复期间保持配置一致。此模式会写入三张实验表。

- `RustCronCursors` 保存每条规则下一个尚未入队的计划时间，游标推进和入队在同一事务提交。独立面板重启时，`catchup_seconds=0` 或未配置表示跳过停机期间未触发的时间点。正值按主规则和各条额外规则分别补窗口内最近一次，同时受任务修订时间、已处理游标和触发 ID 限制。运行中重载保留未变规则的游标。停机前已接收的任务单独核验恢复资格和原始排队期限。开机、一次性任务及显式 Node 调度权交接沿用各自的恢复流程。
- `RustCronSpecial` 保存逻辑启动标识的摘要和已提交的一次性目标。先准备依赖，再由启动方指定 `QL_RUST_BOOT_ID`。同一轮启动重用同一个标识，只有下一次逻辑启动才更换。该轮第一次加载时把启用的 `@boot` 任务以 `boot` 来源和启动标记一起提交。热更新、进程重启和本轮新增的任务不重复提交。禁止同时调用 Node 的开机入口。
- 裸 `@once` 仍由用户手动运行。额外启用 `QL_RUST_ONCE_AT=1` 时支持 `@once <10 位 Unix 秒或 13 位毫秒>`。这是实验扩展。相同任务和目标时间只提交一次，写入 `scheduled_at` 并复用手动执行快照。已过期的目标在下次启用时提交，修改为其他时间可以重新安排。
- `RustCronTransfer` 在撤下 Node 快照前记录边界。重新启动时必须保留相同的交接模式。等待共享锁过期，重新验证服务、计划和在途任务后再请求全量替换。交还期间先记录意图，在 Node 确认后覆盖截至回执的计划并排空已接收任务，最后清除交接记录和游标。Node 离线、仍有未排空的其他调度源或失去共享锁时拒绝继续。不能依靠该记录自动拉起进程或防止其他程序绕过锁直接注册。
- 可选的 `QL_RUST_CROND_DIR` 指向专用、由 root 持有且仅 root 可访问的绝对路径，供同容器的 BusyBox `crond -f -c "$QL_RUST_CROND_DIR"` 使用。只处理有管理标记的 root 计划文件，拒绝覆盖现有的非托管文件。原子写入和回读后通过 `cron.update` 通知守护进程。可移植的五字段计划只写到期信号，脚本由 Rust 队列统一授权。缺失信号超过 2.5 秒后由日历补发。其余规则留在 Rust 计时器。不替换宿主机 crontab 或原有 `crontab.list`，旧系统计划须另行停用。
- 仅在进程身份、未授权证明和退出证据一致时才重新投递未启动的任务。已经授权且没有明确退出信息的任务保留 `unknown` 状态，需结合外部结果核对。SQLite 无法与任意脚本的外部副作用原子提交。具有外部写入的脚本应使用 `QL_TRIGGER_ID` 做幂等处理。

隔离 Linux 测试使用 `QL_TEST_BUSYBOX` 目录中的 musl 加载器 `ld` 和 `busybox`，执行 `node -r ts-node/register/transpile-only server/tests/contracts/transfer-contract.test.cjs`。测试创建临时数据库和独立 spool，启动 develop 的 mTLS 调度器，在撤下及交还已应用但尚未回复时强杀 Rust 进程，同时验证队列积压、开机和一次性任务、真实分钟边界、授权证明和缺失回执。

### 容器启动与原系统计划切换（实验开关，默认关闭）

限 Linux 单实例隔离副本。先保存一致的数据库、配置和系统计划备份，停用外部调度源并排空旧任务。使用本分支入口与编译后的 Node 面板。镜像尚未自动安装 Rust 二进制。

- 通过容器环境传入 `QL_RUST_STARTUP=1` 和可执行文件绝对路径 `QL_RUST_BIN`，默认路径为 `$QL_DIR/bin/qinglong-runtime-shadow`。系统调度沿用 `QL_SCHEDULER=system` 或自动检测，`QL_RUST_CROND_DIR` 指定原 BusyBox 目录，默认解析 `/etc/crontabs`，要求 root 持有且组和其他用户不可写。
- 入口记录秒级启动边界，默认以内核启动标识和容器 PID 1 创建时刻区分开机。PM2 或调度进程重启不重复执行开机任务。重建容器算一次新启动，需要跨容器沿用同次启动时显式复用 `QL_RUST_BOOT_ID`。
- 主进程只派生 HTTP 工作进程，不启动 Node gRPC 或初始化调度证书。Express 完成外层认证，环境和依赖就绪后由 HTTP 进程拉起 Rust。HTTP 工作进程退出会终止其 Rust 子进程，子进程异常退出会按退避策略重启。Node 仍承担启动引导、外层 HTTP 服务及异常退出报告。
- Rust 持有数据库锁和调度计划锁，在 SQLite 写事务中校验 develop 生成的完整命令，保存原计划及清退配置到 `RustCronProduction`。遇到未知青龙命令、旧任务未排空或目录变化时拒绝接管。旧包装器迟到的写入由 `RustCronFence` 拒绝，已启动的旧任务按任务、规则和派发分钟排重。独立启动不需要 mTLS 撤销请求。保留旧版在线交接实验用于差分验证。
- Rust 注释旧配置，原子发布 BusyBox 到期信号并管理前台 crond，保留外部条目和注释。游标和执行记录用于恢复托管任务。外部条目仍沿用 crond 语义。并发修改单独序列化写入系统配置，Rust 在分配许可时读取共享额度。
- 为兼容既有调用方，`/api/health` 与 `/open/health` 仍使用 `services.grpc` 表示调度是否可用。独立模式直接检查 Rust 计时器和数据库，未就绪或超时返回 503，不自动回切 Node。禁用实验开关后恢复原 gRPC 探测。

#### 显式回退到 Node 与原系统 crond

候选流水线从同一份面板和同一份目标二进制构建独立镜像及配套回退镜像。回退归档名为 `ql-rollback-<目标>-<提交>`，与升级包分开保存。解包后在归档目录执行 `sha256sum -c SHA256SUMS`，核对 `image.json` 中的目标、提交、独立镜像 ID 和二进制 SHA-256，再执行 `docker load -i image.tar.gz`。使用 `image.json` 中的镜像 ID。Alpine 选择对应的 musl 目标，Debian 选择 glibc 目标。勿挂载其他镜像的可执行文件覆盖内置版本。

默认调度模式是 `node`。使用 BusyBox 时，两侧都要显式指定 `QL_SCHEDULER=system` 并持久化同一份 `/etc/crontabs`，不得在另一容器同时运行 crond。x64 Alpine 的候选验收额外记录 `crond.json`，覆盖真实分钟的面板规则、外部规则及接管前后的执行归属。

1. 单实例停机，先保留一致备份。核对未决退出回执，处理仍待执行的扩展 `@once 时间戳` 任务。旧调度器无法表示这些计划，存在未消费的扩展计划时回退会停止。
2. 复用同一数据卷、原时区、原调度模式和 BusyBox 目录。去掉 `QL_RUST_STARTUP` 和 `QL_RUST_PANEL`，通过容器环境设置 `QL_RUST_ROLLBACK=1`，使用配套镜像内置的 `QL_RUST_BIN`。同时请求接管和回退会拒绝启动。
3. 入口暂缓系统 crond。Node 启动空的目标 gRPC 服务。Rust 持锁时先由 Node 生成并安装系统计划，核验磁盘内容后通过专用管道确认。Rust 再排空在途工作，按原始游标补齐停机窗口，通过 mTLS 移交即时快照，覆盖到确认时刻。随后 Node 复核系统文件、按原调度模式注册计划并恢复并发额度。系统模式保留原用户条目，核对实际安装内容和配置副本。重试共用 SQLite 中的回退启动标识。
4. 注册、健康检查和文件核验均通过后，在事务中撤销系统写入限制、接管记录和游标，保留历史、特殊任务去重记录和外部条目。移除 `config/.rust-scheduler` 后允许 crond 启动。确认健康、任务执行和用户条目，再去掉回退开关。下次可直接以相同的 Node 模式启动。
5. 如中途断电或发布失败，保持相同配置重新执行回退。文件内容与已记录版本不符时应先人工核对，禁止直接删除接管标记。外部副作用缺少回执时仍需使用触发 ID 对账。恢复流程无法覆盖存储设备丢写或多实例同时抢占。

在 env-access dev 的独立 `/tmp/ql-standalone.*` 目录准备 develop 副本 `base`、本分支入口与 `server`、编译后端 `compiled`、`build/release`、`tools` 和 `extra` 的 Node 依赖及 `musl/{ld,busybox}`。用 `QL_DEV_FIXTURE="$PWD" bash server/tools/startup-contract.sh 512 normal512` 运行全流程，追加环境变量 `QL_TEST_INTERRUPT_RETURN=1` 并更换测试名可模拟计划安装后确认丢失，另测 1024。禁网容器只运行记录触发 ID 的测试命令。覆盖独立启动、暂停时 503、在途强杀、脏事务容器重建、变更计划后回退、旧定时器及 BusyBox 实际执行、再次正常启动。

### 任务执行历史、日志和状态回执

原生 HTTP 调度模式还注册下列 6 条接口，前缀和权限与周期计划相同。读取依据任务 ID 限制实例和触发记录的归属。写入必须在接管范围内。未设置 `QL_RUST_SCHEDULER=native` 时保留原有路由行为。

| 方法 | 路径 | 兼容行为 |
| --- | --- | --- |
| GET | `/:id/instances` | 默认返回全部实例，仅 `paged=true` 启用分页或指定 ID 的查询。暂未确认退出时隐藏结束时间和退出码 |
| GET | `/:id/triggers` | 按时间和 ID 定位下一页，或按 ID 列表查询。保留队列等待时间、冲突和待确认状态 |
| GET | `/:id/daily-results` | 按服务本地日期读取最近七天。分别返回实际退出、统计入账和补录次数 |
| GET | `/:id/log`、`/:id/logs` | 读取日志片段及同目录文件列表。单个日志可指定实例或触发 ID，两者均经校验后优先按实例读取。支持 UTF-8 字节游标、文件重写和路径切换 |
| PUT | `/status` | 处理带执行标识的回执和旧版 PID 回调。任务、实例、触发记录和统计在同一 SQLite 写事务中更新。重复回执不能重复入账，监护进程持有的任务仍由监护进程结算 |

在隔离 dev 副本中运行 `node -r ts-node/register/transpile-only server/tests/contracts/events-contract.test.cjs`。可通过 `QL_TEST_ZONE` 指定时区。测试将 develop 原版 Express 路由与 Rust 指向相同临时数据库，读取比较响应，写入使用独立的任务行比较持久化结果。另测回执并发重试、写统计失败时整笔回滚、强杀后重放及跨任务日志隔离。无效请求主要比对 HTTP 状态码，尚未逐字段对齐全部 Joi 错误正文。测试范围不含系统 crond 的生产接线。

### 任务视图和系统计划导入

在同一原生调度模式下，面板和 Open API 另有以下 7 条路径。应用必须有 `crons` 写权限。已有的 `GET /views` 仍允许 `crons:read`。

| 方法 | 相对路径 | 行为 |
| --- | --- | --- |
| POST、PUT、DELETE | `/views` | 创建、编辑及批量删除。编辑保留省略的筛选、排序及关联方式，显式传入 `sorts: null` 清除排序 |
| PUT | `/views/move` | 按前端的 `id`、`fromIndex`、`toIndex` 移动。按 position 降序定位邻居，超出边界时在同一事务内重排 |
| PUT | `/views/disable`、`/views/enable` | 批量隐藏或显示视图，检查调度就绪状态。视图 ID 独立于任务 ID，不改变同号任务的计划 |
| GET | `/import` | 仅允许全库接管。执行固定的 `crontab -l`，读取五字段规则和别名。按命令和原始规则匹配已有行，保留名称和禁用状态，反向遍历并为新增任务生成名称 |

导入有写入副作用。仅在隔离副本中使用。需事先停止相同任务的其他调度源，原生导入不会卸载系统 crond 的计划。读取上限为 1 MiB、超时 3 秒，空表和未配置用户计划按空输入处理。读取期间不持有数据库写锁。提交前复核权限，并在单个事务内保存任务与计划审计，提交成功后切换计时器。数据回滚时可能留下空日志目录。

与 develop 的异步回调有几处有意差异。Rust 等待写入完成才返回 `{"code":200}`，读取失败、超限或无法安装计划时报告失败。重复行在一次导入中只处理一次。`HEAD` 校验权限但不会触发导入。仅接管部分任务时导入返回 409。系统计划文件发布和生产环境调度权交接仍需独立验证。

在隔离的 dev 容器内运行 `node -r ts-node/register/transpile-only server/tests/contracts/views-contract.test.cjs`。测试使用临时目录中的 crontab 命令、真实 develop 路由和 mTLS 调度器，对照操作响应、任务行和有效规则。最后等待整分钟触发一条临时任务并检查结算。

## 逐接口验收

将 `QL_PANEL_BASELINE_ROOT` 指向已按基线锁文件安装依赖的独立 develop 检出。以下命令启动独立 Node 基线进程、混合面板和回环 Rust 服务。所有断言通过后，会为基线的每条业务路由记录混合与原生的匿名拒绝结果、原生响应状态码和通过断言的业务成功样本。原生验收要求 HTTP 200、业务码 200、结果非 false，且受保护路径必须与基线的未登录响应一致。账户写入另行核对 SQLite 副本和会话效果。

```sh
node server/tests/contracts/migration-gate.cjs /tmp/panel-routes.json --require-native
```

通知测试默认只访问回环可配置端点。完整 25 类、33 组对照只在无外网的 dev 测试容器中执行。将 `notification-fixture.cjs` 中 fixed 列出的所有域名解析到 127.0.0.1，使用覆盖这些域名的临时测试证书。把 `QL_NOTIFY_FIXTURE_TLS` 指向含 server.key 和 server.crt 的临时目录，`NODE_EXTRA_CA_CERTS` 和 `CURL_CA_BUNDLE` 均指向该证书，`QL_SMTP_SERVICES` 指向镜像的邮件目录文件。测试启动容器内的 443 和 465 监听器，要求网络接口只有 lo。证书、临时凭据和配置在测试后销毁。这里验证请求、模拟回复和落库，未验证第三方真实送达。

退出码 2 表示报告已生成，仍有路由缺少原生成功样本。测试本身失败时退出码为 1。完整切换还须单独验证写入、副作用、恢复、长连接和服务退出。

## 私有任务查询

```sh
server/target/release/qinglong-server "$QL_DATA_DIR/db/database.sqlite"
```

启动后第一行是套接字路径。复制到下列命令的 SOCKET，分别查询任务视图和指定日志路径的任务。响应含任务命令，套接字仅供本地对照工具使用。

```sh
curl --unix-socket "$SOCKET" http://localhost/api/crons/views
curl --unix-socket "$SOCKET" --get --data-urlencode 'log_path=example/task.log' http://localhost/api/crons/detail
```

使用 Ctrl-C 或 SIGTERM 停止。每次启动都会分配新的私有目录，正常退出时自动清理。并行查询上限为 4，超过时返回 HTTP 503。

安装仓库的 Node 依赖并构建上述二进制后，可运行同库对照。测试自行创建临时数据库，启动 develop 的 Express 任务路由和 Rust 服务，验证空结果、排序、字段类型、更新可见性、删除和写请求拒绝。

```sh
TS_NODE_PROJECT=back/tsconfig.json node -r ts-node/register/transpile-only --test server/tests/contracts/contract.test.cjs
```

该模式覆盖两个任务查询。带用户会话的接口使用上面的面板模式。
