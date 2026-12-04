-- Event attachments (log files, config, small files) and native crash minidumps.
-- `state`: linked (event seen in ClickHouse), pending (waiting for the event),
-- minidump_pending (a minidump that still has to be stack-walked).
CREATE TABLE event_attachments (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    event_id TEXT NOT NULL,
    issue_id TEXT,
    user_id TEXT NOT NULL DEFAULT '',
    kind TEXT NOT NULL DEFAULT 'attachment',
    name TEXT NOT NULL,
    content_type TEXT NOT NULL,
    size BIGINT NOT NULL,
    sha256 TEXT NOT NULL,
    is_text BIGINT NOT NULL DEFAULT 0,
    path TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'pending',
    meta TEXT NOT NULL DEFAULT '',
    attempts BIGINT NOT NULL DEFAULT 0,
    created_at BIGINT NOT NULL
);
CREATE INDEX event_attachments_event ON event_attachments (project_id, event_id);
CREATE INDEX event_attachments_issue ON event_attachments (issue_id);
CREATE INDEX event_attachments_user ON event_attachments (project_id, user_id);
CREATE INDEX event_attachments_state ON event_attachments (state, created_at);
CREATE INDEX event_attachments_created ON event_attachments (project_id, created_at)
