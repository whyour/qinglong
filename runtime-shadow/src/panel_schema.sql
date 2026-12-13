-- Generated from an empty develop eb86d3907 database after migrateSchema.
CREATE TABLE `Apps` (`id` INTEGER PRIMARY KEY AUTOINCREMENT, `name` VARCHAR(255), `scopes` JSON, `client_id` VARCHAR(255), `client_secret` VARCHAR(255), `tokens` JSON, `createdAt` DATETIME NOT NULL, `updatedAt` DATETIME NOT NULL, UNIQUE (`name`));
CREATE TABLE `Auths` (`id` INTEGER PRIMARY KEY AUTOINCREMENT, `ip` VARCHAR(255), `type` VARCHAR(255), `info` JSON, `createdAt` DATETIME NOT NULL, `updatedAt` DATETIME NOT NULL);
CREATE TABLE CronBoundExitConflicts (
    trigger_id TEXT NOT NULL, outcome TEXT NOT NULL, finished_at INTEGER NOT NULL,
    PRIMARY KEY(trigger_id,outcome,finished_at)) WITHOUT ROWID;
CREATE TABLE CronConcurrencyLeases (
      trigger_id TEXT PRIMARY KEY, token TEXT NOT NULL, owner TEXT NOT NULL,
      command_identity TEXT) WITHOUT ROWID;
CREATE TABLE CronConcurrencyWaiters (
      trigger_id TEXT PRIMARY KEY REFERENCES CronTriggers(id) ON DELETE CASCADE,
      token TEXT NOT NULL, owner TEXT NOT NULL) WITHOUT ROWID;
CREATE TABLE CronExitObservations (
      trigger_id TEXT NOT NULL REFERENCES CronTriggers(id) ON DELETE CASCADE,
      outcome TEXT NOT NULL, finished_at INTEGER NOT NULL,
      PRIMARY KEY(trigger_id,outcome,finished_at)) WITHOUT ROWID;
CREATE TABLE CronHistoryRetention (id INTEGER PRIMARY KEY CHECK(id=1), cutoff INTEGER NOT NULL);
CREATE TABLE `CronLegacyExitBookings` (`trigger_id` TEXT PRIMARY KEY, `cron_id` INTEGER NOT NULL, `source` TEXT NOT NULL, `started_at` INTEGER NOT NULL, `finished_at` INTEGER NOT NULL, `outcome` TEXT NOT NULL, `day` TEXT NOT NULL, `stopped` INTEGER NOT NULL DEFAULT 0, `stat_id` INTEGER REFERENCES `CrontabStats` (`id`) ON DELETE SET NULL, `disputed` INTEGER NOT NULL DEFAULT 0, `bound` INTEGER NOT NULL DEFAULT 0);
CREATE TABLE CronManualSubmissions (
      trigger_id TEXT PRIMARY KEY REFERENCES CronTriggers(id) ON DELETE CASCADE,
      token TEXT NOT NULL, snapshot TEXT NOT NULL) WITHOUT ROWID;
CREATE TABLE CronPlanCoverage (id INTEGER PRIMARY KEY CHECK(id=1), since INTEGER NOT NULL);
CREATE TABLE `CronPlanRules` (`cron_id` TEXT NOT NULL, `rule_index` INTEGER NOT NULL, `schedule` TEXT NOT NULL, `zone` TEXT NOT NULL, `since` INTEGER NOT NULL, `until` INTEGER, `opened_by` TEXT, `closed_by` TEXT);
CREATE TABLE `CronPlanSwitches` (`seq` INTEGER PRIMARY KEY, `token` TEXT NOT NULL UNIQUE, `staged_at` INTEGER NOT NULL, `first_at` INTEGER, `last_at` INTEGER);
CREATE TABLE CronPrunedUnknownRuns (
      trigger_id TEXT PRIMARY KEY, cron_id INTEGER NOT NULL REFERENCES Crontabs(id) ON DELETE CASCADE,
      source TEXT NOT NULL, started_at INTEGER NOT NULL, last_possible_day TEXT NOT NULL) WITHOUT ROWID;
