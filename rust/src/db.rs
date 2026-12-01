use crate::calendar;
use crate::crypto::{CryptoError, VaultCrypto};
use crate::models::{
    AppSettings, Category, EventItem, ImportSummary, Note, PendingReminder, Priority, TaskItem,
    TaskRecurrence, VaultBackup,
};
use crate::vault::{extract_tags, extract_wikilinks, find_backlinks};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

const LATEST_SCHEMA_VERSION: i64 = 8;

// Backup-Importe sind ein potenziell teurer UI-Pfad. Diese Grenzen begrenzen
// Speicher, Transaktionsdauer und die Anzahl synchron geplanter Android-Alarme.
const MAX_BACKUP_BYTES: usize = 32 * 1024 * 1024;
const MAX_BACKUP_CATEGORIES: usize = 1_000;
const MAX_BACKUP_NOTES: usize = 20_000;
const MAX_BACKUP_TASKS: usize = 20_000;
const MAX_BACKUP_EVENTS: usize = 20_000;
const MAX_BACKUP_TOTAL_ROWS: usize = 50_000;
const MAX_BACKUP_REMINDERS: usize = 2_000;

// Android reserviert in den Reminder-/PendingIntent-IDs drei High-Bits für die
// Art. Der höchste zulässige 28-Bit-Wert bleibt als Headroom ungenutzt; alle
// erzeugten und exportierten IDs liegen damit im importierbaren Bereich.
const MAX_ENTITY_ID: i64 = 0x0FFF_FFFE;
const MAX_IMPORT_ID: i64 = MAX_ENTITY_ID;
const LEGACY_EXPORT_REPAIR_KEY: &str = "legacy_export_repaired_v1";

pub const KV_TASK_FILTER: &str = "ui.task_filter";
pub const KV_TASK_CATEGORY_ID: &str = "ui.task_category_id";

#[derive(Debug)]
pub enum VaultError {
    Sql(rusqlite::Error),
    Crypto(CryptoError),
    Json(serde_json::Error),
    NotFound(String),
    VaultLocked,
    InvalidInput(String),
}

impl fmt::Display for VaultError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VaultError::Sql(e) => write!(f, "Database error: {e}"),
            VaultError::Crypto(e) => write!(f, "Crypto error: {e}"),
            VaultError::Json(e) => write!(f, "JSON error: {e}"),
            VaultError::NotFound(msg) => write!(f, "Not found: {msg}"),
            VaultError::VaultLocked => write!(f, "Vault is locked"),
            VaultError::InvalidInput(msg) => write!(f, "Invalid input: {msg}"),
        }
    }
}

impl std::error::Error for VaultError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            VaultError::Sql(e) => Some(e),
            VaultError::Crypto(e) => Some(e),
            VaultError::Json(e) => Some(e),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for VaultError {
    fn from(e: rusqlite::Error) -> Self {
        VaultError::Sql(e)
    }
}

impl From<CryptoError> for VaultError {
    fn from(e: CryptoError) -> Self {
        match e {
            CryptoError::Locked => VaultError::VaultLocked,
            other => VaultError::Crypto(other),
        }
    }
}

impl From<serde_json::Error> for VaultError {
    fn from(e: serde_json::Error) -> Self {
        VaultError::Json(e)
    }
}

pub type Result<T> = std::result::Result<T, VaultError>;

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| (d.as_secs() as i64).max(1))
        .unwrap_or(1)
}

fn serialize_tags(tags: &[String]) -> String {
    serde_json::to_string(tags).unwrap_or_else(|_| "[]".to_string())
}

