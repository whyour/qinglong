const assert = require('node:assert/strict');
const fs = require('node:fs');
const test = require('node:test');
const yaml = require('js-yaml');

const read = (name) => fs.readFileSync(name, 'utf8');

test('standalone Compose preserves the 2.25.0 project-relative volume and port', () => {
  const legacy = yaml.load(read('test/fixtures/compose-2.25.0.yml'));
  const { web } = yaml.load(read('deploy/docker/docker-compose.yml')).services;
  assert.deepEqual(web.volumes, legacy.services.web.volumes);
  assert.deepEqual(web.ports, legacy.services.web.ports);
  assert.deepEqual(web.volumes, ['./data:/ql/data']);
  assert.deepEqual(web.ports, ['5700:5700']);
  for (const dir of ['docker', 'deploy/docker']) {
    assert.ok(
      read('.gitignore')
        .split('\n')
        .includes('/' + dir + '/data/'),
    );
    assert.ok(
      read('.dockerignore')
        .split('\n')
        .includes(dir + '/data'),
    );
  }
});

test('Bake uses deploy/docker while the in-image entrypoint stays fixed', () => {
  assert.match(
    read('deploy/docker/rust-candidate.hcl'),
    /dockerfile = "deploy\/docker\/Dockerfile"/,
  );
  const recipe = read('deploy/docker/Dockerfile');
  assert.match(
    recipe,
    /COPY --chmod=0755 deploy\/docker\/docker-entrypoint\.sh docker\//,
  );
  assert.deepEqual(JSON.parse(recipe.match(/^ENTRYPOINT (.+)$/m)[1]), [
    '/bin/bash',
    '/ql/docker/docker-entrypoint.sh',
  ]);
  assert.ok(
    read('server/tools/legacy-node-entry.py').includes(
      '/ql/docker/docker-entrypoint.sh',
    ),
  );
});

test('Kubernetes keeps one scheduler and the same persistent data mount', () => {
  const objects = yaml.loadAll(read('deploy/kubernetes/base/qinglong.yaml'));
  const { spec } = objects.find((o) => o.kind === 'StatefulSet');
  assert.equal(spec.replicas, 1);
  const [claim] = spec.volumeClaimTemplates;
  assert.deepEqual(claim.spec.accessModes, ['ReadWriteOnce']);
  const [panel] = spec.template.spec.containers;
  assert.ok(
    panel.volumeMounts.some(
      (m) => m.name === claim.metadata.name && m.mountPath === '/ql/data',
    ),
  );
  for (const probe of ['startupProbe', 'readinessProbe', 'livenessProbe'])
    assert.equal(panel[probe].httpGet.path, '/api/health');
});
