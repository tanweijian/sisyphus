-- SMTP belongs to the singleton settings row, with no historical import.
ALTER TABLE instance_settings
    ADD COLUMN smtp_host TEXT,
    ADD COLUMN smtp_port BIGINT CHECK (smtp_port BETWEEN 1 AND 65535),
    ADD COLUMN smtp_username TEXT,
    ADD COLUMN smtp_password_ciphertext BYTEA,
    ADD COLUMN smtp_tls TEXT CHECK (smtp_tls IN ('none', 'starttls', 'implicit')),
    ADD COLUMN smtp_from_address TEXT,
    ADD COLUMN smtp_updated_by TEXT,
    ADD COLUMN smtp_updated_at BIGINT,
    ADD CONSTRAINT smtp_configuration CHECK (
      (smtp_host IS NULL AND smtp_port IS NULL AND smtp_username IS NULL
        AND smtp_password_ciphertext IS NULL AND smtp_tls IS NULL
        AND smtp_from_address IS NULL AND smtp_updated_by IS NULL AND smtp_updated_at IS NULL)
      OR (smtp_host IS NOT NULL AND length(trim(smtp_host)) > 0 AND smtp_port IS NOT NULL
        AND smtp_tls IS NOT NULL AND smtp_from_address IS NOT NULL
        AND length(trim(smtp_from_address)) > 0 AND smtp_updated_by IS NOT NULL AND smtp_updated_at IS NOT NULL));
DROP TABLE global_smtp_config;
