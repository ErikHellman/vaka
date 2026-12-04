CREATE TABLE exports (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    dataset TEXT NOT NULL,
    format TEXT NOT NULL,
    since_ms BIGINT NOT NULL,
    until_ms BIGINT NOT NULL,
    status TEXT NOT NULL,
    row_count BIGINT NOT NULL DEFAULT 0,
    bytes BIGINT NOT NULL DEFAULT 0,
    path TEXT NOT NULL DEFAULT '',
    error TEXT NOT NULL DEFAULT '',
    created_at BIGINT NOT NULL,
    finished_at BIGINT,
    expires_at BIGINT,
    created_by TEXT NOT NULL
);

CREATE INDEX exports_status ON exports (status, created_at);

CREATE TABLE export_schedules (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    name TEXT NOT NULL,
    datasets TEXT NOT NULL,
    format TEXT NOT NULL,
    frequency TEXT NOT NULL,
    destination TEXT NOT NULL,
    secret TEXT NOT NULL DEFAULT '',
    enabled BIGINT NOT NULL DEFAULT 1,
    cursor_ms BIGINT NOT NULL,
    last_run_at BIGINT,
    last_error TEXT NOT NULL DEFAULT '',
    files_written BIGINT NOT NULL DEFAULT 0,
    created_at BIGINT NOT NULL,
    created_by TEXT NOT NULL,
    UNIQUE (project_id, name)
);

CREATE TABLE cohort_syncs (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    cohort TEXT NOT NULL,
    url TEXT NOT NULL,
    secret TEXT NOT NULL,
    frequency TEXT NOT NULL,
    enabled BIGINT NOT NULL DEFAULT 1,
    next_run_at BIGINT NOT NULL,
    last_run_at BIGINT,
    last_status TEXT NOT NULL DEFAULT '',
    last_error TEXT NOT NULL DEFAULT '',
    last_size BIGINT NOT NULL DEFAULT 0,
    created_at BIGINT NOT NULL,
    created_by TEXT NOT NULL
);

CREATE TABLE cohort_sync_members (
    sync_id TEXT NOT NULL,
    member TEXT NOT NULL,
    PRIMARY KEY (sync_id, member)
)
