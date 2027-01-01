# Rust 面板镜像

生产构建和实验验收复用 `rust-candidate.hcl` 与 `Dockerfile`。平台清单是 `targets.json`。其余旧配方保留供查阅，不参与当前流水线。仓库外的旧安装方式不依赖这个镜像。

同一提交的前端清单与原生二进制校验通过后，流水线按目标执行以下步骤。需要为 Bake 指定源码提交、分支、平台、libc、目标名及包含可执行文件 `qinglong-server` 的目录，参数见 [工作流](../.github/workflows/rust-candidate.yml)。

- `candidate` 构建默认 Python 3.12 镜像。Python 用户依赖位于卷内的 `dep_cache/python3.12`，切换版本后按需重装依赖。
- 开发版 `develop`、`debian-dev` 和 Rust 预览版只提供默认 Python 版本。正式版从 `master` 额外构建 `python311` 兼容镜像，使用 `-311` 后缀和原有 `dep_cache/python3` 目录。旧的开发版 `-311` 标签停止更新。
- `upgrade` 从同一面板文件树导出原生包。升级包不改变基础镜像的解释器版本，切换 Python 需要换镜像。

工作流只生成可验证的工件。脚本运行环境仍包含 Node.js、pnpm、TypeScript 和 Python。切换到旧面板须停机并更换整张镜像，见[数据卷操作](../server/docs/operations.md)。
