<div align="center">
<img alt="" width="100" src="https://user-images.githubusercontent.com/22700758/191449379-f9f56204-0e31-4a16-be5a-331f52696a73.png">

<h1 align="center">Qinglong</h1>

[简体中文](./README.md) | English

Schedule and manage Python 3, JavaScript, Shell, and TypeScript tasks.

[![npm version][npm-version-image]][npm-version-url] [![docker pulls][docker-pulls-image]][docker-pulls-url] [![docker stars][docker-stars-image]][docker-stars-url] [![docker image size][docker-image-size-image]][docker-image-size-url]

[npm-version-image]: https://img.shields.io/npm/v/@whyour/qinglong?style=flat
[npm-version-url]: https://www.npmjs.com/package/@whyour/qinglong?activeTab=readme
[docker-pulls-image]: https://img.shields.io/docker/pulls/whyour/qinglong?style=flat
[docker-pulls-url]: https://hub.docker.com/r/whyour/qinglong
[docker-stars-image]: https://img.shields.io/docker/stars/whyour/qinglong?style=flat
[docker-stars-url]: https://hub.docker.com/r/whyour/qinglong
[docker-image-size-image]: https://img.shields.io/docker/image-size/whyour/qinglong?style=flat
[docker-image-size-url]: https://hub.docker.com/r/whyour/qinglong

