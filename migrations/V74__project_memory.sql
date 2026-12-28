CREATE TABLE project_memory_cursors (
    session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
    through_seq INTEGER NOT NULL CHECK (through_seq >= 0),
    final_seq INTEGER NOT NULL DEFAULT 0 CHECK (final_seq >= 0),
    finished_ms INTEGER NOT NULL DEFAULT 0,
    start_index TEXT NOT NULL DEFAULT ''
) WITHOUT ROWID;

INSERT INTO moyai_schema_migrations(version, name) VALUES (74, 'project_memory');
