# 系统设置浏览器回归

从仓库根目录执行下面的命令。镜像必须已包含要验收的前端构建、完整青龙服务和 Debian 12 环境。测试会创建自己的容器和数据卷，仅绑定宿主回环地址。需要 Docker、Node.js、curl、ssh-keygen、Playwright 和 Chromium 或 Chrome。

```bash
PANEL_IMAGE=your-local-qinglong-image \
E2E_OUTPUT_DIR="$(mktemp -d)" \
bash test/e2e/settings/run.sh
```

默认使用能解析为 `playwright` 的包及 Chrome 的 `chrome` 通道。可指定 `PLAYWRIGHT_MODULE` 为 Playwright 的模块名或本地 `index.mjs` 绝对路径，`BROWSER_CHANNEL` 为已安装的通道，或以 `BROWSER_EXECUTABLE` 指向浏览器。容器默认使用 internal Docker 网络、1 vCPU 和 512 MiB 内存，可通过 `E2E_CPUS` 和 `E2E_MEMORY` 调整。`QL_UI_DIST` 可指向本地构建的 dist，作为只读目录挂载。每次运行验证实际 HTTP 返回的首页和应用入口的 SHA-256，与磁盘或镜像一致后写入 `ui-build.json`。主机端口由 Docker 分配，`E2E_PORT` 可指定空闲端口。设置作为容器内的本地夹具通过回环端口 17641 提供，宿主不需要预留这个端口。

可在命令末尾指定一个或多个测试范围。默认执行桌面和移动端标签盘点、`desktop-ops` 和 `mobile-actions`，再在全新面板上执行同一组 `mobile-ops`。原有结果保存在输出目录，新增移动操作结果保存在其 `mobile-ops/` 子目录。例如单测一组时使用 `bash test/e2e/settings/run.sh desktop-security`。桌面分组包括 `desktop-security`、`desktop-app`、`desktop-notification`、`desktop-client`、`desktop-dependence`、`desktop-other`、`desktop-logs` 和 `desktop-about`。用 `E2E_MATCH` 可按用例标题的正则表达式筛选。首次安装、生成账号及每个浏览器上下文的真实登录均由脚本完成。

- 桌面用 1440 × 900 视口，移动用 Pixel 7 的 Chromium 触屏仿真。两端遍历 10 个实际设置页签，测文档总宽并保存页面快照；移动端通过触摸滑动切换溢出的标签。
- 两端共用 30 项操作断言，移动端另有 6 项触屏专项检查。覆盖修改登录凭据、TOTP 激活和二次登录、头像裁剪、应用权限和密钥、通知渠道表单、回环 Webhook 发送与日志、登录 IP 黑名单、客户端 IP 诊断、依赖镜像及缓存、面板与保留策略、时区/主题/语言、SSH 配置、备份和还原确认。
- APT 使用临时容器内独立的空软件包索引，收发不涉及实际软件包。黑名单用例只操作文档保留地址。浏览器中的更新检查使用本地响应，真实备份恢复在上传成功并确认覆盖之前取消；第三方通知平台、真实升级安装、重启和外部链接可用性不在此入口验证。
- 输出包含 JSON 断言结果、截图和页面结构，均写到 `E2E_OUTPUT_DIR`。活跃口令和临时 SSH 密钥不写入证据。容器与卷由退出清理函数移除。复跑请使用空的结果目录。
