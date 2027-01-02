<div align="center">
<img alt="" width="100" src="https://user-images.githubusercontent.com/22700758/191449379-f9f56204-0e31-4a16-be5a-331f52696a73.png">

<h1 align="center">青龙</h1>

简体中文 | [English](./README-en.md)

支持 Python 3、JavaScript、Shell 和 TypeScript 的定时任务管理平台

[![npm version][npm-version-image]][npm-version-url] [![docker pulls][docker-pulls-image]][docker-pulls-url] [![docker stars][docker-stars-image]][docker-stars-url] [![docker image size][docker-image-size-image]][docker-image-size-url]

[npm-version-image]: https://img.shields.io/npm/v/@whyour/qinglong?style=flat
[npm-version-url]: https://www.npmjs.com/package/@whyour/qinglong?activeTab=readme
[docker-pulls-image]: https://img.shields.io/docker/pulls/whyour/qinglong?style=flat
[docker-pulls-url]: https://hub.docker.com/r/whyour/qinglong
[docker-stars-image]: https://img.shields.io/docker/stars/whyour/qinglong?style=flat
[docker-stars-url]: https://hub.docker.com/r/whyour/qinglong
[docker-image-size-image]: https://img.shields.io/docker/image-size/whyour/qinglong?style=flat
[docker-image-size-url]: https://hub.docker.com/r/whyour/qinglong

