<div align="center">
<img width="100" src="https://user-images.githubusercontent.com/22700758/191449379-f9f56204-0e31-4a16-be5a-331f52696a73.png">

<h1 align="center">Qinglong</h1>

[简体中文](./README.md) | English

Timed task management platform supporting Python3, JavaScript, Shell, Typescript

[![npm version][npm-version-image]][npm-version-url] [![docker pulls][docker-pulls-image]][docker-pulls-url] [![docker stars][docker-stars-image]][docker-stars-url] [![docker image size][docker-image-size-image]][docker-image-size-url]

[npm-version-image]: https://img.shields.io/npm/v/@whyour/qinglong?style=flat
[npm-version-url]: https://www.npmjs.com/package/@whyour/qinglong?activeTab=readme
[docker-pulls-image]: https://img.shields.io/docker/pulls/whyour/qinglong?style=flat
[docker-pulls-url]: https://hub.docker.com/r/whyour/qinglong
[docker-stars-image]: https://img.shields.io/docker/stars/whyour/qinglong?style=flat
[docker-stars-url]: https://hub.docker.com/r/whyour/qinglong
[docker-image-size-image]: https://img.shields.io/docker/image-size/whyour/qinglong?style=flat
[docker-image-size-url]: https://hub.docker.com/r/whyour/qinglong

