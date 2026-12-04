-- AI agent and MCP monitoring: per-project prompt/completion capture and model prices.
CREATE TABLE ai_settings (
    project_id TEXT PRIMARY KEY,
    capture_content BIGINT NOT NULL DEFAULT 0,
    prices TEXT NOT NULL DEFAULT '{}',
    updated_at BIGINT NOT NULL
);
