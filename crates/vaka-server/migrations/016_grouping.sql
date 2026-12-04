CREATE TABLE grouping_rules (
    project_id TEXT PRIMARY KEY,
    rules TEXT NOT NULL,
    updated_at BIGINT NOT NULL,
    updated_by TEXT NOT NULL
);

CREATE TABLE issue_fingerprints (
    project_id TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    issue_id TEXT NOT NULL,
    created_at BIGINT NOT NULL,
    PRIMARY KEY (project_id, fingerprint)
);

CREATE INDEX issue_fingerprints_issue ON issue_fingerprints (issue_id);

ALTER TABLE issues ADD COLUMN merged_into TEXT;

CREATE INDEX issues_merged_into ON issues (merged_into)
