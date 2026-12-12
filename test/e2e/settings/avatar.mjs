import assert from 'node:assert/strict';

export async function checkAvatarCrop({
  page,
  pane,
  mobile,
  activate,
  reloadTab,
  ack,
}) {
  // A left/right pattern makes a quarter turn observable in the saved pixels.
  const data = await page.evaluate(() => {
    const canvas = document.createElement('canvas');
    canvas.width = 240;
    canvas.height = 120;
    const g = canvas.getContext('2d');
    g.fillStyle = 'red';
    g.fillRect(0, 0, 120, 120);
    g.fillStyle = 'blue';
    g.fillRect(120, 0, 120, 120);
    return canvas.toDataURL('image/png').split(',')[1];
  });
  const file = {
    name: 'two-colors.png',
    mimeType: 'image/png',
    buffer: Buffer.from(data, 'base64'),
  };
  const modal = page.getByRole('dialog', { name: '编辑图片' });
  const zoom = modal.locator('.img-crop-control-zoom');
  const rotation = modal.locator('.img-crop-control-rotation');
  const open = async () => {
    await pane().locator('input[type=file]').setInputFiles(file);
    await modal.locator('img.img-crop-media').evaluate((img) => img.decode());
    assert.equal(
      await zoom.getByRole('slider').getAttribute('aria-valuenow'),
      '1',
    );
    assert.equal(
      await rotation.getByRole('slider').getAttribute('aria-valuenow'),
      '0',
    );
  };
  const avatar = pane().locator('.ant-avatar img');
  const currentSrc = () =>
    avatar.evaluateAll((images) => images.map((img) => img.src));
  const original = await currentSrc();
  let uploads = 0;
  const onRequest = (req) => {
    if (
      req.method() === 'PUT' &&
      new URL(req.url()).pathname === '/api/user/avatar'
    )
      uploads++;
  };
  page.on('request', onRequest);
  try {
    await open();
    const outside = { position: { x: 2, y: 2 } };
    const wrap = page.locator('.img-crop-modal:visible');
    if (mobile) await wrap.tap(outside);
    else await wrap.click(outside);
    assert(
      await modal.isVisible(),
      'clicking the mask should keep the crop open',
    );
    await activate(zoom.getByRole('button', { name: '＋' }));
    await activate(modal.getByRole('button', { name: /取\s*消/ }));
    await modal.waitFor({ state: 'hidden' });
    await reloadTab('安全设置');
    assert.deepEqual(await currentSrc(), original);
    assert.equal(uploads, 0, 'cancelled crop sent an upload');

    await open();
    for (let i = 0; i < 5; i++)
      await activate(zoom.getByRole('button', { name: '＋' }));
    assert.equal(
      await zoom.getByRole('slider').getAttribute('aria-valuenow'),
      '1.5',
    );
    const track = rotation.locator('.ant-slider');
    const { width, height } = await track.boundingBox();
    const position = { x: width * 0.75, y: height / 2 };
    if (mobile) await track.tap({ position });
    else await track.click({ position });
    const angle = Number(
      await rotation.getByRole('slider').getAttribute('aria-valuenow'),
    );
    assert(
      Math.abs(angle - 90) < 8,
      'rotation control did not set a quarter turn',
    );
    await ack(
      () => activate(modal.getByRole('button', { name: /确\s*定/ })),
      '/api/user/avatar',
      'PUT',
    );
    await reloadTab('安全设置');
    const saved = await avatar.evaluate(async (img) => {
      await img.decode();
      const canvas = document.createElement('canvas');
      canvas.width = img.naturalWidth;
      canvas.height = img.naturalHeight;
      const g = canvas.getContext('2d');
      g.drawImage(img, 0, 0);
      const sample = (y) =>
        Array.from(
          g.getImageData(canvas.width / 2, canvas.height * y, 1, 1).data,
        );
      return {
        width: canvas.width,
        height: canvas.height,
        top: sample(0.25),
        bottom: sample(0.75),
      };
    });
    assert.equal(uploads, 1);
    assert.equal(saved.width, saved.height, 'avatar should be square');
    assert(saved.width > 0 && saved.width < 120, 'zoom should narrow the crop');
    assert(
      saved.top[0] > saved.top[2] + 100 &&
        saved.bottom[2] > saved.bottom[0] + 100,
      'saved avatar should be red above blue after rotation',
    );
  } finally {
    page.off('request', onRequest);
  }
}
