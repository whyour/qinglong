const [id, steps] = process.argv.slice(2);
console.log(`START ${id} ${Date.now() * 1000}`);
const { createHash } = require('node:crypto');
let digest = id;
for (let index = 0; index < Number(steps); index++) {
  digest = createHash('sha256').update(digest).digest('hex');
}
for (let line = 0; line < 32; line++) {
  console.log(`LINE ${id} ${line} ${digest}`);
}
console.log(`DONE ${id}`);