[Quick start](#quick-start) · [Try 3.0](#try-30) · [Migrate from 2.x or roll back](docs/releases/3.0.0.en.md)

[Demo](http://demo.qinglong.online:4433/) · [Issues](https://github.com/whyour/qinglong/issues) · [Telegram Channel](https://t.me/jiao_long) · [Buy Me a Coffee](https://www.buymeacoffee.com/qinglong)

</div>

## Product tour

In this 30-second walkthrough of the 3.0 development build, schedule a daily task for 8 a.m., run it manually, and check the log.

https://github.com/user-attachments/assets/3b57f9e2-1848-4030-af54-4f0bc560db11

<details>
<summary>View the task list, execution log, and mobile dashboard</summary>

![Scheduled tasks with their schedules, last runs, and next runs](https://github.com/user-attachments/assets/a45e1053-15b5-436d-974e-cc9b2279e912)

![Task log with the output from a manual run](https://github.com/user-attachments/assets/1023007b-5daf-49a0-9714-b61b17c43b4a)

<img src="https://github.com/user-attachments/assets/0ca0376f-d5dd-465e-907d-d047257aed90" width="300" alt="Dashboard in dark mode on a phone">

</details>

## Features

- Schedule tasks with Cron expressions down to the second. Run tasks on demand and inspect their duration and logs.
- Subscribe to repositories or scripts. Edit scripts, environment variables, and configuration files, and manage dependencies in the panel.
- Set up notifications and check task status on desktop or mobile, with support for dark mode.
- Manage tasks and subscriptions with the [remote CLI and Agent Skill](#remote-cli-and-agent-skill).

## Quick start

### Install the stable release with Docker

Use a fresh volume for a new installation. If you already run 2.x, read the [migration and rollback guide](docs/releases/3.0.0.en.md) first.

```bash
docker run -d --pull=always --name qinglong --restart unless-stopped \
  -p 127.0.0.1:5700:5700 \
  -v qinglong-data:/ql/data \
  whyour/qinglong:latest
```

Open <http://127.0.0.1:5700> on the Docker host and follow the prompts to create an administrator account. The port is bound to localhost. For a remote server, use SSH port forwarding.

### Create your first task

1. Open **Scheduled Tasks**, select **Create Task**, and name it `Morning check`.
2. Enter `echo "Hello, Qinglong!"` as the command and `0 8 * * *` as the schedule. This runs daily at 8 a.m. in the panel's time zone.
3. Save the task, select **Run**, and confirm. Open **Log** and look for `Hello, Qinglong!`.

## Deployment

| Base image | Stable | Development |
| --- | --- | --- |
| Alpine | `whyour/qinglong:latest` | `whyour/qinglong:develop` |
| Debian | `whyour/qinglong:debian` | `whyour/qinglong:debian-dev` |

Alpine's `crond` needs root privileges. Choose Debian for non-root deployments or dependencies that don't support Alpine. For non-root use, add `--user qinglong` before the image name and give that user write access to the directory mounted at `/ql/data`.

### Try 3.0

The 3.0 development build runs the panel and scheduler in Rust. Node.js still runs JavaScript and TypeScript scripts. Check [Releases](https://github.com/whyour/qinglong/releases) for published versions.

This example uses a separate container, port, and volume. Open <http://127.0.0.1:5701> after startup.

```bash
docker run -d --pull=always --name qinglong-preview \
  -p 127.0.0.1:5701:5700 \
  -v qinglong-preview-data:/ql/data \
  whyour/qinglong:develop
```

**Before migrating from 2.x**, stop accepting work, let tasks and subscriptions finish, stop the service, and make a full backup. The 2.x in-panel updater cannot install 3.0. Never run two panels against the same data volume. Before rolling back, [check and drain pending work](server/docs/operations.md) to avoid missing runs when switching images.

### Docker Compose and Kubernetes

[Deployment guide](deploy/README.md) · [Compose example](deploy/docker/docker-compose.yml) · [Kubernetes](deploy/kubernetes/README.md) · [Existing Compose deployments](deploy/README.md#已有-compose-服务)

Keep standalone Compose files in their original directory. For scripts that referenced `docker/docker-compose.yml` in a checkout, run `docker compose --project-directory "$PWD/docker" -f deploy/docker/docker-compose.yml config` from the repository root. Keep the original project name, environment files, and overrides. Verify that `/ql/data` still maps to the original directory before starting the service.

### Install the panel with npm

On Linux, run `npm install @whyour/qinglong` in an empty directory for the stable release. Check the [system requirements](README-NODE.md) first and follow the instructions for the version you installed.

For 3.x on npm 12, check `npm install-scripts ls` in the installation directory. If blocked, verify the package and version, then run `npm install-scripts approve @whyour/qinglong && npm rebuild @whyour/qinglong`.

- **Through 2.25.x**, follow the [Node setup guide](README-NODE.md#legacy) to configure `QL_DIR`, `QL_DATA_DIR`, and system services.
- **Once 3.0 ships**, start a fresh Rust installation with `./node_modules/.bin/qinglong` from the installation directory. Data defaults to `$HOME/ql/data`. For upgrades, use a new installation directory and keep the old one for rollback.

## Remote CLI and Agent Skill

Install [@whyour/qinglong-cli](https://www.npmjs.com/package/@whyour/qinglong-cli) on your workstation to manage a remote panel through OpenAPI. Use Node.js 22.12 or later, preferably Node.js 24. The panel's internal tool is also named `ql`. This example installs the remote CLI in a separate directory to avoid conflicts.

Create an application under **System Settings → Application Settings** and grant the permissions you need. Replace the example URL with your panel address. Enter the Client ID and Client Secret when prompted.

```bash
npm install --prefix "$HOME/ql-cli" @whyour/qinglong-cli
QL_CLI="$HOME/ql-cli/node_modules/.bin/ql"
"$QL_CLI" login --url https://ql.example.com
"$QL_CLI" auth status --json
"$QL_CLI" task list --json
"$QL_CLI" subscription list --json
"$QL_CLI" --help
```

To use an existing token, set `QL_URL` and `QL_ACCESS_TOKEN`. Set `QL_LANG=en` for English help.

- Remote management · [CLI guide](cli/README.en.md) · [中文指南](cli/README.md) · [Command reference](cli/skills/qinglong-cli/references/openapi.md) · [Agent Skill](cli/skills/qinglong-cli/SKILL.md)
- Local execution and maintenance · [Internal tools](cli/LOCAL.en.md) · [Local skill](cli/skills/qinglong-local/SKILL.md)

## Documentation

[Installation guide](https://qinglong.online/guide/getting-started/installation-guide) · [Built-in API](https://qinglong.online/guide/user-guide/built-in-api) · [Built-in commands](https://qinglong.online/guide/user-guide/basic-explanation)

## Development

Start Docker and use the Node.js version in [.nvmrc](.nvmrc). Corepack uses the pnpm version specified by `packageManager` in [package.json](package.json), so you can skip a global pnpm install. If port 5700 is in use, change `BACK_PORT` in `.env` before starting the development server.

```bash
git clone --branch develop https://github.com/whyour/qinglong.git
cd qinglong
cp .env.example .env
corepack pnpm install --frozen-lockfile
corepack pnpm start
```

Open your browser and visit <http://127.0.0.1:8000>. By default, the development server proxies API requests to the backend on port 5700.

`corepack pnpm start` builds the Rust backend in Linux using the local Docker engine and restarts it on source changes. Development data lives in a dedicated Docker volume per checkout. The first run downloads the build images and dependencies. See the [development guide](server/README.md).

## Links

- [nevinee](https://gitee.com/evine)
- [crontab-ui](https://github.com/alseambusher/crontab-ui)
- [Ant Design](https://ant.design)
- [Ant Design Pro](https://pro.ant.design/)
- [UmiJS](https://umijs.org)
- [admin-server](https://github.com/sunpu007/admin-server)

## Name Origin

Qinglong, the Azure Dragon, is also known as Canglong. In Chinese tradition, it is one of the Four Symbols and one of the [Four Spirits of Heaven](https://zh.wikipedia.org/wiki/%E5%A4%A9%E4%B9%8B%E5%9B%9B%E7%81%B5). It represents the east and spring, corresponds to wood in the Five Phases, and is associated with Zhen (震, Thunder) among the Eight Trigrams. Like Yinglong, Canglong is depicted with wings. The *Zhangguo Xingzong* (《张果星宗》) says, “Only a dragon with wings is a true dragon.”

The *Book of the Later Han* (《后汉书·律历志下》) describes the passing of a year. “The sun completes its circuit of the heavens. Cold and heat come in turn, the four seasons run their course, and all things change. Sheti shifts its position and the Azure Dragon moves to the next station. This is called a year.”

In the Chinese system of [Twenty-Eight Mansions](https://zh.wikipedia.org/wiki/%E4%BA%8C%E5%8D%81%E5%85%AB%E5%AE%BF), Qinglong is the collective name for the seven eastern mansions — Horn (角), Neck (亢), Root (氐), Room (房), Heart (心), Tail (尾), and Winnowing Basket (箕). Once the most revered deity in early Chinese star worship, the Azure Dragon later held a lower rank in the Daoist pantheon. Known as Mengzhang (孟章), it bears various titles in Daoist texts, including Dijun (帝君), Shengjiang (圣将), Shenjiang (神将), and Buguijiang (捕鬼将). Alongside Jianbing (监兵), the White Tiger, it serves as a guardian deity in Daoism.
