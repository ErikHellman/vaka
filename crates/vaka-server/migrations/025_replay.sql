-- Session replay: per-project switch and its own (shorter) retention.
ALTER TABLE projects ADD COLUMN replay_enabled BIGINT NOT NULL DEFAULT 0;
ALTER TABLE projects ADD COLUMN replay_retention_days BIGINT NOT NULL DEFAULT 30;