[Demo](http://demo.qinglong.online:4433/) / [Issues](https://github.com/whyour/qinglong/issues) / [Telegram Channel](https://t.me/jiao_long) / [Buy Me a Coffee](https://www.buymeacoffee.com/qinglong)

[演示](http://demo.qinglong.online:4433/) / [反馈](https://github.com/whyour/qinglong/issues) / [Telegram 频道](https://t.me/jiao_long) / [打赏开发者](https://user-images.githubusercontent.com/22700758/244744295-29cd0cd1-c8bb-4ea1-adf6-29bd390ad4dd.jpg)
</div>

**Release status**  This branch prepares panel `3.0.0-rc.0` and remote CLI `1.0.0-rc.0`. Neither candidate has been published. The stable npm versions are `2.25.0` and `0.1.5`, respectively. Read the [migration and rollback guide](docs/releases/3.0.0.en.md) before moving from 2.x.

![Scheduled tasks with status, schedule and recent run times](docs/images/tasks-en.png)

## Features

- Support for multiple scripting languages (python3, javaScript, shell, typescript)
- Support online management of scripts, environment variables, configuration files
- Support online view task log
- Support second-level task setting
- Support system level notification
- Support dark mode
- Support cell phone operation
- Manage panels through the [remote CLI and Agent Skill](#remote-cli-and-agent-skill)

## Version

### docker

The `latest` image is built on `alpine` and the `debian` image is built on `debian-slim`. If you need to use a dependency that is not supported by `alpine`, it is recommended that you use the `debian` image.

**⚠️ Important**: If you need to run Docker as a **non-root user**, please use the `debian` image. Alpine's `crond` requires root privileges.

```bash
docker pull whyour/qinglong:latest
docker pull whyour/qinglong:debian
```

When running the `debian` image as a non-root user, specify `--user qinglong`:

```bash
docker run -d \
  -v /path/to/ql/data:/ql/data \
  -p 5700:5700 \
  --user qinglong \
  --name qinglong \
  whyour/qinglong:debian
```

### npm

[3.0.0 · A new core — migration and rollback](docs/releases/3.0.0.en.md). Stop 2.25 and back up your data first. Switch Docker images or use a separate npm prefix.

Install the current stable version in an empty directory on Linux. Prepare Node.js, npm, Python 3 and your script dependencies first.

```bash
npm i @whyour/qinglong
```

- **Through 2.25.x**, configure `QL_DIR`, `QL_DATA_DIR` and the required system services before starting the Node panel. See [legacy setup](README-NODE.md#legacy).
- **From 3.0**, start a fresh Rust installation with `./node_modules/.bin/qinglong` in the same directory. Data defaults to `$HOME/ql/data`.

Keep existing installations intact. Follow the [upgrade and rollback guide](docs/releases/3.0.0.en.md) to switch versions.

## Deployment

[Docker Compose](deploy/docker/docker-compose.yml) · [Kubernetes](deploy/kubernetes/README.md)

If you copied the Compose file to your host, keep using it in the same directory. The repository no longer ships `docker/docker-compose.yml`. For scripts that referenced it, run `docker compose --project-directory "$PWD/docker" -f deploy/docker/docker-compose.yml config` from the repository root. Keep your original project name, environment files and overrides. Check that `/ql/data` still points to the original absolute path before starting the service. Never delete the old `docker/data/` directory.

[View Documentation](https://qinglong.online/guide/getting-started/installation-guide)

## Built-in API

[View Documentation](https://qinglong.online/guide/user-guide/built-in-api)

## Built-in commands

[View Documentation](https://qinglong.online/guide/user-guide/basic-explanation)

## Remote CLI and Agent Skill

Use the standalone npm package [@whyour/qinglong-cli](https://www.npmjs.com/package/@whyour/qinglong-cli) to manage a remote QingLong panel from your terminal or automation workflows. Create, update and run tasks and subscriptions, inspect logs, and manage applications, environment variables, scripts, configuration, dependencies and other OpenAPI resources. JSON output supports scripts and AI agents.

Requires Node.js >=22.12; Node.js 24 is recommended. Install the package to use `ql`:

```bash
npm install -g @whyour/qinglong-cli
ql login --url https://ql.example.com
ql auth status --json
ql task list --json
ql subscription list --json
ql --help
```

Create an application in the panel's System Settings → Application Settings and grant the required permissions. Enter its Client ID/Secret when prompted during login. Existing tokens are also supported through `QL_URL` and `QL_ACCESS_TOKEN`. Each command supports `--help`; set `QL_LANG=en` for English help.

The npm CLI manages remote panels. The panel's built-in executable is also named `ql`; use a separate installation directory on panel hosts to avoid replacing it. For local script execution and maintenance, see [panel-internal tools](cli/LOCAL.en.md).

[CLI guide](cli/README.en.md) · [简体中文](cli/README.md) · [Full command reference](cli/skills/qinglong-cli/references/openapi.md)

The package includes a [remote management skill](cli/skills/qinglong-cli/SKILL.md) covering authentication, command selection and result verification for AI agents. Local execution and maintenance have a separate [internal skill](cli/skills/qinglong-local/SKILL.md).

## Development

```bash
git clone https://github.com/whyour/qinglong.git
cd qinglong
cp .env.example .env
# Recommended use pnpm https://pnpm.io/installation
npm install -g pnpm@8.3.1
pnpm install
pnpm start
```

Open your browser and visit <http://127.0.0.1:8000>. The development server proxies API requests to the backend on port 5700.

`pnpm start` builds the Rust backend in Linux using the local Docker engine and restarts it on source changes. Development data lives in a dedicated Docker volume per checkout. The first run downloads the build images and dependencies. Use a separate 2.25.0 installation for the legacy Node panel. See the [development guide](server/README.md).

## Links

- [nevinee](https://gitee.com/evine)
- [crontab-ui](https://github.com/alseambusher/crontab-ui)
- [Ant Design](https://ant.design)
- [Ant Design Pro](https://pro.ant.design/)
- [Umijs](https://umijs.org)
- [admin-server](https://github.com/sunpu007/admin-server)

## Name Origin

The Green Dragon, also known as the Canglong, is one of the four elephants and one of the [four spirits of the heavens](https://zh.wikipedia.org/wiki/%E5%A4%A9%E4%B9%8B%E5%9B%9B%E7%81%B5) in traditional Chinese culture. According to the Five Elements, it is a spirit animal representing the East as a green dragon, the five elements are wood, and the season represented is spring, with the eight trigrams dominating vibration. Like the Ying Long, the Cang Long has feathered wings. According to the Zhang Guo Xing Zong (Zhang Guo Xing Zong), "a true dragon is one that has complementary wings".

In the Book of the Later Han Dynasty (後漢書-律曆志下), it is written: "The sun is in the sky, a cold and a summer, the four seasons are ready, all things are changed, the regency moves, and the green dragon moves to the star, which is called the year. (The Year of the Star)

Among the [twenty-eight Chinese constellations](https://zh.wikipedia.org/wiki/%E4%BA%8C%E5%8D%81%E5%85%AB%E5%AE%BF), the Green Dragon is the generic name for the seven eastern constellations (Horn, Hyper, Diao, Fang, Heart, Tail and Minchi). It is known in Taoism as "Mengzhang" and in different Taoist scriptures as "Dijun", "Shengjian", "Shenjian" and He is also known in different Daoist scriptures as "Dijun", "Shengjun", "Shenjun" and "Ghost Catcher"[1], and is the guardian deity of Daoism, together with the White Tiger Supervisor of Soldiers.
