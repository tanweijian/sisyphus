-- Runtime policy defaults; no import from startup configuration.
ALTER TABLE instance_settings ADD COLUMN orphan_grace_minutes INTEGER NOT NULL DEFAULT 10 CHECK (orphan_grace_minutes BETWEEN 0 AND 153722867280912);
ALTER TABLE instance_settings ADD COLUMN poll_interval_minutes INTEGER NOT NULL DEFAULT 5 CHECK (poll_interval_minutes BETWEEN 1 AND 153722867280912);
ALTER TABLE instance_settings ADD COLUMN retention_days INTEGER NOT NULL DEFAULT 30 CHECK (retention_days BETWEEN 1 AND 106751991167);
ALTER TABLE instance_settings ADD COLUMN log_retention_days INTEGER NOT NULL DEFAULT 30 CHECK (log_retention_days BETWEEN 1 AND 106751991167);
