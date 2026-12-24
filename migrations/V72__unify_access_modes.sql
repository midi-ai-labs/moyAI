-- Preserve stored mode spellings, including checkpointed sessions. Change only
-- the default for new rows. No parent table is dropped and foreign keys stay on.
DROP TRIGGER shared_run_fixed_access_mode;
ALTER TABLE sessions RENAME COLUMN access_mode TO previous_access_mode;
ALTER TABLE sessions ADD COLUMN access_mode TEXT NOT NULL DEFAULT 'auto_review'
    CHECK (access_mode IN ('default', 'normal', 'auto_review', 'full_access'));
UPDATE sessions SET access_mode = previous_access_mode WHERE previous_access_mode <> 'auto_review';
ALTER TABLE sessions DROP COLUMN previous_access_mode;
CREATE TRIGGER shared_run_fixed_access_mode
BEFORE UPDATE OF access_mode ON sessions
WHEN NEW.access_mode <> OLD.access_mode
 AND EXISTS(SELECT 1 FROM shared_run_checkpoints WHERE session_id = OLD.id)
BEGIN
    SELECT RAISE(ABORT, 'shared execution access mode is fixed by its Runner environment');
END;
CREATE TABLE access_mode_notice (
    id INTEGER PRIMARY KEY CHECK (id=1)
);
INSERT INTO moyai_schema_migrations(version, name) VALUES(72,'unify_access_modes');
