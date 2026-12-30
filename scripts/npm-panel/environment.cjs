// Produce NUL-delimited values for Bash. An installed .env is data, never code.
const fs = require('node:fs');
const path = require('node:path');
const { randomBytes } = require('node:crypto');
const { parse } = require('./runtime/node_modules/dotenv');
const data =
  process.env.QL_DATA_DIR ??
  path.join(require('node:os').homedir(), 'ql', 'data');
if (!data || !path.isAbsolute(data) || !data.endsWith('/data'))
  throw Error('Set an external absolute QL_DATA_DIR ending in /data');
if (process.env.QL_DATA_DIR === undefined && process.argv[2] === 'qinglong')
  fs.mkdirSync(path.dirname(data), { recursive: true, mode: 0o700 });
const real = fs.realpathSync;
const canonical = fs.existsSync(data)
  ? real(data)
  : path.join(real(path.dirname(data)), 'data');
if (
  canonical.split('/').includes('node_modules') ||
  canonical.startsWith(__dirname + '/') ||
  __dirname.startsWith(canonical + '/') ||
  path.basename(canonical) !== 'data'
)
  throw Error('The data directory must be outside npm installations');
const config = path.join(__dirname, '.env');
if (process.argv[2] === 'qinglong' && !fs.existsSync(config)) {
  try {
    fs.copyFileSync(
      path.join(__dirname, '.env.example'),
      config,
      fs.constants.COPYFILE_EXCL,
    );
    fs.chmodSync(config, 0o600);
  } catch (error) {
    if (error.code !== 'EEXIST') throw error;
  }
}
const env = fs.existsSync(config) ? parse(fs.readFileSync(config)) : {};
const settings = { QL_DATA_DIR: canonical };
for (const key of [
  'BACK_PORT',
  'GRPC_PORT',
  'BIND_HOST',
  'BIND_HOST_GRPC',
  'CORS_ORIGIN',
  'DeployEnv',
  'QL_BRANCH',
  'QL_TRUST_PROXY',
  'QL_LANG',
  'PYTHON_HOME',
  'PNPM_HOME',
  'LOG_LEVEL',
  'JWT_EXPIRES_IN',
  'PYTHON_VENV_DIR',
  'TZ',
  'QlBaseUrl',
  'QINIU_AK',
  'QINIU_SK',
  'QINIU_SCOPE',
]) {
  if (process.env[key] === undefined && env[key] !== undefined)
    settings[key] = env[key];
}
if (process.argv[2] === 'qinglong') {
  fs.mkdirSync(canonical, { recursive: true, mode: 0o700 });
  let secret = process.env.JWT_SECRET || env.JWT_SECRET;
  if (!secret) {
    const file = path.join(canonical, '.panel-jwt');
    try {
      fs.writeFileSync(file, randomBytes(48).toString('hex') + '\n', {
        flag: 'wx',
        mode: 0o600,
      });
    } catch (error) {
      if (error.code !== 'EEXIST') throw error;
    }
    const fd = fs.openSync(
      file,
      fs.constants.O_NOFOLLOW | fs.constants.O_RDONLY | fs.constants.O_NONBLOCK,
    );
    const stat = fs.fstatSync(fd);
    if (
      !stat.isFile() ||
      stat.uid !== process.getuid() ||
      (stat.mode & 0o777) !== 0o600 ||
      stat.size !== 97
    )
      throw Error('Invalid persisted signing key');
    secret = fs.readFileSync(fd, 'utf8').trimEnd();
    fs.closeSync(fd);
    if (!/^[a-f0-9]{96}$/.test(secret))
      throw Error('Invalid signing key format');
  }
  settings.JWT_SECRET = secret;
}
for (const [key, value] of Object.entries(settings)) {
  if (value.includes('\0')) throw Error('Invalid environment setting');
  process.stdout.write(key + '=' + value + '\0');
}
process.stdout.write('ready\0');
