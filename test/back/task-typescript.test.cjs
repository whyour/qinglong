const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const { execFile } = require('node:child_process');
const { promisify } = require('node:util');
const { fixture, scenarios } = require('../helpers/typescript-fixture.cjs');
const execute = promisify(execFile);
for (const scenario of scenarios)
  test(`real task TypeScript: ${scenario.name}`, async (t) => {
    const f = await fixture(t, scenario);
    let result;
    try {
      result = await execute(
        'bash',
        [path.join(f.root, 'shell/task.sh'), ...f.argv, 'now'],
        { env: f.env, cwd: f.cwd, timeout: 15000 },
      );
      result.code = 0;
    } catch (error) {
      result = error;
    }
    const output = result.stdout + result.stderr;
    if (scenario.error) {
      assert.notEqual(result.code, 0, output);
      assert.ok(output.includes(scenario.error), output);
      assert.ok(!output.includes('TS_RESULT:'), output);
    } else {
      assert.equal(result.code, scenario.exit || 0, output);
      assert.ok(
        output.includes(`TS_RESULT:42:${scenario.arrow !== false}`),
        output,
      );
      assert.ok(!output.includes('TS5109'), output);
    }
  });
