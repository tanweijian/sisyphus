-- Setup is a one-way instance state, independent of the users table.
-- Existing installations with users are initialized during migration.
CREATE TABLE IF NOT EXISTS instance_setup (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    initialized INTEGER NOT NULL CHECK (initialized IN (0, 1))
);

INSERT INTO instance_setup (id, initialized)
SELECT 1, CASE WHEN EXISTS (SELECT 1 FROM users) THEN 1 ELSE 0 END
ON CONFLICT(id) DO UPDATE SET initialized = CASE
    WHEN instance_setup.initialized = 0 AND EXISTS (SELECT 1 FROM users) THEN 1
    ELSE instance_setup.initialized
END;
