const test = require('node:test');
const assert = require('node:assert/strict');
const {
  fixture,
  scenarios,
} = require('../../../test/helpers/typescript-fixture.cjs');
const { createContext } = require('../../dist/internal/runtime/context');
const { executeTask } = require('../../dist/internal/execution/taskRunner');
for (const scenario of scenarios)
  test(`operational runner TypeScript: ${scenario.name}`, async (t) => {
    const f = await fixture(t, scenario);
    let output = '';
    const result = await executeTask(createContext({ root: f.root }, f.env), {
      argv: f.argv,
      mode: 'now',
      output: (chunk) => {
        output += chunk;
      },
    });
    if (scenario.error) {
      assert.notEqual(result.exitCode, 0, output);
      assert.ok(output.includes(scenario.error), output);
      assert.ok(!output.includes('TS_RESULT:'), output);
    } else {
      assert.equal(result.exitCode, scenario.exit || 0, output);
      assert.ok(
        output.includes(`TS_RESULT:42:${scenario.arrow !== false}`),
        output,
      );
      assert.ok(!output.includes('TS5109'), output);
    }
  });
