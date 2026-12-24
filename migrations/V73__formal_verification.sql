-- A new or upgraded conversation starts on the ordinary route. Activating a
-- conversation cannot revoke or change an already admitted turn.
ALTER TABLE sessions ADD COLUMN formal_verification INTEGER NOT NULL DEFAULT 0
    CHECK (formal_verification IN (0, 1));

CREATE TRIGGER sessions_keep_formal_verification
BEFORE UPDATE OF formal_verification ON sessions
WHEN OLD.formal_verification = 1 AND NEW.formal_verification <> 1
BEGIN
    SELECT RAISE(ABORT, 'formal verification cannot be disabled');
END;

-- Evidence is an observation, not authority to edit a file or trust a future version.
CREATE TABLE verification_evidence (
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    turn_id TEXT NOT NULL,
    recorded_at_ms INTEGER NOT NULL,
    payload TEXT NOT NULL CHECK (json_valid(payload) AND json_type(payload) = 'object'),
    PRIMARY KEY (project_id, session_id, turn_id)
) WITHOUT ROWID;

INSERT INTO moyai_schema_migrations(version, name) VALUES (73, 'formal_verification');
