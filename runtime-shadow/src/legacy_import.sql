WITH exits AS (
    SELECT MIN(i.id) AS instance FROM RunningInstances i
    JOIN Crontabs c ON c.id=i.cron_id
    LEFT JOIN CronTriggers linked ON linked.instance_id=i.id
    WHERE (linked.id IS NULL OR (linked.source='legacy' AND linked.owner IS NULL))
      AND i.status IN (1,3) AND i.pid>0 AND i.started_at>0 AND i.finished_at>=i.started_at
      AND i.finished_at*1000>=COALESCE((SELECT cutoff FROM CronHistoryRetention WHERE id=1),0)
    GROUP BY i.cron_id,i.pid,i.finished_at
    HAVING MIN(i.started_at)=MAX(i.started_at)
      AND COUNT(DISTINCT COALESCE(i.log_path,''))=1 AND MIN(i.status)=MAX(i.status)
      AND COUNT(i.exit_code)=COUNT(*) AND MIN(i.exit_code)=MAX(i.exit_code)
      AND COUNT(linked.id)=0
  )
  INSERT INTO CronTriggers(id,cron_id,source,state,observed_at,started_at,finished_at,instance_id,log_path,exit_code,counted)
  SELECT 'legacy-db-' || i.id,i.cron_id,'legacy',CASE i.status WHEN 1 THEN 'finished' ELSE 'failed' END,
    i.started_at*1000,i.started_at*1000,i.finished_at*1000,i.id,i.log_path,i.exit_code,1
  FROM exits JOIN RunningInstances i ON i.id=exits.instance
  WHERE (i.status=1 AND i.exit_code=0) OR (i.status=3 AND i.exit_code<>0);
