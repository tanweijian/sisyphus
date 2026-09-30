-- New builds pin one destination for both artifacts and terminal log archives.
ALTER TABLE builds ADD COLUMN data_backend TEXT CHECK (data_backend IN ('local', 's3'));
