import assert from 'node:assert/strict';

// Geometry catches an SVG <use> whose external sprite never arrived: its
// surrounding span and svg can still have perfectly normal CSS dimensions.
export async function assertVisibleGraphics(page) {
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
          icon.dataset.qlIcon ||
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