fn deserialize_tags(raw: &str, content: &str) -> Vec<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return extract_tags(content);
    }
    if let Ok(parsed) = serde_json::from_str::<Vec<String>>(trimmed) {
        return parsed;
    }
    trimmed
        .split(',')
        .map(|s| s.trim().trim_start_matches('#').to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

pub struct VaultDb {
    conn: Connection,
    crypto: Option<VaultCrypto>,
}

impl VaultDb {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)?;
        let db = Self { conn, crypto: None };
        db.configure_pragmas()?;
        db.init_schema()?;
        db.seed_if_empty()?;
        Ok(db)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        let db = Self { conn, crypto: None };
        db.configure_pragmas()?;
        db.init_schema()?;
        db.seed_if_empty()?;
        Ok(db)
    }

    fn configure_pragmas(&self) -> Result<()> {
        self.conn.execute_batch(
            "
            PRAGMA foreign_keys = ON;
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA busy_timeout = 5000;
            ",
        )?;
        Ok(())
    }

    fn has_column(&self, table: &str, column: &str) -> Result<bool> {
        let sql = format!("PRAGMA table_info({table})");
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
        for name in rows {
            if name? == column {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn schema_version(&self) -> Result<i64> {
        let ver: i64 = self
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))?;
        Ok(ver)
    }

    fn init_schema(&self) -> Result<()> {
        let current = self.schema_version()?;

        if current < 1 {
            let tx = self.conn.unchecked_transaction()?;
            tx.execute_batch(
                "
                CREATE TABLE IF NOT EXISTS categories (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    name TEXT NOT NULL UNIQUE,
                    color_hex TEXT NOT NULL
                );

                CREATE TABLE IF NOT EXISTS notes (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    title TEXT NOT NULL,
                    content TEXT NOT NULL,
                    category_id INTEGER NOT NULL DEFAULT 1 REFERENCES categories(id),
                    pinned INTEGER NOT NULL DEFAULT 0,
                    updated_at TEXT NOT NULL DEFAULT 'Today',
                    updated_ts INTEGER NOT NULL DEFAULT 0
                );

                CREATE TABLE IF NOT EXISTS tasks (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    title TEXT NOT NULL,
                    is_done INTEGER NOT NULL DEFAULT 0,
                    priority INTEGER NOT NULL DEFAULT 1,
                    due_label TEXT NOT NULL DEFAULT 'Today',
                    category_id INTEGER NOT NULL DEFAULT 1 REFERENCES categories(id),
                    due_date TEXT NOT NULL DEFAULT '',
                    due_time TEXT NOT NULL DEFAULT '',
                    remind_lead_min INTEGER NOT NULL DEFAULT -1
                );

                CREATE TABLE IF NOT EXISTS settings (
                    id INTEGER PRIMARY KEY CHECK (id = 1),
                    dark_mode INTEGER NOT NULL DEFAULT 1,
                    accent_index INTEGER NOT NULL DEFAULT 0,
                    font_scale_index INTEGER NOT NULL DEFAULT 1,
                    vault_name TEXT NOT NULL DEFAULT 'My Vault',
                    language_index INTEGER NOT NULL DEFAULT 0,
                    seeded INTEGER NOT NULL DEFAULT 0
                );
                ",
            )?;

            if !self.has_column("settings", "language_index")? {
                tx.execute(
                    "ALTER TABLE settings ADD COLUMN language_index INTEGER NOT NULL DEFAULT 0",
                    [],
                )?;
            }
            if !self.has_column("settings", "seeded")? {
                // Legacy DBs created before `seeded` existed should not re-seed starter items.
                tx.execute(
                    "ALTER TABLE settings ADD COLUMN seeded INTEGER NOT NULL DEFAULT 1",
                    [],
                )?;
            }
            if !self.has_column("notes", "updated_ts")? {
                tx.execute(
                    "ALTER TABLE notes ADD COLUMN updated_ts INTEGER NOT NULL DEFAULT 0",
                    [],
                )?;
            }
            if !self.has_column("tasks", "due_date")? {
                tx.execute(
                    "ALTER TABLE tasks ADD COLUMN due_date TEXT NOT NULL DEFAULT ''",
                    [],
                )?;
            }
            if !self.has_column("tasks", "due_time")? {
                tx.execute(
                    "ALTER TABLE tasks ADD COLUMN due_time TEXT NOT NULL DEFAULT ''",
                    [],
                )?;
            }
            if !self.has_column("tasks", "remind_lead_min")? {
                tx.execute(
                    "ALTER TABLE tasks ADD COLUMN remind_lead_min INTEGER NOT NULL DEFAULT -1",
                    [],
                )?;
            }

            tx.execute_batch("PRAGMA user_version = 1;")?;
            tx.commit()?;
        }

        if current < 2 {
            let tx = self.conn.unchecked_transaction()?;

            if !self.has_column("notes", "created_ts")? {
                tx.execute(
                    "ALTER TABLE notes ADD COLUMN created_ts INTEGER NOT NULL DEFAULT 0",
                    [],
                )?;
                tx.execute(
                    "UPDATE notes SET created_ts = updated_ts WHERE created_ts = 0 AND updated_ts > 0",
                    [],
                )?;
            }
            if !self.has_column("notes", "deleted_ts")? {
                tx.execute(
                    "ALTER TABLE notes ADD COLUMN deleted_ts INTEGER NOT NULL DEFAULT 0",
                    [],
                )?;
            }
            if !self.has_column("notes", "tags")? {
                tx.execute(
                    "ALTER TABLE notes ADD COLUMN tags TEXT NOT NULL DEFAULT ''",
                    [],
                )?;
            }

            if !self.has_column("tasks", "recurrence")? {
                tx.execute(
                    "ALTER TABLE tasks ADD COLUMN recurrence TEXT NOT NULL DEFAULT 'none'",
                    [],
                )?;
            }
            if !self.has_column("tasks", "deleted_ts")? {
                tx.execute(
                    "ALTER TABLE tasks ADD COLUMN deleted_ts INTEGER NOT NULL DEFAULT 0",
                    [],
                )?;
            }
            if !self.has_column("tasks", "is_alarm")? {
                tx.execute(
                    "ALTER TABLE tasks ADD COLUMN is_alarm INTEGER NOT NULL DEFAULT 0",
                    [],
                )?;
                tx.execute(
                    "UPDATE tasks SET is_alarm = 1 WHERE priority = 2 AND remind_lead_min >= 0 AND is_alarm = 0",
                    [],
                )?;
            }
            if !self.has_column("tasks", "updated_ts")? {
                tx.execute(
                    "ALTER TABLE tasks ADD COLUMN updated_ts INTEGER NOT NULL DEFAULT 0",
                    [],
                )?;
            }

            tx.execute_batch(
                "
                CREATE TABLE IF NOT EXISTS note_links (
                    source_note_id INTEGER NOT NULL,
                    target_title TEXT NOT NULL,
                    target_title_lower TEXT NOT NULL,
                    PRIMARY KEY (source_note_id, target_title_lower),
                    FOREIGN KEY (source_note_id) REFERENCES notes(id) ON DELETE CASCADE
                );
                CREATE INDEX IF NOT EXISTS idx_note_links_target ON note_links(target_title_lower);

                CREATE VIRTUAL TABLE IF NOT EXISTS notes_fts USING fts5(
                    note_id UNINDEXED,
                    title,
                    content,
                    tags
                );

                CREATE TABLE IF NOT EXISTS app_kv (
                    key TEXT PRIMARY KEY,
                    value TEXT NOT NULL
                );

                CREATE INDEX IF NOT EXISTS idx_notes_pinned_ts ON notes(pinned, updated_ts, id);
                CREATE INDEX IF NOT EXISTS idx_notes_category ON notes(category_id);
                CREATE INDEX IF NOT EXISTS idx_notes_deleted ON notes(deleted_ts);
                CREATE INDEX IF NOT EXISTS idx_notes_title_nocase ON notes(title COLLATE NOCASE);
                CREATE INDEX IF NOT EXISTS idx_tasks_done_prio ON tasks(is_done, priority, id);
                CREATE INDEX IF NOT EXISTS idx_tasks_category ON tasks(category_id);
                CREATE INDEX IF NOT EXISTS idx_tasks_deleted ON tasks(deleted_ts);
                ",
            )?;

            tx.execute_batch("PRAGMA user_version = 2;")?;
            tx.commit()?;
        }

        if current < 3 {
            let tx = self.conn.unchecked_transaction()?;

            tx.execute_batch(
                "
                CREATE TABLE IF NOT EXISTS vault_meta (
                    id INTEGER PRIMARY KEY CHECK (id = 1),
                    lock_enabled INTEGER NOT NULL DEFAULT 0,
                    kdf_salt TEXT NOT NULL DEFAULT '',
                    verifier_token TEXT NOT NULL DEFAULT ''
                );
                INSERT OR IGNORE INTO vault_meta (id, lock_enabled, kdf_salt, verifier_token)
                VALUES (1, 0, '', '');
                ",
            )?;

            let has_cat_1: i64 =
                tx.query_row("SELECT COUNT(*) FROM categories WHERE id = 1", [], |r| {
                    r.get(0)
                })?;
            if has_cat_1 > 0 {
                tx.execute(
                    "UPDATE notes SET category_id = 1 WHERE category_id NOT IN (SELECT id FROM categories)",
                    [],
                )?;
                tx.execute(
                    "UPDATE tasks SET category_id = 1 WHERE category_id NOT IN (SELECT id FROM categories)",
                    [],
                )?;
            }

            let lock_enabled: i64 = tx.query_row(
                "SELECT lock_enabled FROM vault_meta WHERE id = 1",
                [],
                |r| r.get(0),
            )?;
            if lock_enabled == 0 {
                // Backfill tags, note_links, and notes_fts for migrated v0/v1 plaintext notes.
                Self::rebuild_unencrypted_indexes_in_tx(&tx)?;
            }

            tx.execute_batch("PRAGMA user_version = 3;")?;
            tx.commit()?;
        }

        if current < 4 {
            let tx = self.conn.unchecked_transaction()?;

            if !self.has_column("tasks", "recur_days")? {
                tx.execute(
                    "ALTER TABLE tasks ADD COLUMN recur_days INTEGER NOT NULL DEFAULT 0",
                    [],
                )?;
            }

            tx.execute_batch("PRAGMA user_version = 4;")?;
            tx.commit()?;
        }

        if current < 5 {
            let tx = self.conn.unchecked_transaction()?;
            tx.execute_batch(
                "
                CREATE TABLE IF NOT EXISTS events (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    title TEXT NOT NULL,
                    category_id INTEGER NOT NULL DEFAULT 1 REFERENCES categories(id),
                    event_date TEXT NOT NULL,
                    event_time TEXT NOT NULL,
                    remind_lead_min INTEGER NOT NULL DEFAULT -1,
                    deleted_ts INTEGER NOT NULL DEFAULT 0,
                    created_ts INTEGER NOT NULL DEFAULT 0,
                    updated_ts INTEGER NOT NULL DEFAULT 0
                );
                CREATE INDEX IF NOT EXISTS idx_events_date_time
                    ON events(event_date, event_time, id);
                CREATE INDEX IF NOT EXISTS idx_events_category ON events(category_id);
                CREATE INDEX IF NOT EXISTS idx_events_deleted ON events(deleted_ts);

                UPDATE app_kv SET value = '3'
                WHERE key = 'ui.active_tab' AND value = '2';

                PRAGMA user_version = 5;
                ",
            )?;
            tx.commit()?;
        }

        if current < 8 {
            let tx = self.conn.unchecked_transaction()?;
            tx.execute_batch("PRAGMA defer_foreign_keys = ON;")?;
            tx.execute_batch(
                "
                CREATE TABLE IF NOT EXISTS reminder_cancellations (
                    kind INTEGER NOT NULL,
                    entity_id INTEGER NOT NULL,
                    PRIMARY KEY (kind, entity_id)
                );
                ",
            )?;

            // Repariere ungültige Altbestände, bevor die neuen ID-Trigger aktiv sind.
            tx.execute_batch(
                "
                UPDATE tasks SET due_time = '23:59'
                WHERE due_date != '' AND due_time = '';
                UPDATE tasks SET due_date = date('now', 'localtime'), due_time = '23:59'
                WHERE due_date = '' AND due_time = '' AND due_label IN ('Today', 'Heute');
                UPDATE tasks SET due_date = date('now', 'localtime', '+1 day'), due_time = '23:59'
                WHERE due_date = '' AND due_time = '' AND due_label IN ('Tomorrow', 'Morgen');
                UPDATE tasks SET due_time = ''
                WHERE due_date = '' AND due_time != '';
                INSERT OR IGNORE INTO reminder_cancellations(kind, entity_id)
                SELECT 0, id FROM tasks
                WHERE (due_date = '' OR due_time = '')
                  AND (remind_lead_min >= 0 OR is_alarm != 0);
                UPDATE tasks SET remind_lead_min = -1, is_alarm = 0
                WHERE due_date = '' OR due_time = '';
                UPDATE notes SET deleted_ts = 0 WHERE deleted_ts < 0;
                UPDATE tasks SET deleted_ts = 0 WHERE deleted_ts < 0;
                UPDATE events SET deleted_ts = 0 WHERE deleted_ts < 0;
                DELETE FROM app_kv WHERE key = 'legacy_export_repaired_v1';
                ",
            )?;

            let category_mappings = Self::remap_unsafe_ids_in_tx(&tx, "categories")?;
            for (old_id, new_id) in category_mappings {
                tx.execute(
                    "UPDATE notes SET category_id = ?1 WHERE category_id = ?2",
                    params![new_id, old_id],
                )?;
                tx.execute(
                    "UPDATE tasks SET category_id = ?1 WHERE category_id = ?2",
                    params![new_id, old_id],
                )?;
                tx.execute(
                    "UPDATE events SET category_id = ?1 WHERE category_id = ?2",
                    params![new_id, old_id],
                )?;
            }

            let note_mappings = Self::remap_unsafe_ids_in_tx(&tx, "notes")?;
            for (old_id, new_id) in note_mappings {
                tx.execute(
                    "UPDATE notes_fts SET note_id = ?1 WHERE note_id = ?2",
                    params![new_id, old_id],
                )?;
                tx.execute(
                    "UPDATE note_links SET source_note_id = ?1 WHERE source_note_id = ?2",
                    params![new_id, old_id],
                )?;
            }

            let task_mappings = Self::remap_unsafe_ids_in_tx(&tx, "tasks")?;
            let event_mappings = Self::remap_unsafe_ids_in_tx(&tx, "events")?;
            let old_task_ids = task_mappings
                .iter()
                .map(|(old_id, _)| *old_id)
                .collect::<Vec<_>>();
            let old_event_ids = event_mappings
                .iter()
                .map(|(old_id, _)| *old_id)
                .collect::<Vec<_>>();
            Self::merge_pending_reminder_cancellations_in_tx(&tx, &old_task_ids, &old_event_ids)?;

            for table in ["categories", "notes", "tasks", "events"] {
                tx.execute("DELETE FROM sqlite_sequence WHERE name = ?1", [table])?;
                tx.execute(
                    &format!(
                        "INSERT INTO sqlite_sequence(name, seq)
                         SELECT ?1, COALESCE(MAX(id), 0) FROM {table}"
                    ),
                    [table],
                )?;
            }

            tx.execute_batch(&format!(
                "
                DROP TRIGGER IF EXISTS trg_categories_id_guard;
                DROP TRIGGER IF EXISTS trg_notes_id_guard;
                DROP TRIGGER IF EXISTS trg_tasks_id_guard;
                DROP TRIGGER IF EXISTS trg_events_id_guard;

                CREATE TRIGGER trg_categories_id_guard
                AFTER INSERT ON categories
                WHEN NEW.id < 1 OR NEW.id > {max_id}
                BEGIN SELECT RAISE(ABORT, 'ID outside supported range'); END;

                CREATE TRIGGER trg_notes_id_guard
                AFTER INSERT ON notes
                WHEN NEW.id < 1 OR NEW.id > {max_id}
                BEGIN SELECT RAISE(ABORT, 'ID outside supported range'); END;

                CREATE TRIGGER trg_tasks_id_guard
                AFTER INSERT ON tasks
                WHEN NEW.id < 1 OR NEW.id > {max_id}
                BEGIN SELECT RAISE(ABORT, 'ID outside supported range'); END;

                CREATE TRIGGER trg_events_id_guard
                AFTER INSERT ON events
                WHEN NEW.id < 1 OR NEW.id > {max_id}
                BEGIN SELECT RAISE(ABORT, 'ID outside supported range'); END;

                CREATE TABLE IF NOT EXISTS reminder_cancellations (
                    kind INTEGER NOT NULL,
                    entity_id INTEGER NOT NULL,
                    PRIMARY KEY (kind, entity_id)
                );

                PRAGMA user_version = {version};
                ",
                max_id = MAX_ENTITY_ID,
                version = LATEST_SCHEMA_VERSION
            ))?;
            tx.commit()?;
        }

        if !self.is_vault_locked()? {
            self.repair_legacy_export_fields()?;
        }
        Ok(())
    }

    fn repair_legacy_export_fields(&self) -> Result<()> {
        self.ensure_unlocked()?;
        let repaired: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM app_kv WHERE key = ?1",
                [LEGACY_EXPORT_REPAIR_KEY],
                |row| row.get(0),
            )
            .optional()?;
        if repaired.as_deref() == Some("1") {
            return Ok(());
        }

        let crypto = self.crypto.clone();
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("UPDATE notes SET deleted_ts = 0 WHERE deleted_ts < 0", [])?;
        tx.execute("UPDATE tasks SET deleted_ts = 0 WHERE deleted_ts < 0", [])?;
        tx.execute("UPDATE events SET deleted_ts = 0 WHERE deleted_ts < 0", [])?;

        let categories: Vec<(i64, String)> = {
            let mut stmt = tx.prepare("SELECT id, name FROM categories ORDER BY id")?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        let mut category_counts = HashMap::<String, usize>::new();
        for (_, name) in &categories {
            let lower = name.trim().to_ascii_lowercase();
            if !lower.is_empty() {
                *category_counts.entry(lower).or_default() += 1;
            }
        }
        let reserved_category_names = category_counts.keys().cloned().collect::<HashSet<_>>();
        let mut temp_prefix = "__vaultnotes_legacy_category_".to_string();
        while categories
            .iter()
            .any(|(_, name)| name.starts_with(&temp_prefix))
        {
            temp_prefix.push('_');
        }
        for (id, _) in &categories {
            tx.execute(
                "UPDATE categories SET name = ?1 WHERE id = ?2",
                params![format!("{temp_prefix}{id}"), id],
            )?;
        }
        let mut seen_category_names = HashSet::new();
        let mut ordered_categories = categories;
        ordered_categories.sort_by_key(|(_, name)| name.trim().is_empty());
        for (id, raw_name) in ordered_categories {
            let trimmed = raw_name.trim();
            let original_lower = trimmed.to_ascii_lowercase();
            let base = if trimmed.is_empty() {
                "General"
            } else {
                trimmed
            };
            let mut candidate = base.to_string();
            let mut suffix = 2usize;
            loop {
                let candidate_lower = candidate.to_ascii_lowercase();
                let collides_with_seen = seen_category_names.contains(&candidate_lower);
                let collides_with_reserved = candidate_lower != original_lower
                    && reserved_category_names.contains(&candidate_lower);
                if !collides_with_seen && !collides_with_reserved {
                    break;
                }
                candidate = format!("{base} {suffix}");
                suffix += 1;
            }
            seen_category_names.insert(candidate.to_ascii_lowercase());
            tx.execute(
                "UPDATE categories SET name = ?1 WHERE id = ?2",
                params![candidate, id],
            )?;
        }

        let tasks: Vec<(i64, String, String, String, i32, i32)> = {
            let mut stmt = tx.prepare(
                "SELECT id, title, due_date, due_time, remind_lead_min, is_alarm FROM tasks ORDER BY id",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            })?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        for (id, raw_title, raw_date, raw_time, raw_remind_lead_min, raw_is_alarm) in tasks {
            let plain_title = match &crypto {
                Some(crypto) => crypto.decrypt_str(&raw_title)?,
                None => raw_title.clone(),
            };
            let title_changed = plain_title.trim().is_empty();
            let title = if title_changed {
                "Untitled Task".to_string()
            } else {
                plain_title
            };
            let date = calendar::parse_date_ymd(&raw_date)
                .map(|(year, month, day)| format!("{year:04}-{month:02}-{day:02}"));
            let time = calendar::parse_time_hm(&raw_time)
                .map(|(hour, minute)| format!("{hour:02}:{minute:02}"));
            let (due_date, due_time, remind_lead_min, is_alarm) = match (date, time) {
                (Some(date), Some(time)) => (date, time, raw_remind_lead_min, raw_is_alarm),
                (Some(date), None) if raw_time.trim().is_empty() => {
                    (date, "23:59".to_string(), raw_remind_lead_min, raw_is_alarm)
                }
                _ => (String::new(), String::new(), -1, 0),
            };
            if (raw_remind_lead_min >= 0 || raw_is_alarm != 0)
                && (due_date.is_empty() || due_time.is_empty())
            {
                tx.execute(
                    "INSERT OR IGNORE INTO reminder_cancellations(kind, entity_id) VALUES (0, ?1)",
                    params![id],
                )?;
            }
            let stored_title = if title_changed {
                match &crypto {
                    Some(crypto) => crypto.encrypt_str(&title)?,
                    None => title.clone(),
                }
            } else {
                raw_title.clone()
            };
            if title_changed
                || due_date != raw_date
                || due_time != raw_time
                || remind_lead_min != raw_remind_lead_min
                || is_alarm != raw_is_alarm
            {
                tx.execute(
                    "UPDATE tasks SET title = ?1, due_date = ?2, due_time = ?3,
                            remind_lead_min = ?4, is_alarm = ?5 WHERE id = ?6",
                    params![
                        stored_title,
                        due_date,
                        due_time,
                        remind_lead_min,
                        is_alarm,
                        id
                    ],
                )?;
            }
        }

        let events: Vec<(i64, String, String, String, i32)> = {
            let mut stmt = tx.prepare(
                "SELECT id, title, event_date, event_time, remind_lead_min FROM events ORDER BY id",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            })?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        for (id, raw_title, raw_date, raw_time, raw_remind_lead_min) in events {
            let plain_title = match &crypto {
                Some(crypto) => crypto.decrypt_str(&raw_title)?,
                None => raw_title.clone(),
            };
            let title_changed = plain_title.trim().is_empty();
            let title = if title_changed {
                "Untitled Event".to_string()
            } else {
                plain_title
            };
            let date = calendar::parse_date_ymd(&raw_date)
                .map(|(year, month, day)| format!("{year:04}-{month:02}-{day:02}"));
            let time = calendar::parse_time_hm(&raw_time)
                .map(|(hour, minute)| format!("{hour:02}:{minute:02}"));
            let (date, time, remind_lead_min, schedule_valid) = match (date, time) {
                (Some(date), Some(time)) => (date, time, raw_remind_lead_min, true),
                _ => ("1970-01-01".to_string(), "00:00".to_string(), -1, false),
            };
            if !schedule_valid && raw_remind_lead_min >= 0 {
                tx.execute(
                    "INSERT OR IGNORE INTO reminder_cancellations(kind, entity_id) VALUES (1, ?1)",
                    params![id],
                )?;
            }
            let stored_title = if title_changed {
                match &crypto {
                    Some(crypto) => crypto.encrypt_str(&title)?,
                    None => title.clone(),
                }
            } else {
                raw_title
            };
            tx.execute(
                "UPDATE events SET title = ?1, event_date = ?2, event_time = ?3,
                        remind_lead_min = ?4 WHERE id = ?5",
                params![stored_title, date, time, remind_lead_min, id],
            )?;
        }

        if crypto.is_none() {
            Self::rebuild_unencrypted_indexes_in_tx(&tx)?;
        }

        tx.execute(
            "INSERT INTO app_kv(key, value) VALUES (?1, '1')
             ON CONFLICT(key) DO UPDATE SET value = '1'",
            [LEGACY_EXPORT_REPAIR_KEY],
        )?;
        tx.commit()?;
        Ok(())
    }

    fn remap_unsafe_ids_in_tx(
        tx: &rusqlite::Transaction<'_>,
        table: &str,
    ) -> Result<Vec<(i64, i64)>> {
        let ids = {
            let mut stmt = tx.prepare(&format!("SELECT id FROM {table} ORDER BY id"))?;
            let mapped = stmt.query_map([], |row| row.get::<_, i64>(0))?;
            mapped.collect::<std::result::Result<Vec<_>, _>>()?
        };
        let mut used = ids
            .iter()
            .copied()
            .filter(|id| (1..=MAX_ENTITY_ID).contains(id))
            .collect::<HashSet<_>>();
        let mut next_id = 1i64;
        let mut mappings = Vec::new();
        for old_id in ids {
            if (1..=MAX_ENTITY_ID).contains(&old_id) {
                continue;
            }
            while used.contains(&next_id) {
                next_id += 1;
            }
            if next_id > MAX_ENTITY_ID {
                return Err(VaultError::InvalidInput(format!(
                    "Cannot remap unsafe IDs in {table}: safe ID space exhausted"
                )));
            }
            tx.execute(
                &format!("UPDATE {table} SET id = ?1 WHERE id = ?2"),
                params![next_id, old_id],
            )?;
            used.insert(next_id);
            mappings.push((old_id, next_id));
            next_id += 1;
        }
        Ok(mappings)
    }

    fn rebuild_unencrypted_indexes_in_tx(tx: &rusqlite::Transaction<'_>) -> Result<()> {
        tx.execute("DELETE FROM notes_fts", [])?;
        tx.execute("DELETE FROM note_links", [])?;

        let rows: Vec<(i64, String, String, String)> = {
            let mut stmt =
                tx.prepare("SELECT id, title, content, tags FROM notes WHERE deleted_ts = 0")?;
            let mapped = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?;
            mapped.collect::<std::result::Result<Vec<_>, _>>()?
        };

        for (id, title, content, tags_raw) in rows {
            let tags_vec = deserialize_tags(&tags_raw, &content);
            let tags_json = serialize_tags(&tags_vec);
            if tags_raw.trim().is_empty() && !tags_vec.is_empty() {
                tx.execute(
                    "UPDATE notes SET tags = ?1 WHERE id = ?2",
                    params![tags_json, id],
                )?;
            }
            let tags_joined = tags_vec.join(" ");
            tx.execute(
                "INSERT INTO notes_fts (note_id, title, content, tags) VALUES (?1, ?2, ?3, ?4)",
                params![id, title, content, tags_joined],
            )?;
            Self::sync_note_links_in_tx(tx, id, &content)?;
        }
        Ok(())
    }

    fn sync_note_links_in_tx(
        tx: &rusqlite::Transaction<'_>,
        note_id: i64,
        content: &str,
    ) -> Result<()> {
        tx.execute(
            "DELETE FROM note_links WHERE source_note_id = ?1",
            params![note_id],
        )?;
        for target in extract_wikilinks(content) {
            let lower = target.to_lowercase();
            tx.execute(
                "INSERT OR IGNORE INTO note_links (source_note_id, target_title, target_title_lower)
                 VALUES (?1, ?2, ?3)",
                params![note_id, target, lower],
            )?;
        }
        Ok(())
    }

    fn sync_fts_for_note_in_tx(
        tx: &rusqlite::Transaction<'_>,
        note_id: i64,
        title: &str,
        content: &str,
        tags: &[String],
    ) -> Result<()> {
        tx.execute("DELETE FROM notes_fts WHERE note_id = ?1", params![note_id])?;
        let tags_joined = tags.join(" ");
        tx.execute(
            "INSERT INTO notes_fts (note_id, title, content, tags) VALUES (?1, ?2, ?3, ?4)",
            params![note_id, title, content, tags_joined],
        )?;
        Ok(())
    }

    fn seed_if_empty(&self) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;

        let cat_count: i64 = tx.query_row("SELECT COUNT(*) FROM categories", [], |r| r.get(0))?;
        if cat_count == 0 {
            let defaults = [
                ("General", "#9B7EDE"),
                ("Work", "#3B82F6"),
                ("Ideas", "#10B981"),
                ("Personal", "#F59E0B"),
                ("Projects", "#EC4899"),
            ];
            for (name, color) in defaults {
                tx.execute(
                    "INSERT INTO categories (name, color_hex) VALUES (?1, ?2)",
                    params![name, color],
                )?;
            }
        }

        let settings_count: i64 =
            tx.query_row("SELECT COUNT(*) FROM settings", [], |r| r.get(0))?;
        if settings_count == 0 {
            tx.execute(
                "INSERT INTO settings (id, dark_mode, accent_index, font_scale_index, vault_name, language_index, seeded)
                 VALUES (1, 1, 0, 1, 'My Vault', 0, 0)",
                [],
            )?;
        }

        let already_seeded: i64 = tx
            .query_row("SELECT seeded FROM settings WHERE id = 1", [], |r| r.get(0))
            .unwrap_or(1);

        if already_seeded == 0 {
            let now = now_unix_secs();
            let notes_count: i64 = tx.query_row("SELECT COUNT(*) FROM notes", [], |r| r.get(0))?;
            if notes_count == 0 {
                let starter_notes = [
                    (
                        "Welcome to VaultNotes",
                        "# Welcome to VaultNotes\n\nYour fast, offline, Obsidian-inspired workspace built in Rust.\n\n## Quick Tips\n- Connect notes using [[WikiLinks]] like [[Daily Planning]] or [[Project Ideas]]\n- Add Markdown tasks with `- [ ]` and send them straight to your Task Planner\n- Customize your theme, accent color, and tags in the Personalize tab\n\n- [ ] Explore the Personalize tab and pick your favorite accent color",
                        1i64,
                        1i32,
                        "Just now",
                        now,
                    ),
                    (
                        "Daily Planning",
                        "# Daily Planning\n\nLinked from [[Welcome to VaultNotes]].\n\n## Top Priorities\n- [ ] Review open tasks for today\n- [ ] Capture meeting notes in [[Project Ideas]]\n- [ ] Plan tomorrow's focus block",
                        2i64,
                        0i32,
                        "Today",
                        now.saturating_sub(1),
                    ),
                    (
                        "Project Ideas",
                        "# Project Ideas\n\nBrainstorming space linked with [[Daily Planning]].\n\n- Minimalist Markdown knowledge base\n- Weekly review checklist\n- Reading list & highlights",
                        3i64,
                        0i32,
                        "Today",
                        now.saturating_sub(2),
                    ),
                ];

                for (title, content, cat_id, pinned, updated_at, ts) in starter_notes {
                    let tags = extract_tags(content);
                    let tags_json = serialize_tags(&tags);
                    tx.execute(
                        "INSERT INTO notes (title, content, category_id, pinned, updated_at, updated_ts, created_ts, deleted_ts, tags)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, 0, ?7)",
                        params![title, content, cat_id, pinned, updated_at, ts, tags_json],
                    )?;
                    let note_id = tx.last_insert_rowid();
                    Self::sync_fts_for_note_in_tx(&tx, note_id, title, content, &tags)?;
                    Self::sync_note_links_in_tx(&tx, note_id, content)?;
                }
            }

            let tasks_count: i64 = tx.query_row("SELECT COUNT(*) FROM tasks", [], |r| r.get(0))?;
            if tasks_count == 0 {
                let today: String =
                    tx.query_row("SELECT date('now', 'localtime')", [], |row| row.get(0))?;
                let tomorrow: String =
                    tx.query_row("SELECT date('now', 'localtime', '+1 day')", [], |row| {
                        row.get(0)
                    })?;
                let starter_tasks = [
                    ("Finish weekly plan & review open items", 0, 2, "Today", 2),
                    ("Organize notes with custom tags", 0, 1, "Tomorrow", 1),
                    ("Pick a custom theme & accent color", 0, 0, "This Week", 4),
                    ("Set up VaultNotes workspace", 1, 1, "Done", 1),
                ];
                for (title, done, prio, due, cat) in starter_tasks {
                    let (due_date, due_time) = match due {
                        "Today" => (today.as_str(), "23:59"),
                        "Tomorrow" => (tomorrow.as_str(), "23:59"),
                        _ => ("", ""),
                    };
                    tx.execute(
                        "INSERT INTO tasks (title, is_done, priority, due_label, category_id, due_date, due_time, updated_ts)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                        params![title, done, prio, due, cat, due_date, due_time, now],
                    )?;
                }
            }

            tx.execute("UPDATE settings SET seeded = 1 WHERE id = 1", [])?;
        }

        tx.commit()?;
        Ok(())
    }

    // ---- Vault Encryption & Lock Management ----

    pub fn set_vault_crypto(&mut self, crypto: Option<VaultCrypto>) {
        self.crypto = crypto.filter(|c| !c.is_locked());
    }

    pub fn has_vault_lock(&self) -> Result<bool> {
        let enabled: i64 = self
            .conn
            .query_row(
                "SELECT lock_enabled FROM vault_meta WHERE id = 1",
                [],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0);
        Ok(enabled != 0)
    }

    pub fn is_vault_locked(&self) -> Result<bool> {
        if !self.has_vault_lock()? {
            return Ok(false);
        }
        Ok(self.crypto.as_ref().map_or(true, |c| c.is_locked()))
    }

    pub fn lock_vault(&mut self) {
        if let Some(ref mut c) = self.crypto {
            c.lock();
        }
        self.crypto = None;
    }

    fn ensure_unlocked(&self) -> Result<()> {
        if self.is_vault_locked()? {
            return Err(VaultError::VaultLocked);
        }
        Ok(())
    }

    fn encrypt_field(&self, plain: &str) -> Result<String> {
        self.ensure_unlocked()?;
        match &self.crypto {
            Some(c) => Ok(c.encrypt_str(plain)?),
            None => Ok(plain.to_string()),
        }
    }

    fn decrypt_field(&self, val: &str) -> Result<String> {
        self.ensure_unlocked()?;
        match &self.crypto {
            Some(c) => Ok(c.decrypt_str(val)?),
            None => Ok(val.to_string()),
        }
    }

    fn validate_new_passphrase(passphrase: &str) -> Result<()> {
        if passphrase.chars().count() < 4 {
            return Err(VaultError::InvalidInput(
                "Passphrase must be at least 4 characters".to_string(),
            ));
        }
        Ok(())
    }

    /// Enables vault encryption with `passphrase`, encrypting all existing notes and tasks transactionally
    /// and purging plaintext FTS5/link side-tables.
    pub fn enable_vault_lock(&mut self, passphrase: &str) -> Result<()> {
        Self::validate_new_passphrase(passphrase)?;
        if self.has_vault_lock()? {
            return Err(VaultError::InvalidInput(
                "Vault lock is already enabled".to_string(),
            ));
        }

        let salt_b64 = VaultCrypto::generate_salt_b64()?;
        let new_crypto = VaultCrypto::derive_key_b64(passphrase, &salt_b64)?;
        let verifier = new_crypto.create_verifier()?;

        let tx = self.conn.unchecked_transaction()?;

        let note_rows: Vec<(i64, String, String, String)> = {
            let mut stmt = tx.prepare("SELECT id, title, content, tags FROM notes")?;
            let mapped =
                stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            mapped.collect::<std::result::Result<Vec<_>, _>>()?
        };
        for (id, title, content, tags) in note_rows {
            let enc_title = new_crypto.encrypt_str(&title)?;
            let enc_content = new_crypto.encrypt_str(&content)?;
            let enc_tags = new_crypto.encrypt_str(&tags)?;
            tx.execute(
                "UPDATE notes SET title = ?1, content = ?2, tags = ?3 WHERE id = ?4",
                params![enc_title, enc_content, enc_tags, id],
            )?;
        }

        let task_rows: Vec<(i64, String)> = {
            let mut stmt = tx.prepare("SELECT id, title FROM tasks")?;
            let mapped = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            mapped.collect::<std::result::Result<Vec<_>, _>>()?
        };
        for (id, title) in task_rows {
            let enc_title = new_crypto.encrypt_str(&title)?;
            tx.execute(
                "UPDATE tasks SET title = ?1 WHERE id = ?2",
                params![enc_title, id],
            )?;
        }

        let event_rows: Vec<(i64, String)> = {
            let mut stmt = tx.prepare("SELECT id, title FROM events")?;
            let mapped = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            mapped.collect::<std::result::Result<Vec<_>, _>>()?
        };
        for (id, title) in event_rows {
            let enc_title = new_crypto.encrypt_str(&title)?;
            tx.execute(
                "UPDATE events SET title = ?1 WHERE id = ?2",
                params![enc_title, id],
            )?;
        }

        // Do not keep plaintext note titles/content in FTS5 or note_links when vault is encrypted.
        tx.execute("DELETE FROM notes_fts", [])?;
        tx.execute("DELETE FROM note_links", [])?;
        tx.execute(
            "UPDATE vault_meta SET lock_enabled = 1, kdf_salt = ?1, verifier_token = ?2 WHERE id = 1",
            params![salt_b64, verifier],
        )?;

        tx.commit()?;
        self.crypto = Some(new_crypto);
        Ok(())
    }

    /// Verifies `passphrase` against persisted `vault_meta` and unlocks the vault in memory.
    pub fn unlock_vault(&mut self, passphrase: &str) -> Result<()> {
        let (enabled, salt_b64, verifier): (i64, String, String) = self.conn.query_row(
            "SELECT lock_enabled, kdf_salt, verifier_token FROM vault_meta WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        if enabled == 0 {
            self.crypto = None;
            self.repair_legacy_export_fields()?;
            return Ok(());
        }
        let crypto = VaultCrypto::verify_passphrase_b64(passphrase, &salt_b64, &verifier)?;
        self.crypto = Some(crypto);
        if let Err(err) = self.repair_legacy_export_fields() {
            self.crypto = None;
            return Err(err);
        }
        Ok(())
    }

    /// Re-encrypts all notes and tasks from `old_passphrase` to `new_passphrase` inside a single transaction.
    pub fn change_vault_passphrase(
        &mut self,
        old_passphrase: &str,
        new_passphrase: &str,
    ) -> Result<()> {
        Self::validate_new_passphrase(new_passphrase)?;
        let (enabled, old_salt, old_verifier): (i64, String, String) = self.conn.query_row(
            "SELECT lock_enabled, kdf_salt, verifier_token FROM vault_meta WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        if enabled == 0 {
            return self.enable_vault_lock(new_passphrase);
        }

        let old_crypto =
            VaultCrypto::verify_passphrase_b64(old_passphrase, &old_salt, &old_verifier)?;
        let new_salt = VaultCrypto::generate_salt_b64()?;
        let new_crypto = VaultCrypto::derive_key_b64(new_passphrase, &new_salt)?;
        let new_verifier = new_crypto.create_verifier()?;

        let tx = self.conn.unchecked_transaction()?;

        let note_rows: Vec<(i64, String, String, String)> = {
            let mut stmt = tx.prepare("SELECT id, title, content, tags FROM notes")?;
            let mapped =
                stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            mapped.collect::<std::result::Result<Vec<_>, _>>()?
        };
        for (id, title, content, tags) in note_rows {
            let p_title = old_crypto.decrypt_str(&title)?;
            let p_content = old_crypto.decrypt_str(&content)?;
            let p_tags = old_crypto.decrypt_str(&tags)?;
            tx.execute(
                "UPDATE notes SET title = ?1, content = ?2, tags = ?3 WHERE id = ?4",
                params![
                    new_crypto.encrypt_str(&p_title)?,
                    new_crypto.encrypt_str(&p_content)?,
                    new_crypto.encrypt_str(&p_tags)?,
                    id
                ],
            )?;
        }

        let task_rows: Vec<(i64, String)> = {
            let mut stmt = tx.prepare("SELECT id, title FROM tasks")?;
            let mapped = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            mapped.collect::<std::result::Result<Vec<_>, _>>()?
        };
        for (id, title) in task_rows {
            let p_title = old_crypto.decrypt_str(&title)?;
            tx.execute(
                "UPDATE tasks SET title = ?1 WHERE id = ?2",
                params![new_crypto.encrypt_str(&p_title)?, id],
            )?;
        }

        let event_rows: Vec<(i64, String)> = {
            let mut stmt = tx.prepare("SELECT id, title FROM events")?;
            let mapped = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            mapped.collect::<std::result::Result<Vec<_>, _>>()?
        };
        for (id, title) in event_rows {
            let p_title = old_crypto.decrypt_str(&title)?;
            tx.execute(
                "UPDATE events SET title = ?1 WHERE id = ?2",
                params![new_crypto.encrypt_str(&p_title)?, id],
            )?;
        }

        tx.execute(
            "UPDATE vault_meta SET lock_enabled = 1, kdf_salt = ?1, verifier_token = ?2 WHERE id = 1",
            params![new_salt, new_verifier],
        )?;
        tx.commit()?;

        self.crypto = Some(new_crypto);
        Ok(())
    }

    /// Decrypts all notes and tasks back to plaintext, rebuilds FTS5/link indexes, and disables vault lock.
    pub fn disable_vault_lock(&mut self, passphrase: &str) -> Result<()> {
        let (enabled, salt_b64, verifier): (i64, String, String) = self.conn.query_row(
            "SELECT lock_enabled, kdf_salt, verifier_token FROM vault_meta WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        if enabled == 0 {
            self.crypto = None;
            return Ok(());
        }

        let old_crypto = VaultCrypto::verify_passphrase_b64(passphrase, &salt_b64, &verifier)?;
        let tx = self.conn.unchecked_transaction()?;

        let note_rows: Vec<(i64, String, String, String)> = {
            let mut stmt = tx.prepare("SELECT id, title, content, tags FROM notes")?;
            let mapped =
                stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            mapped.collect::<std::result::Result<Vec<_>, _>>()?
        };
        for (id, title, content, tags) in note_rows {
            let p_title = old_crypto.decrypt_str(&title)?;
            let p_content = old_crypto.decrypt_str(&content)?;
            let p_tags = old_crypto.decrypt_str(&tags)?;
            tx.execute(
                "UPDATE notes SET title = ?1, content = ?2, tags = ?3 WHERE id = ?4",
                params![p_title, p_content, p_tags, id],
            )?;
        }

        let task_rows: Vec<(i64, String)> = {
            let mut stmt = tx.prepare("SELECT id, title FROM tasks")?;
            let mapped = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            mapped.collect::<std::result::Result<Vec<_>, _>>()?
        };
        for (id, title) in task_rows {
            let p_title = old_crypto.decrypt_str(&title)?;
            tx.execute(
                "UPDATE tasks SET title = ?1 WHERE id = ?2",
                params![p_title, id],
            )?;
        }

        let event_rows: Vec<(i64, String)> = {
            let mut stmt = tx.prepare("SELECT id, title FROM events")?;
            let mapped = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            mapped.collect::<std::result::Result<Vec<_>, _>>()?
        };
        for (id, title) in event_rows {
            let p_title = old_crypto.decrypt_str(&title)?;
            tx.execute(
                "UPDATE events SET title = ?1 WHERE id = ?2",
                params![p_title, id],
            )?;
        }

        Self::rebuild_unencrypted_indexes_in_tx(&tx)?;
        tx.execute(
            "UPDATE vault_meta SET lock_enabled = 0, kdf_salt = '', verifier_token = '' WHERE id = 1",
            [],
        )?;
        tx.commit()?;

        self.crypto = None;
        Ok(())
    }

    // ---- Categories ----

    pub fn list_categories(&self) -> Result<Vec<Category>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, name, color_hex FROM categories ORDER BY id ASC")?;
        let rows = stmt.query_map([], |row| {
            Ok(Category {
                id: row.get(0)?,
                name: row.get(1)?,
                color_hex: row.get(2)?,
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(VaultError::from)
    }

    pub fn add_category(&self, name: &str, color_hex: &str) -> Result<i64> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(VaultError::InvalidInput(
                "Category name cannot be empty".to_string(),
            ));
        }
        let exists: Option<i64> = self
            .conn
            .query_row(
                "SELECT id FROM categories WHERE LOWER(name) = LOWER(?1)",
                params![trimmed],
                |r| r.get(0),
            )
            .optional()?;
        if exists.is_some() {
            return Err(VaultError::InvalidInput(format!(
                "Category '{trimmed}' already exists"
            )));
        }
        self.conn.execute(
            "INSERT INTO categories (name, color_hex) VALUES (?1, ?2)",
            params![trimmed, color_hex.trim()],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn delete_category(&self, id: i64) -> Result<()> {
        if id <= 1 {
            return Ok(());
        }
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "UPDATE notes SET category_id = 1 WHERE category_id = ?1",
            params![id],
        )?;
        tx.execute(
            "UPDATE tasks SET category_id = 1 WHERE category_id = ?1",
            params![id],
        )?;
        tx.execute(
            "UPDATE events SET category_id = 1 WHERE category_id = ?1",
            params![id],
        )?;
        tx.execute("DELETE FROM categories WHERE id = ?1", params![id])?;
        tx.commit()?;
        Ok(())
    }

    // ---- Notes ----

    fn note_from_raw(
        &self,
        id: i64,
        raw_title: String,
        raw_content: String,
        category_id: i64,
        pinned: i32,
        updated_at: String,
        updated_ts: i64,
        created_ts: i64,
        deleted_ts: i64,
        raw_tags: String,
    ) -> Result<Note> {
        let title = self.decrypt_field(&raw_title)?;
        let content = self.decrypt_field(&raw_content)?;
        let tags_str = self.decrypt_field(&raw_tags)?;
        let tags = deserialize_tags(&tags_str, &content);
        Ok(Note {
            id,
            title,
            content,
            category_id,
            pinned: pinned != 0,
            updated_at,
            updated_ts,
            created_ts,
            deleted_ts,
            tags,
        })
    }

    pub fn list_notes(&self) -> Result<Vec<Note>> {
        self.ensure_unlocked()?;
        let mut stmt = self.conn.prepare(
            "SELECT id, title, content, category_id, pinned, updated_at, updated_ts, created_ts, deleted_ts, tags
             FROM notes WHERE deleted_ts = 0 ORDER BY pinned DESC, updated_ts DESC, id DESC",
        )?;
        let raw_rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i32>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, i64>(8)?,
                row.get::<_, String>(9)?,
            ))
        })?;
        let mut notes = Vec::new();
        for row in raw_rows {
            let (id, t, c, cat, pin, ua, uts, cts, dts, tags) = row?;
            notes.push(self.note_from_raw(id, t, c, cat, pin, ua, uts, cts, dts, tags)?);
        }
        Ok(notes)
    }

    pub fn list_deleted_notes(&self) -> Result<Vec<Note>> {
        self.ensure_unlocked()?;
        let mut stmt = self.conn.prepare(
            "SELECT id, title, content, category_id, pinned, updated_at, updated_ts, created_ts, deleted_ts, tags
             FROM notes WHERE deleted_ts > 0 ORDER BY deleted_ts DESC, id DESC",
        )?;
        let raw_rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i32>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, i64>(8)?,
                row.get::<_, String>(9)?,
            ))
        })?;
        let mut notes = Vec::new();
        for row in raw_rows {
            let (id, t, c, cat, pin, ua, uts, cts, dts, tags) = row?;
            notes.push(self.note_from_raw(id, t, c, cat, pin, ua, uts, cts, dts, tags)?);
        }
        Ok(notes)
    }

    pub fn create_note(&self, title: &str, content: &str, category_id: i64) -> Result<i64> {
        self.ensure_unlocked()?;
        let now = now_unix_secs();
        let tags = extract_tags(content);
        let tags_json = serialize_tags(&tags);
        let stored_title = self.encrypt_field(title)?;
        let stored_content = self.encrypt_field(content)?;
        let stored_tags = self.encrypt_field(&tags_json)?;

        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO notes (title, content, category_id, pinned, updated_at, updated_ts, created_ts, deleted_ts, tags)
             VALUES (?1, ?2, ?3, 0, 'Just now', ?4, ?4, 0, ?5)",
            params![stored_title, stored_content, category_id, now, stored_tags],
        )?;
        let note_id = tx.last_insert_rowid();

        if self.crypto.is_none() {
            Self::sync_fts_for_note_in_tx(&tx, note_id, title, content, &tags)?;
            Self::sync_note_links_in_tx(&tx, note_id, content)?;
        }

        tx.commit()?;
        Ok(note_id)
    }

    pub fn update_note(
        &self,
        id: i64,
        title: &str,
        content: &str,
        category_id: i64,
        pinned: bool,
    ) -> Result<()> {
        self.ensure_unlocked()?;
        let now = now_unix_secs();
        let tags = extract_tags(content);
        let tags_json = serialize_tags(&tags);
        let stored_title = self.encrypt_field(title)?;
        let stored_content = self.encrypt_field(content)?;
        let stored_tags = self.encrypt_field(&tags_json)?;

        let tx = self.conn.unchecked_transaction()?;
        let changed = tx.execute(
            "UPDATE notes
             SET title = ?1, content = ?2, category_id = ?3, pinned = ?4, updated_at = 'Edited', updated_ts = ?5, tags = ?6
             WHERE id = ?7 AND deleted_ts = 0",
            params![
                stored_title,
                stored_content,
                category_id,
                i32::from(pinned),
                now,
                stored_tags,
                id
            ],
        )?;
        if changed == 0 {
            return Err(VaultError::NotFound(format!("Active note {id} not found")));
        }

        if self.crypto.is_none() {
            Self::sync_fts_for_note_in_tx(&tx, id, title, content, &tags)?;
            Self::sync_note_links_in_tx(&tx, id, content)?;
        }

        tx.commit()?;
        Ok(())
    }

    /// Soft-deletes a note (`deleted_ts = now`), keeping it recoverable in Trash.
    pub fn delete_note(&self, id: i64) -> Result<()> {
        self.soft_delete_note(id)
    }

    pub fn soft_delete_note(&self, id: i64) -> Result<()> {
        let now = now_unix_secs();
        let tx = self.conn.unchecked_transaction()?;
        let exists: Option<i64> = tx
            .query_row("SELECT id FROM notes WHERE id = ?1", params![id], |r| {
                r.get(0)
            })
            .optional()?;
        if exists.is_none() {
            return Err(VaultError::NotFound(format!("Note {id} not found")));
        }
        tx.execute(
            "UPDATE notes SET deleted_ts = ?1 WHERE id = ?2 AND deleted_ts = 0",
            params![now, id],
        )?;
        tx.execute("DELETE FROM notes_fts WHERE note_id = ?1", params![id])?;
        tx.execute(
            "DELETE FROM note_links WHERE source_note_id = ?1",
            params![id],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn restore_note(&self, id: i64) -> Result<()> {
        self.ensure_unlocked()?;
        let tx = self.conn.unchecked_transaction()?;
        let row: Option<(String, String, String)> = tx
            .query_row(
                "SELECT title, content, tags FROM notes WHERE id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((raw_title, raw_content, raw_tags)) = row else {
            return Err(VaultError::NotFound(format!("Note {id} not found")));
        };
        tx.execute("UPDATE notes SET deleted_ts = 0 WHERE id = ?1", params![id])?;
        if self.crypto.is_none() {
            let tags = deserialize_tags(&raw_tags, &raw_content);
            Self::sync_fts_for_note_in_tx(&tx, id, &raw_title, &raw_content, &tags)?;
            Self::sync_note_links_in_tx(&tx, id, &raw_content)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn purge_note(&self, id: i64) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM notes_fts WHERE note_id = ?1", params![id])?;
        tx.execute(
            "DELETE FROM note_links WHERE source_note_id = ?1",
            params![id],
        )?;
        let deleted = tx.execute("DELETE FROM notes WHERE id = ?1", params![id])?;
        if deleted == 0 {
            return Err(VaultError::NotFound(format!("Note {id} not found")));
        }
        tx.commit()?;
        Ok(())
    }

    // ---- FTS5 Search & Backlinks ----

    /// Full-text search across active notes using FTS5 (`notes_fts`) with safe escaping / `LIKE` fallback,
    /// and decrypted in-memory search when vault encryption is enabled.
    pub fn search_notes_fts(&self, query: &str) -> Result<Vec<Note>> {
        self.ensure_unlocked()?;
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return self.list_notes();
        }

        // Encrypted vault: search decrypted notes in memory so no plaintext is indexed on disk.
        if self.crypto.is_some() {
            let terms: Vec<String> = trimmed
                .split_whitespace()
                .map(|t| t.to_lowercase())
                .collect();
            let all = self.list_notes()?;
            return Ok(all
                .into_iter()
                .filter(|n| {
                    let title_l = n.title.to_lowercase();
                    let content_l = n.content.to_lowercase();
                    let tags_l = n.tags.join(" ").to_lowercase();
                    terms.iter().all(|term| {
                        title_l.contains(term) || content_l.contains(term) || tags_l.contains(term)
                    })
                })
                .collect());
        }

        let has_special_syntax = trimmed
            .chars()
            .any(|c| !c.is_alphanumeric() && !c.is_whitespace() && c != '_' && c != '-');

        if !has_special_syntax {
            if let Some(fts_query) = Self::build_fts5_query(trimmed) {
                if let Ok(rows) = self.run_fts5_query(&fts_query) {
                    if !rows.is_empty() {
                        return Ok(rows);
                    }
                }
            }
        }

        // Safe parameterized LIKE fallback (handles special characters, punctuation, or substring matches)
        self.run_like_note_search(trimmed)
    }

    fn build_fts5_query(query: &str) -> Option<String> {
        let mut parts = Vec::new();
        for token in query.split_whitespace() {
            let cleaned: String = token.chars().filter(|&c| c != '\0').collect();
            if cleaned.chars().any(|c| c.is_alphanumeric()) {
                let escaped = cleaned.replace('"', "\"\"");
                parts.push(format!("\"{escaped}\"*"));
            }
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join(" "))
        }
    }

    fn run_fts5_query(&self, fts_query: &str) -> Result<Vec<Note>> {
        let mut stmt = self.conn.prepare(
            "SELECT n.id, n.title, n.content, n.category_id, n.pinned, n.updated_at, n.updated_ts, n.created_ts, n.deleted_ts, n.tags
             FROM notes_fts f
             INNER JOIN notes n ON n.id = f.note_id
             WHERE notes_fts MATCH ?1 AND n.deleted_ts = 0
             ORDER BY n.pinned DESC, bm25(notes_fts), n.updated_ts DESC, n.id DESC",
        )?;
        let raw_rows = stmt.query_map(params![fts_query], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i32>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, i64>(8)?,
                row.get::<_, String>(9)?,
            ))
        })?;
        let mut notes = Vec::new();
        for row in raw_rows {
            let (id, t, c, cat, pin, ua, uts, cts, dts, tags) = row?;
            notes.push(self.note_from_raw(id, t, c, cat, pin, ua, uts, cts, dts, tags)?);
        }
        Ok(notes)
    }

    fn run_like_note_search(&self, query: &str) -> Result<Vec<Note>> {
        let escaped = query
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        let pattern = format!("%{escaped}%");
        let mut stmt = self.conn.prepare(
            "SELECT id, title, content, category_id, pinned, updated_at, updated_ts, created_ts, deleted_ts, tags
             FROM notes
             WHERE deleted_ts = 0
               AND (title LIKE ?1 ESCAPE '\\' OR content LIKE ?1 ESCAPE '\\' OR tags LIKE ?1 ESCAPE '\\')
             ORDER BY pinned DESC, updated_ts DESC, id DESC",
        )?;
        let raw_rows = stmt.query_map(params![pattern], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i32>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, i64>(8)?,
                row.get::<_, String>(9)?,
            ))
        })?;
        let mut notes = Vec::new();
        for row in raw_rows {
            let (id, t, c, cat, pin, ua, uts, cts, dts, tags) = row?;
            notes.push(self.note_from_raw(id, t, c, cat, pin, ua, uts, cts, dts, tags)?);
        }
        Ok(notes)
    }

    /// Indexed `O(log N)` backlink lookup via `note_links` (or decrypted in-memory scan when encrypted).
    pub fn find_backlinks_for_note(&self, note_id: i64, title: &str) -> Result<Vec<Note>> {
        self.ensure_unlocked()?;
        let target_lower = title.trim().to_lowercase();
        if target_lower.is_empty() {
            return Ok(Vec::new());
        }
        if self.crypto.is_some() {
            let all = self.list_notes()?;
            return Ok(find_backlinks(title, note_id, &all));
        }

        let mut stmt = self.conn.prepare(
            "SELECT n.id, n.title, n.content, n.category_id, n.pinned, n.updated_at, n.updated_ts, n.created_ts, n.deleted_ts, n.tags
             FROM notes n
             INNER JOIN note_links l ON l.source_note_id = n.id
             WHERE l.target_title_lower = ?1 AND n.id != ?2 AND n.deleted_ts = 0
             ORDER BY n.pinned DESC, n.updated_ts DESC, n.id DESC",
        )?;
        let raw_rows = stmt.query_map(params![target_lower, note_id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i32>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, i64>(8)?,
                row.get::<_, String>(9)?,
            ))
        })?;
        let mut notes = Vec::new();
        for row in raw_rows {
            let (id, t, c, cat, pin, ua, uts, cts, dts, tags) = row?;
            notes.push(self.note_from_raw(id, t, c, cat, pin, ua, uts, cts, dts, tags)?);
        }
        Ok(notes)
    }

    // ---- Tasks ----

    fn task_from_raw(
        &self,
        id: i64,
        raw_title: String,
        is_done: i32,
        priority: i32,
        due_label: String,
        category_id: i64,
        due_date: String,
        due_time: String,
        remind_lead_min: i32,
        recurrence_str: String,
        recur_days: i32,
        deleted_ts: i64,
        is_alarm: i32,
        updated_ts: i64,
    ) -> Result<TaskItem> {
        let title = self.decrypt_field(&raw_title)?;
        Ok(TaskItem {
            id,
            title,
            is_done: is_done != 0,
            priority: Priority::from_i32(priority),
            due_label,
            category_id,
            due_date,
            due_time,
            remind_lead_min,
            recurrence: TaskRecurrence::from_db_str(&recurrence_str),
            recur_days,
            deleted_ts,
            is_alarm: is_alarm != 0,
            updated_ts,
        })
    }

    pub fn list_tasks(&self) -> Result<Vec<TaskItem>> {
        self.ensure_unlocked()?;
        let mut stmt = self.conn.prepare(
            "SELECT id, title, is_done, priority, due_label, category_id, due_date, due_time,
                    remind_lead_min, recurrence, recur_days, deleted_ts, is_alarm, updated_ts
             FROM tasks WHERE deleted_ts = 0 ORDER BY is_done ASC, priority DESC, id DESC",
        )?;
        let raw_rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i32>(2)?,
                row.get::<_, i32>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, String>(7)?,
                row.get::<_, i32>(8)?,
                row.get::<_, String>(9)?,
                row.get::<_, i32>(10)?,
                row.get::<_, i64>(11)?,
                row.get::<_, i32>(12)?,
                row.get::<_, i64>(13)?,
            ))
        })?;
        let mut tasks = Vec::new();
        for row in raw_rows {
            let (id, title, done, prio, dl, cat, dd, dt, lead, rec, days, dts, alarm, uts) = row?;
            tasks.push(self.task_from_raw(
                id, title, done, prio, dl, cat, dd, dt, lead, rec, days, dts, alarm, uts,
            )?);
        }
        Ok(tasks)
    }

    pub fn list_deleted_tasks(&self) -> Result<Vec<TaskItem>> {
        self.ensure_unlocked()?;
        let mut stmt = self.conn.prepare(
            "SELECT id, title, is_done, priority, due_label, category_id, due_date, due_time,
                    remind_lead_min, recurrence, recur_days, deleted_ts, is_alarm, updated_ts
             FROM tasks WHERE deleted_ts > 0 ORDER BY deleted_ts DESC, id DESC",
        )?;
        let raw_rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i32>(2)?,
                row.get::<_, i32>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, String>(7)?,
                row.get::<_, i32>(8)?,
                row.get::<_, String>(9)?,
                row.get::<_, i32>(10)?,
                row.get::<_, i64>(11)?,
                row.get::<_, i32>(12)?,
                row.get::<_, i64>(13)?,
            ))
        })?;
        let mut tasks = Vec::new();
        for row in raw_rows {
            let (id, title, done, prio, dl, cat, dd, dt, lead, rec, days, dts, alarm, uts) = row?;
            tasks.push(self.task_from_raw(
                id, title, done, prio, dl, cat, dd, dt, lead, rec, days, dts, alarm, uts,
            )?);
        }
        Ok(tasks)
    }

    pub fn add_task(
        &self,
        title: &str,
        priority: Priority,
        due_label: &str,
        category_id: i64,
    ) -> Result<i64> {
        self.add_task_scheduled(title, priority, due_label, category_id, "", "", -1)
    }

    fn resolve_task_due(
        &self,
        due_label: &str,
        due_date: &str,
        due_time: &str,
    ) -> Result<(String, String)> {
        if !due_date.is_empty() || !due_time.is_empty() {
            return Ok((due_date.trim().to_string(), due_time.trim().to_string()));
        }
        let resolved = match due_label.trim() {
            "Today" | "Heute" => Some(self.conn.query_row(
                "SELECT date('now', 'localtime')",
                [],
                |row| row.get::<_, String>(0),
            )?),
            "Tomorrow" | "Morgen" => Some(self.conn.query_row(
                "SELECT date('now', 'localtime', '+1 day')",
                [],
                |row| row.get::<_, String>(0),
            )?),
            _ => None,
        };
        Ok(match resolved {
            Some(date) => (date, "23:59".to_string()),
            None => (String::new(), String::new()),
        })
    }

    pub fn add_task_scheduled(
        &self,
        title: &str,
        priority: Priority,
        due_label: &str,
        category_id: i64,
        due_date: &str,
        due_time: &str,
        remind_lead_min: i32,
    ) -> Result<i64> {
        let is_alarm = priority == Priority::High && remind_lead_min >= 0;
        self.add_task_full(
            title,
            priority,
            due_label,
            category_id,
            due_date,
            due_time,
            remind_lead_min,
            TaskRecurrence::None,
            0,
            is_alarm,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn add_task_full(
        &self,
        title: &str,
        priority: Priority,
        due_label: &str,
        category_id: i64,
        due_date: &str,
        due_time: &str,
        remind_lead_min: i32,
        recurrence: TaskRecurrence,
        recur_days: i32,
        is_alarm: bool,
    ) -> Result<i64> {
        self.ensure_unlocked()?;
        let (raw_due_date, due_time) = self.resolve_task_due(due_label, due_date, due_time)?;
        let aligned_due_date = if recurrence == TaskRecurrence::Days && !raw_due_date.is_empty() {
            calendar::align_date_to_recur_days(&raw_due_date, recur_days)
                .unwrap_or_else(|| raw_due_date.clone())
        } else {
            raw_due_date.clone()
        };
        let effective_due_label = if aligned_due_date != raw_due_date
            && (due_label.trim().is_empty()
                || due_label.trim() == raw_due_date
                || matches!(due_label.trim(), "Today" | "Heute" | "Tomorrow" | "Morgen"))
        {
            aligned_due_date.as_str()
        } else {
            due_label.trim()
        };
        Self::validate_task_schedule(&aligned_due_date, &due_time, remind_lead_min)?;
        let trimmed_title = title.trim();
        if trimmed_title.is_empty() {
            return Err(VaultError::InvalidInput(
                "Task title cannot be empty".to_string(),
            ));
        }
        let stored_title = self.encrypt_field(trimmed_title)?;
        let now = now_unix_secs();

        self.conn.execute(
            "INSERT INTO tasks (title, is_done, priority, due_label, category_id, due_date, due_time,
                                remind_lead_min, recurrence, recur_days, deleted_ts, is_alarm, updated_ts)
             VALUES (?1, 0, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0, ?10, ?11)",
            params![
                stored_title,
                priority as i32,
                effective_due_label,
                category_id,
                aligned_due_date.trim(),
                due_time.trim(),
                remind_lead_min,
                recurrence.as_db_str(),
                recur_days,
                i32::from(is_alarm),
                now
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_task(
        &self,
        id: i64,
        title: &str,
        priority: Priority,
        due_label: &str,
        category_id: i64,
        due_date: &str,
        due_time: &str,
        remind_lead_min: i32,
        recurrence: TaskRecurrence,
        recur_days: i32,
        is_alarm: bool,
    ) -> Result<()> {
        self.ensure_unlocked()?;
        let (raw_due_date, due_time) = self.resolve_task_due(due_label, due_date, due_time)?;
        let aligned_due_date = if recurrence == TaskRecurrence::Days && !raw_due_date.is_empty() {
            calendar::align_date_to_recur_days(&raw_due_date, recur_days)
                .unwrap_or_else(|| raw_due_date.clone())
        } else {
            raw_due_date.clone()
        };
        let effective_due_label = if aligned_due_date != raw_due_date
            && (due_label.trim().is_empty()
                || due_label.trim() == raw_due_date
                || matches!(due_label.trim(), "Today" | "Heute" | "Tomorrow" | "Morgen"))
        {
            aligned_due_date.as_str()
        } else {
            due_label.trim()
        };
        Self::validate_task_schedule(&aligned_due_date, &due_time, remind_lead_min)?;
        let trimmed_title = title.trim();
        if trimmed_title.is_empty() {
            return Err(VaultError::InvalidInput(
                "Task title cannot be empty".to_string(),
            ));
        }
        let stored_title = self.encrypt_field(trimmed_title)?;
        let now = now_unix_secs();

        let changed = self.conn.execute(
            "UPDATE tasks
             SET title = ?1, priority = ?2, due_label = ?3, category_id = ?4,
                 due_date = ?5, due_time = ?6, remind_lead_min = ?7,
                 recurrence = ?8, recur_days = ?9, is_alarm = ?10, updated_ts = ?11
             WHERE id = ?12 AND deleted_ts = 0",
            params![
                stored_title,
                priority as i32,
                effective_due_label,
                category_id,
                aligned_due_date.trim(),
                due_time.trim(),
                remind_lead_min,
                recurrence.as_db_str(),
                recur_days,
                i32::from(is_alarm),
                now,
                id
            ],
        )?;
        if changed == 0 {
            return Err(VaultError::NotFound(format!("Active task {id} not found")));
        }
        Ok(())
    }

    /// Toggles task completion state. Returns `VaultError::NotFound` if the task does not exist or is trashed.
    pub fn toggle_task(&self, id: i64) -> Result<bool> {
        let now = now_unix_secs();
        let updated = self.conn.execute(
            "UPDATE tasks
             SET is_done = CASE WHEN is_done = 0 THEN 1 ELSE 0 END, updated_ts = ?2
             WHERE id = ?1 AND deleted_ts = 0",
            params![id, now],
        )?;
        if updated == 0 {
            return Err(VaultError::NotFound(format!("Active task {id} not found")));
        }
        let is_done: i32 = self.conn.query_row(
            "SELECT is_done FROM tasks WHERE id = ?1",
            params![id],
            |r| r.get(0),
        )?;
        Ok(is_done != 0)
    }

    /// Toggles task completion and, when completing a recurring task with a valid `due_date`,
    /// creates the next open occurrence inside the same transaction.
    /// Returns `(new_is_done, Option<next_task_id>)`.
    pub fn complete_task_and_recur(&self, id: i64) -> Result<(bool, Option<i64>)> {
        self.complete_task_and_recur_from_date(id, "")
    }

    /// Like `complete_task_and_recur`, using `fallback_today_ymd` if the task has no explicit `due_date`.
    pub fn complete_task_and_recur_from_date(
        &self,
        id: i64,
        fallback_today_ymd: &str,
    ) -> Result<(bool, Option<i64>)> {
        self.ensure_unlocked()?;
        let now = now_unix_secs();
        let tx = self.conn.unchecked_transaction()?;

        let row: Option<(String, i32, i32, i64, String, String, i32, String, i32, i32)> = tx
            .query_row(
                "SELECT title, is_done, priority, category_id, due_date, due_time,
                        remind_lead_min, recurrence, recur_days, is_alarm
                 FROM tasks WHERE id = ?1 AND deleted_ts = 0",
                params![id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                        r.get(8)?,
                        r.get(9)?,
                    ))
                },
            )
            .optional()?;

        let Some((
            raw_title,
            was_done,
            priority,
            category_id,
            due_date,
            due_time,
            remind_lead_min,
            recurrence_str,
            recur_days,
            is_alarm,
        )) = row
        else {
            return Err(VaultError::NotFound(format!("Active task {id} not found")));
        };

        let new_done = was_done == 0;
        tx.execute(
            "UPDATE tasks SET is_done = ?1, updated_ts = ?2 WHERE id = ?3",
            params![i32::from(new_done), now, id],
        )?;

        let recurrence = TaskRecurrence::from_db_str(&recurrence_str);
        let mut next_id = None;

        if new_done && recurrence != TaskRecurrence::None {
            if let Some(next_date) = calendar::next_occurrence_after(
                &due_date,
                fallback_today_ymd,
                recurrence,
                recur_days,
            ) {
                let next_due_label = next_date.clone();
                let next_due_time = calendar::parse_time_hm(&due_time)
                    .map(|(hour, minute)| format!("{hour:02}:{minute:02}"))
                    .unwrap_or_else(|| "23:59".to_string());
                let next_remind_lead_min = if calendar::parse_time_hm(&due_time).is_some() {
                    remind_lead_min
                } else {
                    -1
                };
                let next_is_alarm = if calendar::parse_time_hm(&due_time).is_some() {
                    is_alarm
                } else {
                    0
                };
                Self::validate_task_schedule(&next_date, &next_due_time, next_remind_lead_min)?;
                // Re-encrypt title with fresh nonce if crypto active; plaintext otherwise.
                let plain_title = self.decrypt_field(&raw_title)?;
                let stored_title = self.encrypt_field(&plain_title)?;
                tx.execute(
                    "INSERT INTO tasks (title, is_done, priority, due_label, category_id, due_date, due_time,
                                        remind_lead_min, recurrence, recur_days, deleted_ts, is_alarm, updated_ts)
                     VALUES (?1, 0, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0, ?10, ?11)",
                    params![
                        stored_title,
                        priority,
                        next_due_label,
                        category_id,
                        next_date,
                        next_due_time,
                        next_remind_lead_min,
                        recurrence.as_db_str(),
                        recur_days,
                        next_is_alarm,
                        now
                    ],
                )?;
                next_id = Some(tx.last_insert_rowid());
            }
        }

        tx.commit()?;
        Ok((new_done, next_id))
    }

    /// Returns every task/event ID, including trashed rows, so stale Android alarms can be cancelled.
    pub fn list_all_reminder_ids(&self) -> Result<(Vec<i64>, Vec<i64>)> {
        self.ensure_unlocked()?;
        Self::list_all_reminder_ids_in_tx(&self.conn)
    }

    fn list_all_reminder_ids_in_tx(conn: &Connection) -> Result<(Vec<i64>, Vec<i64>)> {
        let mut task_stmt = conn.prepare("SELECT id FROM tasks ORDER BY id")?;
        let task_ids = task_stmt
            .query_map([], |row| row.get::<_, i64>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut event_stmt = conn.prepare("SELECT id FROM events ORDER BY id")?;
        let event_ids = event_stmt
            .query_map([], |row| row.get::<_, i64>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok((task_ids, event_ids))
    }

    fn merge_pending_reminder_cancellations_in_tx(
        tx: &rusqlite::Transaction<'_>,
        task_ids: &[i64],
        event_ids: &[i64],
    ) -> Result<()> {
        for id in task_ids.iter().copied() {
            tx.execute(
                "INSERT OR IGNORE INTO reminder_cancellations(kind, entity_id) VALUES (0, ?1)",
                params![id],
            )?;
        }
        for id in event_ids.iter().copied() {
            tx.execute(
                "INSERT OR IGNORE INTO reminder_cancellations(kind, entity_id) VALUES (1, ?1)",
                params![id],
            )?;
        }
        Ok(())
    }

    pub fn pending_reminder_cancellation_count(&self) -> Result<usize> {
        let count: i64 =
            self.conn
                .query_row("SELECT COUNT(*) FROM reminder_cancellations", [], |row| {
                    row.get(0)
                })?;
        Ok(count.max(0) as usize)
    }

    pub fn take_pending_reminder_cancellations(&self, limit: usize) -> Result<Vec<(bool, i64)>> {
        let mut stmt = self.conn.prepare(
            "SELECT kind, entity_id FROM reminder_cancellations ORDER BY kind, entity_id LIMIT ?1",
        )?;
        let rows = stmt
            .query_map([limit.max(1) as i64], |row| {
                Ok((row.get::<_, i64>(0)? != 0, row.get::<_, i64>(1)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn complete_pending_reminder_cancellations(&self, completed: &[(bool, i64)]) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        for (is_event, id) in completed {
            tx.execute(
                "DELETE FROM reminder_cancellations WHERE kind = ?1 AND entity_id = ?2",
                params![i32::from(*is_event), id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Rückt offene wiederkehrende Aufgaben von vergangenen Kalendertagen (`due_date < heute`)
    /// auf ihren nächsten passenden Termin weiter, damit verpasste Serien nicht auf alten Tagen
    /// feststecken oder falsche „HEUTE“-Einträge erzeugen.
    pub fn advance_past_recurring_tasks(
        &self,
        now: (i32, i32, i32, i32, i32),
    ) -> Result<usize> {
        self.ensure_unlocked()?;
        let rows: Vec<(i64, String, String, String, i32)> = {
            let mut stmt = self.conn.prepare(
                "SELECT id, due_date, due_time, recurrence, recur_days
                 FROM tasks
                 WHERE deleted_ts = 0 AND is_done = 0
                   AND recurrence != 'none' AND due_date != ''",
            )?;
            let mapped = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i32>(4)?,
                ))
            })?;
            mapped.collect::<std::result::Result<Vec<_>, _>>()?
        };

        let mut updates = Vec::new();
        for (id, due_date, due_time, rec_str, recur_days) in rows {
            let recurrence = TaskRecurrence::from_db_str(&rec_str);
            if let Some(next_date) =
                calendar::next_future_occurrence(&due_date, &due_time, now, recurrence, recur_days)
            {
                if next_date != due_date {
                    updates.push((id, next_date));
                }
            }
        }

        if updates.is_empty() {
            return Ok(0);
        }

        let ts = now_unix_secs();
        let tx = self.conn.unchecked_transaction()?;
        for (id, next_date) in &updates {
            tx.execute(
                "UPDATE tasks
                 SET due_date = ?1, due_label = ?1, updated_ts = ?2
                 WHERE id = ?3 AND deleted_ts = 0 AND is_done = 0",
                params![next_date, ts, id],
            )?;
        }
        tx.commit()?;
        Ok(updates.len())
    }

    /// Lists all active open tasks that have a valid scheduled date/time and active reminder (`remind_lead_min >= 0`)
    /// for startup / reboot alarm rescheduling.
    pub fn list_pending_reminders(&self) -> Result<Vec<PendingReminder>> {
        self.ensure_unlocked()?;
        let mut stmt = self.conn.prepare(
            "SELECT id, title, priority, due_date, due_time, remind_lead_min, recurrence, recur_days, is_alarm
             FROM tasks
             WHERE deleted_ts = 0 AND is_done = 0 AND remind_lead_min >= 0
               AND due_date != '' AND due_time != ''
             ORDER BY due_date ASC, due_time ASC, id ASC",
        )?;
        let raw_rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i32>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, i32>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, i32>(7)?,
                r.get::<_, i32>(8)?,
            ))
        })?;
        let mut pending = Vec::new();
        for row in raw_rows {
            let (task_id, raw_title, prio, due_date, due_time, lead, rec_str, recur_days, alarm) =
                row?;
            if calendar::parse_date_ymd(&due_date).is_some()
                && calendar::parse_time_hm(&due_time).is_some()
            {
                let title = self.decrypt_field(&raw_title)?;
                let priority = Priority::from_i32(prio);
                pending.push(PendingReminder {
                    task_id,
                    title,
                    due_date,
                    due_time,
                    remind_lead_min: lead,
                    is_high_priority: priority == Priority::High,
                    is_alarm: alarm != 0 || priority == Priority::High,
                    recurrence: TaskRecurrence::from_db_str(&rec_str),
                    recur_days,
                });
            }
        }
        Ok(pending)
    }

    /// Soft-deletes a task (`deleted_ts = now`), keeping it recoverable in Trash.
    pub fn delete_task(&self, id: i64) -> Result<()> {
        self.soft_delete_task(id)
    }

    pub fn soft_delete_task(&self, id: i64) -> Result<()> {
        let now = now_unix_secs();
        let exists: Option<i64> = self
            .conn
            .query_row("SELECT id FROM tasks WHERE id = ?1", params![id], |r| {
                r.get(0)
            })
            .optional()?;
        if exists.is_none() {
            return Err(VaultError::NotFound(format!("Task {id} not found")));
        }
        self.conn.execute(
            "UPDATE tasks SET deleted_ts = ?1, updated_ts = ?1 WHERE id = ?2 AND deleted_ts = 0",
            params![now, id],
        )?;
        Ok(())
    }

    pub fn restore_task(&self, id: i64) -> Result<()> {
        let now = now_unix_secs();
        let updated = self.conn.execute(
            "UPDATE tasks SET deleted_ts = 0, updated_ts = ?1 WHERE id = ?2",
            params![now, id],
        )?;
        if updated == 0 {
            return Err(VaultError::NotFound(format!("Task {id} not found")));
        }
        Ok(())
    }

    pub fn purge_task(&self, id: i64) -> Result<()> {
        let deleted = self
            .conn
            .execute("DELETE FROM tasks WHERE id = ?1", params![id])?;
        if deleted == 0 {
            return Err(VaultError::NotFound(format!("Task {id} not found")));
        }
        Ok(())
    }

    // ---- Events ----

    fn validate_event_fields(title: &str, event_date: &str, event_time: &str) -> Result<()> {
        if title.trim().is_empty() {
            return Err(VaultError::InvalidInput(
                "Event title cannot be empty".to_string(),
            ));
        }
        if let Some((year, month, day)) = calendar::parse_date_ymd(event_date) {
            if event_date != format!("{year:04}-{month:02}-{day:02}") {
                return Err(VaultError::InvalidInput(
                    "Event date must use canonical YYYY-MM-DD".to_string(),
                ));
            }
        } else {
            return Err(VaultError::InvalidInput(
                "Event date must use YYYY-MM-DD".to_string(),
            ));
        }
        if let Some((hour, minute)) = calendar::parse_time_hm(event_time) {
            if event_time != format!("{hour:02}:{minute:02}") {
                return Err(VaultError::InvalidInput(
                    "Event time must use canonical HH:MM".to_string(),
                ));
            }
        } else {
            return Err(VaultError::InvalidInput(
                "Event time must use HH:MM".to_string(),
            ));
        }
        Ok(())
    }

    fn event_from_raw(
        &self,
        id: i64,
        raw_title: String,
        category_id: i64,
        event_date: String,
        event_time: String,
        remind_lead_min: i32,
        deleted_ts: i64,
        created_ts: i64,
        updated_ts: i64,
    ) -> Result<EventItem> {
        Ok(EventItem {
            id,
            title: self.decrypt_field(&raw_title)?,
            category_id,
            event_date,
            event_time,
            remind_lead_min,
            deleted_ts,
            created_ts,
            updated_ts,
        })
    }

    pub fn list_events(&self) -> Result<Vec<EventItem>> {
        self.ensure_unlocked()?;
        let mut stmt = self.conn.prepare(
            "SELECT id, title, category_id, event_date, event_time, remind_lead_min,
                    deleted_ts, created_ts, updated_ts
             FROM events WHERE deleted_ts = 0 ORDER BY event_date ASC, event_time ASC, id ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i32>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, i64>(8)?,
            ))
        })?;
        let mut events = Vec::new();
        for row in rows {
            let (id, title, cat, date, time, lead, deleted, created, updated) = row?;
            events.push(
                self.event_from_raw(id, title, cat, date, time, lead, deleted, created, updated)?,
            );
        }
        Ok(events)
    }

    pub fn list_deleted_events(&self) -> Result<Vec<EventItem>> {
        self.ensure_unlocked()?;
        let mut stmt = self.conn.prepare(
            "SELECT id, title, category_id, event_date, event_time, remind_lead_min,
                    deleted_ts, created_ts, updated_ts
             FROM events WHERE deleted_ts > 0 ORDER BY deleted_ts DESC, id DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i32>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, i64>(8)?,
            ))
        })?;
        let mut events = Vec::new();
        for row in rows {
            let (id, title, cat, date, time, lead, deleted, created, updated) = row?;
            events.push(
                self.event_from_raw(id, title, cat, date, time, lead, deleted, created, updated)?,
            );
        }
        Ok(events)
    }

    pub fn add_event(
        &self,
        title: &str,
        event_date: &str,
        event_time: &str,
        category_id: i64,
        remind_lead_min: i32,
    ) -> Result<i64> {
        self.ensure_unlocked()?;
        Self::validate_event_fields(title, event_date, event_time)?;
        let stored_title = self.encrypt_field(title.trim())?;
        let now = now_unix_secs();
        self.conn.execute(
            "INSERT INTO events (title, category_id, event_date, event_time, remind_lead_min,
                                 deleted_ts, created_ts, updated_ts)
             VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6, ?6)",
            params![
                stored_title,
                category_id,
                event_date.trim(),
                event_time.trim(),
                remind_lead_min,
                now
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn update_event(
        &self,
        id: i64,
        title: &str,
        event_date: &str,
        event_time: &str,
        category_id: i64,
        remind_lead_min: i32,
    ) -> Result<()> {
        self.ensure_unlocked()?;
        Self::validate_event_fields(title, event_date, event_time)?;
        let stored_title = self.encrypt_field(title.trim())?;
        let changed = self.conn.execute(
            "UPDATE events
             SET title = ?1, category_id = ?2, event_date = ?3, event_time = ?4,
                 remind_lead_min = ?5, updated_ts = ?6
             WHERE id = ?7 AND deleted_ts = 0",
            params![
                stored_title,
                category_id,
                event_date.trim(),
                event_time.trim(),
                remind_lead_min,
                now_unix_secs(),
                id
            ],
        )?;
        if changed == 0 {
            return Err(VaultError::NotFound(format!("Active event {id} not found")));
        }
        Ok(())
    }

    pub fn delete_event(&self, id: i64) -> Result<()> {
        let exists: Option<i64> = self
            .conn
            .query_row("SELECT id FROM events WHERE id = ?1", params![id], |r| {
                r.get(0)
            })
            .optional()?;
        if exists.is_none() {
            return Err(VaultError::NotFound(format!("Event {id} not found")));
        }
        let now = now_unix_secs();
        self.conn.execute(
            "UPDATE events SET deleted_ts = ?1, updated_ts = ?1 WHERE id = ?2 AND deleted_ts = 0",
            params![now, id],
        )?;
        Ok(())
    }

    pub fn restore_event(&self, id: i64) -> Result<()> {
        let now = now_unix_secs();
        let updated = self.conn.execute(
            "UPDATE events SET deleted_ts = 0, updated_ts = ?1 WHERE id = ?2",
            params![now, id],
        )?;
        if updated == 0 {
            return Err(VaultError::NotFound(format!("Event {id} not found")));
        }
        Ok(())
    }

    pub fn purge_event(&self, id: i64) -> Result<()> {
        let deleted = self
            .conn
            .execute("DELETE FROM events WHERE id = ?1", params![id])?;
        if deleted == 0 {
            return Err(VaultError::NotFound(format!("Event {id} not found")));
        }
        Ok(())
    }

    pub fn clear_completed_tasks(&self) -> Result<Vec<i64>> {
        let now = now_unix_secs();
        let tx = self.conn.unchecked_transaction()?;
        let ids: Vec<i64> = {
            let mut stmt =
                tx.prepare("SELECT id FROM tasks WHERE is_done = 1 AND deleted_ts = 0")?;
            let mapped = stmt.query_map([], |row| row.get(0))?;
            mapped.collect::<std::result::Result<Vec<_>, _>>()?
        };
        tx.execute(
            "UPDATE tasks SET deleted_ts = ?1, updated_ts = ?1 WHERE is_done = 1 AND deleted_ts = 0",
            params![now],
        )?;
        tx.commit()?;
        Ok(ids)
    }

    /// Permanently deletes all soft-deleted notes, tasks and events from Trash.
    /// Returns `(purged_notes_count, purged_tasks_count, purged_events_count)`.
    pub fn empty_trash(&self) -> Result<(usize, usize, usize)> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM notes_fts WHERE note_id IN (SELECT id FROM notes WHERE deleted_ts > 0)",
            [],
        )?;
        tx.execute(
            "DELETE FROM note_links WHERE source_note_id IN (SELECT id FROM notes WHERE deleted_ts > 0)",
            [],
        )?;
        let purged_notes = tx.execute("DELETE FROM notes WHERE deleted_ts > 0", [])?;
        let purged_tasks = tx.execute("DELETE FROM tasks WHERE deleted_ts > 0", [])?;
        let purged_events = tx.execute("DELETE FROM events WHERE deleted_ts > 0", [])?;
        tx.commit()?;
        Ok((purged_notes, purged_tasks, purged_events))
    }

    // ---- Settings & Key-Value UI Preferences ----

    pub fn load_settings(&self) -> Result<AppSettings> {
        self.conn
            .query_row(
                "SELECT dark_mode, accent_index, font_scale_index, vault_name, language_index FROM settings WHERE id = 1",
                [],
                |row| {
                    Ok(AppSettings {
                        dark_mode: row.get::<_, i32>(0)? != 0,
                        accent_index: row.get(1)?,
                        font_scale_index: row.get(2)?,
                        vault_name: row.get(3)?,
                        language_index: row.get(4)?,
                    })
                },
            )
            .map_err(VaultError::from)
    }

    pub fn save_settings(&self, s: &AppSettings) -> Result<()> {
        self.conn.execute(
            "UPDATE settings
             SET dark_mode = ?1, accent_index = ?2, font_scale_index = ?3, vault_name = ?4, language_index = ?5
             WHERE id = 1",
            params![
                i32::from(s.dark_mode),
                s.accent_index,
                s.font_scale_index,
                s.vault_name.trim(),
                s.language_index
            ],
        )?;
        Ok(())
    }

    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT value FROM app_kv WHERE key = ?1",
                params![key.trim()],
                |r| r.get(0),
            )
            .optional()
            .map_err(VaultError::from)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        let k = key.trim();
        if k.is_empty() {
            return Err(VaultError::InvalidInput(
                "Setting key cannot be empty".to_string(),
            ));
        }
        self.conn.execute(
            "INSERT INTO app_kv (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![k, value],
        )?;
        Ok(())
    }

    // ---- JSON Vault Backup Export / Import ----

    fn parse_backup_json(json: &str) -> Result<VaultBackup> {
        if json.len() > MAX_BACKUP_BYTES {
            return Err(VaultError::InvalidInput(format!(
                "Backup exceeds the {MAX_BACKUP_BYTES} byte limit"
            )));
        }
        let backup: VaultBackup = serde_json::from_str(json)?;
        Self::validate_backup_payload(&backup)?;
        Ok(backup)
    }

    fn validate_backup_payload(backup: &VaultBackup) -> Result<()> {
        if !(1..=2).contains(&backup.version) {
            return Err(VaultError::InvalidInput(format!(
                "Unsupported backup version {}",
                backup.version
            )));
        }
        Self::validate_backup_row_limits(&backup)?;
        Self::validate_backup_id("category", backup.categories.iter().map(|cat| cat.id))?;
        Self::validate_backup_id("note", backup.notes.iter().map(|note| note.id))?;
        Self::validate_backup_id("task", backup.tasks.iter().map(|task| task.id))?;
        Self::validate_backup_id("event", backup.events.iter().map(|event| event.id))?;
        Self::validate_backup_deleted_ts("note", backup.notes.iter().map(|note| note.deleted_ts))?;
        Self::validate_backup_deleted_ts("task", backup.tasks.iter().map(|task| task.deleted_ts))?;
        Self::validate_backup_deleted_ts(
            "event",
            backup.events.iter().map(|event| event.deleted_ts),
        )?;
        let mut category_names = HashSet::new();
        for category in &backup.categories {
            let name = category.name.trim();
            if name.is_empty() {
                return Err(VaultError::InvalidInput(
                    "Category name must not be empty".to_string(),
                ));
            }
            if !category_names.insert(name.to_ascii_lowercase()) {
                return Err(VaultError::InvalidInput(format!(
                    "Duplicate category name '{name}' in backup"
                )));
            }
        }
        for task in &backup.tasks {
            if task.title.trim().is_empty() {
                return Err(VaultError::InvalidInput(
                    "Task title must not be empty".to_string(),
                ));
            }
            Self::validate_task_schedule(&task.due_date, &task.due_time, task.remind_lead_min)?;
        }
        for event in &backup.events {
            Self::validate_event_fields(&event.title, &event.event_date, &event.event_time)?;
        }
        Ok(())
    }

    fn validate_backup_row_limits(backup: &VaultBackup) -> Result<()> {
        let limits = [
            ("categories", backup.categories.len(), MAX_BACKUP_CATEGORIES),
            ("notes", backup.notes.len(), MAX_BACKUP_NOTES),
            ("tasks", backup.tasks.len(), MAX_BACKUP_TASKS),
            ("events", backup.events.len(), MAX_BACKUP_EVENTS),
        ];
        for (entity, count, limit) in limits {
            if count > limit {
                return Err(VaultError::InvalidInput(format!(
                    "Backup contains too many {entity}: {count} (limit {limit})"
                )));
            }
        }
        let total_rows = backup
            .categories
            .len()
            .saturating_add(backup.notes.len())
            .saturating_add(backup.tasks.len())
            .saturating_add(backup.events.len());
        if total_rows > MAX_BACKUP_TOTAL_ROWS {
            return Err(VaultError::InvalidInput(format!(
                "Backup contains too many rows: {total_rows} (limit {MAX_BACKUP_TOTAL_ROWS})"
            )));
        }
        let reminder_count = backup
            .tasks
            .iter()
            .filter(|task| {
                !task.is_done
                    && task.deleted_ts == 0
                    && task.remind_lead_min >= 0
                    && !task.due_date.is_empty()
                    && !task.due_time.is_empty()
            })
            .count()
            .saturating_add(
                backup
                    .events
                    .iter()
                    .filter(|event| event.deleted_ts == 0 && event.remind_lead_min >= 0)
                    .count(),
            );
        if reminder_count > MAX_BACKUP_REMINDERS {
            return Err(VaultError::InvalidInput(format!(
                "Backup contains too many reminders: {reminder_count} (limit {MAX_BACKUP_REMINDERS})"
            )));
        }
        Ok(())
    }

    fn validate_task_schedule(due_date: &str, due_time: &str, remind_lead_min: i32) -> Result<()> {
        Self::validate_optional_backup_date(due_date, "Task due date")?;
        Self::validate_optional_backup_time(due_time, "Task due time")?;
        let has_date = !due_date.is_empty();
        let has_time = !due_time.is_empty();
        if has_date != has_time {
            return Err(VaultError::InvalidInput(
                "Task due date and due time must both be set or both be empty".to_string(),
            ));
        }
        if remind_lead_min >= 0 && (!has_date || !has_time) {
            return Err(VaultError::InvalidInput(
                "Task reminder requires both due date and due time".to_string(),
            ));
        }
        Ok(())
    }

    fn validate_optional_backup_date(value: &str, label: &str) -> Result<()> {
        if value.is_empty() {
            return Ok(());
        }
        if let Some((year, month, day)) = calendar::parse_date_ymd(value) {
            if value == format!("{year:04}-{month:02}-{day:02}") {
                return Ok(());
            }
        }
        Err(VaultError::InvalidInput(format!(
            "{label} must use canonical YYYY-MM-DD"
        )))
    }

    fn validate_optional_backup_time(value: &str, label: &str) -> Result<()> {
        if value.is_empty() {
            return Ok(());
        }
        if let Some((hour, minute)) = calendar::parse_time_hm(value) {
            if value == format!("{hour:02}:{minute:02}") {
                return Ok(());
            }
        }
        Err(VaultError::InvalidInput(format!(
            "{label} must use canonical HH:MM"
        )))
    }

    fn validate_backup_deleted_ts(
        entity: &str,
        timestamps: impl Iterator<Item = i64>,
    ) -> Result<()> {
        for timestamp in timestamps {
            if timestamp < 0 {
                return Err(VaultError::InvalidInput(format!(
                    "{entity} deleted_ts must not be negative"
                )));
            }
        }
        Ok(())
    }

    fn validate_backup_id(entity: &str, ids: impl Iterator<Item = i64>) -> Result<()> {
        let mut seen = HashSet::new();
        for id in ids {
            if !(1..=MAX_IMPORT_ID).contains(&id) {
                return Err(VaultError::InvalidInput(format!(
                    "{entity} ID {id} is outside the supported UI/Android range"
                )));
            }
            if !seen.insert(id) {
                return Err(VaultError::InvalidInput(format!(
                    "Duplicate {entity} ID {id} in backup"
                )));
            }
        }
        Ok(())
    }

    /// Exports all categories, decrypted notes (active & trashed), decrypted tasks (active & trashed),
    /// and settings into a portable JSON string.
    pub fn export_vault_json(&self) -> Result<String> {
        self.ensure_unlocked()?;
        let categories = self.list_categories()?;
        let settings = self.load_settings()?;

        let mut notes = self.list_notes()?;
        notes.extend(self.list_deleted_notes()?);

        let mut tasks = self.list_tasks()?;
        tasks.extend(self.list_deleted_tasks()?);

        let mut events = self.list_events()?;
        events.extend(self.list_deleted_events()?);

        let backup = VaultBackup {
            version: 2,
            exported_ts: now_unix_secs(),
            categories,
            notes,
            tasks,
            events,
            settings,
        };
        Self::validate_backup_payload(&backup)?;
        let json = serde_json::to_string_pretty(&backup)?;
        if json.len() > MAX_BACKUP_BYTES {
            return Err(VaultError::InvalidInput(format!(
                "Vault backup exceeds the {MAX_BACKUP_BYTES} byte import limit"
            )));
        }
        Ok(json)
    }

    /// Validates a JSON backup and reports the row counts an import would restore without changing the vault.
    pub fn preview_vault_json(&self, json: &str) -> Result<ImportSummary> {
        self.ensure_unlocked()?;
        let backup = Self::parse_backup_json(json)?;
        if backup.version == 0 {
            return Err(VaultError::InvalidInput(
                "Unsupported backup version 0".to_string(),
            ));
        }

        let mut seen_cat_ids = HashSet::new();
        let mut seen_cat_names = HashSet::new();
        let mut categories = 0usize;
        for cat in &backup.categories {
            if seen_cat_ids.insert(cat.id)
                && seen_cat_names.insert(cat.name.trim().to_ascii_lowercase())
            {
                categories += 1;
            }
        }
        if !seen_cat_ids.contains(&1) {
            categories += 1;
        }

        for event in &backup.events {
            Self::validate_event_fields(&event.title, &event.event_date, &event.event_time)?;
        }

        Ok(ImportSummary {
            categories,
            notes: backup.notes.len(),
            tasks: backup.tasks.len(),
            events: backup.events.len(),
            reminder_cleanup_failures: 0,
        })
    }

    /// Transactionally restores categories, notes, tasks, and settings from a JSON backup exported by
    /// `export_vault_json()`. Re-encrypts restored data if vault lock is active, and rebuilds FTS5/link indexes.
    pub fn import_vault_json(&self, json: &str) -> Result<ImportSummary> {
        self.ensure_unlocked()?;
        let backup = Self::parse_backup_json(json)?;
        if backup.version == 0 {
            return Err(VaultError::InvalidInput(
                "Unsupported backup version 0".to_string(),
            ));
        }

        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "INSERT OR IGNORE INTO reminder_cancellations(kind, entity_id)
             SELECT 0, id FROM tasks",
            [],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO reminder_cancellations(kind, entity_id)
             SELECT 1, id FROM events",
            [],
        )?;

        tx.execute("DELETE FROM note_links", [])?;
        tx.execute("DELETE FROM notes_fts", [])?;
        tx.execute("DELETE FROM notes", [])?;
        tx.execute("DELETE FROM tasks", [])?;
        tx.execute("DELETE FROM events", [])?;
        tx.execute("DELETE FROM categories", [])?;
        tx.execute(
            "DELETE FROM sqlite_sequence WHERE name IN ('categories', 'notes', 'tasks', 'events')",
            [],
        )?;

        let mut seen_cat_ids = HashSet::new();
        let mut seen_cat_names = HashSet::new();
        let mut imported_cats = 0usize;

        // Ensure category id=1 exists first (or restore it from backup)
        for cat in &backup.categories {
            if seen_cat_ids.insert(cat.id)
                && seen_cat_names.insert(cat.name.trim().to_ascii_lowercase())
            {
                tx.execute(
                    "INSERT INTO categories (id, name, color_hex) VALUES (?1, ?2, ?3)",
                    params![cat.id, cat.name.trim(), cat.color_hex.trim()],
                )?;
                imported_cats += 1;
            }
        }
        if !seen_cat_ids.contains(&1) {
            let base_name = if seen_cat_names.contains("general") {
                "General (Default)"
            } else {
                "General"
            };
            let mut fallback_name = base_name.to_string();
            let mut suffix = 2;
            while seen_cat_names.contains(&fallback_name.to_ascii_lowercase()) {
                fallback_name = format!("{base_name} ({suffix})");
                suffix += 1;
            }
            tx.execute(
                "INSERT INTO categories (id, name, color_hex) VALUES (1, ?1, '#9B7EDE')",
                params![fallback_name],
            )?;
            seen_cat_ids.insert(1);
            imported_cats += 1;
        }

        let mut imported_notes = 0usize;
        for note in &backup.notes {
            let cat_id = if seen_cat_ids.contains(&note.category_id) {
                note.category_id
            } else {
                1
            };
            let tags = if note.tags.is_empty() {
                extract_tags(&note.content)
            } else {
                note.tags.clone()
            };
            let tags_json = serialize_tags(&tags);
            let stored_title = self.encrypt_field(&note.title)?;
            let stored_content = self.encrypt_field(&note.content)?;
            let stored_tags = self.encrypt_field(&tags_json)?;

            tx.execute(
                "INSERT INTO notes (id, title, content, category_id, pinned, updated_at, updated_ts, created_ts, deleted_ts, tags)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    note.id,
                    stored_title,
                    stored_content,
                    cat_id,
                    i32::from(note.pinned),
                    note.updated_at,
                    note.updated_ts,
                    note.created_ts,
                    note.deleted_ts,
                    stored_tags
                ],
            )?;
            if self.crypto.is_none() && note.deleted_ts == 0 {
                Self::sync_fts_for_note_in_tx(&tx, note.id, &note.title, &note.content, &tags)?;
                Self::sync_note_links_in_tx(&tx, note.id, &note.content)?;
            }
            imported_notes += 1;
        }

        let mut imported_tasks = 0usize;
        let today: String =
            tx.query_row("SELECT date('now', 'localtime')", [], |row| row.get(0))?;
        let tomorrow: String =
            tx.query_row("SELECT date('now', 'localtime', '+1 day')", [], |row| {
                row.get(0)
            })?;
        for task in &backup.tasks {
            let cat_id = if seen_cat_ids.contains(&task.category_id) {
                task.category_id
            } else {
                1
            };
            let stored_title = self.encrypt_field(&task.title)?;
            let (due_date, due_time) = if task.due_date.is_empty() && task.due_time.is_empty() {
                match task.due_label.trim() {
                    "Today" | "Heute" => (today.as_str(), "23:59"),
                    "Tomorrow" | "Morgen" => (tomorrow.as_str(), "23:59"),
                    _ => ("", ""),
                }
            } else {
                (task.due_date.as_str(), task.due_time.as_str())
            };
            tx.execute(
                "INSERT INTO tasks (id, title, is_done, priority, due_label, category_id, due_date, due_time,
                                    remind_lead_min, recurrence, recur_days, deleted_ts, is_alarm, updated_ts)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                params![
                    task.id,
                    stored_title,
                    i32::from(task.is_done),
                    task.priority as i32,
                    task.due_label,
                    cat_id,
                    due_date,
                    due_time,
                    task.remind_lead_min,
                    task.recurrence.as_db_str(),
                    task.recur_days,
                    task.deleted_ts,
                    i32::from(task.is_alarm),
                    task.updated_ts
                ],
            )?;
            imported_tasks += 1;
        }

        let mut imported_events = 0usize;
        for event in &backup.events {
            Self::validate_event_fields(&event.title, &event.event_date, &event.event_time)?;
            let cat_id = if seen_cat_ids.contains(&event.category_id) {
                event.category_id
            } else {
                1
            };
            let stored_title = self.encrypt_field(&event.title)?;
            tx.execute(
                "INSERT INTO events (id, title, category_id, event_date, event_time,
                                     remind_lead_min, deleted_ts, created_ts, updated_ts)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    event.id,
                    stored_title,
                    cat_id,
                    event.event_date,
                    event.event_time,
                    event.remind_lead_min,
                    event.deleted_ts,
                    event.created_ts,
                    event.updated_ts
                ],
            )?;
            imported_events += 1;
        }

        tx.execute(
            "UPDATE settings
             SET dark_mode = ?1, accent_index = ?2, font_scale_index = ?3, vault_name = ?4, language_index = ?5, seeded = 1
             WHERE id = 1",
            params![
                i32::from(backup.settings.dark_mode),
                backup.settings.accent_index,
                backup.settings.font_scale_index,
                backup.settings.vault_name.trim(),
                backup.settings.language_index
            ],
        )?;

        tx.execute(
            "INSERT INTO app_kv(key, value) VALUES (?1, '0')
             ON CONFLICT(key) DO UPDATE SET value = '0'",
            [KV_TASK_FILTER],
        )?;
        tx.execute(
            "INSERT INTO app_kv(key, value) VALUES (?1, '0')
             ON CONFLICT(key) DO UPDATE SET value = '0'",
            [KV_TASK_CATEGORY_ID],
        )?;

        tx.commit()?;
        Ok(ImportSummary {
            categories: imported_cats,
            notes: imported_notes,
            tasks: imported_tasks,
            events: imported_events,
            reminder_cleanup_failures: 0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_db_path(label: &str) -> std::path::PathBuf {
        let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("vaultnotes_test_{label}_{pid}_{n}_{nanos}.db"));
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("db-wal"));
        let _ = std::fs::remove_file(path.with_extension("db-shm"));
        path
    }

    #[test]
    fn test_db_seed_and_crud() {
        let db = VaultDb::open_in_memory().unwrap();
        assert_eq!(db.list_categories().unwrap().len(), 5);
        assert_eq!(db.list_notes().unwrap().len(), 3);
        assert_eq!(db.list_tasks().unwrap().len(), 4);

        let note_id = db
            .create_note("Test Note", "Hello [[Daily Planning]] #rust", 2)
            .unwrap();
        db.update_note(note_id, "Updated Note", "Body [[Daily Planning]]", 2, true)
            .unwrap();
        let notes = db.list_notes().unwrap();
        assert!(notes
            .iter()
            .any(|n| n.id == note_id && n.title == "Updated Note" && n.pinned));

        let task_id = db.add_task("Ship v1", Priority::High, "Today", 2).unwrap();
        assert!(db.toggle_task(task_id).unwrap());
        let tasks = db.list_tasks().unwrap();
        assert!(tasks.iter().any(|t| t.id == task_id && t.is_done));

        // Non-existent task returns NotFound error instead of Ok(false)
        assert!(matches!(
            db.toggle_task(999_999),
            Err(VaultError::NotFound(_))
        ));

        let mut settings = db.load_settings().unwrap();
        settings.dark_mode = false;
        settings.accent_index = 2;
        settings.vault_name = "Work Vault".into();
        settings.language_index = 1;
        db.save_settings(&settings).unwrap();
        assert_eq!(db.load_settings().unwrap(), settings);
    }

    #[test]
    fn test_legacy_v0_migration_and_indexes() {
        let path = temp_db_path("migrate_v0");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "
                CREATE TABLE categories (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    name TEXT NOT NULL UNIQUE,
                    color_hex TEXT NOT NULL
                );
                CREATE TABLE notes (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    title TEXT NOT NULL,
                    content TEXT NOT NULL,
                    category_id INTEGER NOT NULL DEFAULT 1,
                    pinned INTEGER NOT NULL DEFAULT 0,
                    updated_at TEXT NOT NULL DEFAULT 'Today',
                    updated_ts INTEGER NOT NULL DEFAULT 0
                );
                CREATE TABLE tasks (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    title TEXT NOT NULL,
                    is_done INTEGER NOT NULL DEFAULT 0,
                    priority INTEGER NOT NULL DEFAULT 1,
                    due_label TEXT NOT NULL DEFAULT 'Today',
                    category_id INTEGER NOT NULL DEFAULT 1
                );
                CREATE TABLE settings (
                    id INTEGER PRIMARY KEY CHECK (id = 1),
                    dark_mode INTEGER NOT NULL DEFAULT 1,
                    accent_index INTEGER NOT NULL DEFAULT 0,
                    font_scale_index INTEGER NOT NULL DEFAULT 1,
                    vault_name TEXT NOT NULL DEFAULT 'Legacy Vault'
                );
                INSERT INTO categories (id, name, color_hex) VALUES (1, 'General', '#9B7EDE');
                INSERT INTO settings (id, dark_mode, accent_index, font_scale_index, vault_name)
                    VALUES (1, 0, 2, 1, 'Legacy Vault');
                INSERT INTO notes (id, title, content, category_id, pinned, updated_at, updated_ts)
                    VALUES (10, 'Target Note', 'Old body #legacy', 1, 1, 'Today', 555);
                INSERT INTO notes (id, title, content, category_id, pinned, updated_at, updated_ts)
                    VALUES (11, 'Source Note', 'Points to [[Target Note]]', 99, 0, 'Today', 666);
                INSERT INTO tasks (id, title, is_done, priority, due_label, category_id)
                    VALUES (20, 'Legacy Task', 0, 2, 'Today', 1);
                PRAGMA user_version = 0;
                ",
            )
            .unwrap();
        }

        let db = VaultDb::open(&path).unwrap();
        assert_eq!(db.schema_version().unwrap(), LATEST_SCHEMA_VERSION);

        let fk: i64 = db
            .conn
            .query_row("PRAGMA foreign_keys", [], |r| r.get(0))
            .unwrap();
        assert_eq!(fk, 1);

        for idx_name in [
            "idx_notes_pinned_ts",
            "idx_notes_category",
            "idx_notes_deleted",
            "idx_notes_title_nocase",
            "idx_tasks_done_prio",
            "idx_tasks_category",
            "idx_tasks_deleted",
            "idx_note_links_target",
        ] {
            let count: i64 = db
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = ?1",
                    params![idx_name],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(count, 1, "Missing index {idx_name}");
        }

        // Existing data preserved, orphaned category_id=99 normalized to 1, seeded did not overwrite notes
        let notes = db.list_notes().unwrap();
        assert_eq!(notes.len(), 2);
        let source = notes.iter().find(|n| n.id == 11).unwrap();
        assert_eq!(source.category_id, 1);
        let target = notes.iter().find(|n| n.id == 10).unwrap();
        assert_eq!(target.created_ts, 555);
        assert_eq!(target.tags, vec!["legacy"]);

        // Migrated FTS5 and note_links work immediately
        let fts = db.search_notes_fts("legacy").unwrap();
        assert_eq!(fts.len(), 1);
        assert_eq!(fts[0].id, 10);

        let backlinks = db.find_backlinks_for_note(10, "Target Note").unwrap();
        assert_eq!(backlinks.len(), 1);
        assert_eq!(backlinks[0].id, 11);

        let settings = db.load_settings().unwrap();
        assert_eq!(settings.vault_name, "Legacy Vault");

        drop(db);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("db-wal"));
        let _ = std::fs::remove_file(path.with_extension("db-shm"));
    }

    #[test]
    fn test_fts5_search_special_chars_and_note_links() {
        let db = VaultDb::open_in_memory().unwrap();
        let target_id = db
            .create_note("Architecture", "# Architecture\nCore specs #design", 1)
            .unwrap();
        let src_id = db
            .create_note(
                "Sprint Plan",
                "Review [[Architecture|Arch]] and C++ notes",
                2,
            )
            .unwrap();

        let hits = db.search_notes_fts("design").unwrap();
        assert!(hits.iter().any(|n| n.id == target_id));

        // Special characters and FTS5 operators do not error
        let special = db.search_notes_fts("[[Architecture").unwrap();
        assert!(special.iter().any(|n| n.id == src_id));
        let cpp = db.search_notes_fts("C++").unwrap();
        assert!(cpp.iter().any(|n| n.id == src_id));
        let weird = db.search_notes_fts("\"unclosed (OR AND NOT *").unwrap();
        assert!(weird.is_empty());

        let backlinks = db
            .find_backlinks_for_note(target_id, "architecture")
            .unwrap();
        assert_eq!(backlinks.len(), 1);
        assert_eq!(backlinks[0].id, src_id);

        // Updating note removes stale backlink
        db.update_note(src_id, "Sprint Plan", "No links anymore", 2, false)
            .unwrap();
        assert!(db
            .find_backlinks_for_note(target_id, "Architecture")
            .unwrap()
            .is_empty());
    }

    #[test]
    fn test_soft_delete_restore_purge_and_empty_trash() {
        let db = VaultDb::open_in_memory().unwrap();
        let n1 = db
            .create_note("Keep Me", "Links [[Daily Planning]]", 1)
            .unwrap();
        let t1 = db
            .add_task("Trash Task", Priority::Medium, "Today", 1)
            .unwrap();
        let e1 = db
            .add_event("Trash Event", "2026-12-06", "12:00", 1, -1)
            .unwrap();

        db.soft_delete_note(n1).unwrap();
        assert!(!db.list_notes().unwrap().iter().any(|n| n.id == n1));
        assert!(db.list_deleted_notes().unwrap().iter().any(|n| n.id == n1));
        // Soft-deleted note is excluded from FTS5 & backlinks
        assert!(!db
            .search_notes_fts("Keep Me")
            .unwrap()
            .iter()
            .any(|n| n.id == n1));
        assert!(!db
            .find_backlinks_for_note(2, "Daily Planning")
            .unwrap()
            .iter()
            .any(|n| n.id == n1));

        // Restore restores FTS5 & backlinks
        db.restore_note(n1).unwrap();
        assert!(db.list_notes().unwrap().iter().any(|n| n.id == n1));
        assert!(db
            .search_notes_fts("Keep Me")
            .unwrap()
            .iter()
            .any(|n| n.id == n1));
        assert!(db
            .find_backlinks_for_note(2, "Daily Planning")
            .unwrap()
            .iter()
            .any(|n| n.id == n1));

        // Soft-delete both and empty trash
        db.soft_delete_note(n1).unwrap();
        db.soft_delete_task(t1).unwrap();
        assert!(db.list_deleted_tasks().unwrap().iter().any(|t| t.id == t1));
        assert!(matches!(db.toggle_task(t1), Err(VaultError::NotFound(_))));

        db.restore_task(t1).unwrap();
        assert!(db.list_tasks().unwrap().iter().any(|t| t.id == t1));
        db.soft_delete_task(t1).unwrap();
        db.delete_event(e1).unwrap();

        let (purged_n, purged_t, purged_e) = db.empty_trash().unwrap();
        assert_eq!((purged_n, purged_t, purged_e), (1, 1, 1));
        assert!(db.list_deleted_notes().unwrap().is_empty());
        assert!(db.list_deleted_tasks().unwrap().is_empty());
        assert!(db.list_deleted_events().unwrap().is_empty());

        // Purge non-existent errors cleanly
        assert!(matches!(db.purge_note(n1), Err(VaultError::NotFound(_))));
        assert!(matches!(db.purge_task(t1), Err(VaultError::NotFound(_))));
    }

    #[test]
    fn test_backup_preview_counts_without_mutating_existing_vault() {
        let source = VaultDb::open_in_memory().unwrap();
        source
            .create_note("Preview Note", "Body #preview", 1)
            .unwrap();
        source
            .add_task("Preview Task", Priority::High, "Today", 1)
            .unwrap();
        source
            .add_event("Preview Event", "2026-12-03", "14:00", 1, 10)
            .unwrap();
        let json = source.export_vault_json().unwrap();

        let target = VaultDb::open_in_memory().unwrap();
        let existing_id = target
            .create_note("Existing Note", "Must survive preview", 1)
            .unwrap();
        let before_notes = target.list_notes().unwrap();
        let before_tasks = target.list_tasks().unwrap();
        let before_events = target.list_events().unwrap();
        let before_categories = target.list_categories().unwrap();
        let before_settings = target.load_settings().unwrap();

        let summary = target.preview_vault_json(&json).unwrap();

        assert_eq!(summary.notes, source.list_notes().unwrap().len());
        assert_eq!(summary.tasks, source.list_tasks().unwrap().len());
        assert_eq!(summary.events, source.list_events().unwrap().len());
        assert_eq!(target.list_notes().unwrap(), before_notes);
        assert_eq!(target.list_tasks().unwrap(), before_tasks);
        assert_eq!(target.list_events().unwrap(), before_events);
        assert_eq!(target.list_categories().unwrap(), before_categories);
        assert_eq!(target.load_settings().unwrap(), before_settings);
        assert!(before_notes
            .iter()
            .any(|note| note.id == existing_id && note.title == "Existing Note"));
    }

    #[test]
    fn test_backup_preview_rejects_ids_outside_ui_range() {
        let source = VaultDb::open_in_memory().unwrap();
        let mut json: serde_json::Value =
            serde_json::from_str(&source.export_vault_json().unwrap()).unwrap();
        json["notes"][0]["id"] = serde_json::json!(i64::from(i32::MAX) + 1);

        let target = VaultDb::open_in_memory().unwrap();
        let before = target.list_notes().unwrap();

        assert!(matches!(
            target.preview_vault_json(&json.to_string()),
            Err(VaultError::InvalidInput(_))
        ));
        assert!(matches!(
            target.import_vault_json(&json.to_string()),
            Err(VaultError::InvalidInput(_))
        ));
        assert_eq!(target.list_notes().unwrap(), before);

        json["notes"][0]["id"] = serde_json::json!(i64::from(i32::MAX));
        assert!(matches!(
            target.preview_vault_json(&json.to_string()),
            Err(VaultError::InvalidInput(_))
        ));
    }

    #[test]
    fn test_backup_preview_rejects_android_reminder_id_collisions() {
        let source = VaultDb::open_in_memory().unwrap();
        source
            .add_event("First Event", "2026-12-01", "09:00", 1, 10)
            .unwrap();
        source
            .add_event("Second Event", "2026-12-02", "09:00", 1, 10)
            .unwrap();
        let mut json: serde_json::Value =
            serde_json::from_str(&source.export_vault_json().unwrap()).unwrap();
        json["tasks"][1]["id"] = serde_json::json!(1i64 << 28);
        json["events"][1]["id"] = serde_json::json!(1i64 << 28);

        let target = VaultDb::open_in_memory().unwrap();
        assert!(matches!(
            target.preview_vault_json(&json.to_string()),
            Err(VaultError::InvalidInput(_))
        ));
    }

    #[test]
    fn test_max_entity_id_export_import_roundtrip_and_overflow_guard() {
        let source = VaultDb::open_in_memory().unwrap();
        source
            .add_event("Max ID Event", "2026-12-03", "14:00", 1, -1)
            .unwrap();
        let mut json: serde_json::Value =
            serde_json::from_str(&source.export_vault_json().unwrap()).unwrap();
        json["notes"][0]["id"] = serde_json::json!(MAX_ENTITY_ID);
        json["tasks"][0]["id"] = serde_json::json!(MAX_ENTITY_ID);
        json["events"][0]["id"] = serde_json::json!(MAX_ENTITY_ID);

        let target = VaultDb::open_in_memory().unwrap();
        target.import_vault_json(&json.to_string()).unwrap();
        let exported = target.export_vault_json().unwrap();
        let roundtrip = VaultDb::open_in_memory().unwrap();
        roundtrip.import_vault_json(&exported).unwrap();
        assert!(roundtrip
            .list_notes()
            .unwrap()
            .iter()
            .any(|note| note.id == MAX_ENTITY_ID));
        assert!(target.create_note("Overflow", "body", 1).is_err());
    }

    #[test]
    fn test_import_resets_stale_sqlite_sequence_values() {
        let source = VaultDb::open_in_memory().unwrap();
        let mut json: serde_json::Value =
            serde_json::from_str(&source.export_vault_json().unwrap()).unwrap();
        json["notes"] = serde_json::json!([]);
        json["tasks"] = serde_json::json!([]);
        json["events"] = serde_json::json!([]);

        let target = VaultDb::open_in_memory().unwrap();
        target.create_note("Old Note", "body", 1).unwrap();
        target
            .conn
            .execute(
                "UPDATE sqlite_sequence SET seq = ?1 WHERE name = 'notes'",
                params![i64::from(i32::MAX)],
            )
            .unwrap();
        target.import_vault_json(&json.to_string()).unwrap();

        assert_eq!(target.create_note("New Note", "body", 1).unwrap(), 1);
    }

    #[test]
    fn test_task_schedule_validation_and_relative_resolution() {
        let db = VaultDb::open_in_memory().unwrap();
        let today: String = db
            .conn
            .query_row("SELECT date('now', 'localtime')", [], |row| row.get(0))
            .unwrap();
        let tomorrow: String = db
            .conn
            .query_row("SELECT date('now', 'localtime', '+1 day')", [], |row| {
                row.get(0)
            })
            .unwrap();

        let today_id = db
            .add_task("Today task", Priority::Low, "Today", 1)
            .unwrap();
        let tomorrow_id = db
            .add_task("Tomorrow task", Priority::Low, "Tomorrow", 1)
            .unwrap();
        let tasks = db.list_tasks().unwrap();
        let today_task = tasks.iter().find(|task| task.id == today_id).unwrap();
        let tomorrow_task = tasks.iter().find(|task| task.id == tomorrow_id).unwrap();
        assert_eq!(
            (today_task.due_date.as_str(), today_task.due_time.as_str()),
            (today.as_str(), "23:59")
        );
        assert_eq!(
            (
                tomorrow_task.due_date.as_str(),
                tomorrow_task.due_time.as_str()
            ),
            (tomorrow.as_str(), "23:59")
        );

        assert!(db
            .add_task_scheduled("Date only", Priority::Low, "", 1, "2026-12-01", "", -1)
            .is_err());
        assert!(db
            .add_task_scheduled("Time only", Priority::Low, "", 1, "", "09:00", -1)
            .is_err());
        assert!(db
            .add_task_scheduled("Reminder without pair", Priority::Low, "", 1, "", "", 10)
            .is_err());

        db.update_task(
            today_id,
            "Updated relative task",
            Priority::Low,
            "Tomorrow",
            1,
            "",
            "",
            -1,
            TaskRecurrence::None,
            0,
            false,
        )
        .unwrap();
        let updated = db
            .list_tasks()
            .unwrap()
            .into_iter()
            .find(|task| task.id == today_id)
            .unwrap();
        assert_eq!(updated.due_date, tomorrow);
        assert_eq!(updated.due_time, "23:59");
    }

    #[test]
    fn test_passphrase_minimum_length_is_enforced() {
        let mut db = VaultDb::open_in_memory().unwrap();
        assert!(matches!(
            db.enable_vault_lock("abc"),
            Err(VaultError::InvalidInput(_))
        ));
        db.enable_vault_lock("secret123").unwrap();
        assert!(matches!(
            db.change_vault_passphrase("secret123", "abc"),
            Err(VaultError::InvalidInput(_))
        ));
    }

    #[test]
    fn test_import_queues_old_reminders_and_resets_filters_transactionally() {
        let source = VaultDb::open_in_memory().unwrap();
        source.create_note("Imported", "body", 1).unwrap();
        let target = VaultDb::open_in_memory().unwrap();
        let old_task = target
            .add_task_scheduled("Old task", Priority::Low, "", 1, "2099-01-01", "09:00", 10)
            .unwrap();
        let old_event = target
            .add_event("Old event", "2099-01-02", "09:00", 1, 10)
            .unwrap();
        target.set_setting(KV_TASK_FILTER, "2").unwrap();
        target.set_setting(KV_TASK_CATEGORY_ID, "2").unwrap();

        target
            .import_vault_json(&source.export_vault_json().unwrap())
            .unwrap();

        assert_eq!(
            target.get_setting(KV_TASK_FILTER).unwrap().as_deref(),
            Some("0")
        );
        assert_eq!(
            target.get_setting(KV_TASK_CATEGORY_ID).unwrap().as_deref(),
            Some("0")
        );
        let queued = target.take_pending_reminder_cancellations(10).unwrap();
        assert_eq!(queued.len(), 6);
        assert!(queued.contains(&(false, old_task)));
        assert!(queued.contains(&(true, old_event)));
    }

    #[test]
    fn test_export_rejects_row_reminder_and_byte_limits() {
        let db = VaultDb::open_in_memory().unwrap();
        db.conn
            .execute_batch(&format!(
                "
                WITH RECURSIVE cnt(x) AS (
                    VALUES(1) UNION ALL SELECT x + 1 FROM cnt WHERE x < {limit}
                )
                INSERT INTO notes(title, content, category_id)
                SELECT 'Bulk note ' || x, 'body', 1 FROM cnt;
                ",
                limit = MAX_BACKUP_NOTES + 1
            ))
            .unwrap();
        assert!(matches!(
            db.export_vault_json(),
            Err(VaultError::InvalidInput(_))
        ));

        let reminder_db = VaultDb::open_in_memory().unwrap();
        reminder_db
            .conn
            .execute_batch(&format!(
                "
                WITH RECURSIVE cnt(x) AS (
                    VALUES(1) UNION ALL SELECT x + 1 FROM cnt WHERE x < {limit}
                )
                INSERT INTO tasks(title, priority, due_label, category_id, due_date, due_time, remind_lead_min)
                SELECT 'Bulk task ' || x, 1, '', 1, '2099-01-01', '09:00', 10 FROM cnt;
                ",
                limit = MAX_BACKUP_REMINDERS + 1
            ))
            .unwrap();
        assert!(matches!(
            reminder_db.export_vault_json(),
            Err(VaultError::InvalidInput(_))
        ));

        let byte_db = VaultDb::open_in_memory().unwrap();
        let note_id = byte_db.list_notes().unwrap()[0].id;
        let huge = "x".repeat(MAX_BACKUP_BYTES);
        byte_db
            .conn
            .execute(
                "UPDATE notes SET content = ?1 WHERE id = ?2",
                params![huge, note_id],
            )
            .unwrap();
        assert!(matches!(
            byte_db.export_vault_json(),
            Err(VaultError::InvalidInput(_))
        ));
    }

    #[test]
    fn test_recurring_task_without_schedule_spawns_exportable_occurrence() {
        let db = VaultDb::open_in_memory().unwrap();
        let task_id = db
            .add_task_full(
                "Daily unscheduled habit",
                Priority::Medium,
                "",
                1,
                "",
                "",
                -1,
                TaskRecurrence::Daily,
                0,
                false,
            )
            .unwrap();

        let (done, next_id) = db
            .complete_task_and_recur_from_date(task_id, "2026-11-21")
            .unwrap();
        assert!(done);
        let next_id = next_id.expect("Unscheduled recurring task must spawn next occurrence");
        let next = db
            .list_tasks()
            .unwrap()
            .into_iter()
            .find(|task| task.id == next_id)
            .unwrap();
        assert_eq!(next.due_date, "2026-11-22");
        assert_eq!(next.due_time, "23:59");
        assert_eq!(next.remind_lead_min, -1);
        assert!(db.export_vault_json().is_ok());
    }

    #[test]
    fn test_v8_migration_repairs_legacy_export_fields() {
        let path = temp_db_path("migrate_legacy_export_fields");
        {
            let db = VaultDb::open(&path).unwrap();
            db.conn
                .execute_batch(
                    "
                    DELETE FROM app_kv WHERE key = 'legacy_export_repaired_v1';
                    PRAGMA user_version = 7;
                    ",
                )
                .unwrap();
            db.conn
                .execute(
                    "INSERT INTO categories(id, name, color_hex) VALUES (100, '', '#10B981')",
                    [],
                )
                .unwrap();
            db.conn
                .execute(
                    "INSERT INTO tasks(id, title, category_id, due_date, due_time, remind_lead_min)
                     VALUES (100, '', 100, '2099-1-2', '9:5', 10)",
                    [],
                )
                .unwrap();
            db.conn
                .execute(
                    "INSERT INTO tasks(id, title, category_id, due_date, due_time, remind_lead_min)
                     VALUES (101, 'Invalid Task Schedule', 1, 'not-a-date', '09:00', 10)",
                    [],
                )
                .unwrap();
            db.conn
                .execute(
                    "INSERT INTO events(id, title, category_id, event_date, event_time)
                     VALUES (100, '', 100, '2099-1-2', '9:5')",
                    [],
                )
                .unwrap();
            db.conn
                .execute(
                    "INSERT INTO events(id, title, category_id, event_date, event_time, remind_lead_min)
                     VALUES (101, 'Invalid Event Schedule', 1, 'not-a-date', '09:00', 10)",
                    [],
                )
                .unwrap();
        }

        let db = VaultDb::open(&path).unwrap();
        assert!(db
            .list_categories()
            .unwrap()
            .iter()
            .any(|category| category.id == 100 && !category.name.trim().is_empty()));
        let task = db
            .list_tasks()
            .unwrap()
            .into_iter()
            .find(|task| task.id == 100)
            .unwrap();
        assert!(!task.title.trim().is_empty());
        assert_eq!(task.due_date, "2099-01-02");
        assert_eq!(task.due_time, "09:05");
        assert_eq!(task.remind_lead_min, 10);
        let invalid_task = db
            .list_tasks()
            .unwrap()
            .into_iter()
            .find(|task| task.id == 101)
            .unwrap();
        assert!(invalid_task.due_date.is_empty());
        assert!(invalid_task.due_time.is_empty());
        assert_eq!(invalid_task.remind_lead_min, -1);
        let event = db
            .list_events()
            .unwrap()
            .into_iter()
            .find(|event| event.id == 100)
            .unwrap();
        assert!(!event.title.trim().is_empty());
        assert_eq!(event.event_date, "2099-01-02");
        assert_eq!(event.event_time, "09:05");
        let invalid_event = db
            .list_events()
            .unwrap()
            .into_iter()
            .find(|event| event.id == 101)
            .unwrap();
        assert_eq!(invalid_event.event_date, "1970-01-01");
        assert_eq!(invalid_event.event_time, "00:00");
        assert_eq!(
            db.take_pending_reminder_cancellations(10).unwrap(),
            vec![(false, 101), (true, 101)]
        );
        assert!(db.export_vault_json().is_ok());
    }

    #[test]
    fn test_encrypted_legacy_export_repair_runs_after_unlock() {
        let path = temp_db_path("encrypted_legacy_export_repair");
        let passphrase = "legacy-repair-pass";
        let (task_id, event_id);
        {
            let mut db = VaultDb::open(&path).unwrap();
            task_id = db
                .add_task_scheduled(
                    "Legacy Task",
                    Priority::Low,
                    "Today",
                    1,
                    "2099-01-02",
                    "09:05",
                    10,
                )
                .unwrap();
            event_id = db
                .add_event("Legacy Event", "2099-01-02", "09:05", 1, 10)
                .unwrap();
            db.enable_vault_lock(passphrase).unwrap();
            let empty_title = db.crypto.as_ref().unwrap().encrypt_str("").unwrap();
            db.conn
                .execute(
                    "UPDATE tasks SET title = ?1, due_date = '2099-1-2', due_time = '9:5' WHERE id = ?2",
                    params![empty_title, task_id],
                )
                .unwrap();
            db.conn
                .execute(
                    "UPDATE events SET title = ?1, event_date = '2099-1-2', event_time = '9:5' WHERE id = ?2",
                    params![empty_title, event_id],
                )
                .unwrap();
            db.conn
                .execute(
                    "DELETE FROM app_kv WHERE key = 'legacy_export_repaired_v1'",
                    [],
                )
                .unwrap();
            db.lock_vault();
        }

        let mut db = VaultDb::open(&path).unwrap();
        assert!(db.is_vault_locked().unwrap());
        db.unlock_vault(passphrase).unwrap();
        let task = db
            .list_tasks()
            .unwrap()
            .into_iter()
            .find(|task| task.id == task_id)
            .unwrap();
        assert!(!task.title.trim().is_empty());
        assert_eq!(task.due_date, "2099-01-02");
        assert_eq!(task.due_time, "09:05");
        let event = db
            .list_events()
            .unwrap()
            .into_iter()
            .find(|event| event.id == event_id)
            .unwrap();
        assert!(!event.title.trim().is_empty());
        assert_eq!(event.event_date, "2099-01-02");
        assert_eq!(event.event_time, "09:05");
        assert!(db.export_vault_json().is_ok());
    }

    #[test]
    fn test_v6_migration_repairs_unsafe_ids_sequences_and_indexes() {
        let path = temp_db_path("migrate_unsafe_ids");
        let old_task_id = MAX_ENTITY_ID + 101;
        let old_event_id = MAX_ENTITY_ID + 102;
        let old_category_id = MAX_ENTITY_ID + 103;
        let old_note_id = MAX_ENTITY_ID + 104;
        let negative_task_id = -101;
        let negative_event_id = -102;
        {
            let db = VaultDb::open(&path).unwrap();
            db.conn
                .execute_batch(
                    "
                    DROP TRIGGER IF EXISTS trg_categories_id_guard;
                    DROP TRIGGER IF EXISTS trg_notes_id_guard;
                    DROP TRIGGER IF EXISTS trg_tasks_id_guard;
                    DROP TRIGGER IF EXISTS trg_events_id_guard;
                    DELETE FROM app_kv WHERE key = 'legacy_export_repaired_v1';
                    PRAGMA user_version = 6;
                    ",
                )
                .unwrap();
            db.conn
                .execute(
                    "INSERT INTO categories(id, name, color_hex) VALUES (?1, 'Unsafe Category', '#10B981')",
                    params![old_category_id],
                )
                .unwrap();
            db.conn
                .execute(
                    "INSERT INTO notes(id, title, content, category_id) VALUES (?1, 'Unsafe Note', 'Links [[Daily Planning]]', ?2)",
                    params![old_note_id, old_category_id],
                )
                .unwrap();
            db.conn
                .execute(
                    "INSERT INTO tasks(id, title, category_id) VALUES (?1, 'Unsafe Task', ?2)",
                    params![old_task_id, old_category_id],
                )
                .unwrap();
            db.conn
                .execute(
                    "INSERT INTO tasks(id, title, category_id, due_date, due_time, remind_lead_min)
                     VALUES (10001, 'Date Only Legacy', ?1, '2099-02-01', '', 10)",
                    params![old_category_id],
                )
                .unwrap();
            db.conn
                .execute(
                    "INSERT INTO tasks(id, title, category_id, due_date, due_time, remind_lead_min)
                     VALUES (10002, 'Time Only Legacy', ?1, '', '09:00', 10)",
                    params![old_category_id],
                )
                .unwrap();
            db.conn
                .execute(
                    "INSERT INTO events(id, title, category_id, event_date, event_time) VALUES (?1, 'Unsafe Event', ?2, '2099-01-01', '09:00')",
                    params![old_event_id, old_category_id],
                )
                .unwrap();
            db.conn
                .execute(
                    "INSERT INTO tasks(id, title, category_id) VALUES (?1, 'Negative Task', ?2)",
                    params![negative_task_id, old_category_id],
                )
                .unwrap();
            db.conn
                .execute(
                    "INSERT INTO events(id, title, category_id, event_date, event_time) VALUES (?1, 'Negative Event', ?2, '2099-01-03', '10:00')",
                    params![negative_event_id, old_category_id],
                )
                .unwrap();
            db.conn
                .execute(
                    "INSERT INTO notes(id, title, content, category_id, deleted_ts) VALUES (10003, 'Negative Deleted Note', 'body [[Daily Planning]]', ?1, -5)",
                    params![old_category_id],
                )
                .unwrap();
            db.conn
                .execute(
                    "INSERT INTO tasks(id, title, category_id, deleted_ts) VALUES (10004, 'Negative Deleted Task', ?1, -5)",
                    params![old_category_id],
                )
                .unwrap();
            db.conn
                .execute(
                    "INSERT INTO events(id, title, category_id, event_date, event_time, deleted_ts) VALUES (10005, 'Negative Deleted Event', ?1, '2099-01-04', '11:00', -5)",
                    params![old_category_id],
                )
                .unwrap();
            db.conn
                .execute(
                    "INSERT INTO notes_fts(note_id, title, content, tags) VALUES (?1, 'Unsafe Note', 'Links [[Daily Planning]]', '')",
                    params![old_note_id],
                )
                .unwrap();
            db.conn
                .execute(
                    "INSERT INTO note_links(source_note_id, target_title, target_title_lower) VALUES (?1, 'Daily Planning', 'daily planning')",
                    params![old_note_id],
                )
                .unwrap();
            for table in ["categories", "notes", "tasks", "events"] {
                db.conn
                    .execute(
                        "UPDATE sqlite_sequence SET seq = ?1 WHERE name = ?2",
                        params![i64::from(i32::MAX), table],
                    )
                    .unwrap();
            }
        }

        let db = VaultDb::open(&path).unwrap();
        assert_eq!(db.schema_version().unwrap(), LATEST_SCHEMA_VERSION);
        let categories = db.list_categories().unwrap();
        assert!(
            categories
                .iter()
                .any(|category| category.name == "Unsafe Category"),
            "categories after repair: {categories:?}"
        );
        let category = categories
            .into_iter()
            .find(|category| category.name == "Unsafe Category")
            .unwrap();
        let note = db
            .list_notes()
            .unwrap()
            .into_iter()
            .find(|note| note.title == "Unsafe Note")
            .unwrap();
        let task = db
            .list_tasks()
            .unwrap()
            .into_iter()
            .find(|task| task.title == "Unsafe Task")
            .unwrap();
        let event = db
            .list_events()
            .unwrap()
            .into_iter()
            .find(|event| event.title == "Unsafe Event")
            .unwrap();
        assert!(category.id <= MAX_ENTITY_ID);
        assert!(note.id <= MAX_ENTITY_ID);
        assert!(task.id <= MAX_ENTITY_ID);
        assert!(event.id <= MAX_ENTITY_ID);
        assert!(db
            .list_tasks()
            .unwrap()
            .iter()
            .any(|task| task.title == "Negative Task" && task.id > 0));
        assert!(db
            .list_events()
            .unwrap()
            .iter()
            .any(|event| event.title == "Negative Event" && event.id > 0));
        assert!(db
            .list_notes()
            .unwrap()
            .iter()
            .any(|note| note.title == "Negative Deleted Note" && note.deleted_ts == 0));
        let repaired_note = db
            .list_notes()
            .unwrap()
            .into_iter()
            .find(|note| note.title == "Negative Deleted Note")
            .unwrap();
        assert!(db
            .search_notes_fts("Negative Deleted Note")
            .unwrap()
            .iter()
            .any(|note| note.id == repaired_note.id));
        let backlink_count: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM note_links
                 WHERE source_note_id = ?1 AND target_title_lower = 'daily planning'",
                params![repaired_note.id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(backlink_count, 1);
        assert!(db
            .list_tasks()
            .unwrap()
            .iter()
            .any(|task| task.title == "Negative Deleted Task" && task.deleted_ts == 0));
        assert!(db
            .list_events()
            .unwrap()
            .iter()
            .any(|event| event.title == "Negative Deleted Event" && event.deleted_ts == 0));
        assert_eq!(note.category_id, category.id);
        assert_eq!(task.category_id, category.id);
        assert_eq!(event.category_id, category.id);
        let date_only = db
            .list_tasks()
            .unwrap()
            .into_iter()
            .find(|task| task.title == "Date Only Legacy")
            .unwrap();
        let time_only = db
            .list_tasks()
            .unwrap()
            .into_iter()
            .find(|task| task.title == "Time Only Legacy")
            .unwrap();
        assert_eq!(date_only.due_date, "2099-02-01");
        assert_eq!(date_only.due_time, "23:59");
        assert_eq!(date_only.remind_lead_min, 10);
        assert!(time_only.due_date.is_empty());
        assert!(time_only.due_time.is_empty());
        assert_eq!(time_only.remind_lead_min, -1);
        assert!(!time_only.is_alarm);
        let fts_note_id: i64 = db
            .conn
            .query_row(
                "SELECT note_id FROM notes_fts WHERE title = 'Unsafe Note'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let link_note_id: i64 = db
            .conn
            .query_row(
                "SELECT source_note_id FROM note_links
                 WHERE source_note_id = ?1 AND target_title = 'Daily Planning'",
                params![note.id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(fts_note_id, note.id);
        assert_eq!(link_note_id, note.id);
        assert_eq!(
            db.take_pending_reminder_cancellations(10).unwrap(),
            vec![
                (false, negative_task_id),
                (false, 10002),
                (false, old_task_id),
                (true, negative_event_id),
                (true, old_event_id),
            ]
        );
        assert!(db.export_vault_json().is_ok());
        assert!(db.create_note("After migration", "body", 1).is_ok());
        assert!(db
            .add_task("After migration", Priority::Low, "Today", 1)
            .is_ok());
        assert!(db
            .add_event("After migration", "2099-01-02", "09:00", 1, -1)
            .is_ok());

        drop(db);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("db-wal"));
        let _ = std::fs::remove_file(path.with_extension("db-shm"));
    }

    #[test]
    fn test_backup_preview_rejects_excessive_rows() {
        let source = VaultDb::open_in_memory().unwrap();
        let mut json: serde_json::Value =
            serde_json::from_str(&source.export_vault_json().unwrap()).unwrap();
        let note = json["notes"][0].clone();
        let mut notes = Vec::new();
        for idx in 1..=MAX_BACKUP_NOTES + 1 {
            let mut note = note.clone();
            note["id"] = serde_json::json!(idx);
            notes.push(note);
        }
        json["notes"] = serde_json::json!(notes);

        let target = VaultDb::open_in_memory().unwrap();
        assert!(matches!(
            target.preview_vault_json(&json.to_string()),
            Err(VaultError::InvalidInput(_))
        ));
    }

    #[test]
    fn test_backup_preview_rejects_excessive_reminders() {
        let source = VaultDb::open_in_memory().unwrap();
        source
            .add_task_scheduled(
                "Reminder Fixture",
                Priority::Low,
                "",
                1,
                "2099-01-01",
                "09:00",
                10,
            )
            .unwrap();
        let mut json: serde_json::Value =
            serde_json::from_str(&source.export_vault_json().unwrap()).unwrap();
        let mut tasks = Vec::new();
        let fixture = json["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|task| task["title"] == "Reminder Fixture")
            .unwrap()
            .clone();
        for idx in 1..=MAX_BACKUP_REMINDERS + 1 {
            let mut task = fixture.clone();
            task["id"] = serde_json::json!(idx);
            tasks.push(task);
        }
        json["tasks"] = serde_json::json!(tasks);

        let target = VaultDb::open_in_memory().unwrap();
        assert!(matches!(
            target.preview_vault_json(&json.to_string()),
            Err(VaultError::InvalidInput(_))
        ));
    }

    #[test]
    fn test_backup_preview_rejects_duplicate_entity_ids() {
        let source = VaultDb::open_in_memory().unwrap();
        let mut json: serde_json::Value =
            serde_json::from_str(&source.export_vault_json().unwrap()).unwrap();
        json["notes"][1]["id"] = json["notes"][0]["id"].clone();

        let target = VaultDb::open_in_memory().unwrap();
        let before = target.list_notes().unwrap();

        assert!(matches!(
            target.preview_vault_json(&json.to_string()),
            Err(VaultError::InvalidInput(_))
        ));
        assert!(matches!(
            target.import_vault_json(&json.to_string()),
            Err(VaultError::InvalidInput(_))
        ));
        assert_eq!(target.list_notes().unwrap(), before);
    }

    #[test]
    fn test_backup_preview_rejects_negative_deleted_timestamps() {
        let source = VaultDb::open_in_memory().unwrap();
        source
            .add_event("Timestamp Fixture", "2026-12-03", "14:00", 1, -1)
            .unwrap();
        let base: serde_json::Value =
            serde_json::from_str(&source.export_vault_json().unwrap()).unwrap();

        for entity in ["notes", "tasks", "events"] {
            let mut json = base.clone();
            json[entity][0]["deleted_ts"] = serde_json::json!(-1);
            let target = VaultDb::open_in_memory().unwrap();
            let before_notes = target.list_notes().unwrap();
            let before_tasks = target.list_tasks().unwrap();
            let before_events = target.list_events().unwrap();
            let before_categories = target.list_categories().unwrap();
            let before_settings = target.load_settings().unwrap();

            assert!(matches!(
                target.preview_vault_json(&json.to_string()),
                Err(VaultError::InvalidInput(_))
            ));
            assert!(matches!(
                target.import_vault_json(&json.to_string()),
                Err(VaultError::InvalidInput(_))
            ));
            assert_eq!(target.list_notes().unwrap(), before_notes);
            assert_eq!(target.list_tasks().unwrap(), before_tasks);
            assert_eq!(target.list_events().unwrap(), before_events);
            assert_eq!(target.list_categories().unwrap(), before_categories);
            assert_eq!(target.load_settings().unwrap(), before_settings);
        }
    }

    #[test]
    fn test_backup_preview_rejects_noncanonical_event_date_time() {
        let source = VaultDb::open_in_memory().unwrap();
        source
            .add_event("Canonical Fixture", "2026-12-03", "14:00", 1, -1)
            .unwrap();
        let base: serde_json::Value =
            serde_json::from_str(&source.export_vault_json().unwrap()).unwrap();

        for (field, value) in [
            ("event_date", "2026-2-03"),
            ("event_date", " 2026-12-03 "),
            ("event_time", "9:5"),
            ("event_time", " 14:00 "),
        ] {
            let mut json = base.clone();
            json["events"][0][field] = serde_json::json!(value);
            let target = VaultDb::open_in_memory().unwrap();
            let before = target.list_events().unwrap();

            assert!(matches!(
                target.preview_vault_json(&json.to_string()),
                Err(VaultError::InvalidInput(_))
            ));
            assert!(matches!(
                target.import_vault_json(&json.to_string()),
                Err(VaultError::InvalidInput(_))
            ));
            assert_eq!(target.list_events().unwrap(), before);
        }
    }

    #[test]
    fn test_backup_import_preserves_unicode_category_case_distinction() {
        let source = VaultDb::open_in_memory().unwrap();
        let upper = source.add_category("Ä", "#10B981").unwrap();
        let lower = source.add_category("ä", "#3B82F6").unwrap();
        let note_id = source
            .create_note("Unicode Category Note", "Body", lower)
            .unwrap();
        let json = source.export_vault_json().unwrap();

        let target = VaultDb::open_in_memory().unwrap();
        let summary = target.import_vault_json(&json).unwrap();

        assert_eq!(summary.categories, source.list_categories().unwrap().len());
        let categories = target.list_categories().unwrap();
        assert!(categories
            .iter()
            .any(|cat| cat.id == upper && cat.name == "Ä"));
        assert!(categories
            .iter()
            .any(|cat| cat.id == lower && cat.name == "ä"));
        let note = target
            .list_notes()
            .unwrap()
            .into_iter()
            .find(|note| note.id == note_id)
            .unwrap();
        assert_eq!(note.category_id, lower);
    }

    #[test]
    fn test_backup_preview_rejects_invalid_categories() {
        let source = VaultDb::open_in_memory().unwrap();
        let base: serde_json::Value =
            serde_json::from_str(&source.export_vault_json().unwrap()).unwrap();

        let mut empty = base.clone();
        empty["categories"][0]["name"] = serde_json::json!("   ");
        let mut duplicate = base.clone();
        duplicate["categories"][1]["name"] = duplicate["categories"][0]["name"].clone();

        for json in [empty, duplicate] {
            let target = VaultDb::open_in_memory().unwrap();
            let before = target.list_categories().unwrap();
            assert!(matches!(
                target.preview_vault_json(&json.to_string()),
                Err(VaultError::InvalidInput(_))
            ));
            assert!(matches!(
                target.import_vault_json(&json.to_string()),
                Err(VaultError::InvalidInput(_))
            ));
            assert_eq!(target.list_categories().unwrap(), before);
        }
    }

    #[test]
    fn test_backup_preview_rejects_invalid_task_fields() {
        let source = VaultDb::open_in_memory().unwrap();
        let base: serde_json::Value =
            serde_json::from_str(&source.export_vault_json().unwrap()).unwrap();

        for (field, value) in [
            ("title", "   "),
            ("due_date", "2026-2-03"),
            ("due_date", " 2026-12-03 "),
            ("due_time", "9:5"),
            ("due_time", " 14:00 "),
        ] {
            let mut json = base.clone();
            json["tasks"][0][field] = serde_json::json!(value);
            let target = VaultDb::open_in_memory().unwrap();
            let before = target.list_tasks().unwrap();

            assert!(matches!(
                target.preview_vault_json(&json.to_string()),
                Err(VaultError::InvalidInput(_))
            ));
            assert!(matches!(
                target.import_vault_json(&json.to_string()),
                Err(VaultError::InvalidInput(_))
            ));
            assert_eq!(target.list_tasks().unwrap(), before);
        }
    }

    #[test]
    fn test_backup_preview_rejects_incomplete_reminder_pairs() {
        let source = VaultDb::open_in_memory().unwrap();
        source
            .add_task_scheduled(
                "Pair Fixture",
                Priority::Low,
                "",
                1,
                "2099-01-01",
                "09:00",
                10,
            )
            .unwrap();
        let base: serde_json::Value =
            serde_json::from_str(&source.export_vault_json().unwrap()).unwrap();

        for (date, time, lead) in [
            ("2099-01-01", "", -1),
            ("", "09:00", -1),
            ("", "", 10),
            ("2099-01-01", "", 10),
            ("", "09:00", 10),
        ] {
            let mut json = base.clone();
            let task = json["tasks"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|task| task["title"] == "Pair Fixture")
                .unwrap();
            task["due_date"] = serde_json::json!(date);
            task["due_time"] = serde_json::json!(time);
            task["remind_lead_min"] = serde_json::json!(lead);
            let target = VaultDb::open_in_memory().unwrap();
            assert!(matches!(
                target.preview_vault_json(&json.to_string()),
                Err(VaultError::InvalidInput(_))
            ));
        }
    }

    #[test]
    fn test_backup_preview_rejects_unsupported_future_version() {
        let source = VaultDb::open_in_memory().unwrap();
        let mut json: serde_json::Value =
            serde_json::from_str(&source.export_vault_json().unwrap()).unwrap();
        json["version"] = serde_json::json!(3);

        let target = VaultDb::open_in_memory().unwrap();
        let before = target.list_notes().unwrap();

        assert!(matches!(
            target.preview_vault_json(&json.to_string()),
            Err(VaultError::InvalidInput(_))
        ));
        assert!(matches!(
            target.import_vault_json(&json.to_string()),
            Err(VaultError::InvalidInput(_))
        ));
        assert_eq!(target.list_notes().unwrap(), before);
    }

    #[test]
    fn test_plaintext_with_encryption_prefix_remains_readable() {
        let db = VaultDb::open_in_memory().unwrap();
        let id = db
            .create_note("enc:v1:not-a-real-ciphertext", "ordinary body", 1)
            .unwrap();

        let notes = db.list_notes().unwrap();
        let note = notes.iter().find(|note| note.id == id).unwrap();
        assert_eq!(note.title, "enc:v1:not-a-real-ciphertext");
        assert_eq!(note.content, "ordinary body");
    }

    #[test]
    fn test_structurally_valid_encryption_prefix_plaintext_remains_readable() {
        let mut db = VaultDb::open_in_memory().unwrap();
        let title = "enc:v1:AAAAAAAAAAAAAAAA:AAAAAAAAAAAAAAAAAAAAAA==";
        let id = db.create_note(title, "ordinary body", 1).unwrap();
        db.enable_vault_lock("test passphrase").unwrap();
        db.disable_vault_lock("test passphrase").unwrap();

        let notes = db.list_notes().unwrap();
        let note = notes.iter().find(|note| note.id == id).unwrap();
        assert_eq!(note.title, title);
        assert_eq!(note.content, "ordinary body");
        assert!(db
            .search_notes_fts("ordinary")
            .unwrap()
            .iter()
            .any(|note| note.id == id));
    }

    #[test]
    fn test_list_all_reminder_ids_includes_active_and_trashed_rows() {
        let db = VaultDb::open_in_memory().unwrap();
        let active_task = db
            .add_task("Active Reminder", Priority::High, "Today", 1)
            .unwrap();
        let trashed_task = db
            .add_task("Trashed Reminder", Priority::Medium, "Today", 1)
            .unwrap();
        let active_event = db
            .add_event("Active Event", "2026-12-03", "14:00", 1, 10)
            .unwrap();
        let trashed_event = db
            .add_event("Trashed Event", "2026-12-04", "15:00", 1, 10)
            .unwrap();
        db.soft_delete_task(trashed_task).unwrap();
        db.delete_event(trashed_event).unwrap();

        let (task_ids, event_ids) = db.list_all_reminder_ids().unwrap();

        assert!(task_ids.contains(&active_task));
        assert!(task_ids.contains(&trashed_task));
        assert!(event_ids.contains(&active_event));
        assert!(event_ids.contains(&trashed_event));

        db.purge_task(trashed_task).unwrap();
        db.purge_event(trashed_event).unwrap();
        let (task_ids, event_ids) = db.list_all_reminder_ids().unwrap();
        assert!(!task_ids.contains(&trashed_task));
        assert!(!event_ids.contains(&trashed_event));
    }

    #[test]
    fn test_backup_import_creates_unique_fallback_category_name() {
        let source = VaultDb::open_in_memory().unwrap();
        let mut json: serde_json::Value =
            serde_json::from_str(&source.export_vault_json().unwrap()).unwrap();
        json["categories"][0]["id"] = serde_json::json!(99);
        json["categories"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "id": 100,
                "name": "General (Default)",
                "color_hex": "#3B82F6"
            }));

        let target = VaultDb::open_in_memory().unwrap();
        let summary = target.import_vault_json(&json.to_string()).unwrap();
        let categories = target.list_categories().unwrap();

        assert_eq!(
            summary.categories,
            json["categories"].as_array().unwrap().len() + 1
        );
        assert!(categories.iter().any(|cat| cat.id == 1));
        let names: HashSet<_> = categories
            .iter()
            .map(|cat| cat.name.to_ascii_lowercase())
            .collect();
        assert_eq!(names.len(), categories.len());
    }

    #[test]
    fn test_task_edit_recurrence_and_pending_reminders() {
        let db = VaultDb::open_in_memory().unwrap();
        let tid = db
            .add_task_full(
                "Pay rent",
                Priority::High,
                "2026-01-31",
                2,
                "2026-01-31",
                "09:30",
                15,
                TaskRecurrence::Monthly,
                0,
                true,
            )
            .unwrap();

        db.update_task(
            tid,
            "Pay monthly rent",
            Priority::High,
            "2026-01-31",
            2,
            "2026-01-31",
            "10:00",
            30,
            TaskRecurrence::Monthly,
            0,
            true,
        )
        .unwrap();

        let pending = db.list_pending_reminders().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].title, "Pay monthly rent");
        assert_eq!(pending[0].remind_lead_min, 30);

        let (done, next_id) = db.complete_task_and_recur(tid).unwrap();
        assert!(done);
        let next_id = next_id.expect("Monthly recurrence must spawn next occurrence");

        let tasks = db.list_tasks().unwrap();
        let next_task = tasks.iter().find(|t| t.id == next_id).unwrap();
        assert!(!next_task.is_done);
        assert_eq!(next_task.title, "Pay monthly rent");
        assert_eq!(next_task.due_date, "2026-02-28");
        assert_eq!(next_task.due_time, "10:00");
        assert_eq!(next_task.remind_lead_min, 30);
        assert_eq!(next_task.recurrence, TaskRecurrence::Monthly);
        assert!(next_task.is_alarm);

        // Unchecking a completed recurring task must not spawn a duplicate
        let (done2, next_id2) = db.complete_task_and_recur(tid).unwrap();
        assert!(!done2);
        assert_eq!(next_id2, None);

        // Recurring tasks require an explicit absolute date/time pair.
        let daily_id = db
            .add_task_full(
                "Daily standup",
                Priority::Medium,
                "2026-11-21",
                1,
                "2026-11-21",
                "09:00",
                10,
                TaskRecurrence::Daily,
                0,
                false,
            )
            .unwrap();
        let (done3, next_daily) = db
            .complete_task_and_recur_from_date(daily_id, "2026-11-21")
            .unwrap();
        assert!(done3);
        let next_daily_task = db
            .list_tasks()
            .unwrap()
            .into_iter()
            .find(|t| t.id == next_daily.unwrap())
            .unwrap();
        assert_eq!(next_daily_task.due_date, "2026-11-22");
    }

    #[test]
    fn test_category_transaction_and_clear_completed() {
        let db = VaultDb::open_in_memory().unwrap();
        let cat_id = db.add_category("Research", "#06B6D4").unwrap();
        // Case-insensitive duplicate rejected
        assert!(db.add_category("research", "#06B6D4").is_err());

        let nid = db.create_note("Paper", "Notes", cat_id).unwrap();
        let tid = db
            .add_task("Read paper", Priority::Medium, "Today", cat_id)
            .unwrap();
        let eid = db
            .add_event("Paper defense", "2026-12-10", "10:00", cat_id, 10)
            .unwrap();
        db.delete_category(cat_id).unwrap();

        let note = db
            .list_notes()
            .unwrap()
            .into_iter()
            .find(|n| n.id == nid)
            .unwrap();
        let task = db
            .list_tasks()
            .unwrap()
            .into_iter()
            .find(|t| t.id == tid)
            .unwrap();
        let event = db
            .list_events()
            .unwrap()
            .into_iter()
            .find(|e| e.id == eid)
            .unwrap();
        assert_eq!(note.category_id, 1);
        assert_eq!(task.category_id, 1);
        assert_eq!(event.category_id, 1);

        db.toggle_task(tid).unwrap();
        let cleared = db.clear_completed_tasks().unwrap();
        assert!(cleared.contains(&tid));
        assert!(!db.list_tasks().unwrap().iter().any(|t| t.id == tid));
    }

    #[test]
    fn test_vault_encryption_lock_reencrypt_and_disable() {
        let path = temp_db_path("crypto_vault");
        {
            let mut db = VaultDb::open(&path).unwrap();
            db.create_note("Secret Note", "Top secret [[Daily Planning]] #priv", 1)
                .unwrap();
            db.add_task("Secret Task", Priority::High, "Today", 1)
                .unwrap();
            db.add_event("Secret Event", "2026-12-05", "18:30", 1, 10)
                .unwrap();

            db.enable_vault_lock("alpha-pass").unwrap();
            assert!(db.has_vault_lock().unwrap());
            assert!(!db.is_vault_locked().unwrap());

            // Raw DB rows on disk must be encrypted and FTS5/note_links cleared
            let raw_title: String = db
                .conn
                .query_row(
                    "SELECT title FROM notes ORDER BY id DESC LIMIT 1",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(VaultCrypto::is_encrypted(&raw_title));
            let raw_event_title: String = db
                .conn
                .query_row(
                    "SELECT title FROM events ORDER BY id DESC LIMIT 1",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(VaultCrypto::is_encrypted(&raw_event_title));
            let fts_count: i64 = db
                .conn
                .query_row("SELECT COUNT(*) FROM notes_fts", [], |r| r.get(0))
                .unwrap();
            assert_eq!(fts_count, 0);

            // In-memory search & backlinks still work while unlocked
            let hits = db.search_notes_fts("secret").unwrap();
            assert!(hits.iter().any(|n| n.title == "Secret Note"));
            let backlinks = db.find_backlinks_for_note(2, "Daily Planning").unwrap();
            assert!(backlinks.iter().any(|n| n.title == "Secret Note"));

            // Lock clears key and rejects note/task access, while settings stay readable for lock UI
            db.lock_vault();
            assert!(db.is_vault_locked().unwrap());
            assert!(matches!(db.list_notes(), Err(VaultError::VaultLocked)));
            assert!(matches!(db.list_tasks(), Err(VaultError::VaultLocked)));
            assert!(matches!(db.list_events(), Err(VaultError::VaultLocked)));
            assert!(db.load_settings().is_ok());

            // Wrong passphrase fails
            assert!(db.unlock_vault("wrong").is_err());
            assert!(db.is_vault_locked().unwrap());

            // Correct passphrase unlocks
            db.unlock_vault("alpha-pass").unwrap();
            assert!(!db.is_vault_locked().unwrap());
            assert!(db
                .list_notes()
                .unwrap()
                .iter()
                .any(|n| n.title == "Secret Note"));

            // Re-encrypt with new passphrase
            db.change_vault_passphrase("alpha-pass", "beta-pass")
                .unwrap();
            db.lock_vault();
            assert!(db.unlock_vault("alpha-pass").is_err());
            db.unlock_vault("beta-pass").unwrap();
            assert!(db
                .list_tasks()
                .unwrap()
                .iter()
                .any(|t| t.title == "Secret Task"));
            assert!(db
                .list_events()
                .unwrap()
                .iter()
                .any(|event| event.title == "Secret Event"));
        }

        // Re-opening persisted DB starts locked until unlocked
        {
            let mut db = VaultDb::open(&path).unwrap();
            assert!(db.has_vault_lock().unwrap());
            assert!(db.is_vault_locked().unwrap());
            assert!(matches!(db.list_notes(), Err(VaultError::VaultLocked)));
            assert!(matches!(db.list_events(), Err(VaultError::VaultLocked)));

            db.unlock_vault("beta-pass").unwrap();
            assert!(db
                .list_notes()
                .unwrap()
                .iter()
                .any(|n| n.title == "Secret Note"));

            // Disable vault lock decrypts back to plaintext & rebuilds FTS5/note_links
            db.disable_vault_lock("beta-pass").unwrap();
            assert!(!db.has_vault_lock().unwrap());
            assert!(!db.is_vault_locked().unwrap());
            let fts_hits = db.search_notes_fts("secret").unwrap();
            assert!(fts_hits.iter().any(|n| n.title == "Secret Note"));
        }

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("db-wal"));
        let _ = std::fs::remove_file(path.with_extension("db-shm"));
    }

    #[test]
    fn test_settings_kv_and_backup_export_import() {
        let mut src = VaultDb::open_in_memory().unwrap();
        let cat = src.add_category("VaultCat", "#10B981").unwrap();
        src.create_note("Exported", "Content [[Daily Planning]] #backup", cat)
            .unwrap();
        src.add_task_full(
            "Backup Task",
            Priority::High,
            "2026-12-01",
            cat,
            "2026-12-01",
            "08:00",
            10,
            TaskRecurrence::Weekly,
            0,
            true,
        )
        .unwrap();
        src.add_event("Backup Event", "2026-12-03", "19:30", cat, 15)
            .unwrap();
        src.set_setting("active_tab", "1").unwrap();
        src.set_setting("compact_notes", "true").unwrap();
        assert_eq!(src.get_setting("active_tab").unwrap().as_deref(), Some("1"));
        assert_eq!(
            src.get_setting("compact_notes").unwrap().as_deref(),
            Some("true")
        );

        // Export even while encrypted yields decrypted portable JSON
        src.enable_vault_lock("export-pass").unwrap();
        let json = src.export_vault_json().unwrap();
        assert!(json.contains("Exported"));
        assert!(json.contains("Backup Task"));
        assert!(json.contains("Backup Event"));

        // Import into encrypted destination vault re-encrypts everything transactionally
        let mut dst = VaultDb::open_in_memory().unwrap();
        dst.enable_vault_lock("dst-pass").unwrap();
        let summary = dst.import_vault_json(&json).unwrap();
        assert_eq!(summary.categories, 6);
        assert_eq!(summary.notes, 4);
        assert_eq!(summary.tasks, 5);
        assert_eq!(summary.events, 1);

        let dst_notes = dst.list_notes().unwrap();
        assert!(dst_notes.iter().any(|n| n.title == "Exported"));
        let dst_tasks = dst.list_tasks().unwrap();
        assert!(dst_tasks
            .iter()
            .any(|t| t.title == "Backup Task" && t.recurrence == TaskRecurrence::Weekly));
        assert!(dst
            .list_events()
            .unwrap()
            .iter()
            .any(|event| event.title == "Backup Event" && event.remind_lead_min == 15));

        let mut legacy_json: serde_json::Value = serde_json::from_str(&json).unwrap();
        legacy_json.as_object_mut().unwrap().remove("events");
        let legacy_dst = VaultDb::open_in_memory().unwrap();
        let legacy_summary = legacy_dst
            .import_vault_json(&legacy_json.to_string())
            .unwrap();
        assert_eq!(legacy_summary.events, 0);
        assert!(legacy_dst.list_events().unwrap().is_empty());
    }

    #[test]
    fn test_event_crud_sort_and_validation() {
        let db = VaultDb::open_in_memory().unwrap();
        assert!(db.list_events().unwrap().is_empty());

        let later_id = db
            .add_event("Later meeting", "2026-12-02", "09:30", 2, 10)
            .unwrap();
        let first_id = db
            .add_event("First meeting", "2026-12-01", "14:00", 1, -1)
            .unwrap();
        let early_id = db
            .add_event("Early meeting", "2026-12-01", "08:00", 3, 30)
            .unwrap();

        let events = db.list_events().unwrap();
        assert_eq!(
            events.iter().map(|event| event.id).collect::<Vec<_>>(),
            vec![early_id, first_id, later_id]
        );
        assert_eq!(events[0].title, "Early meeting");
        assert_eq!(events[0].event_date, "2026-12-01");
        assert_eq!(events[0].event_time, "08:00");
        assert_eq!(events[0].category_id, 3);
        assert_eq!(events[0].remind_lead_min, 30);

        db.update_event(first_id, "Renamed meeting", "2026-12-03", "10:15", 2, 0)
            .unwrap();
        let updated = db
            .list_events()
            .unwrap()
            .into_iter()
            .find(|event| event.id == first_id)
            .unwrap();
        assert_eq!(updated.title, "Renamed meeting");
        assert_eq!(updated.event_date, "2026-12-03");
        assert_eq!(updated.event_time, "10:15");
        assert_eq!(updated.remind_lead_min, 0);

        assert!(matches!(
            db.add_event("   ", "2026-12-01", "09:00", 1, -1),
            Err(VaultError::InvalidInput(_))
        ));
        assert!(matches!(
            db.add_event("Bad date", "2026-02-30", "09:00", 1, -1),
            Err(VaultError::InvalidInput(_))
        ));
        assert!(matches!(
            db.add_event("Bad time", "2026-12-01", "25:00", 1, -1),
            Err(VaultError::InvalidInput(_))
        ));
        assert!(matches!(
            db.update_event(999_999, "Missing", "2026-12-01", "09:00", 1, -1),
            Err(VaultError::NotFound(_))
        ));
    }

    #[test]
    fn test_event_soft_delete_restore_and_purge() {
        let db = VaultDb::open_in_memory().unwrap();
        let id = db
            .add_event("Delete me", "2026-12-04", "11:00", 1, 10)
            .unwrap();

        db.delete_event(id).unwrap();
        assert!(db.list_events().unwrap().is_empty());
        assert_eq!(db.list_deleted_events().unwrap().len(), 1);
        assert!(matches!(
            db.update_event(id, "Nope", "2026-12-04", "11:00", 1, -1),
            Err(VaultError::NotFound(_))
        ));

        db.restore_event(id).unwrap();
        assert_eq!(db.list_events().unwrap().len(), 1);
        assert!(db.list_deleted_events().unwrap().is_empty());

        db.delete_event(id).unwrap();
        db.purge_event(id).unwrap();
        assert!(db.list_deleted_events().unwrap().is_empty());
        assert!(matches!(db.purge_event(id), Err(VaultError::NotFound(_))));
    }

    #[test]
    fn test_v4_migration_adds_events_and_moves_settings_tab() {
        let path = temp_db_path("migrate_events");
        {
            let db = VaultDb::open(&path).unwrap();
            db.set_setting("ui.active_tab", "2").unwrap();
            db.conn
                .execute_batch("DROP TABLE IF EXISTS events; PRAGMA user_version = 4;")
                .unwrap();
        }

        let db = VaultDb::open(&path).unwrap();
        assert_eq!(db.schema_version().unwrap(), LATEST_SCHEMA_VERSION);
        assert!(db.list_events().unwrap().is_empty());
        assert_eq!(
            db.get_setting("ui.active_tab").unwrap().as_deref(),
            Some("3")
        );
        drop(db);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("db-wal"));
        let _ = std::fs::remove_file(path.with_extension("db-shm"));
    }

    #[test]
    fn test_days_recurrence_aligns_mismatched_due_date_on_add_and_update() {
        let db = VaultDb::open_in_memory().unwrap();
        // 2026-11-28 ist Samstag; nur Mittwoch (Maske 4) ausgewählt -> muss auf Mi 02.12. landen.
        let id = db
            .add_task_full(
                "Musik",
                Priority::Medium,
                "2026-11-28",
                1,
                "2026-11-28",
                "09:00",
                10,
                TaskRecurrence::Days,
                0b000_0100,
                false,
            )
            .unwrap();
        let added = db
            .list_tasks()
            .unwrap()
            .into_iter()
            .find(|t| t.id == id)
            .unwrap();
        assert_eq!(added.due_date, "2026-12-02");
        assert_eq!(added.due_label, "2026-12-02");

        // Update auf nur Montag (Maske 1) bei Datum Sa 28.11. -> muss auf Mo 30.11. landen.
        db.update_task(
            id,
            "Musik Mo",
            Priority::Medium,
            "2026-11-28",
            1,
            "2026-11-28",
            "10:00",
            10,
            TaskRecurrence::Days,
            0b000_0001,
            false,
        )
        .unwrap();
        let updated = db
            .list_tasks()
            .unwrap()
            .into_iter()
            .find(|t| t.id == id)
            .unwrap();
        assert_eq!(updated.due_date, "2026-11-30");
        assert_eq!(updated.due_label, "2026-11-30");
    }

    #[test]
    fn test_advance_past_recurring_tasks_and_overdue_completion() {
        let db = VaultDb::open_in_memory().unwrap();
        let abend = db
            .add_task_full(
                "Abendrunde",
                Priority::Medium,
                "2026-11-24",
                1,
                "2026-11-24",
                "17:30",
                10,
                TaskRecurrence::Days,
                0b000_0111, // Mo, Di, Mi
                false,
            )
            .unwrap();
        let mittag = db
            .add_task_full(
                "Mittagessen",
                Priority::Medium,
                "2026-11-26",
                1,
                "2026-11-26",
                "11:30",
                10,
                TaskRecurrence::Days,
                123, // Mo, Di, Do, Fr, Sa, So
                false,
            )
            .unwrap();
        let fruehstueck = db
            .add_task_full(
                "Frühstück",
                Priority::Medium,
                "2026-11-25",
                1,
                "2026-11-25",
                "07:30",
                10,
                TaskRecurrence::Daily,
                0,
                false,
            )
            .unwrap();
        let einmalig = db
            .add_task_full(
                "Einmalig überfällig",
                Priority::Medium,
                "2026-11-24",
                1,
                "2026-11-24",
                "10:00",
                -1,
                TaskRecurrence::None,
                0,
                false,
            )
            .unwrap();

        let advanced = db
            .advance_past_recurring_tasks((2026, 11, 28, 10, 39))
            .unwrap();
        assert_eq!(advanced, 3);

        let tasks = db.list_tasks().unwrap();
        let find = |id| tasks.iter().find(|t| t.id == id).unwrap().due_date.clone();
        assert_eq!(find(abend), "2026-11-30");
        assert_eq!(find(mittag), "2026-11-28");
        assert_eq!(find(fruehstueck), "2026-11-29");
        assert_eq!(find(einmalig), "2026-11-24");

        // Überfällige wiederkehrende Aufgabe abhaken springt strikt über heute hinaus.
        let musik = db
            .add_task_full(
                "Musik",
                Priority::Medium,
                "2026-11-25",
                1,
                "2026-11-25",
                "09:00",
                10,
                TaskRecurrence::Days,
                0b000_0100, // Mi
                false,
            )
            .unwrap();
        let (done, next_id) = db
            .complete_task_and_recur_from_date(musik, "2026-11-28")
            .unwrap();
        assert!(done);
        let next = db
            .list_tasks()
            .unwrap()
            .into_iter()
            .find(|t| t.id == next_id.unwrap())
            .unwrap();
        assert_eq!(next.due_date, "2026-12-02");
    }
}
