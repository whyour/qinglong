# 部署青龙

- [Docker 和 Compose](docker/README.md) 使用官方镜像。构建配方、平台清单及运行时脚本位于 `deploy/docker/`。
- [Kubernetes](kubernetes/README.md) 使用单副本 StatefulSet 和持久卷。已有的 Kustomize 路径保持不变。
- [升级与回切](../server/docs/operations.md) 说明如何停机备份、检查积压和离线排空。不要让两个面板同时使用同一个数据目录。

## 新建 Compose 服务

从仓库根目录执行以下命令。默认使用 `whyour/qinglong:latest`，数据写入 `deploy/docker/data/`。

```sh
docker compose -f deploy/docker/docker-compose.yml up -d
```

## 已有 Compose 服务

继续使用原来的项目目录、项目名、环境文件和挂载参数。旧命令 `docker compose -f docker/docker-compose.yml up -d` 保持有效。旧路径仍提供可单独下载的 Compose 文件，并为支持符号链接的源码检出保留 Dockerfile 和 Bake 入口。不要把整个旧目录替换为符号链接，里面可能有用户数据。

若一直使用仓库中的 `docker/data/`，改用新文件时请显式指定原项目目录。先检查以下两条命令输出中的项目名和 `/ql/data` 对应的绝对路径是否相同。曾使用 `-p` 或 `--env-file` 的部署请继续传入相同参数。

```sh
docker compose -f docker/docker-compose.yml config
docker compose --project-directory "$PWD/docker" -f deploy/docker/docker-compose.yml config
```

确认备份可用且挂载一致后，才将第二条命令中的 `config` 换成 `up -d`。直接在新目录启动会使用另一份相对数据目录，面板可能显示初始化页面。使用独立下载的 Compose 文件时，将文件保留在原目录即可。
