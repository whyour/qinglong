// A rollback is an explicit cold start. The old Node scheduler is the target,
// never a fallback for a transient Rust failure.
import { execFile } from 'node:child_process';
import { existsSync } from 'node:fs';
import { readFile, rmdir } from 'node:fs/promises';
import path from 'node:path';
import { createInterface } from 'node:readline';
import { promisify } from 'node:util';
import { QueryTypes, Sequelize, Transaction } from 'sequelize';
import config from '../../config';
import type { SchedulerReadiness } from './schedulerReadiness';

const marker = () => path.join(config.configPath, '.rust-scheduler');
export const rollbackRequested =
  process.env.QL_RUST_ROLLBACK === '1' && existsSync(marker());

async function exists(db: Sequelize, name: string) {
  const rows = await db.query(
    "SELECT 1 FROM sqlite_master WHERE type='table' AND name=$name",
    { bind: { name }, type: QueryTypes.SELECT },
  );
  return rows.length !== 0;
}

// Only the legacy adapter installs executable lines. Preserve unrelated
// crond entries across the first and subsequent full Node registrations.
export async function nodePlan(db: Sequelize, generated: string) {
  const returning =
    rollbackRequested &&
    existsSync(marker()) &&
    (await exists(db, 'RustCronProduction'));
  if (!returning && !(await exists(db, 'RustCronLegacy'))) return generated;
  const [row] = await db.query<{ external: string }>(
    returning
      ? 'SELECT external FROM RustCronProduction WHERE id=1'
      : 'SELECT external FROM RustCronLegacy WHERE id=1',
    { type: QueryTypes.SELECT },
  );
  if (!row) throw new Error('Missing preserved system plan');
  const external = row.external.replace(
    /^# [^\n]* real_time=false no_tee=true ID=\d+ [^\n]*\n/gm,
    '',
  );
  const next = generated + external;
  if (returning) {
    const current = await readFile(
      path.join(process.env.QL_RUST_CROND_DIR!, 'root'),
      'utf8',
    ).catch((e: NodeJS.ErrnoException) => {
      if (e.code === 'ENOENT') return null;
      throw e;
    });
    const list = await readFile(config.crontabFile, 'utf8').catch(
      (e: NodeJS.ErrnoException) => {
        if (e.code === 'ENOENT') return null;
        throw e;
      },
    );
    const [owner] = await db.query<{ phase: string; pending: string | null }>(
      `SELECT (SELECT phase FROM RustCronTransfer WHERE id=1) AS phase,pending FROM RustCronProduction
       WHERE id=1 AND retired IS $list AND ($current IS NULL OR $current IS installed OR $current IS pending OR $current IS original)
       AND EXISTS (SELECT 1 FROM RustCronTransfer WHERE phase IN ('publishing','returning'))`,
      { bind: { current, list }, type: QueryTypes.SELECT },
    );
    if (!owner) throw new Error('Unexpected system plan during rollback');
    if (owner.phase === 'returning') {
      if (current !== next || list !== next || owner.pending !== next)
        throw new Error('System plan changed after acknowledgement');
      // Already published while gRPC was idle. Do not install it a second time.
      return null;
    }
    // Record both images before the adapter writes either file. Re-entering
    // after a crash must accept a partial publication, never unrelated changes.
    await db.query(
      `UPDATE RustCronProduction SET installed=$current, pending=$next,
      original_list=retired, retired=$next WHERE id=1`,
      { bind: { current, next } },
    );
  }
  return next;
}

async function readNodeList() {
  return readFile(config.crontabFile, 'utf8').catch(
    (e: NodeJS.ErrnoException) => {
      if (e.code === 'ENOENT') return null;
      throw e;
    },
  );
}

// Node-only registration also rewrites crontab.list. Retain both images
// until the final handback commits, even though no crond spool is installed.
export async function stageNodeList(db: Sequelize, next: string) {
  if (
    !rollbackRequested ||
    !existsSync(marker()) ||
    !(await exists(db, 'RustCronProduction'))
  )
    return;
  const current = await readNodeList();
  await db.transaction(
    { type: Transaction.TYPES.IMMEDIATE },
    async (transaction) => {
      const [owner] = await db.query<{ retired: string | null }>(
        `SELECT retired FROM RustCronProduction WHERE id=1 AND directory=''
          AND retired IS $current
          AND EXISTS (SELECT 1 FROM RustCronTransfer WHERE id=1 AND phase='returning')`,
        { bind: { current }, transaction, type: QueryTypes.SELECT },
      );
      if (!owner) throw new Error('Unexpected Node plan during rollback');
      if (owner.retired !== next) {
        await db.query(
          'UPDATE RustCronProduction SET original_list=retired, retired=$next WHERE id=1',
          { bind: { next }, transaction },
        );
      }
    },
  );
}

