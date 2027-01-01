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

**已拷贝到主机的文件**可以继续在原目录运行。保留本地修改、项目名、环境文件和挂载参数。更新下载脚本时，将仓库中的文件地址改为 `deploy/docker/docker-compose.yml`。不要直接覆盖自定义配置。

**直接在仓库中部署**时，3.0 起不再提供根目录的 `docker/docker-compose.yml`。更新仓库前记录原项目名、`/ql/data` 的宿主机绝对路径和自定义参数，停服并备份。不要删除旧的 `docker/data/` 或 `.env`。更新后从仓库根目录执行以下检查。若原项目目录并非 `$PWD/docker`，请替换成实际路径，并沿用原有的 `-p`、`--env-file` 和覆盖文件。

```sh
docker compose --project-directory "$PWD/docker" -f deploy/docker/docker-compose.yml config
```

确认项目名、镜像和数据挂载一致，并完成[升级前检查](../server/docs/operations.md)后，再把 `config` 换成 `up -d`。直接在新目录启动会使用另一份相对数据目录，面板可能显示初始化页面。若已更新仓库，可先用 `docker inspect <原容器名>` 核对挂载和 Compose 项目标签。

自建镜像的脚本请将 Dockerfile 和 Bake 文件路径分别改为 `deploy/docker/Dockerfile` 和 `deploy/docker/rust-candidate.hcl`，构建上下文仍为仓库根目录。容器内部的 `/ql/docker/docker-entrypoint.sh` 保持不变。
