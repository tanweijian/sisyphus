ALTER TABLE instance_settings
    ADD COLUMN build_data_backend TEXT NOT NULL DEFAULT 'local' CHECK (build_data_backend IN ('local', 's3')),
    ADD COLUMN s3_endpoint TEXT,
    ADD COLUMN s3_region TEXT,
    ADD COLUMN s3_bucket TEXT,
    ADD COLUMN s3_prefix TEXT NOT NULL DEFAULT '',
    ADD COLUMN s3_path_style BOOLEAN NOT NULL DEFAULT TRUE,
    ADD COLUMN s3_ca_path TEXT,
    ADD COLUMN s3_access_key_ciphertext BYTEA,
    ADD COLUMN s3_secret_key_ciphertext BYTEA,
    ADD CONSTRAINT complete_build_storage CHECK (
        (s3_endpoint IS NULL AND s3_region IS NULL AND s3_bucket IS NULL AND s3_access_key_ciphertext IS NULL AND s3_secret_key_ciphertext IS NULL AND build_data_backend = 'local')
        OR (s3_endpoint IS NOT NULL AND length(s3_endpoint) > 0 AND s3_region IS NOT NULL AND length(s3_region) > 0 AND s3_bucket IS NOT NULL AND length(s3_bucket) > 0 AND s3_access_key_ciphertext IS NOT NULL AND length(s3_access_key_ciphertext) > 0 AND s3_secret_key_ciphertext IS NOT NULL AND length(s3_secret_key_ciphertext) > 0)
    );
