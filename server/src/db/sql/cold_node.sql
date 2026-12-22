-- The unmodified Node image publishes under crontab.list.scheduler.lock.
-- A stopped Rust container cannot run a shutdown hook. Arm both witnesses at
-- acquisition, but release system dispatch only on an installed plan.
DROP TRIGGER IF EXISTS RustCronColdNode;
DROP TRIGGER IF EXISTS RustCronNodeTimers;
DROP TRIGGER IF EXISTS RustCronRecover;
DROP TRIGGER IF EXISTS RustCronSameMinute;

CREATE TRIGGER RustCronColdNode AFTER UPDATE OF confirmed ON CronSystemPlans
WHEN OLD.confirmed IS NULL AND NEW.confirmed>=NEW.staged
  AND NEW.id=(SELECT max(id) FROM CronSystemPlans)
BEGIN
  UPDATE RustCronTransfer SET phase='legacy'
  WHERE id=1 AND phase IN ('active','parked','withdrawing','publishing')
    AND EXISTS (SELECT 1 FROM RustCronProduction WHERE id=1);
END;

-- With QL_SCHEDULER=node there is no crond plan. Node commits the replacement
-- audit before addCron asks resumeAcceptedCrons for the original slot IDs.
CREATE TRIGGER RustCronNodeTimers AFTER INSERT ON CronPlanSwitches
WHEN EXISTS (SELECT 1 FROM RustCronProduction WHERE id=1 AND directory='')
BEGIN
  UPDATE RustCronTransfer SET phase='legacy'
  WHERE id=1 AND phase IN ('active','parked','withdrawing','publishing');
END;

-- BusyBox wrappers allocate random IDs. Don't let an already admitted native
-- slot run twice across a same-minute switch, even with multiple instances.
CREATE TRIGGER RustCronSameMinute BEFORE INSERT ON CronTriggers
WHEN NEW.source='system' AND NEW.owner IS NOT 'rust-timer'
  AND NEW.system_dispatch_at IS NOT NULL
  AND EXISTS (SELECT 1 FROM RustCronTransfer WHERE id=1 AND phase='legacy')
  AND EXISTS (
    SELECT 1 FROM CronTriggers t
    WHERE t.scheduled_at=NEW.system_dispatch_at/60000*60000
      AND t.cron_id=NEW.cron_id
      AND (t.owner='rust-timer' OR EXISTS (SELECT 1 FROM CronManualSubmissions
           WHERE trigger_id=t.id AND token='rust-slot:'||t.id))
      AND t.source IN ('system','recovery','node')
      AND (t.started_at IS NOT NULL OR t.state='queued' OR t.resume_pending=1)
  )
BEGIN
  -- develop enqueues the random ID first. Only its second INSERT (the
  -- claim UPSERT) carries the dispatch minute. Close that exact unstarted
  -- reservation or a subsequent cold restart will see an ambiguous owner.
  UPDATE CronTriggers SET state='skipped',reason='overlap',
    system_rule=NEW.system_rule,system_dispatch_at=NEW.system_dispatch_at,
    finished_at=CAST((julianday('now')-2440587.5)*86400000 AS INTEGER),
    queue_live_context=NULL
  WHERE id=NEW.id AND cron_id=NEW.cron_id AND owner=NEW.owner AND owner LIKE 'crond:%'
    AND source='system' AND state='queued' AND started_at IS NULL AND instance_id IS NULL
    AND command_identity IS NULL AND process_identity IS NULL AND finished_at IS NULL
    AND coalesce(stop_requested,0)=0 AND coalesce(exit_pending,0)=0
    AND EXISTS (SELECT 1 FROM CronConcurrencyLeases WHERE trigger_id=NEW.id
                AND owner=NEW.owner AND command_identity=NEW.command_identity);
  DELETE FROM CronConcurrencyLeases
  WHERE changes()=1 AND trigger_id=NEW.id AND owner=NEW.owner
    AND command_identity=NEW.command_identity;
  SELECT RAISE(IGNORE);
END;

