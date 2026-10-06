-- Only these two product settings move to the database in #210.
CREATE TABLE instance_settings (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    registration_enabled BOOLEAN NOT NULL DEFAULT FALSE,
    metrics_auth BOOLEAN NOT NULL DEFAULT TRUE,
    updated_by TEXT,
    updated_at BIGINT
);
INSERT INTO instance_settings (id) VALUES (1);
