# 青龙面板用户页端到端验收

入口为 `node test/e2e/pages/run.mjs`。它创建临时容器、仅限本地的网络和空数据卷，逐页启动桌面与触屏 Chromium，最后删除容器、网络和含临时凭证的目录。截图与 JSON 写入独立输出目录。

## 从空数据卷运行

准备 Docker、Node.js 20 或以上版本、Playwright 和 Chromium。镜像须已存在于本机，内含基于当前源码构建的青龙面板及 Ant Design 6 产物。若需覆盖镜像中的静态资源，将 `QL_UI_DIST` 指向 `npm run build:front` 输出的 `static/dist`。脚本会核对经 HTTP 提供的首页和 JS 入口的 SHA-256。

```sh
QL_UI_IMAGE=qinglong:local \
QL_UI_DIST="$PWD/static/dist" \
QL_UI_OUTPUT="$TMPDIR/ql-pages-results" \
node test/e2e/pages/run.mjs
```

如果 Playwright 没有安装在 Node 默认的模块解析路径，通过 `QL_PLAYWRIGHT` 指定其入口文件的绝对路径，例如项目外的 `node_modules/playwright/index.mjs`。`QL_BROWSER` 可指定 Chrome/Chromium 可执行文件。Linux 默认使用 Playwright 管理的 Chromium，macOS 默认使用系统 Chrome。资源默认 1 核和 512 MiB，可设置 `QL_UI_CPUS`、`QL_UI_MEMORY`。端口由 Docker 自动分配；日志和截图留在 `QL_UI_OUTPUT`，缺省在系统临时目录。

## 对已有的隔离测试面板执行

`gate.mjs` 接受 `BASE_URL`（也支持 `QL_UI_BASE`）和显式页面名称。它会创建账户、任务、依赖、脚本和订阅，仅用于任务单独创建的本机回环测试实例。首次运行要求面板尚未安装。`QL_UI_STATE`、`QL_UI_PASSWORD_FILE` 应指向私有临时目录中的文件；首次登录后其他页面可以重复使用这两个文件。订阅与依赖测试要求在同一容器启动本目录的 `fixture.py`，并将 pip 配置为 `no-index` 和 `find-links=/tmp/ql-ui-offline-wheelhouse`。`run.mjs` 自动设置这些前置条件。

```sh
session_dir="$(mktemp -d)"
export BASE_URL=http://127.0.0.1:5701
export QL_UI_STATE="$session_dir/storage.json"
export QL_UI_PASSWORD_FILE="$session_dir/password"
export QL_UI_OUTPUT="$TMPDIR/ql-pages-results"
node test/e2e/pages/gate.mjs initialization login home navigation 404 error
node test/e2e/pages/gate.mjs crontab dashboard env config script log diff
```

`run.mjs` 默认按依赖顺序执行全部页面，并在测试结束后用 Python 实际导入两个已安装包。手动按页运行时，先验证 `crontab`，其产生日志供 `log` 使用。依赖用例从空数据卷各安装一次本地 wheel，重新执行完整安装流程请创建新实例。

| 页面 | 操作与断言 |
| --- | --- |
| 首装、登录 | 手机检查账户表单，桌面完成一次性安装。两端提交错误密码，再验证成功登录。 |
| 侧栏导航 | 从首页实际点击全部菜单，对照每个 URL 与页面标题，经设置返回仪表盘。手机通过页头打开抽屉。 |
| 首页、404、错误页 | 根路由进入仪表盘，未知路由返回首页，浏览器局部替换健康探针验证超时重试与错误详情。 |
| 仪表盘 | 显示资源和调度统计说明，点进今日成功详情。 |
| 定时任务、日志 | 创建并编辑任务，重新载入确认，手动运行后读取实际进程输出。通过文件浏览器读取日志，在桌面下载并比对内容。 |
| 环境变量 | 创建并编辑独立变量，刷新后核对持久化值。 |
| 配置 | 使用 Monaco 或 CodeMirror 追加一行注释，重新读取并比对完整原文，验证换行设置持久化。 |
| 脚本 | 新建脚本、用编辑器修改并保存，刷新并重新选择文件核对内容，打开历史抽屉。 |
| 对比 | 桌面编辑修改侧并保存、刷新核对，双端切换到另一份样本，手机核对实际源和目标标题。 |
| 订阅 | 通过面板创建并持久化单文件订阅，运行、检查日志并读取真实下载的脚本内容。 |
| 依赖 | 通过面板各安装一个本地 Python wheel，刷新并核对状态与安装日志。 |

`results.json` 汇总每个页面/设备的结果，`evidence/` 保存逐页 JSON，`screens/` 保存截图。失败会附带可访问性树和截图。`manifest.json` 记录静态资源哈希、后端构建信息与资源限制，`container-probes.json` 保存包导入结果与内存事件。移动用例使用 Chromium 触屏仿真。系统设置另有专项用例。真实外部订阅、包仓库、通知提供方与物理手机都不在本套件范围。
