import { translate } from '../../shared/i18n/index';
import { fail } from '../../shared/errors';

export function isRemoteHttp(url: URL): boolean {
  return (
    url.protocol === 'http:' &&
    !['localhost', '127.0.0.1', '[::1]'].includes(url.hostname)
  );
}

export function panelUrl(value: string, allowRemoteHttp = false): string {
  let url: URL;
  try {
    url = new URL(value);
  } catch {
    fail(translate(process.env, '请输入有效的面板 URL。'), 2);
  }
  // The serialized URL retains bare '?' and '#'; URL.search/hash do not.
  if (
    !['http:', 'https:'].includes(url.protocol) ||
    url.username ||
    url.password ||
    url.href.includes('?') ||
    url.href.includes('#')
  ) {
    fail(
      translate(
        process.env,
        '请使用不含凭据、查询参数或片段的 HTTP(S) 面板 URL。',
      ),
      2,
    );
  }
  if (isRemoteHttp(url) && !allowRemoteHttp) {
    fail(
      translate(
        process.env,
        '远程连接默认要求 HTTPS。仅在可信网络中，可用 ql login --allow-http 显式允许该面板使用 HTTP。',
      ),
      2,
    );
  }
  return url.href.replace(/\/+$/, '');
}
