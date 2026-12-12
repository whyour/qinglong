import assert from 'node:assert/strict';

// Only the panel's public, read-only assets need external access.
const panelAssets = new Set([
  'https://at.alicdn.com/t/c/font_3354854_lc939gab1iq.js',
  'https://qn.whyour.cn/logo.png',
  'https://qn.whyour.cn/favicon.svg',
  'https://gw.alipayobjects.com/zos/rmsportal/TVYTbAXWheQpRcWDaDMu.svg',
]);

export function routePanelRequest(route, base) {
  const request = route.request();
  const url = new URL(request.url());
  if (
    url.origin === base ||
    ['data:', 'blob:'].includes(url.protocol) ||
    (request.method() === 'GET' && panelAssets.has(url.href))
  )
    return route.continue();
  return route.abort();
}

// Geometry catches an SVG <use> whose external sprite never arrived: its
// surrounding span and svg can still have perfectly normal CSS dimensions.
export async function assertVisibleGraphics(page) {
  await page.waitForFunction(
    () =>
      Array.from(document.querySelectorAll('.anticon use')).every((use) => {
        const ref = use.href.baseVal;
        return (
          !ref.startsWith('#ql-icon-') ||
          !!document.getElementById(ref.slice(1))
        );
      }),
    undefined,
    { timeout: 15000 },
  );
  const missing = await page.evaluate(async () => {
    await document.fonts.ready;
    const visible = (el) =>
      el.checkVisibility({ checkOpacity: true, checkVisibilityCSS: true }) &&
      el.getBoundingClientRect().width > 0;
    const problems = [];
    for (const icon of document.querySelectorAll('.anticon')) {
      if (!visible(icon)) continue;
      const svg = icon.querySelector('svg');
      const box = svg?.getBBox();
      if (!box || (!box.width && !box.height)) {
        problems.push(
          svg?.querySelector('use')?.href.baseVal ||
            icon.getAttribute('aria-label') ||
            icon.className,
        );
      }
    }
    for (const img of document.images) {
      if (!visible(img) || !img.currentSrc) continue;
      try {
        await img.decode();
      } catch {
        problems.push(new URL(img.currentSrc).pathname);
      }
    }
    return problems;
  });
  assert.deepEqual(
    missing,
    [],
    'visible icons or images missing on ' + new URL(page.url()).pathname,
  );
}
