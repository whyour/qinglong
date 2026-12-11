import { readFile } from 'fs/promises';
import { Service } from 'typedi';
import config from '../config';
import { SAMPLE_FILES } from '../config/const';
import { getFileContentByName } from '../config/util';
import { t } from '../shared/i18n';
import { Response } from 'express';
import { request } from 'undici';
import { resolveFileAccess } from '../shared/fileAccess';

@Service()
export default class ConfigService {
  constructor() {}

  public async getFile(filePath: string, res: Response) {
    let content: string | undefined;
    if (!filePath || filePath.startsWith('data/scripts/')) {
      return res.send({ code: 403, message: t('文件无法访问') });
    }
    const resolved = resolveFileAccess(
      config.configPath,
      [filePath],
      config.blackFileList,
    );
    if (!resolved) {
      return res.send({ code: 403, message: t('文件无法访问') });
    }

    if (filePath.startsWith('sample/')) {
      const controller = new AbortController();
      const timeout = setTimeout(() => controller.abort(), 5000);
      try {
        const upstream = await request(
          `https://gitlab.com/whyour/qinglong/-/raw/master/${filePath}`,
          { signal: controller.signal },
        );
        if (upstream.statusCode >= 200 && upstream.statusCode < 300) {
          content = await upstream.body.text();
        } else {
          await upstream.body.dump();
        }
      } catch {
        // The packaged comparison samples are also available when offline.
      } finally {
        clearTimeout(timeout);
      }
      if (content === undefined) {
        const sample = SAMPLE_FILES.find((entry) => entry.value === filePath);
        if (!sample) {
          return res.status(404).send({ code: 404, message: t('文件不存在') });
        }
        const local = resolveFileAccess(
          config.samplePath,
          [sample.title],
          config.blackFileList,
        );
        if (!local) {
          return res
            .status(403)
            .send({ code: 403, message: t('文件无法访问') });
        }
        try {
          content = await readFile(local, 'utf8');
        } catch (error) {
          if ((error as NodeJS.ErrnoException).code !== 'ENOENT') throw error;
          return res.status(404).send({ code: 404, message: t('文件不存在') });
        }
      }
    } else {
      content = await getFileContentByName(resolved);
    }

    res.send({ code: 200, data: content });
  }
}
