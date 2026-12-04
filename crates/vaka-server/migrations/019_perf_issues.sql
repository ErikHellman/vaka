-- Automatic performance issues: issue kind (error or performance) and the detector's scan cursor.
ALTER TABLE issues ADD COLUMN kind TEXT NOT NULL DEFAULT 'error';
CREATE TABLE perf_detector_state (
    id TEXT PRIMARY KEY,
    until_ms BIGINT NOT NULL,
    updated_at BIGINT NOT NULL
)
