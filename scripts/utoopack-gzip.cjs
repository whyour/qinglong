const fs = require('node:fs/promises');
const path = require('node:path');
const { gzipSync, constants } = require('node:zlib');

module.exports = (api) => {
  api.onBuildComplete(async ({ err }) => {
    if (err) return;
    const output = api.paths.absOutputPath;
    for (const name of await fs.readdir(output, { recursive: true })) {
      if (!/\.(js|css)$/.test(name)) continue;
      const file = path.join(output, name);
      const data = await fs.readFile(file);
      if (data.length < 10240) continue;
      const compressed = gzipSync(data, {
        level: constants.Z_BEST_COMPRESSION,
      });
      if (compressed.length / data.length <= 0.6) {
        await fs.writeFile(file + '.gz', compressed);
      }
    }
  });
};
