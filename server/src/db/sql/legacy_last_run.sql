WITH ranked AS (
    SELECT cron_id,instance_id,started_at/1000 AS start,(finished_at-started_at)/1000 AS elapsed,
      ROW_NUMBER() OVER (PARTITION BY cron_id ORDER BY started_at DESC,instance_id DESC) AS position
    FROM CronTriggers WHERE source='legacy' AND id LIKE 'legacy-db-%'
  )
  UPDATE Crontabs AS c SET (last_instance_id,last_execution_time,last_running_time)=
    (SELECT instance_id,start,elapsed FROM ranked WHERE cron_id=c.id AND position=1)
  WHERE EXISTS (SELECT 1 FROM ranked r WHERE r.cron_id=c.id AND r.position=1 AND
    (c.last_execution_time IS NULL OR c.last_execution_time<r.start OR
     (c.last_execution_time=r.start AND (c.last_instance_id IS NULL OR c.last_instance_id<r.instance_id)))
    AND NOT EXISTS (SELECT 1 FROM RunningInstances i WHERE i.cron_id=c.id AND
      (i.started_at>r.start OR (i.started_at=r.start AND i.id>r.instance_id))));
