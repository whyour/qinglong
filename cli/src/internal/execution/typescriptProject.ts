import fs from 'node:fs/promises';
import path from 'node:path';

// Match ts-node's script-relative, symlink-aware configuration discovery.
export async function typescriptEnvironment(
  root: string,
  script: string,
  cwd: string,
  env: NodeJS.ProcessEnv,
): Promise<NodeJS.ProcessEnv> {
  if (
    env.TS_NODE_PROJECT ||
    /^(?:1|y|yes|true)$/i.test(env.TS_NODE_SKIP_PROJECT || '')
  )
    return env;
  const entry = await fs
    .realpath(
      path.resolve(cwd, env.TS_NODE_CWD || env.TS_NODE_DIR || '.', script),
    )
    .catch(() => undefined);
  if (!entry) return env;
  let directory = path.dirname(entry);
  for (;;) {
    if (
      (
        await fs
          .stat(path.join(directory, 'tsconfig.json'))
          .catch(() => undefined)
      )?.isFile()
    )
      return env;
    const parent = path.dirname(directory);
    if (parent === directory) break;
    directory = parent;
  }
  const project = path.join(root, 'tsconfig.json');
  return (await fs.stat(project).catch(() => undefined))?.isFile()
    ? { ...env, TS_NODE_PROJECT: project }
    : env;
}
