import { defineConfig } from '@umijs/max';

const baseUrl = process.env.QlBaseUrl || '/';
export default defineConfig({
  hash: true,
  utoopack: {},
  plugins: ['./scripts/utoopack-gzip.cjs'],
  antd: {},
  locale: {
    antd: true,
    title: true,
    baseNavigator: true,
  },
  outputPath: 'static/dist',
  fastRefresh: true,
  // The panel handles light, dark and system themes from the first render.
  metas: [{ name: 'darkreader-lock' }],
  favicons: [`https://qn.whyour.cn/favicon.svg`],
  publicPath: process.env.NODE_ENV === 'production' ? './' : '/',
  proxy: {
    [`${baseUrl}api`]: {
      target: `http://127.0.0.1:${
        process.env.QL_DEV_BACK_PORT || process.env.BACK_PORT || '5700'
      }/`,
      changeOrigin: true,
      ws: true,
      pathRewrite: { [`^${baseUrl}api`]: '/api' },
    },
  },
  headScripts: [`./api/env.js`],
  copy: [
    {
      from: 'node_modules/monaco-editor/min/vs',
      to: 'monaco-editor/min/vs',
    },
  ],
  npmClient: 'pnpm',
});