-- One transaction, once per handoff. A second registration must not interrupt
-- the old panel's live work. Do not guess an exit code or replay bound jobs.
CREATE TRIGGER RustCronRecover AFTER UPDATE OF phase ON RustCronTransfer
WHEN NEW.id=1 AND NEW.phase='legacy' AND OLD.phase NOT IN ('legacy','parked')
BEGIN
  UPDATE RunningInstances SET status=4, finished_at=CAST(strftime('%s','now') AS INTEGER),
    updatedAt=CURRENT_TIMESTAMP
  WHERE status=0 AND (id,cron_id) IN (
    SELECT instance_id,cron_id FROM CronTriggers WHERE owner='rust-timer'
      AND state='running' AND counted=0 AND exit_code IS NULL
      AND coalesce(stop_requested,0)=0 AND coalesce(exit_pending,0)=0
  );
  UPDATE Crontabs SET status=1,pid=NULL,queued_token=NULL
  WHERE status=0 AND (id,pid) IN (
    SELECT t.cron_id,i.pid FROM CronTriggers t JOIN RunningInstances i ON i.id=t.instance_id
    WHERE t.state='running' AND t.owner='rust-timer' AND i.status=4 AND i.cron_id=t.cron_id
  ) AND NOT EXISTS (
    SELECT 1 FROM RunningInstances WHERE cron_id=Crontabs.id AND status=0
  );
  UPDATE CronTriggers SET state='unknown',reason='restart',
    finished_at=CAST((julianday('now')-2440587.5)*86400000 AS INTEGER)
  WHERE owner='rust-timer' AND state='running' AND counted=0 AND exit_code IS NULL
    AND coalesce(stop_requested,0)=0 AND coalesce(exit_pending,0)=0;

  -- Node re-validates both the deterministic slot hash and the task revision.
  -- Leave manual submissions to recoverQueued with their original token.
  UPDATE CronTriggers SET state='skipped',reason='restart',resume_pending=1,
    queue_live_context=NULL,finished_at=CAST((julianday('now')-2440587.5)*86400000 AS INTEGER)
  WHERE owner='rust-timer' AND state='queued' AND source IN ('node','recovery')
    AND scheduled_at IS NOT NULL AND queued_at IS NOT NULL AND started_at IS NULL
    AND command_identity IS NULL AND process_identity IS NULL AND instance_id IS NULL
    AND coalesce(stop_requested,0)=0 AND coalesce(exit_pending,0)=0
    AND NOT EXISTS (SELECT 1 FROM CronManualSubmissions m WHERE m.trigger_id=CronTriggers.id);

  DELETE FROM CronConcurrencyWaiters WHERE trigger_id IN (
    SELECT id FROM CronTriggers WHERE owner='rust-timer' AND state='skipped' AND resume_pending=1
  );
  DELETE FROM CronConcurrencyLeases WHERE trigger_id IN (
    SELECT id FROM CronTriggers WHERE owner='rust-timer' AND state='unknown' AND reason='restart' AND id=CronConcurrencyLeases.trigger_id
  );
END;

-- Node may drain recoverQueued before it confirms its replacement plan.
-- Its permit precedes the claim. Rust binds the lease *after* the claim.
-- Only expose a single-instance token when the old worker can actually run.
-- Publishing several slots must neither overwrite a user token nor reserve
-- the task against its own earlier slot.
DROP TRIGGER IF EXISTS RustCronNodePermit;
CREATE TRIGGER RustCronNodePermit AFTER INSERT ON CronConcurrencyLeases
WHEN NEW.command_identity IS NULL
BEGIN
  UPDATE Crontabs SET status=3,queued_token='rust-slot:'||NEW.trigger_id
  WHERE id=(
    SELECT t.cron_id FROM CronTriggers t JOIN CronManualSubmissions m ON m.trigger_id=t.id
    WHERE t.id=NEW.trigger_id AND t.owner='rust-timer' AND t.state='queued'
      AND t.source IN ('system','recovery') AND t.started_at IS NULL AND t.instance_id IS NULL
      AND t.command_identity IS NULL AND t.process_identity IS NULL
      AND coalesce(t.stop_requested,0)=0 AND m.token='rust-slot:'||t.id
  ) AND status=1 AND allow_multiple_instances IS NOT 1;
END;

-- A claim made by Node before plan confirmation is live work, not an
-- orphan of the previous Rust process. Preserve its submission through bind.
DROP TRIGGER IF EXISTS RustCronNodeClaim;
CREATE TRIGGER RustCronNodeClaim AFTER UPDATE OF state ON CronTriggers
WHEN OLD.owner='rust-timer' AND OLD.state='queued' AND NEW.state='running'
  AND EXISTS (SELECT 1 FROM CronConcurrencyLeases WHERE trigger_id=OLD.id)
  AND EXISTS (SELECT 1 FROM CronManualSubmissions WHERE trigger_id=OLD.id)
BEGIN
  UPDATE CronTriggers SET owner='http' WHERE id=NEW.id;
END;

-- Retire the shadow copy in the native claim or cancellation transaction.
DROP TRIGGER IF EXISTS RustCronRetireSlot;
CREATE TRIGGER RustCronRetireSlot AFTER UPDATE OF state ON CronTriggers
WHEN OLD.owner='rust-timer' AND OLD.state='queued' AND NEW.state<>'queued'
  AND OLD.source IN ('system','recovery')
  AND NOT EXISTS (SELECT 1 FROM CronConcurrencyLeases WHERE trigger_id=OLD.id)
BEGIN
  DELETE FROM CronManualSubmissions WHERE trigger_id=OLD.id AND token='rust-slot:'||OLD.id;
END;