export async function returnToNode(
  db: Sequelize,
  readiness: SchedulerReadiness,
  publish: () => Promise<void>,
  configure: () => void,
) {
  const active = await exists(db, 'RustCronProduction');
  if (active) {
    const binary = process.env.QL_RUST_BIN;
    if (!binary || !path.isAbsolute(binary))
      throw new Error('Missing rollback binary');
    // A retry after container loss is still the same logical rollback boot.
    const [attempt] = await db.transaction(
      { type: Transaction.TYPES.IMMEDIATE },
      async (transaction) => {
        await db.query(
          'CREATE TABLE IF NOT EXISTS RustCronRollback(id INTEGER PRIMARY KEY CHECK(id=1),boot TEXT NOT NULL)',
          { transaction },
        );
        await db.query(
          'INSERT OR IGNORE INTO RustCronRollback VALUES(1,$boot)',
          {
            bind: { boot: process.env.QL_RUST_BOOT_ID },
            transaction,
          },
        );
        return db.query<{ boot: string }>(
          'SELECT boot FROM RustCronRollback WHERE id=1',
          { transaction, type: QueryTypes.SELECT },
        );
      },
    );
    if (!attempt?.boot) throw new Error('Missing rollback boot identity');
    // Wait for replay, live timer replacement and its mTLS acknowledgement.
    const complete = promisify(execFile)(
      binary,
      [
        '--native-scheduler',
        path.join(config.dbPath, 'database.sqlite'),
        'all',
      ],
      {
        env: {
          ...process.env,
          QL_DIR: config.rootPath,
          QL_DATA_DIR: config.dataPath,
          QL_RUST_STARTUP: '1',
          QL_RUST_ROLLBACK: '1',
          QL_RUST_DURABLE: '1',
          QL_RUST_BOOT_ID: attempt.boot,
          QL_RUST_PARENT_PID: String(process.pid),
          QL_RUST_CRON_HANDOFF: 'node',
          QL_SCHEDULER: 'node',
          GRPC_PORT: String(config.grpcPort),
        },
      },
    );
    const child = complete.child;
    const input = child.stdin!;
    input.on('error', () => child.kill());
    const lines = createInterface({ input: child.stdout! });
    let publicationError: unknown;
    lines.once('line', async (line) => {
      if (line !== 'publish') return;
      try {
        await publish();
        const [plan] = await db.query<{ directory: string; pending: string }>(
          'SELECT directory,pending FROM RustCronProduction WHERE id=1',
          { type: QueryTypes.SELECT },
        );
        if (
          !plan?.pending ||
          (await readFile(path.join(plan.directory, 'root'), 'utf8')) !==
            plan.pending ||
          (await readFile(config.crontabFile, 'utf8')) !== plan.pending
        )
          throw new Error('Unconfirmed system plan');
        input.end('installed\n');
      } catch (error) {
        publicationError = error;
        input.end();
      }
    });
    try {
      await complete;
    } catch (error) {
      throw publicationError ?? error;
    }
  } else if (!(await exists(db, 'RustCronLegacy'))) {
    throw new Error('No verified ownership journal for rollback');
  }
  // No automatic registration retries are armed during pre-publication.
  configure();
  if (!(await readiness.recover()))
    throw new Error('Node registration failed during rollback');
  if (active) {
    await db.transaction(
      { type: Transaction.TYPES.IMMEDIATE },
      async (transaction) => {
        const [owner] = await db.query<{
          directory: string;
          retired: string | null;
          pending: string | null;
          external: string;
        }>(
          `
        SELECT directory,retired,pending,external FROM RustCronProduction WHERE id=1
        AND EXISTS(SELECT 1 FROM RustCronTransfer WHERE phase='returning')
        AND NOT EXISTS(SELECT 1 FROM CronTriggers WHERE owner='rust-timer' AND state IN ('queued','running'))`,
          { type: QueryTypes.SELECT, transaction },
        );
        if (!owner) throw new Error('Incomplete Rust handback');
        if (!owner.directory && (await readNodeList()) !== owner.retired) {
          throw new Error('Rollback Node plan was not installed');
        }
        if (
          owner.directory &&
          (!owner.pending ||
            (await readFile(path.join(owner.directory, 'root'), 'utf8')) !==
              owner.pending ||
            (await readFile(config.crontabFile, 'utf8')) !== owner.pending)
        ) {
          throw new Error('Rollback system plan was not installed');
        }
        await db.query(
          'CREATE TABLE IF NOT EXISTS RustCronLegacy(id INTEGER PRIMARY KEY CHECK(id=1),external TEXT NOT NULL)',
          { transaction },
        );
        await db.query(
          'INSERT OR REPLACE INTO RustCronLegacy VALUES(1,$external)',
          { bind: { external: owner.external }, transaction },
        );
        for (const sql of [
          'DROP TRIGGER RustCronFence',
          'DROP TABLE RustCronProduction',
          'DROP TABLE RustCronRollback',
          'DELETE FROM RustCronCursors',
          'DELETE FROM RustCronTransfer',
        ]) {
          await db.query(sql, { transaction });
        }
      },
    );
  }
  // The launcher will not run crond until this point. A crash after COMMIT
  // leaves the marker and RustCronLegacy so the same rollback can finish.
  await rmdir(marker());
}
