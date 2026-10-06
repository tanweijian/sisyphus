-- Only these two product settings move to the database in #210.
CREATE TABLE instance_settings (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    registration_enabled INTEGER NOT NULL DEFAULT 0 CHECK (registration_enabled IN (0, 1)),
    metrics_auth INTEGER NOT NULL DEFAULT 1 CHECK (metrics_auth IN (0, 1)),
    updated_by TEXT,
    updated_at INTEGER
);
INSERT INTO instance_settings (id) VALUES (1);
