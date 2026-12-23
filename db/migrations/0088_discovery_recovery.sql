ALTER TABLE archive.discovery_cursor ADD COLUMN consecutive_failures smallint NOT NULL DEFAULT 0;
GRANT SELECT ON archive.discovery_cursor TO pintt_notifier;
GRANT SELECT (kind, started_at, finished_at, error, target) ON ops.backups TO pintt_notifier;
GRANT SELECT (kind, requested_at, done_at, error) ON ops.archive_requests TO pintt_notifier;