[快速开始](#快速开始) · [试用 3.0](#试用-30) · [从 2.x 升级与回切](docs/releases/3.0.0.md)

[演示](http://demo.qinglong.online:4433/) · [反馈](https://github.com/whyour/qinglong/issues) · [Telegram 频道](https://t.me/jiao_long) · [打赏开发者](https://user-images.githubusercontent.com/22700758/244744295-29cd0cd1-c8bb-4ea1-adf6-29bd390ad4dd.jpg)

</div>

## 操作演示

用 30 秒看一遍青龙 3.0 开发版的操作流程。创建一个每天早上 8 点运行的任务，手动执行一次，再打开日志检查输出。

https://github.com/user-attachments/assets/d810297f-56a3-407a-9dd1-f0ffc7e39803

<details>
<summary>查看任务列表、执行日志和手机端仪表盘</summary>

![定时任务列表，显示定时规则、最近运行时间和下次运行时间](https://github.com/user-attachments/assets/ca1995d8-a8ec-4df4-901e-a7de187f562d)

![手动执行后，在任务日志中查看命令输出](https://github.com/user-attachments/assets/a3a915ab-d438-48a5-bf10-8e2e9d96a588)

<img src="https://github.com/user-attachments/assets/5992a9d6-86a0-4de8-bc36-af32b2ece39f" width="300" alt="手机端深色模式下的仪表盘">

</details>

## 功能

- 用 Cron 表达式安排任务，支持秒级调度。随时手动运行，查看执行耗时和日志。
- 订阅仓库或脚本，在线编辑脚本、环境变量和配置文件，管理运行依赖。
- 配置通知，在手机或电脑上查看任务状态，支持深色模式。
- 通过 [远程 CLI 与 Agent Skill](#远程-cli-与-agent-skill) 管理任务和订阅。

## 快速开始

### 用 Docker 安装稳定版

首次安装请使用新的数据卷。已有 2.x 实例请先阅读[升级与回切说明](docs/releases/3.0.0.md)。

```bash
docker run -d --pull=always --name qinglong --restart unless-stopped \
  -p 127.0.0.1:5700:5700 \
  -v qinglong-data:/ql/data \
  whyour/qinglong:latest
```

在运行 Docker 的主机上打开 <http://127.0.0.1:5700>，按提示创建管理员账号。上面的端口只允许本机访问。部署在远程服务器时，可以通过 SSH 端口转发访问。

### 创建第一个任务

1. 在「定时任务」中点击「创建任务」，名称填 `早安青龙`。
2. 命令填 `echo "Hello, Qinglong!"`，定时规则填 `0 8 * * *`，按面板时区每天早上 8 点执行。
3. 保存后点击「运行」并确认。打开「日志」，检查是否出现 `Hello, Qinglong!`。

## 部署

| 镜像 | 稳定版 | 开发版 |
| --- | --- | --- |
| Alpine | `whyour/qinglong:latest` | `whyour/qinglong:develop` |
| Debian | `whyour/qinglong:debian` | `whyour/qinglong:debian-dev` |

Alpine 的 `crond` 需要 root 权限。若要以非 root 用户运行，或脚本依赖无法在 Alpine 上安装，请选 Debian。非 root 部署时，在镜像名前添加 `--user qinglong`，并确保该用户能写入挂载到 `/ql/data` 的目录。

### 试用 3.0

3.0 开发版的面板和调度器由 Rust 实现，JavaScript 和 TypeScript 脚本仍由 Node.js 运行。[查看已发布的版本](https://github.com/whyour/qinglong/releases)。

下面的命令使用独立的容器、端口和数据卷。启动后访问 <http://127.0.0.1:5701>。

```bash
docker run -d --pull=always --name qinglong-preview \
  -p 127.0.0.1:5701:5700 \
  -v qinglong-preview-data:/ql/data \
  whyour/qinglong:develop
```

**从 2.x 迁移前**，先停止提交，等任务和订阅完成，停服并完整备份。旧面板不能直接在线升级到 3.0。不要让两个面板同时使用同一个数据卷。回切前先按[调度交接手册](server/docs/operations.md)核对并排空积压，直接换回旧镜像可能漏跑任务。

### Docker Compose 和 Kubernetes

[部署指南](deploy/README.md) · [Compose 示例](deploy/docker/docker-compose.yml) · [Kubernetes 部署](deploy/kubernetes/README.md) · [旧部署迁移](deploy/README.md#已有-compose-服务)

已复制到主机的 Compose 文件可以留在原目录。直接引用仓库 `docker/docker-compose.yml` 的脚本请改用 `deploy/docker/docker-compose.yml`，保留原项目目录，确认 `/ql/data` 仍指向原来的数据。

### npm 安装面板

在 Linux 空目录中执行 `npm install @whyour/qinglong` 安装稳定版。请先按[非 Docker 安装文档](README-NODE.md)准备系统依赖，并根据安装的版本选择启动方式。

使用 npm 12 安装 3.x 时请按[安装脚本授权说明](README-NODE.md#npm-12-安装脚本授权)检查运行时。

- **2.25.x 及更早版本**使用 Node 面板。按[旧版启动说明](README-NODE.md#legacy)配置 `QL_DIR`、`QL_DATA_DIR` 和系统服务。
- **3.0 发布后**，新装的 Rust 面板可在安装目录运行 `./node_modules/.bin/qinglong`，数据默认保存在 `$HOME/ql/data`。升级请另建安装目录，保留旧目录用于回切。

## 远程 CLI 与 Agent Skill

在管理端安装 [@whyour/qinglong-cli](https://www.npmjs.com/package/@whyour/qinglong-cli)，可通过 OpenAPI 管理远程面板。需要 Node.js 22.12 或更高版本，推荐 Node.js 24。面板内置工具也叫 `ql`，下例把远程 CLI 装到独立目录，避免命令冲突。

在「系统设置 → 应用设置」创建应用并按需授权。将示例地址换成你的面板地址，登录时按提示输入 Client ID 和 Client Secret。

```bash
npm install --prefix "$HOME/ql-cli" @whyour/qinglong-cli
QL_CLI="$HOME/ql-cli/node_modules/.bin/ql"
"$QL_CLI" login --url https://ql.example.com
"$QL_CLI" auth status --json
"$QL_CLI" task list --json
"$QL_CLI" subscription list --json
"$QL_CLI" --help
```

已有令牌可通过 `QL_URL` 和 `QL_ACCESS_TOKEN` 使用。设置 `QL_LANG=en` 可查看英文帮助。

- 远程管理 · [CLI 中文指南](cli/README.md) · [English guide](cli/README.en.md) · [命令参考](cli/skills/qinglong-cli/references/openapi.md) · [Agent Skill](cli/skills/qinglong-cli/SKILL.md)
- 本机执行与运维 · [内置工具](cli/LOCAL.md) · [本机 Skill](cli/skills/qinglong-local/SKILL.md)

## 文档

[安装指南](https://qinglong.online/guide/getting-started/installation-guide) · [内置 API](https://qinglong.online/guide/user-guide/built-in-api) · [内置命令](https://qinglong.online/guide/user-guide/basic-explanation)

## 开发

启动 Docker，使用 [.nvmrc](.nvmrc) 指定的 Node.js 版本。Corepack 会根据 [package.json](package.json) 中的 `packageManager` 选择 pnpm 版本，无需全局安装 pnpm。若本机的 5700 端口已被占用，启动前在 `.env` 中修改 `BACK_PORT`。

```bash
git clone --branch develop https://github.com/whyour/qinglong.git
cd qinglong
cp .env.example .env
corepack pnpm install --frozen-lockfile
corepack pnpm start
```

打开你的浏览器，访问 <http://127.0.0.1:8000>，开发服务器默认将 API 请求代理到后端的 5700 端口。

`corepack pnpm start` 使用本机 Docker 中的 Linux 构建环境编译 Rust 面板。修改 Rust 源码后会自动重启后端。开发数据使用当前工作树专属的 Docker 卷，不会挂载仓库的 `data` 目录。首次启动需要下载构建镜像和依赖。详见[开发与验证](server/README.md)。

## 链接

- [nevinee](https://gitee.com/evine)
- [crontab-ui](https://github.com/alseambusher/crontab-ui)
- [Ant Design](https://ant.design)
- [Ant Design Pro](https://pro.ant.design/)
- [UmiJS](https://umijs.org)
- [admin-server](https://github.com/sunpu007/admin-server)

## 名称来源

青龙，又名苍龙，在中国传统文化中是四象之一、[天之四灵](https://zh.wikipedia.org/wiki/%E5%A4%A9%E4%B9%8B%E5%9B%9B%E7%81%B5)之一，根据五行学说，它是代表东方的灵兽，为青色的龙，五行属木，代表的季节是春季，八卦主震。苍龙与应龙一样，都是身具羽翼。《张果星宗》称“又有辅翼，方为真龙”。

《后汉书·律历志下》记载：日周于天，一寒一暑，四时备成，万物毕改，摄提迁次，青龙移辰，谓之岁。

在中国[二十八宿](https://zh.wikipedia.org/wiki/%E4%BA%8C%E5%8D%81%E5%85%AB%E5%AE%BF)中，青龙是东方七宿（角、亢、氐、房、心、尾、箕）的总称。 在早期星宿信仰中，祂是最尊贵的天神。 但被道教信仰吸纳入其神系后，神格大跌，道教将其称为“孟章”，在不同的道经中有“帝君”、“圣将”、“神将”和“捕鬼将”等称呼，与白虎监兵神君一起，是道教的护卫天神。