CREATE TABLE `CronShellBindings` (`receipt` TEXT PRIMARY KEY, `trigger_id` TEXT NOT NULL REFERENCES `CronTriggers` (`id`) ON DELETE CASCADE);
CREATE TABLE CronStatRetention (id INTEGER PRIMARY KEY CHECK(id=1), first_day TEXT NOT NULL);
CREATE TABLE `CronStopBatches` (`request_id` TEXT PRIMARY KEY, `cron_ids` TEXT NOT NULL, `snapshot` TEXT, `status_code` INTEGER NOT NULL DEFAULT 200);
CREATE TABLE `CronStopRequests` (`instance_id` INTEGER PRIMARY KEY, `cron_id` INTEGER NOT NULL, `pid` INTEGER NOT NULL, `targets` TEXT, `signalled` INTEGER NOT NULL DEFAULT 0, `signalled_at` INTEGER, `root_identity` TEXT, `namespace_owner` TEXT);
CREATE TABLE `CronSystemPlans` (`id` INTEGER PRIMARY KEY, `staged` INTEGER NOT NULL, `confirmed` INTEGER, `zone` TEXT NOT NULL, `rules` TEXT NOT NULL);
CREATE TABLE `CronTriggers` (`id` TEXT PRIMARY KEY, `cron_id` INTEGER NOT NULL, `source` TEXT NOT NULL, `state` TEXT NOT NULL, `scheduled_at` INTEGER, `queued_at` INTEGER, `started_at` INTEGER, `finished_at` INTEGER, `reason` TEXT, `exit_code` INTEGER, `log_path` TEXT, `counted` INTEGER NOT NULL DEFAULT 0, `owner` TEXT, `observed_at` INTEGER NOT NULL, `queue_live_context` TEXT, `dequeued_at` INTEGER, `system_dispatch_at` INTEGER, `queue_context` TEXT, `system_rule` TEXT, `command_started_at` INTEGER, `instance_id` INTEGER, `script_started_at` INTEGER, `stop_requested` INTEGER, `resume_pending` INTEGER, `process_identity` TEXT, `command_identity` TEXT, `stop_exit_at` INTEGER, `stop_exit_verified` INTEGER, `exit_pending` INTEGER);
CREATE TABLE CronUnmatchedBoundExits (
      trigger_id TEXT PRIMARY KEY, outcome TEXT NOT NULL, finished_at INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE `CrontabStats` (`id` INTEGER PRIMARY KEY AUTOINCREMENT, `ref_id` NUMBER NOT NULL, `date` VARCHAR(255) NOT NULL, `run_count` NUMBER DEFAULT 0, `success_count` NUMBER DEFAULT 0, `fail_count` NUMBER DEFAULT 0, `untimed_count` INTEGER NOT NULL DEFAULT 0, `total_time` NUMBER DEFAULT 0, `fixed_max_time` NUMBER, `max_time` NUMBER DEFAULT 0, `createdAt` DATETIME NOT NULL, `updatedAt` DATETIME NOT NULL);
CREATE TABLE `CrontabViews` (`id` INTEGER PRIMARY KEY AUTOINCREMENT, `name` VARCHAR(255), `position` NUMBER, `isDisabled` NUMBER, `filters` JSON, `sorts` JSON, `filterRelation` VARCHAR(255), `type` NUMBER, `createdAt` DATETIME NOT NULL, `updatedAt` DATETIME NOT NULL, UNIQUE (`name`));
CREATE TABLE `Crontabs` (`id` INTEGER PRIMARY KEY AUTOINCREMENT, `name` VARCHAR(255), `command` VARCHAR(255), `schedule` VARCHAR(255), `timestamp` VARCHAR(255), `saved` TINYINT(1), `status` NUMBER, `isSystem` NUMBER, `pid` NUMBER, `isDisabled` NUMBER, `isPinned` NUMBER, `log_path` VARCHAR(255), `queued_token` VARCHAR(255), `labels` JSON, `last_instance_id` INTEGER, `last_running_time` NUMBER, `last_execution_time` NUMBER, `sub_id` NUMBER, `extra_schedules` JSON, `task_before` VARCHAR(255), `task_after` VARCHAR(255), `log_name` VARCHAR(255), `allow_multiple_instances` NUMBER, `skip_if_pending` TINYINT(1), `max_queue_wait` INTEGER, `catchup_seconds` INTEGER, `recovery_from` BIGINT, `work_dir` VARCHAR(255), `createdAt` DATETIME NOT NULL, `updatedAt` DATETIME NOT NULL, UNIQUE (`name`, `command`, `schedule`));
CREATE TABLE `Dependences` (`id` INTEGER PRIMARY KEY AUTOINCREMENT, `name` VARCHAR(255), `type` NUMBER, `timestamp` VARCHAR(255), `status` NUMBER, `log` JSON, `remark` VARCHAR(255), `createdAt` DATETIME NOT NULL, `updatedAt` DATETIME NOT NULL);
CREATE TABLE `Envs` (`id` INTEGER PRIMARY KEY AUTOINCREMENT, `value` VARCHAR(255), `timestamp` VARCHAR(255), `status` NUMBER, `position` NUMBER, `name` VARCHAR(255), `remarks` VARCHAR(255), `isPinned` NUMBER, `labels` JSON, `createdAt` DATETIME NOT NULL, `updatedAt` DATETIME NOT NULL, UNIQUE (`value`, `name`));
CREATE TABLE `RunningInstances` (`id` INTEGER PRIMARY KEY AUTOINCREMENT, `cron_id` NUMBER NOT NULL, `pid` NUMBER, `log_path` VARCHAR(255), `started_at` NUMBER NOT NULL, `finished_at` NUMBER, `status` NUMBER NOT NULL DEFAULT 0, `exit_code` NUMBER, `createdAt` DATETIME NOT NULL, `updatedAt` DATETIME NOT NULL);
CREATE TABLE `SchemaMigrations` (`id` TEXT PRIMARY KEY, `applied_at` TEXT NOT NULL);
CREATE TABLE `Subscriptions` (`id` INTEGER PRIMARY KEY AUTOINCREMENT, `name` VARCHAR(255), `url` VARCHAR(255), `schedule` VARCHAR(255), `interval_schedule` JSON, `type` VARCHAR(255), `whitelist` VARCHAR(255), `blacklist` VARCHAR(255), `status` NUMBER, `dependences` VARCHAR(255), `extensions` VARCHAR(255), `sub_before` VARCHAR(255), `sub_after` VARCHAR(255), `branch` VARCHAR(255), `pull_type` VARCHAR(255), `pull_option` JSON, `pid` NUMBER, `is_disabled` NUMBER, `log_path` VARCHAR(255), `schedule_type` VARCHAR(255), `alias` VARCHAR(255), `proxy` VARCHAR(255), `autoAddCron` NUMBER, `autoDelCron` NUMBER, `createdAt` DATETIME NOT NULL, `updatedAt` DATETIME NOT NULL, UNIQUE (`name`, `url`, `schedule`, `interval_schedule`), UNIQUE (`alias`));
CREATE TRIGGER cron_exit_observations_settled AFTER UPDATE OF counted ON CronTriggers
    WHEN OLD.exit_pending=1 AND OLD.counted=0 AND NEW.counted=1 BEGIN
      DELETE FROM CronExitObservations WHERE trigger_id=NEW.id;
    END;
CREATE INDEX cron_legacy_booking_stat ON CronLegacyExitBookings(stat_id) WHERE stat_id IS NOT NULL;
CREATE UNIQUE INDEX cron_plan_active ON CronPlanRules(cron_id,rule_index) WHERE until IS NULL;
CREATE INDEX cron_pruned_unknown_day ON CronPrunedUnknownRuns(last_possible_day);
CREATE INDEX cron_shell_binding_trigger ON CronShellBindings(trigger_id);
CREATE INDEX cron_stop_batch_pending ON CronStopBatches(request_id) WHERE snapshot IS NOT NULL;
CREATE INDEX cron_system_dispatch ON CronTriggers(COALESCE(system_dispatch_at,observed_at)) WHERE source='system';
CREATE INDEX cron_trigger_active ON CronTriggers(source, state) WHERE finished_at IS NULL;
CREATE INDEX cron_trigger_day ON CronTriggers(observed_at);
CREATE UNIQUE INDEX cron_trigger_instance ON CronTriggers(instance_id) WHERE instance_id IS NOT NULL;
CREATE INDEX cron_trigger_pending_exit ON CronTriggers(id) WHERE exit_pending=1;
CREATE INDEX cron_trigger_queued_task ON CronTriggers(cron_id) WHERE state='queued';
CREATE INDEX cron_trigger_recent ON CronTriggers(cron_id, observed_at DESC);
CREATE INDEX cron_trigger_running_task ON CronTriggers(cron_id) WHERE state='running';
CREATE INDEX cron_trigger_slot ON CronTriggers(scheduled_at) WHERE scheduled_at IS NOT NULL;
CREATE INDEX `crontab_stats_date` ON `CrontabStats` (`date`);
CREATE UNIQUE INDEX `crontab_stats_ref_id_date` ON `CrontabStats` (`ref_id`, `date`);
CREATE INDEX `running_instances_active_cron_id` ON `RunningInstances` (`cron_id`, `id`) WHERE `status` = 0;
CREATE INDEX `running_instances_cron_id_id` ON `RunningInstances` (`cron_id`, `id`);
CREATE INDEX `running_instances_cron_id_pid_started_at` ON `RunningInstances` (`cron_id`, `pid`, `started_at`);
INSERT INTO SchemaMigrations VALUES ('add-CrontabStats-fixed_max_time',CURRENT_TIMESTAMP);
INSERT INTO SchemaMigrations VALUES ('add-CrontabStats-untimed_count',CURRENT_TIMESTAMP);
INSERT INTO SchemaMigrations VALUES ('add-CrontabViews-filterRelation',CURRENT_TIMESTAMP);
INSERT INTO SchemaMigrations VALUES ('add-CrontabViews-type',CURRENT_TIMESTAMP);
INSERT INTO SchemaMigrations VALUES ('add-Crontabs-allow_multiple_instances',CURRENT_TIMESTAMP);
INSERT INTO SchemaMigrations VALUES ('add-Crontabs-catchup_seconds',CURRENT_TIMESTAMP);
INSERT INTO SchemaMigrations VALUES ('add-Crontabs-extra_schedules',CURRENT_TIMESTAMP);
INSERT INTO SchemaMigrations VALUES ('add-Crontabs-last_instance_id',CURRENT_TIMESTAMP);
INSERT INTO SchemaMigrations VALUES ('add-Crontabs-log_name',CURRENT_TIMESTAMP);
INSERT INTO SchemaMigrations VALUES ('add-Crontabs-max_queue_wait',CURRENT_TIMESTAMP);
INSERT INTO SchemaMigrations VALUES ('add-Crontabs-queued_token',CURRENT_TIMESTAMP);
INSERT INTO SchemaMigrations VALUES ('add-Crontabs-recovery_from',CURRENT_TIMESTAMP);
INSERT INTO SchemaMigrations VALUES ('add-Crontabs-skip_if_pending',CURRENT_TIMESTAMP);
INSERT INTO SchemaMigrations VALUES ('add-Crontabs-sub_id',CURRENT_TIMESTAMP);
INSERT INTO SchemaMigrations VALUES ('add-Crontabs-task_after',CURRENT_TIMESTAMP);
INSERT INTO SchemaMigrations VALUES ('add-Crontabs-task_before',CURRENT_TIMESTAMP);
INSERT INTO SchemaMigrations VALUES ('add-Crontabs-work_dir',CURRENT_TIMESTAMP);
INSERT INTO SchemaMigrations VALUES ('add-Envs-isPinned',CURRENT_TIMESTAMP);
INSERT INTO SchemaMigrations VALUES ('add-Envs-labels',CURRENT_TIMESTAMP);
INSERT INTO SchemaMigrations VALUES ('add-Subscriptions-autoAddCron',CURRENT_TIMESTAMP);
INSERT INTO SchemaMigrations VALUES ('add-Subscriptions-autoDelCron',CURRENT_TIMESTAMP);
INSERT INTO SchemaMigrations VALUES ('add-Subscriptions-proxy',CURRENT_TIMESTAMP);
INSERT INTO SchemaMigrations VALUES ('preserve-cron-stat-retention-v1',CURRENT_TIMESTAMP);
INSERT INTO SchemaMigrations VALUES ('preserve-pruned-bound-exits-v1',CURRENT_TIMESTAMP);
INSERT INTO SchemaMigrations VALUES ('repair-legacy-daily-statistics-v1',CURRENT_TIMESTAMP);
INSERT INTO SchemaMigrations VALUES ('repair-legacy-daily-statistics-v2',CURRENT_TIMESTAMP);
INSERT INTO SchemaMigrations VALUES ('repair-legacy-daily-statistics-v3',CURRENT_TIMESTAMP);
