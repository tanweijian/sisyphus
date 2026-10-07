-- SMTP belongs to the singleton settings row and is read afresh for each send.
-- No import from the historical table: this project targets new installations.
ALTER TABLE instance_settings ADD COLUMN smtp_host TEXT;
ALTER TABLE instance_settings ADD COLUMN smtp_port INTEGER CHECK (smtp_port BETWEEN 1 AND 65535);
ALTER TABLE instance_settings ADD COLUMN smtp_username TEXT;
ALTER TABLE instance_settings ADD COLUMN smtp_password_ciphertext BLOB;
ALTER TABLE instance_settings ADD COLUMN smtp_tls TEXT CHECK (smtp_tls IN ('none', 'starttls', 'implicit'));
ALTER TABLE instance_settings ADD COLUMN smtp_from_address TEXT;
ALTER TABLE instance_settings ADD COLUMN smtp_updated_by TEXT;
ALTER TABLE instance_settings ADD COLUMN smtp_updated_at INTEGER
    CHECK ((smtp_host IS NULL AND smtp_port IS NULL AND smtp_username IS NULL
        AND smtp_password_ciphertext IS NULL AND smtp_tls IS NULL
        AND smtp_from_address IS NULL AND smtp_updated_by IS NULL AND smtp_updated_at IS NULL)
      OR (smtp_host IS NOT NULL AND length(trim(smtp_host)) > 0 AND smtp_port IS NOT NULL
        AND smtp_tls IS NOT NULL AND smtp_from_address IS NOT NULL
        AND length(trim(smtp_from_address)) > 0 AND smtp_updated_by IS NOT NULL AND smtp_updated_at IS NOT NULL));
DROP TABLE global_smtp_config;
