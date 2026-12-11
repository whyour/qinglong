const net = require('node:net');
const target = process.env.PANEL_CONTAINER;
if (!target) throw new Error('Missing panel target');
net
  .createServer((client) => {
    const upstream = net.connect(5700, target);
    client.on('error', () => upstream.destroy());
    upstream.on('error', () => client.destroy());
    client.on('close', () => upstream.destroy());
    upstream.on('close', () => client.destroy());
    client.pipe(upstream).pipe(client);
  })
  .listen(5700, '0.0.0.0');
