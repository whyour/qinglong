-- Same materialized trigger window as back/cron/queries/triggerQueries.ts
WITH today AS MATERIALIZED (
         SELECT state,observed_at,scheduled_at,started_at,script_started_at,dequeued_at,queued_at
         FROM CronTriggers WHERE observed_at >= ?1),
       triggers AS (SELECT ABS(observed_at - scheduled_at) AS deviation FROM today WHERE scheduled_at IS NOT NULL),
       scripts AS (SELECT script_started_at - scheduled_at AS delay FROM today
         WHERE scheduled_at IS NOT NULL AND script_started_at >= scheduled_at),
       waits AS (SELECT COALESCE(dequeued_at,started_at) - queued_at AS delay FROM today WHERE COALESCE(dequeued_at,started_at) >= queued_at)
       SELECT COUNT(*) AS observed, COUNT(CASE WHEN state='skipped' THEN 1 END) AS skipped,
       COUNT(scheduled_at) AS planned, COUNT(CASE WHEN started_at <= scheduled_at + 5000 THEN 1 END) AS onTime,
       (SELECT COUNT(*) FROM triggers WHERE deviation <= 5000) AS triggerOnTime,
       (SELECT deviation FROM triggers ORDER BY deviation LIMIT 1 OFFSET (SELECT MAX(0,(95*COUNT(*)+99)/100-1) FROM triggers)) AS triggerDeviationP95,
       (SELECT COUNT(*) FROM scripts) AS scriptSamples,
       (SELECT COUNT(*) FROM scripts WHERE delay <= 5000) AS scriptOnTime,
       (SELECT delay FROM scripts ORDER BY delay LIMIT 1 OFFSET (SELECT MAX(0,(95*COUNT(*)+99)/100-1) FROM scripts)) AS scriptStartP95,
       (SELECT COUNT(*) FROM waits) AS samples,
       (SELECT delay FROM waits ORDER BY delay LIMIT 1 OFFSET (SELECT MAX(0, (95*COUNT(*)+99)/100-1) FROM waits)) AS waitP95
       FROM today
