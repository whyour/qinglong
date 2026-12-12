# 面板全页面端到端测试

用同一个本地镜像依次验证用户页面和系统设置。每套测试启动自己的空面板，浏览器会实际初始化账户、修改配置和创建数据。桌面和手机触屏视口使用 Chromium。两套测试均须成功，命令才以 0 退出。

从仓库根目录运行。准备 Docker、本机已有的面板镜像、Node.js 和可用的 Playwright/Chromium。

```sh
QL_UI_IMAGE=qinglong:local \
QL_UI_DIST="$PWD/static/dist" \
bash test/e2e/run.sh
```

`QL_UI_DIST` 可省略，省略时测试镜像内置前端。用独立构建的静态资源时，脚本验证 HTTP 返回的首页和主脚本与挂载文件的摘要一致。可用 `QL_PLAYWRIGHT` 和 `QL_BROWSER` 指定 Playwright 入口及浏览器的绝对路径。默认单容器 1 vCPU、512 MiB。浏览器需要访问原有的 Iconfont 脚本、青龙 Logo、标签页图标和登录背景 CDN；面板容器及测试业务数据仍使用隔离网络。可通过 `QL_UI_CPUS` 和 `QL_UI_MEMORY` 调整。

执行时会打印结果目录；也可设置 `QL_UI_OUTPUT`。用户页面的逐步断言、截图和环境清单写入 `pages/`，设置页的检查结果和截图写入 `settings/`。各套件可以单独执行以复现某一类失败。

- [用户页面、账户入口与异常路径](pages/README.md)
- [系统设置的十个标签页与真实操作](settings/README.md)
