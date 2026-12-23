const fs = require('node:fs');
const path = require('node:path');
const { createRequire } = require('node:module');

const root =
  process.env.QL_PANEL_BASELINE_ROOT || path.resolve(__dirname, '../../..');
const reference = createRequire(path.join(root, 'package.json'));
reference('reflect-metadata');
const rows = [];
for (const file of fs.readdirSync(path.join(root, 'back/api')).sort()) {
  if (file === 'index.ts' || !file.endsWith('.ts')) continue;
  const mounts = [];
  reference('./back/api/' + file).default({
    use: (prefix, router) => mounts.push({ prefix, router }),
  });
  for (const { prefix, router } of mounts) {
    for (const { route } of router.stack) {
      if (!route) continue;
      for (const method of Object.keys(route.methods)) {
        rows.push({
          module: file.slice(0, -3),
          method: method.toUpperCase(),
          path: ['/api', prefix, route.path]
            .join('/')
            .replace(/\/{2,}/g, '/')
            .replace(/\/$/, ''),
        });
      }
    }
  }
}
fs.writeFileSync(process.argv[2], JSON.stringify(rows, null, 2));
