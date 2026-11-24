use crate::calendar;
use crate::crypto::{CryptoError, VaultCrypto};
use crate::models::{
    AppSettings, Category, EventItem, ImportSummary, Note, PendingReminder, Priority, TaskItem,
    TaskRecurrence, VaultBackup,
};
use crate::vault::{extract_tags, extract_wikilinks, find_backlinks};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashSet;
use std::fmt;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

const LATEST_SCHEMA_VERSION: i64 = 5;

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

        Ok(())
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
            if VaultCrypto::is_encrypted(&title) || VaultCrypto::is_encrypted(&content) {
                continue;
            }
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
                let starter_tasks = [
                    ("Finish weekly plan & review open items", 0, 2, "Today", 2),
                    ("Organize notes with custom tags", 0, 1, "Tomorrow", 1),
                    ("Pick a custom theme & accent color", 0, 0, "This Week", 4),
                    ("Set up VaultNotes workspace", 1, 1, "Done", 1),
                ];
                for (title, done, prio, due, cat) in starter_tasks {
                    tx.execute(
                        "INSERT INTO tasks (title, is_done, priority, due_label, category_id, updated_ts)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        params![title, done, prio, due, cat, now],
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
            None => {
                if VaultCrypto::is_encrypted(val) {
                    Err(VaultError::VaultLocked)
                } else {
                    Ok(val.to_string())
                }
            }
        }
    }

    /// Enables vault encryption with `passphrase`, encrypting all existing notes and tasks transactionally
    /// and purging plaintext FTS5/link side-tables.
    pub fn enable_vault_lock(&mut self, passphrase: &str) -> Result<()> {
        if passphrase.is_empty() {
            return Err(VaultError::InvalidInput(
                "Passphrase cannot be empty".to_string(),
            ));
        }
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
            return Ok(());
        }
        let crypto = VaultCrypto::verify_passphrase_b64(passphrase, &salt_b64, &verifier)?;
        self.crypto = Some(crypto);
        Ok(())
    }

    /// Re-encrypts all notes and tasks from `old_passphrase` to `new_passphrase` inside a single transaction.
    pub fn change_vault_passphrase(
        &mut self,
        old_passphrase: &str,
        new_passphrase: &str,
    ) -> Result<()> {
        if new_passphrase.is_empty() {
            return Err(VaultError::InvalidInput(
                "New passphrase cannot be empty".to_string(),
            ));
        }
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
                due_label.trim(),
                category_id,
                due_date.trim(),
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
                due_label.trim(),
                category_id,
                due_date.trim(),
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
            let base_date = if calendar::parse_date_ymd(&due_date).is_some() {
                due_date.as_str()
            } else {
                fallback_today_ymd
            };
            if let Some(next_date) = calendar::next_occurrence(base_date, recurrence, recur_days) {
                let next_due_label = next_date.clone();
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
                        due_time,
                        remind_lead_min,
                        recurrence.as_db_str(),
                        recur_days,
                        is_alarm,
                        now
                    ],
                )?;
                next_id = Some(tx.last_insert_rowid());
            }
        }

        tx.commit()?;
        Ok((new_done, next_id))
    }

    /// Lists all active open tasks that have a valid scheduled date/time and active reminder (`remind_lead_min >= 0`)
    /// for startup / reboot alarm rescheduling.
    pub fn list_pending_reminders(&self) -> Result<Vec<PendingReminder>> {
        self.ensure_unlocked()?;
        let mut stmt = self.conn.prepare(
            "SELECT id, title, priority, due_date, due_time, remind_lead_min, recurrence, is_alarm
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
            ))
        })?;
        let mut pending = Vec::new();
        for row in raw_rows {
            let (task_id, raw_title, prio, due_date, due_time, lead, rec_str, alarm) = row?;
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
        if calendar::parse_date_ymd(event_date).is_none() {
            return Err(VaultError::InvalidInput(
                "Event date must use YYYY-MM-DD".to_string(),
            ));
        }
        if calendar::parse_time_hm(event_time).is_none() {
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
        Ok(serde_json::to_string_pretty(&backup)?)
    }

    /// Transactionally restores categories, notes, tasks, and settings from a JSON backup exported by
    /// `export_vault_json()`. Re-encrypts restored data if vault lock is active, and rebuilds FTS5/link indexes.
    pub fn import_vault_json(&self, json: &str) -> Result<ImportSummary> {
        self.ensure_unlocked()?;
        let backup: VaultBackup = serde_json::from_str(json)?;
        if backup.version == 0 {
            return Err(VaultError::InvalidInput(
                "Unsupported backup version 0".to_string(),
            ));
        }

        let tx = self.conn.unchecked_transaction()?;

        tx.execute("DELETE FROM note_links", [])?;
        tx.execute("DELETE FROM notes_fts", [])?;
        tx.execute("DELETE FROM notes", [])?;
        tx.execute("DELETE FROM tasks", [])?;
        tx.execute("DELETE FROM events", [])?;
        tx.execute("DELETE FROM categories", [])?;

        let mut seen_cat_ids = HashSet::new();
        let mut seen_cat_names = HashSet::new();
        let mut imported_cats = 0usize;

        // Ensure category id=1 exists first (or restore it from backup)
        for cat in &backup.categories {
            if seen_cat_ids.insert(cat.id) && seen_cat_names.insert(cat.name.trim().to_lowercase())
            {
                tx.execute(
                    "INSERT INTO categories (id, name, color_hex) VALUES (?1, ?2, ?3)",
                    params![cat.id, cat.name.trim(), cat.color_hex.trim()],
                )?;
                imported_cats += 1;
            }
        }
        if !seen_cat_ids.contains(&1) {
            let fallback_name = if seen_cat_names.contains("general") {
                "General (Default)"
            } else {
                "General"
            };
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
        for task in &backup.tasks {
            let cat_id = if seen_cat_ids.contains(&task.category_id) {
                task.category_id
            } else {
                1
            };
            let stored_title = self.encrypt_field(&task.title)?;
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
                    task.due_date,
                    task.due_time,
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

        tx.commit()?;
        Ok(ImportSummary {
            categories: imported_cats,
            notes: imported_notes,
            tasks: imported_tasks,
            events: imported_events,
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
        std::env::temp_dir().join(format!("vaultnotes_test_{label}_{pid}_{n}.db"))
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

        // Recurrence without explicit due_date uses fallback_today_ymd
        let daily_id = db
            .add_task_full(
                "Daily standup",
                Priority::Medium,
                "Today",
                1,
                "",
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
        assert_eq!(db.schema_version().unwrap(), 5);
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
}
