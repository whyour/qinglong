#!/usr/bin/env bash
# Run the Node compatibility suite outside the current checkout. No user data,
# production .env, Git credentials or local build output enters the fixture.
set -euo pipefail
cd "$(dirname "$0")/.."
root=$(pwd -P)
ref=58171befdb09be9cfb838441c9bd8c4caf77e055
tree=2e934ca7ba64c750c75533dec3ebb80d0bd7d2ba
tmp=$(mktemp -d "${TMPDIR:-/tmp}/ql-node-reference.XXXXXXXX")
trap 'rm -rf -- "$tmp"' EXIT
source_repo=$root
if ! git cat-file -e "$ref^{commit}" 2>/dev/null; then
  if [[ ${GITHUB_ACTIONS:-} != true && ${VERCEL:-} != 1 ]]; then
    echo "Missing Node baseline. Run git fetch --no-tags origin $ref" >&2
    exit 1
  fi
  source_repo=$tmp/history
  git init -q --bare "$source_repo"
  git -C "$source_repo" fetch -q --depth=1 --no-tags https://github.com/whyour/qinglong.git "$ref"
fi
[[ $(git -C "$source_repo" rev-parse "$ref:back") == "$tree" ]] || exit 1
work=$tmp/work
mkdir "$work"
# Read current tracked files (including edits) so the tests exercise this PR.
git ls-files -z | tar -cf - --null -T - | tar -xf - -C "$work"
git -C "$source_repo" archive "$ref" back nodemon.json | tar -xf - -C "$work"
if [[ $1 == cli ]]; then
  for dir in cli/node_modules cli/dist; do
    ln -s "$root/$dir" "$work/$dir"
  done
else
  # The last pre-removal lock and Sequelize patch belong to the reference
  # only. Never install them into the app or the image build context.
  deps=$root/.tmp/node-reference/$ref
  if [[ $1 == setup || ${VERCEL:-} == 1 && $1 == build ]]; then
    mkdir -p "$deps"
    git -C "$source_repo" archive "$ref" package.json pnpm-lock.yaml patches .npmrc | tar -xf - -C "$deps"
    (cd "$deps" && node -e "const p=require('./package.json');delete p.scripts;require('fs').writeFileSync('package.json',JSON.stringify(p))" && pnpm install --frozen-lockfile)
    if [[ $1 == setup ]]; then exit 0; fi
  fi
  if [[ ! -d $deps/node_modules ]]; then
    echo 'Prepare the isolated Node test dependencies with pnpm test:setup' >&2
    exit 1
  fi
  ln -s "$deps/node_modules" "$work/node_modules"
fi
cd "$work"
cp .env.example .env
export TS_NODE_PROJECT="$work/back/tsconfig.json"
case "${1:-}" in
  test) node -r ts-node/register/transpile-only --test test/back/*.test.cjs test/front/*.test.cjs ;;
  cli) node --test cli/test/legacy/*.test.cjs cli/test/linux/entrypoints.test.cjs ;;
  build) tsc -p back/tsconfig.json --outDir "$root/static/build" ;;
  benchmark) shift; cd "$root"; node -r ts-node/register/transpile-only "$work/scripts/benchmark-execution.cjs" "$@" ;;
  contract)
    shift
    export QL_PANEL_BASELINE_ROOT=$work
    export QL_SHADOW_BIN=${QL_SHADOW_BIN:-$root/server/target/release/qinglong-server}
    node -r ts-node/register/transpile-only "$@"
    ;;
  *) echo 'Expected test, cli, build, benchmark or contract' >&2; exit 2 ;;
esac
