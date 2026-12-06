import type { Sequelize } from 'sequelize';
import { performance } from 'perf_hooks';

const pending = new WeakMap<Sequelize, Promise<unknown>>();

// SQLite has one writer. A burst of manual submissions otherwise opens a
// connection per request and repeatedly competes with dispatch/settlement.
// Wait before opening the transaction; acknowledgement still follows commit.
export function serializeManualSubmission<T>(
  database: Sequelize,
  submit: () => Promise<T>,
): Promise<T> {
  if (!database || typeof database !== 'object')
    throw new TypeError('Submission writes require a database owner');
  const queuedAt = performance.now();
  const previous = pending.get(database) ?? Promise.resolve();
  const start = () => {
    // Match the existing SQLite retry budget before opening another writer.
    // A persistent external lock must not turn one burst into minutes of retries.
    if (performance.now() - queuedAt >= 15_000)
      throw Object.assign(new Error('Manual submission queue wait exceeded'), {
        status: 503,
      });
    return submit();
  };
  const result = previous.then(start, start);
  pending.set(database, result);
  const cleanup = () => {
    if (pending.get(database) === result) pending.delete(database);
  };
  void result.then(cleanup, cleanup);
  return result;
}
