CREATE TEMP TABLE ql_daily_evidence AS
WITH exits AS (
    SELECT t.cron_id,t.state,date(t.finished_at/1000,'unixepoch','localtime') AS day,
      t.started_at,i.createdAt,t.id
    FROM CronTriggers t LEFT JOIN RunningInstances i ON i.id=t.instance_id
    WHERE t.counted=1 AND t.started_at IS NOT NULL AND t.finished_at>=t.started_at
  AND t.state IN ('finished','failed')
  AND (t.source<>'legacy' OR (
    ((t.state='finished' AND t.exit_code=0) OR (t.state='failed' AND t.exit_code<>0))
    AND NOT EXISTS (SELECT 1 FROM RunningInstances sibling
      LEFT JOIN CronTriggers linked ON linked.instance_id=sibling.id
      WHERE sibling.cron_id=i.cron_id AND sibling.pid=i.pid AND sibling.finished_at=i.finished_at
        AND sibling.id<>i.id AND sibling.status IN (1,3)
        AND (linked.id IS NULL OR (linked.source='legacy' AND linked.owner IS NULL))
        AND (sibling.started_at<>i.started_at OR COALESCE(sibling.log_path,'')<>COALESCE(i.log_path,'')
          OR sibling.status<>i.status OR sibling.exit_code IS NOT i.exit_code OR linked.id IS NOT NULL))))
  ), ordered AS (
    SELECT e.*, CASE WHEN e.id LIKE 'legacy-db-%' AND s.untimed_count=0
      AND date(s.updatedAt,'localtime')=e.day AND julianday(s.createdAt)<=julianday(s.updatedAt)
      AND e.started_at/1000>CAST(strftime('%s',s.updatedAt) AS INTEGER)
      AND julianday(e.createdAt)>julianday(s.updatedAt) THEN 1 ELSE 0 END AS later
    FROM exits e LEFT JOIN CrontabStats s ON s.ref_id=e.cron_id AND s.date=e.day
  ), evidence AS (
    SELECT cron_id,day,SUM(state='finished') AS successes,SUM(state='failed') AS failures,
      SUM(later*(state='finished')) AS later_successes,SUM(later*(state='failed')) AS later_failures,
      0 AS has_bookings,0 AS saved_successes,0 AS saved_failures FROM ordered GROUP BY cron_id,day
    UNION ALL
    SELECT ref_id,date,0,0,0,0,1,COALESCE(success_count,0),COALESCE(fail_count,0) FROM CrontabStats
  )
  SELECT cron_id,day,MAX(has_bookings) AS has_bookings,SUM(successes) AS successes,SUM(failures) AS failures,
    SUM(later_successes) AS later_successes,SUM(later_failures) AS later_failures,
    SUM(saved_successes) AS saved_successes,SUM(saved_failures) AS saved_failures
  FROM evidence WHERE day>=MIN(date('now','localtime','-1 day'),COALESCE((SELECT MIN(date) FROM CrontabStats),date('now','localtime','-1 day')))
    AND day>=COALESCE((SELECT first_day FROM CronStatRetention WHERE id=1),'')
  GROUP BY cron_id,day;
