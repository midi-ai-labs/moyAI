-- Records explain the decision. A live permission is never read back from this table.
CREATE TABLE deferred_permissions (
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    id TEXT NOT NULL PRIMARY KEY,
    identity TEXT NOT NULL,
    operation TEXT NOT NULL,
    purpose TEXT NOT NULL,
    reason TEXT NOT NULL,
    reviewable INTEGER NOT NULL CHECK(reviewable IN (0,1)),
    resolved INTEGER NOT NULL DEFAULT 0 CHECK(resolved IN (0,1)),
    UNIQUE(session_id,identity)
);
INSERT INTO moyai_schema_migrations(version,name) VALUES(71,'deferred_permissions');
