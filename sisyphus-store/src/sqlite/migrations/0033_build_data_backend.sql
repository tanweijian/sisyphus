-- New builds pin one destination for both artifacts and terminal log archives.
-- NULL keeps pre-upgrade builds distinguishable for legacy reads.
ALTER TABLE builds ADD COLUMN data_backend TEXT CHECK (data_backend IN ('local', 's3'));
