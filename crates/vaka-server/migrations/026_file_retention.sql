-- Per-project retention for stored files (storage.rs). 0 turns a limit off.
ALTER TABLE projects ADD COLUMN debug_keep_releases BIGINT NOT NULL DEFAULT 10;
ALTER TABLE projects ADD COLUMN debug_active_days BIGINT NOT NULL DEFAULT 30;
ALTER TABLE projects ADD COLUMN debug_max_age_days BIGINT NOT NULL DEFAULT 0;
ALTER TABLE projects ADD COLUMN debug_max_storage_mb BIGINT NOT NULL DEFAULT 2048;
ALTER TABLE projects ADD COLUMN debug_dedupe BIGINT NOT NULL DEFAULT 1;
ALTER TABLE projects ADD COLUMN attachment_max_age_days BIGINT NOT NULL DEFAULT 0;
ALTER TABLE projects ADD COLUMN attachment_max_storage_mb BIGINT NOT NULL DEFAULT 1024;
-- Content hash of uploaded debug files, so identical uploads are stored once.
ALTER TABLE artifacts ADD COLUMN sha256 TEXT NOT NULL DEFAULT '';
CREATE INDEX artifacts_sha256 ON artifacts (project_id, sha256);
CREATE INDEX artifacts_path ON artifacts (path)
