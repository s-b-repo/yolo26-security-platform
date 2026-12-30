use rusqlite::Connection;

pub const PRAGMAS_SQL: &str = r#"
PRAGMA journal_mode = WAL;
PRAGMA busy_timeout = 5000;
PRAGMA foreign_keys = ON;
PRAGMA synchronous = NORMAL;
PRAGMA temp_store = MEMORY;
PRAGMA cache_size = -16000;
PRAGMA mmap_size = 67108864;
"#;

pub const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS cameras (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    location TEXT NOT NULL,
    stream_url TEXT NOT NULL,
    resolution TEXT NOT NULL,
    fps INTEGER NOT NULL DEFAULT 25,
    orientation TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'offline',
    model_tier TEXT NOT NULL DEFAULT 'yolo26n-edge',
    zones TEXT NOT NULL DEFAULT '[]',
    calibration TEXT NOT NULL DEFAULT '{}',
    edge_device TEXT,
    snapshot TEXT,
    last_heartbeat TEXT,
    telemetry TEXT,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS tracks (
    id TEXT PRIMARY KEY NOT NULL,
    camera_id TEXT NOT NULL,
    track_num INTEGER NOT NULL,
    object_type TEXT NOT NULL,
    confidence REAL NOT NULL DEFAULT 0.5,
    frames_confirmed INTEGER NOT NULL DEFAULT 1,
    status TEXT NOT NULL DEFAULT 'active',
    current_zone TEXT,
    bbox TEXT NOT NULL DEFAULT '{}',
    trail TEXT NOT NULL DEFAULT '[]',
    first_seen TEXT NOT NULL,
    last_seen TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_tracks_camera_status ON tracks(camera_id, status);
CREATE INDEX IF NOT EXISTS idx_tracks_object_status ON tracks(object_type, status);
CREATE INDEX IF NOT EXISTS idx_tracks_last_seen ON tracks(last_seen DESC);
CREATE INDEX IF NOT EXISTS idx_tracks_camera_status_last_seen ON tracks(camera_id, status, last_seen DESC);
CREATE INDEX IF NOT EXISTS idx_tracks_status_last_seen ON tracks(status, last_seen DESC);

CREATE TABLE IF NOT EXISTS security_events (
    id TEXT PRIMARY KEY NOT NULL,
    camera_id TEXT NOT NULL,
    type TEXT NOT NULL,
    severity TEXT NOT NULL,
    object TEXT,
    person_track INTEGER,
    confidence REAL NOT NULL,
    zone TEXT,
    model TEXT NOT NULL,
    timestamp TEXT NOT NULL,
    frames_confirmed INTEGER NOT NULL DEFAULT 1,
    summary TEXT NOT NULL,
    evidence TEXT NOT NULL DEFAULT '{}',
    status TEXT NOT NULL DEFAULT 'open',
    acknowledged_by TEXT,
    acknowledged_at TEXT,
    notes TEXT,
    rule_id TEXT
);

CREATE INDEX IF NOT EXISTS idx_events_severity_ts ON security_events(severity, timestamp DESC);
CREATE INDEX IF NOT EXISTS idx_events_camera_ts ON security_events(camera_id, timestamp DESC);
CREATE INDEX IF NOT EXISTS idx_events_status ON security_events(status);
CREATE INDEX IF NOT EXISTS idx_events_timestamp ON security_events(timestamp DESC);
CREATE INDEX IF NOT EXISTS idx_security_events_status_severity_ts ON security_events(status, severity, timestamp DESC);

CREATE TABLE IF NOT EXISTS rules (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    description TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    conditions TEXT NOT NULL,
    action TEXT NOT NULL,
    severity TEXT NOT NULL,
    priority INTEGER NOT NULL DEFAULT 1,
    hits INTEGER NOT NULL DEFAULT 0,
    last_triggered TEXT,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_rules_enabled_priority ON rules(enabled, priority DESC, name ASC);

CREATE TABLE IF NOT EXISTS model_versions (
    id TEXT PRIMARY KEY NOT NULL,
    variant TEXT NOT NULL,
    tier TEXT NOT NULL,
    formats TEXT NOT NULL DEFAULT '["onnx"]',
    status TEXT NOT NULL DEFAULT 'shadow',
    metrics TEXT NOT NULL DEFAULT '{}',
    trained_at TEXT,
    dataset_size INTEGER,
    notes TEXT,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS system_logs (
    id TEXT PRIMARY KEY NOT NULL,
    ts TEXT NOT NULL,
    level TEXT NOT NULL,
    component TEXT NOT NULL,
    message TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_system_logs_ts ON system_logs(ts DESC);

CREATE TABLE IF NOT EXISTS webhooks (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    url TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    min_severity TEXT NOT NULL DEFAULT 'high',
    event_types TEXT NOT NULL DEFAULT '[]',
    secret TEXT,
    last_status INTEGER,
    last_error TEXT,
    last_triggered TEXT,
    delivery_count INTEGER NOT NULL DEFAULT 0,
    failure_count INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_webhooks_enabled ON webhooks(enabled);

CREATE TABLE IF NOT EXISTS audit_logs (
    id TEXT PRIMARY KEY NOT NULL,
    ts TEXT NOT NULL,
    actor TEXT NOT NULL,
    action TEXT NOT NULL,
    resource_type TEXT NOT NULL,
    resource_id TEXT NOT NULL,
    detail TEXT
);

CREATE INDEX IF NOT EXISTS idx_audit_logs_ts ON audit_logs(ts DESC);
CREATE INDEX IF NOT EXISTS idx_audit_logs_resource_ts ON audit_logs(resource_type, ts DESC);
"#;

fn table_has_column(conn: &Connection, table: &str, column: &str) -> rusqlite::Result<bool> {
    let sql = format!("PRAGMA table_info({table})");
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(1)?;
        if name == column {
            return Ok(true);
        }
    }
    Ok(false)
}

fn ensure_column_exists(
    conn: &Connection,
    table: &str,
    column: &str,
    definition: &str,
) -> rusqlite::Result<()> {
    if !table_has_column(conn, table, column)? {
        conn.execute(
            &format!("ALTER TABLE {table} ADD COLUMN {column} {definition}"),
            [],
        )?;
    }
    Ok(())
}

pub fn configure_and_migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(PRAGMAS_SQL)?;
    conn.execute_batch(SCHEMA_SQL)?;
    // Idempotent upgrades for pre-existing databases
    ensure_column_exists(conn, "cameras", "telemetry", "TEXT")?;
    ensure_column_exists(conn, "webhooks", "event_types", "TEXT NOT NULL DEFAULT '[]'")?;
    ensure_column_exists(conn, "webhooks", "last_triggered", "TEXT")?;
    ensure_column_exists(conn, "webhooks", "delivery_count", "INTEGER NOT NULL DEFAULT 0")?;
    ensure_column_exists(conn, "webhooks", "failure_count", "INTEGER NOT NULL DEFAULT 0")?;
    Ok(())
}
