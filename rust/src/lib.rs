pub mod android_bridge;
pub mod calendar;
pub mod crypto;
pub mod db;
pub mod models;
pub mod vault;

use crate::crypto::CryptoError;
use crate::db::{VaultDb, VaultError, KV_TASK_CATEGORY_ID, KV_TASK_FILTER};
use crate::models::{
    parse_hex_color, AppSettings, BlockKind, Category, EventItem, ImportSummary, MarkdownBlock,
    Note, Priority, TaskFilter, TaskItem, TaskRecurrence, TextSegment,
};
use crate::vault::{
    append_markdown_snippet, count_markdown_checkboxes, extract_markdown_todos, extract_tags,
    extract_wikilinks, filter_notes, filter_tasks, has_meaningful_body_for_reading,
    make_note_snippet, parse_markdown_blocks, toggle_markdown_checkbox,
};
use slint::{Color, ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use zeroize::Zeroizing;

slint::include_modules!();

const SWATCH_HEXES: [&str; 6] = [
    "#9B7EDE", // Obsidian Violet
    "#3B82F6", // Ocean Blue
    "#10B981", // Emerald
    "#F59E0B", // Amber
    "#EC4899", // Rose
    "#06B6D4", // Cyan
];

const KV_ACTIVE_TAB: &str = "ui.active_tab";
const KV_COMPACT_NOTES: &str = "ui.compact_notes";
const KV_NOTE_SORT_ALPHA: &str = "ui.note_sort_alpha";
const KV_LANGUAGE_EXPLICIT: &str = "ui.language_explicit";

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(1)
}

fn format_event_date_label(date: &str, is_de: bool) -> String {
    if let Some((y, m, d)) = calendar::parse_date_ymd(date) {
        calendar::format_date_with_weekday(y, m, d, is_de)
    } else {
        date.to_string()
    }
}

fn shift_event_date(date: &str, delta_days: i32) -> String {
    let Some((year, month, day)) = calendar::parse_date_ymd(date) else {
        return date.to_string();
    };
    let (year, month, day) = calendar::add_days(year, month, day, delta_days);
    format!("{year:04}-{month:02}-{day:02}")
}

fn shift_event_time(time: &str, delta_minutes: i32) -> String {
    let Some((hour, minute)) = calendar::parse_time_hm(time) else {
        return time.to_string();
    };
    let (_, _, _, hour, minute) = calendar::add_minutes(2026, 1, 1, hour, minute, delta_minutes);
    format!("{hour:02}:{minute:02}")
}

fn color_from_hex(hex: &str) -> Color {
    let (r, g, b) = parse_hex_color(hex);
    Color::from_rgb_u8(r, g, b)
}

fn localize_due_label(val: &str, is_de: bool) -> String {
    if !is_de {
        return val.to_string();
    }
    match val {
        "Today" => "Heute".to_string(),
        "Tomorrow" => "Morgen".to_string(),
        "This Week" => "Diese Woche".to_string(),
        "Done" => "Erledigt".to_string(),
        other => other.to_string(),
    }
}

fn localize_category_name(name: &str, is_de: bool) -> String {
    if !is_de {
        return name.to_string();
    }
    match name {
        "General" => "Allgemein".to_string(),
        "Work" => "Arbeit".to_string(),
        "Ideas" => "Ideen".to_string(),
        "Personal" => "Privat".to_string(),
        "Projects" => "Projekte".to_string(),
        other => other.to_string(),
    }
}

fn localize_vault_name(name: &str, is_de: bool) -> String {
    if is_de && name == "My Vault" {
        "Mein Notizbuch".to_string()
    } else if !is_de && name == "Mein Notizbuch" {
        "My Vault".to_string()
    } else {
        name.to_string()
    }
}

fn format_vault_error(err: &VaultError, is_de: bool) -> String {
    match err {
        VaultError::VaultLocked => {
            if is_de {
                "Tresor ist gesperrt — bitte zuerst entsperren".to_string()
            } else {
                "Vault is locked — please unlock first".to_string()
            }
        }
        VaultError::Crypto(CryptoError::InvalidPassphrase) => {
            if is_de {
                "Falsches Passwort".to_string()
            } else {
                "Incorrect passphrase".to_string()
            }
        }
        VaultError::Crypto(ce) => {
            if is_de {
                format!("Verschlüsselungsfehler: {ce}")
            } else {
                format!("Encryption error: {ce}")
            }
        }
        VaultError::NotFound(_) => {
            if is_de {
                "Eintrag nicht gefunden".to_string()
            } else {
                "Item not found".to_string()
            }
        }
        VaultError::Json(_) => {
            if is_de {
                "Ungültiges Backup-JSON-Format".to_string()
            } else {
                "Invalid backup JSON format".to_string()
            }
        }
        VaultError::InvalidInput(msg) => {
            if is_de {
                format!("Ungültige Eingabe: {msg}")
            } else {
                format!("Invalid input: {msg}")
            }
        }
        VaultError::Sql(e) => {
            if is_de {
                format!("Datenbankfehler: {e}")
            } else {
                format!("Database error: {e}")
            }
        }
    }
}

fn db_unavailable_msg(is_de: bool) -> String {
    if is_de {
        "Datenbank nicht verfügbar".to_string()
    } else {
        "Database unavailable".to_string()
    }
}

fn reminder_not_scheduled_msg(is_de: bool) -> String {
    if is_de {
        "Aufgabe gespeichert — Erinnerung konnte nicht geplant werden (Zeit liegt in der Vergangenheit oder Berechtigung fehlt)".to_string()
    } else {
        "Task saved — reminder could not be scheduled (time in the past or permission missing)"
            .to_string()
    }
}

fn event_reminder_not_scheduled_msg(is_de: bool) -> String {
    if is_de {
        "Termin gespeichert — Erinnerung konnte nicht geplant werden (Zeit liegt in der Vergangenheit oder Berechtigung fehlt)".to_string()
    } else {
        "Event saved — reminder could not be scheduled (time in the past or permission missing)"
            .to_string()
    }
}

fn blocks_to_preview_data(blocks: &[MarkdownBlock]) -> Vec<MarkdownBlockData> {
    blocks
        .iter()
        .map(|block| {
            let (kind, level, checked, line_idx, fallback_text, code_lang) = match &block.kind {
                BlockKind::Paragraph { text } => (0, 0, false, -1, text.as_str(), ""),
                BlockKind::Heading { level, text } => {
                    (1, (*level as i32).clamp(1, 3), false, -1, text.as_str(), "")
                }
                BlockKind::Bullet { text } => (2, 0, false, -1, text.as_str(), ""),
                BlockKind::Numbered { number, text } => {
                    (3, *number as i32, false, -1, text.as_str(), "")
                }
                BlockKind::Checkbox {
                    line_idx,
                    checked,
                    text,
                } => (4, 0, *checked, *line_idx as i32, text.as_str(), ""),
                BlockKind::Quote { text } => (5, 0, false, -1, text.as_str(), ""),
                BlockKind::Code { language, code } => {
                    (6, 0, false, -1, code.as_str(), language.trim())
                }
                BlockKind::Divider => (7, 0, false, -1, "", ""),
            };

            let display_text = if matches!(block.kind, BlockKind::Code { .. } | BlockKind::Divider)
                || block.segments.is_empty()
            {
                fallback_text.to_string()
            } else {
                let mut out = String::new();
                for seg in &block.segments {
                    match seg {
                        TextSegment::Plain(p) => out.push_str(p),
                        TextSegment::WikiLink { display, .. } => out.push_str(display),
                    }
                }
                out
            };

            let links: Vec<SharedString> = block
                .wikilinks()
                .into_iter()
                .map(SharedString::from)
                .collect();

            MarkdownBlockData {
                kind,
                level,
                text: SharedString::from(display_text),
                checked,
                line_idx,
                links: ModelRc::new(VecModel::from(links)),
                code_lang: SharedString::from(code_lang),
            }
        })
        .collect()
}

fn compute_outgoing_links(notes: &[Note], content: &str) -> Vec<(String, bool, i32)> {
    extract_wikilinks(content)
        .into_iter()
        .map(|link_title| {
            let link_lower = link_title.to_lowercase();
            let target = notes.iter().find(|n| n.title.to_lowercase() == link_lower);
            (
                link_title,
                target.is_some(),
                target.map(|n| n.id as i32).unwrap_or(-1),
            )
        })
        .collect()
}

fn collect_note_tags(explicit_tags: &[String], content: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for t in explicit_tags
        .iter()
        .cloned()
        .chain(extract_tags(content).into_iter())
    {
        let clean = t.trim().trim_start_matches('#');
        if !clean.is_empty() && seen.insert(clean.to_lowercase()) {
            out.push(clean.to_string());
        }
    }
    out
}

fn extract_shared_note_title(shared: &str, is_de: bool) -> String {
    for raw_line in shared.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
        if (1..=6).contains(&hashes) {
            let after = trimmed[hashes..].trim();
            if !after.is_empty() {
                return after.chars().take(80).collect();
            }
        }
        let preview: String = trimmed.chars().take(48).collect();
        if !preview.is_empty() {
            return preview;
        }
    }
    if is_de {
        "Geteilte Notiz".to_string()
    } else {
        "Shared Note".to_string()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ToastRequest {
    text: String,
    is_error: bool,
    action_label: String,
    seq: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum UndoAction {
    RestoreNote(i64),
    RestoreTask(i64),
    RestoreTasks(Vec<i64>),
    RestoreEvent(i64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CalendarTarget {
    QuickAdd,
    TaskEdit,
}

#[derive(Debug, Clone)]
struct QuickSchedule {
    year: i32,
    month: i32,
    day: i32,
    hour: i32,
    minute: i32,
    lead_min: i32,
}

#[derive(Debug, Clone)]
struct CalendarSnapshot {
    target: CalendarTarget,
    cal_view_year: i32,
    cal_view_month: i32,
    cal_sel_year: i32,
    cal_sel_month: i32,
    cal_sel_day: i32,
    cal_hour: i32,
    cal_minute: i32,
    cal_lead_min: i32,
    cal_selection_cleared: bool,
    quick_schedule: Option<QuickSchedule>,
    task_edit_due_date: String,
    task_edit_due_time: String,
    task_edit_due_label_raw: String,
    task_edit_due_label_display: String,
    task_edit_lead_min: i32,
    task_edit_is_alarm: bool,
}

#[derive(Debug, Clone)]
struct CalendarUiSnapshot {
    month_label: String,
    days: Vec<calendar::CalCell>,
    cal_hour: i32,
    cal_minute: i32,
    cal_lead_min: i32,
    new_task_has_schedule: bool,
    new_task_schedule_label: String,
}

#[derive(Debug, Clone)]
struct CategoryUiSnapshot {
    id: i32,
    name: String,
    color: Color,
    color_hex: String,
    note_count: i32,
}

#[derive(Debug, Clone)]
struct NoteCardUiSnapshot {
    id: i32,
    title: String,
    snippet: String,
    category_name: String,
    category_color: Color,
    pinned: bool,
    links_count: i32,
    todo_done: i32,
    todo_total: i32,
    updated_at: String,
    tags: Vec<String>,
    extra_tags_count: i32,
}

#[derive(Debug, Clone)]
struct TaskRowUiSnapshot {
    id: i32,
    title: String,
    is_done: bool,
    priority: i32,
    priority_label: String,
    due_label: String,
    category_name: String,
    category_color: Color,
    reminder_label: String,
    is_overdue: bool,
    recurrence_label: String,
}

#[derive(Debug, Clone)]
struct AgendaTaskUiSnapshot {
    id: i32,
    title: String,
    due_label: String,
    is_overdue: bool,
}

#[derive(Debug, Clone)]
struct AgendaEventUiSnapshot {
    id: i32,
    title: String,
    time: String,
    category_color: Color,
}

#[derive(Debug, Clone)]
struct EventDayUiSnapshot {
    day: i32,
    in_month: bool,
    is_today: bool,
    is_selected: bool,
    event_count: i32,
}

#[derive(Debug, Clone)]
struct EventRowUiSnapshot {
    id: i32,
    title: String,
    time: String,
    category_name: String,
    category_color: Color,
    reminder_label: String,
}

#[derive(Debug, Clone)]
struct EventUiSnapshot {
    month_label: String,
    days: Vec<EventDayUiSnapshot>,
    selected_date_label: String,
    selected_events: Vec<EventRowUiSnapshot>,
    month_event_count: i32,
    today_event_count: i32,
    is_today_selected: bool,
}

#[derive(Debug, Clone)]
struct UiSnapshot {
    dark_mode: bool,
    accent_index: i32,
    font_scale_index: i32,
    language_index: i32,
    vault_name: String,
    categories: Vec<CategoryUiSnapshot>,
    note_sort_alpha: bool,
    visible_notes_count: i32,
    total_notes_count: i32,
    pinned_notes: Vec<NoteCardUiSnapshot>,
    other_notes: Vec<NoteCardUiSnapshot>,
    editor_category_name: String,
    editor_category_color: Color,
    open_tasks_count: i32,
    filtered_open_tasks_count: i32,
    high_tasks_count: i32,
    done_tasks_count: i32,
    completion_percent: i32,
    selected_task_category_name: String,
    selected_task_category_color: Color,
    tasks: Vec<TaskRowUiSnapshot>,
    agenda_tasks: Vec<AgendaTaskUiSnapshot>,
    agenda_events: Vec<AgendaEventUiSnapshot>,
    events: EventUiSnapshot,
    trash_count: i32,
    vault_lock_enabled: bool,
    vault_locked: bool,
    calendar: CalendarUiSnapshot,
}

#[derive(Debug, Clone)]
struct EditorLinksSnapshot {
    outgoing: Vec<(String, bool, i32)>,
    backlinks: Vec<(String, i32)>,
    tags: Vec<String>,
}

#[derive(Debug, Clone)]
struct OpenEditorSnapshot {
    note_id: i32,
    title: String,
    content: String,
    category_id: i32,
    category_name: String,
    category_color: Color,
    pinned: bool,
    links: EditorLinksSnapshot,
    can_navigate_back: bool,
    start_in_preview: bool,
    preview_blocks: Vec<MarkdownBlockData>,
}

#[derive(Debug, Clone)]
struct TaskEditSnapshot {
    id: i32,
    title: String,
    priority: i32,
    category_idx: i32,
    due_label: String,
    recurrence: i32,
    recur_days: i32,
    lead_min: i32,
    is_alarm: bool,
}

#[derive(Debug, Clone)]
struct EventEditSnapshot {
    id: i32,
    title: String,
    category_id: i32,
    category_name: String,
    category_color: Color,
    event_date: String,
    event_date_label: String,
    event_time: String,
    remind_lead_min: i32,
}

#[derive(Debug, Clone)]
struct TrashItemSnapshot {
    id: i32,
    is_note: bool,
    is_event: bool,
    title: String,
    subtitle: String,
    category_color: Color,
    deleted_label: String,
}

#[derive(Debug, Clone)]
struct TrashUiSnapshot {
    items: Vec<TrashItemSnapshot>,
    count: i32,
}

struct ImportWorkerResult {
    db: VaultDb,
    result: Result<ImportSummary, VaultError>,
}

struct AppState {
    db: Option<VaultDb>,
    categories: Vec<Category>,
    notes: Vec<Note>,
    tasks: Vec<TaskItem>,
    events: Vec<EventItem>,
    deleted_notes_count: usize,
    deleted_tasks_count: usize,
    deleted_events_count: usize,
    settings: AppSettings,

    vault_lock_enabled: bool,
    vault_locked: bool,

    note_search: String,
    selected_note_category: i64,
    note_sort_alpha: bool,
    task_filter: TaskFilter,
    selected_task_category: i64,
    task_search: String,

    event_view_year: i32,
    event_view_month: i32,
    event_selected_year: i32,
    event_selected_month: i32,
    event_selected_day: i32,

    active_tab: i32,
    compact_notes: bool,

    editing_note_id: Option<i64>,
    editor_dirty: bool,
    editor_edit_seq: u64,
    note_nav_stack: Vec<i64>,

    // Task edit modal backing fields
    task_edit_id: Option<i64>,
    task_edit_due_date: String,
    task_edit_due_time: String,
    task_edit_due_label_raw: String,

    // Calendar & reminder picker state (shared by QuickAdd & TaskEdit)
    cal_view_year: i32,
    cal_view_month: i32,
    cal_sel_year: i32,
    cal_sel_month: i32,
    cal_sel_day: i32,
    cal_hour: i32,
    cal_minute: i32,
    cal_lead_min: i32,
    cal_selection_cleared: bool,
    quick_schedule: Option<QuickSchedule>,
    cal_target: CalendarTarget,
    cal_snapshot: Option<CalendarSnapshot>,

    // Undo / toast state
    pending_undo: Option<UndoAction>,
    toast_seq: u64,

    // SAF async operation tracking & cached Android poll state
    saf_export_pending: bool,
    saf_import_pending: bool,
    pending_import_json: Option<Zeroizing<String>>,
    import_in_progress: bool,
    import_worker_rx: Option<mpsc::Receiver<ImportWorkerResult>>,
    last_insets: Option<(i32, i32, i32)>,
    last_perms: Option<(bool, bool, bool)>,
    last_checked_ymd: (i32, i32, i32),
    day_check_ticks: u32,
}

impl AppState {
    fn new(db: Option<VaultDb>) -> Self {
        let (y, m, d, h, min) = android_bridge::get_local_date_time();
        let (ny, nm, nd, nh, nmin) = calendar::add_minutes(y, m, d, h, min, 30);
        Self {
            db,
            categories: Vec::new(),
            notes: Vec::new(),
            tasks: Vec::new(),
            events: Vec::new(),
            deleted_notes_count: 0,
            deleted_tasks_count: 0,
            deleted_events_count: 0,
            settings: AppSettings::default(),
            vault_lock_enabled: false,
            vault_locked: false,
            note_search: String::new(),
            selected_note_category: 0,
            note_sort_alpha: false,
            task_filter: TaskFilter::Open,
            selected_task_category: 0,
            task_search: String::new(),
            event_view_year: y,
            event_view_month: m,
            event_selected_year: y,
            event_selected_month: m,
            event_selected_day: d,
            active_tab: 0,
            compact_notes: false,
            editing_note_id: None,
            editor_dirty: false,
            editor_edit_seq: 0,
            note_nav_stack: Vec::new(),
            task_edit_id: None,
            task_edit_due_date: String::new(),
            task_edit_due_time: String::new(),
            task_edit_due_label_raw: String::new(),
            cal_view_year: ny,
            cal_view_month: nm,
            cal_sel_year: ny,
            cal_sel_month: nm,
            cal_sel_day: nd,
            cal_hour: nh,
            cal_minute: nmin,
            cal_lead_min: 10,
            cal_selection_cleared: false,
            quick_schedule: None,
            cal_target: CalendarTarget::QuickAdd,
            cal_snapshot: None,
            pending_undo: None,
            toast_seq: 0,
            saf_export_pending: false,
            saf_import_pending: false,
            pending_import_json: None,
            import_in_progress: false,
            import_worker_rx: None,
            last_insets: None,
            last_perms: None,
            last_checked_ymd: (y, m, d),
            day_check_ticks: 0,
        }
    }

    fn is_de(&self) -> bool {
        self.settings.language_index == 1
    }

    fn make_toast(
        &mut self,
        text: impl Into<String>,
        is_error: bool,
        action_label: impl Into<String>,
    ) -> ToastRequest {
        self.toast_seq = self.toast_seq.wrapping_add(1);
        ToastRequest {
            text: text.into(),
            is_error,
            action_label: action_label.into(),
            seq: self.toast_seq,
        }
    }

    fn make_err_toast(&mut self, err: &VaultError) -> ToastRequest {
        let msg = format_vault_error(err, self.is_de());
        self.make_toast(msg, true, "")
    }

    fn category_meta(&self, cat_id: i64) -> (String, Color) {
        if let Some(c) = self.categories.iter().find(|c| c.id == cat_id) {
            (
                localize_category_name(&c.name, self.is_de()),
                color_from_hex(&c.color_hex),
            )
        } else {
            let fallback = if self.is_de() { "Allgemein" } else { "General" };
            (fallback.to_string(), color_from_hex("#9B7EDE"))
        }
    }

    fn load_startup_state(&mut self) -> Result<(), String> {
        let Some(ref db) = self.db else {
            return Ok(());
        };

        if drain_pending_reminder_cancellations(db, 500, 1) > 0 {
            log::warn!("Some stale reminder cancellations will be retried on a later start");
        }

        if let Ok(settings) = db.load_settings() {
            self.settings = settings;
        }

        // Follow the system language until the user picks one explicitly in Settings.
        let explicit_lang = db.get_setting(KV_LANGUAGE_EXPLICIT).ok().flatten();
        if explicit_lang.as_deref() != Some("1") {
            if let Some(sys_lang) = android_bridge::get_system_language() {
                let wanted = if sys_lang.eq_ignore_ascii_case("de") {
                    1
                } else {
                    0
                };
                if self.settings.language_index != wanted {
                    self.settings.language_index = wanted;
                    if let Err(e) = db.save_settings(&self.settings) {
                        log::warn!("Failed to persist auto-detected language: {e}");
                    }
                }
            }
        }

        let is_de = self.is_de();

        let lock_enabled = db
            .has_vault_lock()
            .map_err(|e| format_vault_error(&e, is_de))?;
        self.vault_lock_enabled = lock_enabled;
        self.vault_locked = lock_enabled;

        self.load_ui_prefs_from_db();

        if !lock_enabled {
            let now = android_bridge::get_local_date_time();
            self.last_checked_ymd = (now.0, now.1, now.2);
            if let Some(ref db) = self.db {
                if let Err(e) = db.advance_past_recurring_tasks(now) {
                    log::warn!("Failed to advance past recurring tasks at startup: {e}");
                }
            }
            self.reload_all()?;
        } else {
            self.clear_decrypted_memory();
        }
        Ok(())
    }

    fn load_ui_prefs_from_db(&mut self) {
        let Some(ref db) = self.db else {
            return;
        };
        if let Ok(Some(v)) = db.get_setting(KV_ACTIVE_TAB) {
            if let Ok(tab) = v.parse::<i32>() {
                self.active_tab = tab.clamp(0, 3);
            }
        }
        if let Ok(Some(v)) = db.get_setting(KV_COMPACT_NOTES) {
            self.compact_notes = v == "1" || v.eq_ignore_ascii_case("true");
        }
        if let Ok(Some(v)) = db.get_setting(KV_NOTE_SORT_ALPHA) {
            self.note_sort_alpha = v == "1" || v.eq_ignore_ascii_case("true");
        }
        if let Ok(Some(v)) = db.get_setting(KV_TASK_FILTER) {
            if let Ok(f) = v.parse::<i32>() {
                self.task_filter = TaskFilter::from_i32(f);
            }
        }
        if let Ok(Some(v)) = db.get_setting(KV_TASK_CATEGORY_ID) {
            if let Ok(cid) = v.parse::<i64>() {
                self.selected_task_category = cid.max(0);
            }
        }
    }

    fn prepare_for_vault_replacement(&mut self) {
        self.editing_note_id = None;
        self.editor_dirty = false;
        self.editor_edit_seq = self.editor_edit_seq.wrapping_add(1);
        self.note_nav_stack.clear();
        self.task_edit_id = None;
        self.task_edit_due_date.clear();
        self.task_edit_due_time.clear();
        self.task_edit_due_label_raw.clear();
        self.quick_schedule = None;
        self.cal_snapshot = None;
        self.pending_undo = None;
    }

    fn clear_decrypted_memory(&mut self) {
        self.notes.clear();
        self.tasks.clear();
        self.events.clear();
        self.categories.clear();
        self.deleted_notes_count = 0;
        self.deleted_tasks_count = 0;
        self.deleted_events_count = 0;
        self.prepare_for_vault_replacement();
        self.pending_import_json = None;
    }

    fn stage_vault_import(&mut self, json: String) -> Result<ImportSummary, VaultError> {
        self.pending_import_json = None;
        let db = self
            .db
            .as_ref()
            .ok_or_else(|| VaultError::InvalidInput("Database unavailable".to_string()))?;
        let summary = db.preview_vault_json(&json)?;
        self.pending_import_json = Some(Zeroizing::new(json));
        Ok(summary)
    }

    fn take_pending_import(&mut self) -> Option<Zeroizing<String>> {
        self.pending_import_json.take()
    }

    fn cancel_pending_import(&mut self) {
        self.pending_import_json = None;
    }

    #[cfg(test)]
    fn confirm_pending_import(&mut self) -> Result<ImportSummary, VaultError> {
        let json = self.take_pending_import().ok_or_else(|| {
            VaultError::InvalidInput("No backup is awaiting confirmation".to_string())
        })?;
        let db = self
            .db
            .as_ref()
            .ok_or_else(|| VaultError::InvalidInput("Database unavailable".to_string()))?;
        let summary = perform_vault_import(db, &json)?;
        self.clear_decrypted_memory();
        self.note_search.clear();
        self.selected_note_category = 0;
        self.task_filter = TaskFilter::Open;
        self.selected_task_category = 0;
        self.task_search.clear();
        Ok(summary)
    }

    fn start_pending_import_worker(&mut self) -> Result<(), VaultError> {
        if self.import_in_progress {
            return Err(VaultError::InvalidInput(
                "A backup import is already running".to_string(),
            ));
        }
        let json = self.take_pending_import().ok_or_else(|| {
            VaultError::InvalidInput("No backup is awaiting confirmation".to_string())
        })?;
        let Some(db) = self.db.take() else {
            self.pending_import_json = Some(json);
            return Err(VaultError::InvalidInput("Database unavailable".to_string()));
        };
        let (tx, rx) = mpsc::channel();
        let payload = Arc::new(Mutex::new(Some((db, json))));
        let worker_payload = payload.clone();
        let worker = thread::Builder::new()
            .name("vaultnotes-import".to_string())
            .spawn(move || {
                let (db, json) = worker_payload
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take()
                    .expect("import payload missing");
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    perform_vault_import(&db, &json)
                }))
                .unwrap_or_else(|_| {
                    Err(VaultError::InvalidInput(
                        "Backup import worker stopped unexpectedly".to_string(),
                    ))
                });
                let _ = tx.send(ImportWorkerResult { db, result });
            });
        let worker = match worker {
            Ok(worker) => worker,
            Err(err) => {
                if let Some((db, json)) = payload
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take()
                {
                    self.db = Some(db);
                    self.pending_import_json = Some(json);
                }
                return Err(VaultError::InvalidInput(format!(
                    "Could not start backup import: {err}"
                )));
            }
        };
        drop(worker);
        self.clear_decrypted_memory();
        self.import_in_progress = true;
        self.import_worker_rx = Some(rx);
        Ok(())
    }

    fn poll_import_worker(&mut self) -> Option<Result<ImportSummary, VaultError>> {
        let rx = self.import_worker_rx.as_ref()?;
        match rx.try_recv() {
            Ok(completed) => {
                self.db = Some(completed.db);
                self.import_in_progress = false;
                self.import_worker_rx = None;
                Some(completed.result)
            }
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.import_in_progress = false;
                self.import_worker_rx = None;
                Some(Err(VaultError::InvalidInput(
                    "Backup import worker stopped unexpectedly".to_string(),
                )))
            }
        }
    }

    fn reload_after_vault_import(&mut self) -> Result<(), String> {
        match self.reload_all() {
            Ok(()) => Ok(()),
            Err(msg) => {
                self.clear_decrypted_memory();
                Err(msg)
            }
        }
    }

    fn reload_all(&mut self) -> Result<(), String> {
        let is_de = self.is_de();
        let Some(ref db) = self.db else {
            return Err(db_unavailable_msg(is_de));
        };

        self.settings = db
            .load_settings()
            .map_err(|e| format_vault_error(&e, is_de))?;
        let is_de = self.is_de();
        self.vault_lock_enabled = db
            .has_vault_lock()
            .map_err(|e| format_vault_error(&e, is_de))?;
        self.vault_locked = db
            .is_vault_locked()
            .map_err(|e| format_vault_error(&e, is_de))?;

        if self.vault_locked {
            self.clear_decrypted_memory();
            return Ok(());
        }

        self.categories = db
            .list_categories()
            .map_err(|e| format_vault_error(&e, is_de))?;
        self.notes = db.list_notes().map_err(|e| format_vault_error(&e, is_de))?;
        self.tasks = db.list_tasks().map_err(|e| format_vault_error(&e, is_de))?;
        self.events = db
            .list_events()
            .map_err(|e| format_vault_error(&e, is_de))?;
        self.deleted_notes_count = db
            .list_deleted_notes()
            .map_err(|e| format_vault_error(&e, is_de))?
            .len();
        self.deleted_tasks_count = db
            .list_deleted_tasks()
            .map_err(|e| format_vault_error(&e, is_de))?
            .len();
        self.deleted_events_count = db
            .list_deleted_events()
            .map_err(|e| format_vault_error(&e, is_de))?
            .len();

        // Guard against deleted task/note filter categories
        if self.selected_task_category > 0
            && !self
                .categories
                .iter()
                .any(|c| c.id == self.selected_task_category)
        {
            self.selected_task_category = 0;
            if let Err(e) = db.set_setting(KV_TASK_CATEGORY_ID, "0") {
                log::warn!("Failed to reset deleted task category filter: {e}");
            }
        }
        if self.selected_note_category > 0
            && !self
                .categories
                .iter()
                .any(|c| c.id == self.selected_note_category)
        {
            self.selected_note_category = 0;
        }

        Ok(())
    }

    fn persist_setting_kv(&self, key: &str, value: &str) {
        if let Some(ref db) = self.db {
            if let Err(e) = db.set_setting(key, value) {
                log::warn!("Failed to persist setting {key}: {e}");
            }
        }
    }

    fn build_calendar_snapshot(&self, now: (i32, i32, i32, i32, i32)) -> CalendarUiSnapshot {
        let is_de = self.is_de();
        let today = (now.0, now.1, now.2);
        let selected = if self.cal_selection_cleared || self.cal_sel_day <= 0 {
            (0, 0, 0)
        } else {
            (self.cal_sel_year, self.cal_sel_month, self.cal_sel_day)
        };
        let days =
            calendar::build_month_grid(self.cal_view_year, self.cal_view_month, today, selected);

        let new_task_has_schedule = self.quick_schedule.is_some();
        let new_task_schedule_label = if let Some(ref qs) = self.quick_schedule {
            let short = calendar::format_due_short(
                qs.year, qs.month, qs.day, qs.hour, qs.minute, today, is_de,
            );
            let badge = calendar::format_reminder_badge(qs.lead_min, is_de);
            if badge.is_empty() {
                short
            } else {
                format!("{short} · {badge}")
            }
        } else {
            String::new()
        };

        CalendarUiSnapshot {
            month_label: format!(
                "{} {}",
                calendar::month_name(self.cal_view_month, is_de),
                self.cal_view_year
            ),
            days,
            cal_hour: self.cal_hour,
            cal_minute: self.cal_minute,
            cal_lead_min: self.cal_lead_min,
            new_task_has_schedule,
            new_task_schedule_label,
        }
    }

    fn event_date_string(&self) -> String {
        format!(
            "{:04}-{:02}-{:02}",
            self.event_selected_year, self.event_selected_month, self.event_selected_day
        )
    }

    fn move_event_month(&mut self, delta: i32) {
        let month_index = self.event_view_year * 12 + (self.event_view_month - 1) + delta;
        self.event_view_year = month_index.div_euclid(12);
        self.event_view_month = month_index.rem_euclid(12) + 1;
        self.event_selected_year = self.event_view_year;
        self.event_selected_month = self.event_view_month;
        self.event_selected_day = 1;
    }

    fn select_event_day(&mut self, day: i32) {
        if (1..=calendar::days_in_month(self.event_view_year, self.event_view_month)).contains(&day)
        {
            self.event_selected_year = self.event_view_year;
            self.event_selected_month = self.event_view_month;
            self.event_selected_day = day;
        }
    }

    fn jump_event_today(&mut self, today: (i32, i32, i32)) {
        self.event_view_year = today.0;
        self.event_view_month = today.1;
        self.event_selected_year = today.0;
        self.event_selected_month = today.1;
        self.event_selected_day = today.2;
    }

    fn build_event_snapshot(&self, now: (i32, i32, i32, i32, i32)) -> EventUiSnapshot {
        let is_de = self.is_de();
        let today = (now.0, now.1, now.2);
        let today_date = format!("{:04}-{:02}-{:02}", today.0, today.1, today.2);
        let month_prefix = format!("{:04}-{:02}-", self.event_view_year, self.event_view_month);
        let selected_date = self.event_date_string();
        let visible_events = if self.vault_locked {
            Vec::new()
        } else {
            self.events.clone()
        };

        let month_event_count = visible_events
            .iter()
            .filter(|event| event.event_date.starts_with(&month_prefix))
            .count() as i32;
        let today_event_count = visible_events
            .iter()
            .filter(|event| event.event_date == today_date)
            .count() as i32;

        let grid = calendar::build_month_grid(
            self.event_view_year,
            self.event_view_month,
            today,
            (
                self.event_selected_year,
                self.event_selected_month,
                self.event_selected_day,
            ),
        );
        let days = grid
            .into_iter()
            .map(|cell| {
                let date = format!(
                    "{:04}-{:02}-{:02}",
                    self.event_view_year, self.event_view_month, cell.day
                );
                let event_count = if cell.in_month {
                    visible_events
                        .iter()
                        .filter(|event| event.event_date == date)
                        .count() as i32
                } else {
                    0
                };
                EventDayUiSnapshot {
                    day: cell.day,
                    in_month: cell.in_month,
                    is_today: cell.is_today,
                    is_selected: cell.is_selected,
                    event_count,
                }
            })
            .collect();

        let selected_events = visible_events
            .iter()
            .filter(|event| event.event_date == selected_date)
            .map(|event| {
                let (category_name, category_color) = self.category_meta(event.category_id);
                EventRowUiSnapshot {
                    id: event.id as i32,
                    title: event.title.clone(),
                    time: event.event_time.clone(),
                    category_name,
                    category_color,
                    reminder_label: calendar::format_reminder_badge(event.remind_lead_min, is_de),
                }
            })
            .collect();

        let selected_date_label = calendar::format_date_with_weekday(
            self.event_selected_year,
            self.event_selected_month,
            self.event_selected_day,
            is_de,
        );
        let is_today_selected = (self.event_view_year, self.event_view_month) == (today.0, today.1)
            && (
                self.event_selected_year,
                self.event_selected_month,
                self.event_selected_day,
            ) == today;

        EventUiSnapshot {
            month_label: format!(
                "{} {}",
                calendar::month_name(self.event_view_month, is_de),
                self.event_view_year
            ),
            days,
            selected_date_label,
            selected_events,
            month_event_count,
            today_event_count,
            is_today_selected,
        }
    }

    fn build_event_edit_snapshot(&self, event_id: Option<i64>) -> EventEditSnapshot {
        let is_de = self.is_de();
        let event = event_id.and_then(|id| self.events.iter().find(|event| event.id == id));
        let category_id = event.map(|event| event.category_id).unwrap_or(1);
        let (category_name, category_color) = self.category_meta(category_id);
        let event_date = event
            .map(|event| event.event_date.clone())
            .unwrap_or_else(|| self.event_date_string());
        let event_date_label = format_event_date_label(&event_date, is_de);
        EventEditSnapshot {
            id: event.map(|event| event.id as i32).unwrap_or(-1),
            title: event.map(|event| event.title.clone()).unwrap_or_default(),
            category_id: category_id as i32,
            category_name,
            category_color,
            event_date,
            event_date_label,
            event_time: event
                .map(|event| event.event_time.clone())
                .unwrap_or_else(|| "09:00".to_string()),
            remind_lead_min: event.map(|event| event.remind_lead_min).unwrap_or(-1),
        }
    }

    fn schedule_event_reminder_if_needed(&self, event: &EventItem) -> Option<bool> {
        Self::schedule_event_reminder_if_needed_with_language(event, self.is_de())
    }

    fn save_event_fields(
        &mut self,
        event_id: Option<i64>,
        title: &str,
        event_date: &str,
        event_time: &str,
        category_id: i64,
        remind_lead_min: i32,
    ) -> Result<(i64, Option<bool>), ToastRequest> {
        let is_de = self.is_de();
        let Some(ref db) = self.db else {
            return Err(self.make_toast(db_unavailable_msg(is_de), true, ""));
        };
        let saved_id = if let Some(id) = event_id {
            db.update_event(
                id,
                title,
                event_date,
                event_time,
                category_id,
                remind_lead_min,
            )
            .map_err(|e| self.make_err_toast(&e))?;
            id
        } else {
            db.add_event(title, event_date, event_time, category_id, remind_lead_min)
                .map_err(|e| self.make_err_toast(&e))?
        };

        android_bridge::cancel_event_reminder(saved_id);
        if let Err(msg) = self.reload_all() {
            return Err(self.make_toast(msg, true, ""));
        }
        if let Some((year, month, day)) = calendar::parse_date_ymd(event_date) {
            self.event_view_year = year;
            self.event_view_month = month;
            self.event_selected_year = year;
            self.event_selected_month = month;
            self.event_selected_day = day;
        }
        let reminder = self
            .events
            .iter()
            .find(|event| event.id == saved_id)
            .and_then(|event| self.schedule_event_reminder_if_needed(event));
        Ok((saved_id, reminder))
    }

    fn delete_event_fields(&mut self, event_id: i64) -> Result<(), ToastRequest> {
        let is_de = self.is_de();
        let Some(ref db) = self.db else {
            return Err(self.make_toast(db_unavailable_msg(is_de), true, ""));
        };
        db.delete_event(event_id)
            .map_err(|e| self.make_err_toast(&e))?;
        android_bridge::cancel_event_reminder(event_id);
        self.reload_all()
            .map_err(|msg| self.make_toast(msg, true, ""))
    }

    fn build_ui_snapshot(&self, editor_cat_id_from_ui: i32) -> UiSnapshot {
        // Call android_bridge::get_local_date_time() ONCE per sync!
        let now = android_bridge::get_local_date_time();
        let (ty, tm, td, th, tmin) = now;
        let today = (ty, tm, td);
        let is_de = self.is_de();
        let events = self.build_event_snapshot(now);

        let categories: Vec<CategoryUiSnapshot> = self
            .categories
            .iter()
            .map(|c| {
                let note_count = self.notes.iter().filter(|n| n.category_id == c.id).count() as i32;
                CategoryUiSnapshot {
                    id: c.id as i32,
                    name: localize_category_name(&c.name, is_de),
                    color: color_from_hex(&c.color_hex),
                    color_hex: c.color_hex.clone(),
                    note_count,
                }
            })
            .collect();

        // Visible notes: use db.search_notes_fts when search query is active
        let mut visible_notes = if self.vault_locked {
            Vec::new()
        } else if !self.note_search.trim().is_empty() {
            let searched = if let Some(ref db) = self.db {
                match db.search_notes_fts(&self.note_search) {
                    Ok(rows) => rows,
                    Err(e) => {
                        log::warn!("FTS search failed, falling back to in-memory filter: {e}");
                        filter_notes(&self.notes, &self.note_search, self.selected_note_category)
                    }
                }
            } else {
                filter_notes(&self.notes, &self.note_search, self.selected_note_category)
            };
            if self.selected_note_category > 0 {
                searched
                    .into_iter()
                    .filter(|n| n.category_id == self.selected_note_category)
                    .collect()
            } else {
                searched
            }
        } else {
            filter_notes(&self.notes, "", self.selected_note_category)
        };

        if self.note_sort_alpha {
            visible_notes.sort_by(|a, b| {
                b.pinned
                    .cmp(&a.pinned)
                    .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
            });
        }

        let visible_notes_count = visible_notes.len() as i32;
        let total_notes_count = self.notes.len() as i32;

        let mut pinned_notes = Vec::new();
        let mut other_notes = Vec::new();
        let now_ts = now_unix_secs();
        for n in &visible_notes {
            let (cat_name, cat_color) = self.category_meta(n.category_id);
            let links_count = extract_wikilinks(&n.content).len() as i32;
            let snippet = make_note_snippet(&n.title, &n.content, 96);
            let (todo_done, todo_total) = count_markdown_checkboxes(&n.content);
            let all_tags = collect_note_tags(&n.tags, &n.content);
            let extra_tags_count = all_tags.len().saturating_sub(2) as i32;
            let tags: Vec<String> = all_tags.into_iter().take(2).collect();
            let card = NoteCardUiSnapshot {
                id: n.id as i32,
                title: n.title.clone(),
                snippet,
                category_name: cat_name,
                category_color: cat_color,
                pinned: n.pinned,
                links_count,
                todo_done: todo_done as i32,
                todo_total: todo_total as i32,
                updated_at: calendar::format_relative_ts(n.updated_ts, now_ts, is_de),
                tags,
                extra_tags_count,
            };
            if n.pinned {
                pinned_notes.push(card);
            } else {
                other_notes.push(card);
            }
        }

        let ed_cat_id = editor_cat_id_from_ui.max(1) as i64;
        let (editor_category_name, editor_category_color) = self.category_meta(ed_cat_id);

        // Task statistics
        let open_tasks_count = self.tasks.iter().filter(|t| !t.is_done).count() as i32;
        let task_filter_active =
            self.selected_task_category > 0 || !self.task_search.trim().is_empty();
        let filtered_open_tasks_count = if task_filter_active {
            filter_tasks(
                &self.tasks,
                TaskFilter::Open,
                self.selected_task_category,
                &self.task_search,
            )
            .len() as i32
        } else {
            -1
        };
        let high_tasks_count = if task_filter_active {
            filter_tasks(
                &self.tasks,
                TaskFilter::HighPriority,
                self.selected_task_category,
                &self.task_search,
            )
            .len() as i32
        } else {
            self.tasks
                .iter()
                .filter(|t| !t.is_done && t.priority == Priority::High)
                .count() as i32
        };
        let done_tasks_count = self.tasks.iter().filter(|t| t.is_done).count() as i32;
        let total = self.tasks.len() as i32;
        let completion_percent = if total > 0 {
            (done_tasks_count * 100) / total
        } else {
            0
        };

        let (selected_task_category_name, selected_task_category_color) =
            if self.selected_task_category > 0 {
                self.category_meta(self.selected_task_category)
            } else {
                (String::new(), color_from_hex("#9B7EDE"))
            };

        let visible_tasks = if self.vault_locked {
            Vec::new()
        } else {
            filter_tasks(
                &self.tasks,
                self.task_filter,
                self.selected_task_category,
                &self.task_search,
            )
        };
        let tasks: Vec<TaskRowUiSnapshot> = visible_tasks
            .iter()
            .map(|t| {
                let (cat_name, cat_color) = self.category_meta(t.category_id);
                let due_display = if let (Some((y, m, d)), Some((h, min))) = (
                    calendar::parse_date_ymd(&t.due_date),
                    calendar::parse_time_hm(&t.due_time),
                ) {
                    calendar::format_due_short(y, m, d, h, min, today, is_de)
                } else {
                    localize_due_label(&t.due_label, is_de)
                };
                let mut reminder_display = if !t.is_done && t.remind_lead_min >= 0 {
                    calendar::format_reminder_badge(t.remind_lead_min, is_de)
                } else {
                    String::new()
                };
                if (t.is_alarm || t.priority == Priority::High) && !reminder_display.is_empty() {
                    reminder_display = reminder_display.replacen("🔔", "⏰", 1);
                }
                let is_overdue = !t.is_done
                    && calendar::is_overdue(&t.due_date, &t.due_time, ty, tm, td, th, tmin);
                let recurrence_label =
                    crate::models::recurrence_badge(t.recurrence, t.recur_days, is_de);

                TaskRowUiSnapshot {
                    id: t.id as i32,
                    title: t.title.clone(),
                    is_done: t.is_done,
                    priority: t.priority as i32,
                    priority_label: t.priority.label_localized(is_de).to_string(),
                    due_label: due_display,
                    category_name: cat_name,
                    category_color: cat_color,
                    reminder_label: reminder_display,
                    is_overdue,
                    recurrence_label,
                }
            })
            .collect();

        // Today's agenda for the notes tab: open tasks that are due today or overdue.
        // Wiederkehrende Wochentags-Aufgaben von früheren Tagen werden nicht an unpassenden
        // Wochentagen unter „HEUTE“ gelistet.
        let today_ymd = format!("{ty:04}-{tm:02}-{td:02}");
        let mut agenda_src = self
            .tasks
            .iter()
            .filter(|t| !t.is_done)
            .filter_map(|t| {
                let overdue = calendar::is_overdue(&t.due_date, &t.due_time, ty, tm, td, th, tmin);
                let due_today = t.due_date == today_ymd
                    || (t.due_date.is_empty() && matches!(t.due_label.as_str(), "Today" | "Heute"));
                if overdue
                    && !due_today
                    && t.recurrence == TaskRecurrence::Days
                    && !calendar::matches_weekday_mask(ty, tm, td, t.recur_days)
                {
                    return None;
                }
                (overdue || due_today).then_some((overdue, t))
            })
            .collect::<Vec<_>>();
        agenda_src.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| a.1.due_date.cmp(&b.1.due_date))
                .then_with(|| a.1.due_time.cmp(&b.1.due_time))
        });
        let agenda_tasks: Vec<AgendaTaskUiSnapshot> = agenda_src
            .into_iter()
            .map(|(is_overdue, t)| {
                let due_display = if let (Some((y, m, d)), Some((h, min))) = (
                    calendar::parse_date_ymd(&t.due_date),
                    calendar::parse_time_hm(&t.due_time),
                ) {
                    calendar::format_due_short(y, m, d, h, min, today, is_de)
                } else {
                    localize_due_label(&t.due_label, is_de)
                };
                AgendaTaskUiSnapshot {
                    id: t.id as i32,
                    title: t.title.clone(),
                    due_label: due_display,
                    is_overdue,
                }
            })
            .collect();

        let mut agenda_events: Vec<AgendaEventUiSnapshot> = if self.vault_locked {
            Vec::new()
        } else {
            self.events
                .iter()
                .filter(|event| event.event_date == today_ymd)
                .map(|event| {
                    let (_, cat_color) = self.category_meta(event.category_id);
                    AgendaEventUiSnapshot {
                        id: event.id as i32,
                        title: event.title.clone(),
                        time: event.event_time.clone(),
                        category_color: cat_color,
                    }
                })
                .collect()
        };
        agenda_events.sort_by(|a, b| a.time.cmp(&b.time).then_with(|| a.id.cmp(&b.id)));

        let trash_count = (self.deleted_notes_count
            + self.deleted_tasks_count
            + self.deleted_events_count) as i32;
        let calendar = self.build_calendar_snapshot(now);

        UiSnapshot {
            dark_mode: self.settings.dark_mode,
            accent_index: self.settings.accent_index,
            font_scale_index: self.settings.font_scale_index,
            language_index: self.settings.language_index,
            vault_name: localize_vault_name(&self.settings.vault_name, is_de),
            categories,
            note_sort_alpha: self.note_sort_alpha,
            visible_notes_count,
            total_notes_count,
            pinned_notes,
            other_notes,
            editor_category_name,
            editor_category_color,
            open_tasks_count,
            filtered_open_tasks_count,
            high_tasks_count,
            done_tasks_count,
            completion_percent,
            selected_task_category_name,
            selected_task_category_color,
            tasks,
            agenda_tasks,
            agenda_events,
            events,
            trash_count,
            vault_lock_enabled: self.vault_lock_enabled,
            vault_locked: self.vault_locked,
            calendar,
        }
    }

    fn build_editor_links_snapshot(
        &self,
        note_id: Option<i64>,
        title: &str,
        content: &str,
        include_backlinks: bool,
    ) -> EditorLinksSnapshot {
        let outgoing = compute_outgoing_links(&self.notes, content);
        let explicit_tags = note_id
            .and_then(|id| self.notes.iter().find(|n| n.id == id))
            .map(|n| n.tags.as_slice())
            .unwrap_or(&[]);
        let tags = collect_note_tags(explicit_tags, content);

        let backlinks = if include_backlinks {
            if let (Some(id), Some(ref db)) = (note_id, &self.db) {
                match db.find_backlinks_for_note(id, title) {
                    Ok(rows) => rows.into_iter().map(|n| (n.title, n.id as i32)).collect(),
                    Err(e) => {
                        log::warn!("find_backlinks_for_note failed: {e}");
                        Vec::new()
                    }
                }
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };

        EditorLinksSnapshot {
            outgoing,
            backlinks,
            tags,
        }
    }

    fn prepare_open_note(&mut self, note_id: i64) -> Option<OpenEditorSnapshot> {
        let note = self.notes.iter().find(|n| n.id == note_id)?.clone();
        let (cat_name, cat_color) = self.category_meta(note.category_id);
        self.editing_note_id = Some(note.id);
        self.editor_dirty = false;
        self.editor_edit_seq = self.editor_edit_seq.wrapping_add(1);
        let links =
            self.build_editor_links_snapshot(Some(note.id), &note.title, &note.content, true);
        let start_in_preview = has_meaningful_body_for_reading(&note.title, &note.content);
        let preview_blocks = if start_in_preview {
            blocks_to_preview_data(&parse_markdown_blocks(&note.content))
        } else {
            Vec::new()
        };
        Some(OpenEditorSnapshot {
            note_id: note.id as i32,
            title: note.title,
            content: note.content,
            category_id: note.category_id as i32,
            category_name: cat_name,
            category_color: cat_color,
            pinned: note.pinned,
            links,
            can_navigate_back: !self.note_nav_stack.is_empty(),
            start_in_preview,
            preview_blocks,
        })
    }

    /// Saves current editor fields to DB.
    /// Returns `Ok((saved_id, fallback_title_if_used))` or `Err(ToastRequest)`.
    fn save_editor_fields(
        &mut self,
        title_raw: &str,
        content: &str,
        category_id: i64,
        pinned: bool,
        allow_empty_new: bool,
    ) -> Result<Option<(i64, Option<String>)>, ToastRequest> {
        let is_de = self.is_de();
        let title_trimmed = title_raw.trim();
        let content_empty = content.trim().is_empty();

        if self.editing_note_id.is_none()
            && !allow_empty_new
            && title_trimmed.is_empty()
            && content_empty
            && !pinned
        {
            self.editor_dirty = false;
            return Ok(None);
        }

        let fallback_used = title_trimmed.is_empty();
        let title = if fallback_used {
            if is_de {
                "Unbenannte Notiz".to_string()
            } else {
                "Untitled Note".to_string()
            }
        } else {
            title_trimmed.to_string()
        };

        let Some(ref db) = self.db else {
            return Err(self.make_toast(db_unavailable_msg(is_de), true, ""));
        };

        let saved_id = if let Some(id) = self.editing_note_id {
            if let Err(e) = db.update_note(id, &title, content, category_id, pinned) {
                return Err(self.make_err_toast(&e));
            }
            id
        } else {
            let new_id = match db.create_note(&title, content, category_id) {
                Ok(id) => id,
                Err(e) => return Err(self.make_err_toast(&e)),
            };
            if pinned {
                if let Err(e) = db.update_note(new_id, &title, content, category_id, true) {
                    return Err(self.make_err_toast(&e));
                }
            }
            self.editing_note_id = Some(new_id);
            new_id
        };

        self.editor_dirty = false;
        self.editor_edit_seq = self.editor_edit_seq.wrapping_add(1);
        if let Err(msg) = self.reload_all() {
            return Err(self.make_toast(msg, true, ""));
        }

        let synced_title = if fallback_used { Some(title) } else { None };
        Ok(Some((saved_id, synced_title)))
    }

    fn build_trash_snapshot(&self) -> Result<TrashUiSnapshot, ToastRequest> {
        let is_de = self.is_de();
        let Some(ref db) = self.db else {
            return Err(ToastRequest {
                text: db_unavailable_msg(is_de),
                is_error: true,
                action_label: String::new(),
                seq: self.toast_seq.wrapping_add(1),
            });
        };

        let deleted_notes = db.list_deleted_notes().map_err(|e| ToastRequest {
            text: format_vault_error(&e, is_de),
            is_error: true,
            action_label: String::new(),
            seq: self.toast_seq.wrapping_add(1),
        })?;
        let deleted_tasks = db.list_deleted_tasks().map_err(|e| ToastRequest {
            text: format_vault_error(&e, is_de),
            is_error: true,
            action_label: String::new(),
            seq: self.toast_seq.wrapping_add(1),
        })?;
        let deleted_events = db.list_deleted_events().map_err(|e| ToastRequest {
            text: format_vault_error(&e, is_de),
            is_error: true,
            action_label: String::new(),
            seq: self.toast_seq.wrapping_add(1),
        })?;

        let now_ts = now_unix_secs();
        let mut combined: Vec<(i64, TrashItemSnapshot)> =
            Vec::with_capacity(deleted_notes.len() + deleted_tasks.len() + deleted_events.len());

        for n in deleted_notes {
            let (cat_name, cat_color) = self.category_meta(n.category_id);
            combined.push((
                n.deleted_ts,
                TrashItemSnapshot {
                    id: n.id as i32,
                    is_note: true,
                    is_event: false,
                    title: n.title,
                    subtitle: cat_name,
                    category_color: cat_color,
                    deleted_label: calendar::format_relative_ts(n.deleted_ts, now_ts, is_de),
                },
            ));
        }

        for t in deleted_tasks {
            let (cat_name, cat_color) = self.category_meta(t.category_id);
            combined.push((
                t.deleted_ts,
                TrashItemSnapshot {
                    id: t.id as i32,
                    is_note: false,
                    is_event: false,
                    title: t.title,
                    subtitle: cat_name,
                    category_color: cat_color,
                    deleted_label: calendar::format_relative_ts(t.deleted_ts, now_ts, is_de),
                },
            ));
        }

        for event in deleted_events {
            let (cat_name, cat_color) = self.category_meta(event.category_id);
            combined.push((
                event.deleted_ts,
                TrashItemSnapshot {
                    id: event.id as i32,
                    is_note: false,
                    is_event: true,
                    title: event.title,
                    subtitle: cat_name,
                    category_color: cat_color,
                    deleted_label: calendar::format_relative_ts(event.deleted_ts, now_ts, is_de),
                },
            ));
        }

        combined.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.id.cmp(&a.1.id)));
        let items: Vec<TrashItemSnapshot> = combined.into_iter().map(|(_, item)| item).collect();
        let count = items.len() as i32;
        Ok(TrashUiSnapshot { items, count })
    }

    fn take_cal_snapshot(
        &mut self,
        target: CalendarTarget,
        cur_due_label: &str,
        cur_lead: i32,
        cur_alarm: bool,
    ) {
        self.cal_snapshot = Some(CalendarSnapshot {
            target,
            cal_view_year: self.cal_view_year,
            cal_view_month: self.cal_view_month,
            cal_sel_year: self.cal_sel_year,
            cal_sel_month: self.cal_sel_month,
            cal_sel_day: self.cal_sel_day,
            cal_hour: self.cal_hour,
            cal_minute: self.cal_minute,
            cal_lead_min: self.cal_lead_min,
            cal_selection_cleared: self.cal_selection_cleared,
            quick_schedule: self.quick_schedule.clone(),
            task_edit_due_date: self.task_edit_due_date.clone(),
            task_edit_due_time: self.task_edit_due_time.clone(),
            task_edit_due_label_raw: self.task_edit_due_label_raw.clone(),
            task_edit_due_label_display: cur_due_label.to_string(),
            task_edit_lead_min: cur_lead,
            task_edit_is_alarm: cur_alarm,
        });
    }

    fn restore_cal_snapshot(&mut self) -> Option<CalendarSnapshot> {
        let snap = self.cal_snapshot.take()?;
        self.cal_view_year = snap.cal_view_year;
        self.cal_view_month = snap.cal_view_month;
        self.cal_sel_year = snap.cal_sel_year;
        self.cal_sel_month = snap.cal_sel_month;
        self.cal_sel_day = snap.cal_sel_day;
        self.cal_hour = snap.cal_hour;
        self.cal_minute = snap.cal_minute;
        self.cal_lead_min = snap.cal_lead_min;
        self.cal_selection_cleared = snap.cal_selection_cleared;
        self.quick_schedule = snap.quick_schedule.clone();
        if snap.target == CalendarTarget::TaskEdit {
            self.task_edit_due_date = snap.task_edit_due_date.clone();
            self.task_edit_due_time = snap.task_edit_due_time.clone();
            self.task_edit_due_label_raw = snap.task_edit_due_label_raw.clone();
        }
        Some(snap)
    }

    fn reschedule_all_pending_reminders(&self) {
        if let Some(ref db) = self.db {
            reschedule_db_reminders(db);
        }
    }

    fn schedule_event_reminder_if_needed_with_language(
        event: &EventItem,
        is_de: bool,
    ) -> Option<bool> {
        if event.remind_lead_min < 0 {
            return None;
        }
        let (Some((year, month, day)), Some((hour, minute))) = (
            calendar::parse_date_ymd(&event.event_date),
            calendar::parse_time_hm(&event.event_time),
        ) else {
            return None;
        };
        Some(android_bridge::schedule_event_reminder(
            event.id,
            &event.title,
            year,
            month,
            day,
            hour,
            minute,
            event.remind_lead_min,
            is_de,
        ))
    }

    fn schedule_task_reminder_if_needed(&self, task: &TaskItem) -> Option<bool> {
        if task.is_done || task.remind_lead_min < 0 {
            return None;
        }
        let (Some((y, m, d)), Some((h, min))) = (
            calendar::parse_date_ymd(&task.due_date),
            calendar::parse_time_hm(&task.due_time),
        ) else {
            return None;
        };
        let ok = android_bridge::schedule_reminder(
            task.id,
            &task.title,
            y,
            m,
            d,
            h,
            min,
            task.remind_lead_min,
            self.is_de(),
            task.is_alarm || task.priority == Priority::High,
            task.recurrence as i32,
            task.recur_days,
        );
        Some(ok)
    }

    fn build_task_edit_snapshot(&self, task_id: i64) -> Option<TaskEditSnapshot> {
        let task = self.tasks.iter().find(|t| t.id == task_id)?;
        let is_de = self.is_de();
        let (ty, tm, td, _, _) = android_bridge::get_local_date_time();
        let today = (ty, tm, td);
        let category_idx = self
            .categories
            .iter()
            .position(|c| c.id == task.category_id)
            .unwrap_or(0) as i32;
        let due_label = if let (Some((y, m, d)), Some((h, min))) = (
            calendar::parse_date_ymd(&task.due_date),
            calendar::parse_time_hm(&task.due_time),
        ) {
            calendar::format_due_short(y, m, d, h, min, today, is_de)
        } else if !task.due_label.is_empty() {
            localize_due_label(&task.due_label, is_de)
        } else {
            String::new()
        };

        Some(TaskEditSnapshot {
            id: task.id as i32,
            title: task.title.clone(),
            priority: task.priority as i32,
            category_idx,
            due_label,
            recurrence: task.recurrence as i32,
            recur_days: task.recur_days,
            lead_min: task.remind_lead_min,
            is_alarm: task.is_alarm,
        })
    }
}

fn drain_pending_reminder_cancellations(
    db: &VaultDb,
    batch_size: usize,
    max_batches: usize,
) -> usize {
    let batch_size = batch_size.max(1);
    let mut failed = HashSet::new();
    for _ in 0..max_batches.max(1) {
        let pending = match db.take_pending_reminder_cancellations(batch_size + failed.len()) {
            Ok(pending) => pending,
            Err(err) => {
                log::warn!("Failed to read pending reminder cancellations: {err}");
                return failed.len().max(1);
            }
        };
        if pending.is_empty() {
            return failed.len();
        }
        let batch = pending
            .into_iter()
            .filter(|key| !failed.contains(key))
            .take(batch_size)
            .collect::<Vec<_>>();
        if batch.is_empty() {
            return failed.len();
        }
        let mut completed = Vec::with_capacity(batch.len());
        for key @ (is_event, id) in batch {
            let ok = if is_event {
                android_bridge::cancel_event_reminder(id)
            } else {
                android_bridge::cancel_reminder(id)
            };
            if ok {
                completed.push(key);
            } else {
                failed.insert(key);
            }
        }
        if !completed.is_empty() {
            if let Err(err) = db.complete_pending_reminder_cancellations(&completed) {
                log::warn!("Failed to acknowledge reminder cancellations: {err}");
                return failed.len().max(1);
            }
        }
    }
    db.pending_reminder_cancellation_count()
        .unwrap_or_else(|_| failed.len().max(1))
}

fn perform_vault_import(db: &VaultDb, json: &str) -> Result<ImportSummary, VaultError> {
    let mut summary = db.import_vault_json(json)?;
    let reminder_failures = drain_pending_reminder_cancellations(db, 500, 40);
    summary.reminder_cleanup_failures = reminder_failures;
    if reminder_failures > 0 {
        log::warn!(
            "Backup imported, but {reminder_failures} stale reminder cancellations remain queued"
        );
    }
    reschedule_db_reminders(db);
    Ok(summary)
}

fn reschedule_db_reminders(db: &VaultDb) {
    let is_de = db
        .load_settings()
        .map(|settings| settings.language_index == 1)
        .unwrap_or(false);
    if db.is_vault_locked().unwrap_or(true) {
        return;
    }
    let reminders = match db.list_pending_reminders() {
        Ok(reminders) => reminders,
        Err(err) => {
            log::warn!("Failed to list pending reminders: {err}");
            Vec::new()
        }
    };
    let events = match db.list_events() {
        Ok(events) => events,
        Err(err) => {
            log::warn!("Failed to list event reminders: {err}");
            Vec::new()
        }
    };

    // Verwaiste Einträge im Android-Spiegel (z. B. gelöschte oder abgehakte IDs) bereinigen.
    let active_task_ids: Vec<i64> = reminders.iter().map(|r| r.task_id).collect();
    let active_event_ids: Vec<i64> = events
        .iter()
        .filter(|e| e.remind_lead_min >= 0)
        .map(|e| e.id)
        .collect();
    android_bridge::prune_orphaned_reminders(&active_task_ids, &active_event_ids);

    for reminder in reminders {
        if let (Some((year, month, day)), Some((hour, minute))) = (
            calendar::parse_date_ymd(&reminder.due_date),
            calendar::parse_time_hm(&reminder.due_time),
        ) {
            let scheduled = android_bridge::schedule_reminder(
                reminder.task_id,
                &reminder.title,
                year,
                month,
                day,
                hour,
                minute,
                reminder.remind_lead_min,
                is_de,
                reminder.is_alarm,
                reminder.recurrence as i32,
                reminder.recur_days,
            );
            if !scheduled {
                log::debug!(
                    "Pending reminder for task {} not scheduled (past or non-Android)",
                    reminder.task_id
                );
            }
        }
    }
    for event in events {
        if let Some(scheduled) =
            AppState::schedule_event_reminder_if_needed_with_language(&event, is_de)
        {
            if !scheduled {
                log::debug!(
                    "Pending reminder for event {} not scheduled (past or non-Android)",
                    event.id
                );
            }
        }
    }
}

fn apply_calendar_ui(ui: &MainWindow, snap: CalendarUiSnapshot) {
    let slint_days: Vec<CalendarDayItem> = snap
        .days
        .into_iter()
        .map(|c| CalendarDayItem {
            day: c.day,
            in_month: c.in_month,
            is_today: c.is_today,
            is_selected: c.is_selected,
        })
        .collect();
    ui.set_cal_month_label(SharedString::from(snap.month_label));
    ui.set_cal_days(ModelRc::new(VecModel::from(slint_days)));
    ui.set_cal_hour(snap.cal_hour);
    ui.set_cal_minute(snap.cal_minute);
    ui.set_cal_lead_min(snap.cal_lead_min);
    ui.set_new_task_has_schedule(snap.new_task_has_schedule);
    ui.set_new_task_schedule_label(SharedString::from(snap.new_task_schedule_label));
}

fn apply_ui_snapshot(ui: &MainWindow, snap: UiSnapshot) {
    ui.set_dark_mode(snap.dark_mode);
    ui.set_accent_index(snap.accent_index);
    ui.set_font_scale_index(snap.font_scale_index);
    ui.set_language_index(snap.language_index);
    ui.set_vault_name(SharedString::from(snap.vault_name));

    let cat_items: Vec<CategoryItem> = snap
        .categories
        .into_iter()
        .map(|c| CategoryItem {
            id: c.id,
            name: SharedString::from(c.name),
            color: c.color,
            color_hex: SharedString::from(c.color_hex),
            note_count: c.note_count,
        })
        .collect();

    // Keep the quick-add category chip label in sync (also heals deleted categories).
    let mut new_task_cat_id = ui.get_new_task_category_id().max(1);
    if !cat_items.iter().any(|c| c.id == new_task_cat_id) {
        new_task_cat_id = 1;
        ui.set_new_task_category_id(1);
    }
    if let Some(c) = cat_items.iter().find(|c| c.id == new_task_cat_id) {
        ui.set_new_task_category_name(c.name.clone());
        ui.set_new_task_category_color(c.color);
    }

    ui.set_categories(ModelRc::new(VecModel::from(cat_items)));

    ui.set_note_sort_alpha(snap.note_sort_alpha);
    ui.set_visible_notes_count(snap.visible_notes_count);
    ui.set_total_notes_count(snap.total_notes_count);

    let map_note = |n: NoteCardUiSnapshot| NoteCardItem {
        id: n.id,
        title: SharedString::from(n.title),
        snippet: SharedString::from(n.snippet),
        category_name: SharedString::from(n.category_name),
        category_color: n.category_color,
        pinned: n.pinned,
        links_count: n.links_count,
        todo_done: n.todo_done,
        todo_total: n.todo_total,
        updated_at: SharedString::from(n.updated_at),
        tags: ModelRc::new(VecModel::from(
            n.tags
                .into_iter()
                .map(SharedString::from)
                .collect::<Vec<_>>(),
        )),
        extra_tags_count: n.extra_tags_count,
    };
    let pinned_cards: Vec<NoteCardItem> = snap.pinned_notes.into_iter().map(map_note).collect();
    let other_cards: Vec<NoteCardItem> = snap.other_notes.into_iter().map(map_note).collect();
    ui.set_pinned_notes(ModelRc::new(VecModel::from(pinned_cards)));
    ui.set_other_notes(ModelRc::new(VecModel::from(other_cards)));

    ui.set_editor_category_name(SharedString::from(snap.editor_category_name));
    ui.set_editor_category_color(snap.editor_category_color);

    ui.set_open_tasks_count(snap.open_tasks_count);
    ui.set_filtered_open_tasks_count(snap.filtered_open_tasks_count);
    ui.set_high_tasks_count(snap.high_tasks_count);
    ui.set_done_tasks_count(snap.done_tasks_count);
    ui.set_completion_percent(snap.completion_percent);
    ui.set_selected_task_category_name(SharedString::from(snap.selected_task_category_name));
    ui.set_selected_task_category_color(snap.selected_task_category_color);

    let task_rows: Vec<TaskRowItem> = snap
        .tasks
        .into_iter()
        .map(|t| TaskRowItem {
            id: t.id,
            title: SharedString::from(t.title),
            is_done: t.is_done,
            priority: t.priority,
            priority_label: SharedString::from(t.priority_label),
            due_label: SharedString::from(t.due_label),
            category_name: SharedString::from(t.category_name),
            category_color: t.category_color,
            reminder_label: SharedString::from(t.reminder_label),
            is_overdue: t.is_overdue,
            recurrence_label: SharedString::from(t.recurrence_label),
        })
        .collect();
    ui.set_tasks(ModelRc::new(VecModel::from(task_rows)));

    let agenda_rows: Vec<AgendaTaskItem> = snap
        .agenda_tasks
        .into_iter()
        .map(|t| AgendaTaskItem {
            id: t.id,
            title: SharedString::from(t.title),
            due_label: SharedString::from(t.due_label),
            is_overdue: t.is_overdue,
        })
        .collect();
    ui.set_agenda_tasks(ModelRc::new(VecModel::from(agenda_rows)));

    let agenda_event_rows: Vec<AgendaEventItem> = snap
        .agenda_events
        .into_iter()
        .map(|ev| AgendaEventItem {
            id: ev.id,
            title: SharedString::from(ev.title),
            time: SharedString::from(ev.time),
            category_color: ev.category_color,
        })
        .collect();
    ui.set_agenda_events(ModelRc::new(VecModel::from(agenda_event_rows)));

    ui.set_trash_count(snap.trash_count);
    ui.set_vault_lock_enabled(snap.vault_lock_enabled);
    ui.set_vault_locked(snap.vault_locked);

    apply_calendar_ui(ui, snap.calendar);
    apply_event_ui(ui, snap.events);
}

fn apply_editor_links(ui: &MainWindow, links: EditorLinksSnapshot, include_backlinks: bool) {
    let outgoing: Vec<LinkedNoteItem> = links
        .outgoing
        .into_iter()
        .map(|(title, exists, note_id)| LinkedNoteItem {
            title: SharedString::from(title),
            exists,
            note_id,
        })
        .collect();
    ui.set_editor_outgoing_links(ModelRc::new(VecModel::from(outgoing)));

    let tags: Vec<SharedString> = links.tags.into_iter().map(SharedString::from).collect();
    ui.set_editor_tags(ModelRc::new(VecModel::from(tags)));

    if include_backlinks {
        let backlinks: Vec<LinkedNoteItem> = links
            .backlinks
            .into_iter()
            .map(|(title, note_id)| LinkedNoteItem {
                title: SharedString::from(title),
                exists: true,
                note_id,
            })
            .collect();
        ui.set_editor_backlinks(ModelRc::new(VecModel::from(backlinks)));
    }
}

fn apply_open_editor(ui: &MainWindow, snap: OpenEditorSnapshot) {
    ui.set_editor_note_id(snap.note_id);
    ui.set_editor_title(SharedString::from(snap.title));
    ui.set_editor_content(SharedString::from(snap.content));
    ui.set_editor_category_id(snap.category_id);
    ui.set_editor_category_name(SharedString::from(snap.category_name));
    ui.set_editor_category_color(snap.category_color);
    ui.set_editor_pinned(snap.pinned);
    ui.set_editor_cat_picker_open(false);
    ui.set_editor_links_expanded(false);
    ui.set_editor_confirm_delete(false);
    ui.set_editor_focus_body_on_edit(!snap.start_in_preview && snap.note_id >= 0);
    ui.set_editor_preview_mode(snap.start_in_preview);
    ui.set_editor_preview_blocks(ModelRc::new(VecModel::from(snap.preview_blocks)));
    ui.set_can_navigate_back(snap.can_navigate_back);
    ui.set_editor_save_state(0);
    apply_editor_links(ui, snap.links, true);
    ui.set_editor_open(true);
}

fn close_editors_for_vault_replacement(ui: &MainWindow) {
    ui.set_editor_open(false);
    ui.set_editor_note_id(-1);
    ui.set_editor_title(SharedString::from(""));
    ui.set_editor_content(SharedString::from(""));
    ui.set_editor_category_id(1);
    ui.set_editor_pinned(false);
    ui.set_editor_focus_body_on_edit(false);
    ui.set_editor_cat_picker_open(false);
    ui.set_editor_links_expanded(false);
    ui.set_editor_confirm_delete(false);
    ui.set_editor_preview_mode(false);
    ui.set_editor_preview_blocks(ModelRc::new(
        VecModel::from(Vec::<MarkdownBlockData>::new()),
    ));
    ui.set_editor_tags(ModelRc::new(VecModel::from(Vec::<SharedString>::new())));
    ui.set_editor_outgoing_links(ModelRc::new(VecModel::from(Vec::<LinkedNoteItem>::new())));
    ui.set_editor_backlinks(ModelRc::new(VecModel::from(Vec::<LinkedNoteItem>::new())));
    ui.set_can_navigate_back(false);
    ui.set_editor_save_state(0);

    ui.set_task_edit_open(false);
    ui.set_task_edit_id(-1);
    ui.set_task_edit_title(SharedString::from(""));
    ui.set_task_edit_priority(1);
    ui.set_task_edit_category_idx(0);
    ui.set_task_edit_due_label(SharedString::from(""));
    ui.set_task_edit_recurrence(0);
    set_task_edit_days(ui, 0);
    ui.set_task_edit_lead_min(-1);
    ui.set_task_edit_is_alarm(false);

    ui.set_event_editor_open(false);
    ui.set_event_edit_id(-1);
    ui.set_event_edit_title(SharedString::from(""));
    ui.set_event_edit_category_id(1);
    ui.set_event_edit_category_name(ui.get_editor_category_name());
    ui.set_event_edit_category_color(ui.get_editor_category_color());
    ui.set_event_edit_date(SharedString::from(""));
    ui.set_event_edit_date_label(SharedString::from(""));
    apply_event_time_to_ui(ui, "09:00");
    ui.set_event_edit_lead_min(-1);
    ui.set_delete_event_confirm_open(false);
    ui.set_cal_picker_open(false);
    ui.set_trash_open(false);
}

fn reset_vault_filter_ui(ui: &MainWindow) {
    ui.set_note_search(SharedString::from(""));
    ui.set_selected_note_category(0);
    ui.set_task_filter(0);
    ui.set_selected_task_category(0);
    ui.set_task_search_query(SharedString::from(""));
}

fn task_edit_days_mask(ui: &MainWindow) -> i32 {
    let mut mask = 0;
    if ui.get_task_edit_day_0() {
        mask |= 1;
    }
    if ui.get_task_edit_day_1() {
        mask |= 2;
    }
    if ui.get_task_edit_day_2() {
        mask |= 4;
    }
    if ui.get_task_edit_day_3() {
        mask |= 8;
    }
    if ui.get_task_edit_day_4() {
        mask |= 16;
    }
    if ui.get_task_edit_day_5() {
        mask |= 32;
    }
    if ui.get_task_edit_day_6() {
        mask |= 64;
    }
    mask
}

fn set_task_edit_days(ui: &MainWindow, mask: i32) {
    ui.set_task_edit_day_0(mask & 1 != 0);
    ui.set_task_edit_day_1(mask & 2 != 0);
    ui.set_task_edit_day_2(mask & 4 != 0);
    ui.set_task_edit_day_3(mask & 8 != 0);
    ui.set_task_edit_day_4(mask & 16 != 0);
    ui.set_task_edit_day_5(mask & 32 != 0);
    ui.set_task_edit_day_6(mask & 64 != 0);
}

fn apply_task_edit(ui: &MainWindow, snap: TaskEditSnapshot) {
    ui.set_task_edit_id(snap.id);
    ui.set_task_edit_title(SharedString::from(snap.title));
    ui.set_task_edit_priority(snap.priority);
    ui.set_task_edit_category_idx(snap.category_idx);
    ui.set_task_edit_due_label(SharedString::from(snap.due_label));
    ui.set_task_edit_recurrence(snap.recurrence);
    set_task_edit_days(ui, snap.recur_days);
    ui.set_task_edit_lead_min(snap.lead_min);
    ui.set_task_edit_is_alarm(snap.is_alarm);
    ui.set_task_edit_open(true);
}

fn apply_event_time_to_ui(ui: &MainWindow, time: &str) {
    let (h, m) = calendar::parse_time_hm(time).unwrap_or((9, 0));
    ui.set_event_edit_time(SharedString::from(format!("{h:02}:{m:02}")));
    ui.set_event_edit_hour(h);
    ui.set_event_edit_minute(m);
}

fn apply_event_edit(ui: &MainWindow, snap: EventEditSnapshot) {
    ui.set_event_edit_id(snap.id);
    ui.set_event_edit_title(SharedString::from(snap.title));
    ui.set_event_edit_category_id(snap.category_id);
    ui.set_event_edit_category_name(SharedString::from(snap.category_name));
    ui.set_event_edit_category_color(snap.category_color);
    ui.set_event_edit_date(SharedString::from(snap.event_date));
    ui.set_event_edit_date_label(SharedString::from(snap.event_date_label));
    apply_event_time_to_ui(ui, &snap.event_time);
    ui.set_event_edit_lead_min(snap.remind_lead_min);
    ui.set_delete_event_confirm_open(false);
    ui.set_event_editor_open(true);
}

fn apply_event_ui(ui: &MainWindow, snap: EventUiSnapshot) {
    let days: Vec<EventDayItem> = snap
        .days
        .into_iter()
        .map(|day| EventDayItem {
            day: day.day,
            in_month: day.in_month,
            is_today: day.is_today,
            is_selected: day.is_selected,
            event_count: day.event_count,
        })
        .collect();
    let events: Vec<EventItemData> = snap
        .selected_events
        .into_iter()
        .map(|event| EventItemData {
            id: event.id,
            title: SharedString::from(event.title),
            time: SharedString::from(event.time),
            category_name: SharedString::from(event.category_name),
            category_color: event.category_color,
            reminder_label: SharedString::from(event.reminder_label),
        })
        .collect();
    ui.set_event_month_label(SharedString::from(snap.month_label));
    ui.set_event_days(ModelRc::new(VecModel::from(days)));
    ui.set_event_selected_date_label(SharedString::from(snap.selected_date_label));
    ui.set_events(ModelRc::new(VecModel::from(events)));
    ui.set_event_month_count(snap.month_event_count);
    ui.set_event_today_count(snap.today_event_count);
    ui.set_event_is_today_selected(snap.is_today_selected);
}

fn apply_trash_snapshot(ui: &MainWindow, snap: TrashUiSnapshot) {
    let rows: Vec<TrashItemData> = snap
        .items
        .into_iter()
        .map(|item| TrashItemData {
            id: item.id,
            is_note: item.is_note,
            is_event: item.is_event,
            title: SharedString::from(item.title),
            subtitle: SharedString::from(item.subtitle),
            category_color: item.category_color,
            deleted_label: SharedString::from(item.deleted_label),
        })
        .collect();
    ui.set_trash_items(ModelRc::new(VecModel::from(rows)));
    ui.set_trash_count(snap.count);
}

fn apply_toast(
    ui: &MainWindow,
    toast_timer: &Rc<Timer>,
    state: &Rc<RefCell<AppState>>,
    toast: ToastRequest,
) {
    toast_timer.stop();
    // Set error/action flags BEFORE status_banner so `changed status-banner` in app.slint sees them!
    ui.set_status_is_error(toast.is_error);
    ui.set_status_action_label(SharedString::from(&toast.action_label));
    ui.set_status_banner(SharedString::from(&toast.text));

    if !toast.is_error && !toast.text.is_empty() {
        let delay_ms = if toast.action_label.is_empty() {
            4000
        } else {
            5500
        };
        let expected_seq = toast.seq;
        let ui_weak = ui.as_weak();
        let state_ref = state.clone();
        toast_timer.start(
            TimerMode::SingleShot,
            Duration::from_millis(delay_ms),
            move || {
                let should_clear = {
                    let mut s = state_ref.borrow_mut();
                    if s.toast_seq == expected_seq {
                        s.pending_undo = None;
                        true
                    } else {
                        false
                    }
                };
                if should_clear {
                    if let Some(ui) = ui_weak.upgrade() {
                        if !ui.get_status_is_error() {
                            ui.set_status_action_label(SharedString::from(""));
                            ui.set_status_is_error(false);
                            ui.set_status_banner(SharedString::from(""));
                        }
                    }
                }
            },
        );
    }
}

fn clear_status_ui(ui: &MainWindow, toast_timer: &Rc<Timer>, state: &Rc<RefCell<AppState>>) {
    toast_timer.stop();
    {
        let mut s = state.borrow_mut();
        s.toast_seq = s.toast_seq.wrapping_add(1);
        s.pending_undo = None;
    }
    ui.set_status_is_error(false);
    ui.set_status_action_label(SharedString::from(""));
    ui.set_status_banner(SharedString::from(""));
}

fn flush_editor_before_switch(
    ui: &MainWindow,
    state: &Rc<RefCell<AppState>>,
    autosave_timer: &Rc<Timer>,
) -> Result<(), ToastRequest> {
    if !ui.get_editor_open() {
        return Ok(());
    }
    autosave_timer.stop();
    let title_raw = ui.get_editor_title().to_string();
    let content = ui.get_editor_content().to_string();
    let category_id = ui.get_editor_category_id().max(1) as i64;
    let pinned = ui.get_editor_pinned();

    let (res, synced_title, saved_note_id, ui_snap) = {
        let mut s = state.borrow_mut();
        s.editor_edit_seq = s.editor_edit_seq.wrapping_add(1);
        if !s.editor_dirty {
            return Ok(());
        }
        let ed_cat = category_id as i32;
        match s.save_editor_fields(&title_raw, &content, category_id, pinned, false) {
            Ok(Some((id, synced))) => (Ok(()), synced, Some(id), Some(s.build_ui_snapshot(ed_cat))),
            Ok(None) => (Ok(()), None, None, None),
            Err(toast) => (Err(toast), None, None, None),
        }
    };

    if let Some(t) = synced_title {
        ui.set_editor_title(SharedString::from(t));
    }
    if let Some(id) = saved_note_id {
        ui.set_editor_note_id(id as i32);
    }
    if let Some(snap) = ui_snap {
        apply_ui_snapshot(ui, snap);
    }
    ui.set_editor_save_state(if res.is_err() { 2 } else { 0 });
    res
}

fn schedule_debounced_autosave(
    ui: &MainWindow,
    state: &Rc<RefCell<AppState>>,
    autosave_timer: &Rc<Timer>,
    toast_timer: &Rc<Timer>,
    expected_seq: u64,
) {
    let ui_weak = ui.as_weak();
    let state_ref = state.clone();
    let toast_timer_ref = toast_timer.clone();
    ui.set_editor_save_state(1); // "Saving…" indicator while the debounce runs
    autosave_timer.start(
        TimerMode::SingleShot,
        Duration::from_millis(1200),
        move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            if !ui.get_editor_open() {
                return;
            }
            let title_raw = ui.get_editor_title().to_string();
            let content = ui.get_editor_content().to_string();
            let category_id = ui.get_editor_category_id().max(1) as i64;
            let pinned = ui.get_editor_pinned();
            let preview_mode = ui.get_editor_preview_mode();

            let (saved_id, synced_title, ui_snap, links_snap, err_toast) = {
                let mut s = state_ref.borrow_mut();
                if s.vault_locked || !s.editor_dirty || s.editor_edit_seq != expected_seq {
                    ui.set_editor_save_state(0);
                    return;
                }
                match s.save_editor_fields(&title_raw, &content, category_id, pinned, false) {
                    Ok(Some((id, synced))) => {
                        let effective_title = synced.as_deref().unwrap_or(title_raw.trim());
                        let links = s.build_editor_links_snapshot(
                            Some(id),
                            effective_title,
                            &content,
                            true,
                        );
                        let snap = s.build_ui_snapshot(category_id as i32);
                        (Some(id), synced, Some(snap), Some(links), None)
                    }
                    Ok(None) => (None, None, None, None, None),
                    Err(toast) => (None, None, None, None, Some(toast)),
                }
            };

            if let Some(t) = synced_title {
                ui.set_editor_title(SharedString::from(t));
            }
            if let Some(id) = saved_id {
                ui.set_editor_note_id(id as i32);
            }
            if let Some(snap) = ui_snap {
                apply_ui_snapshot(&ui, snap);
            }
            if let Some(links) = links_snap {
                apply_editor_links(&ui, links, true);
            }
            if preview_mode && saved_id.is_some() {
                let blocks = blocks_to_preview_data(&parse_markdown_blocks(&content));
                ui.set_editor_preview_blocks(ModelRc::new(VecModel::from(blocks)));
            }
            ui.set_editor_save_state(if err_toast.is_some() { 2 } else { 0 });
            if let Some(toast) = err_toast {
                apply_toast(&ui, &toast_timer_ref, &state_ref, toast);
            }
        },
    );
}

fn process_pending_android_intents(
    ui: &MainWindow,
    state: &Rc<RefCell<AppState>>,
    autosave_timer: &Rc<Timer>,
    toast_timer: &Rc<Timer>,
) {
    let locked = { state.borrow().vault_locked };
    if locked {
        return;
    }

    if let Some(shared_text) = android_bridge::take_pending_shared_text() {
        if let Err(toast) = flush_editor_before_switch(ui, state, autosave_timer) {
            apply_toast(ui, toast_timer, state, toast);
        }
        let ed_cat = ui.get_editor_category_id();
        let (open_snap, ui_snap, toast) = {
            let mut s = state.borrow_mut();
            let is_de = s.is_de();
            let title = extract_shared_note_title(&shared_text, is_de);
            match s.db.as_ref() {
                None => (
                    None,
                    None,
                    Some(s.make_toast(db_unavailable_msg(is_de), true, "")),
                ),
                Some(db) => match db.create_note(&title, &shared_text, 1) {
                    Ok(new_id) => {
                        if let Err(msg) = s.reload_all() {
                            (None, None, Some(s.make_toast(msg, true, "")))
                        } else {
                            s.note_nav_stack.clear();
                            let open = s.prepare_open_note(new_id);
                            let snap = s.build_ui_snapshot(ed_cat);
                            let t = s.make_toast(
                                if is_de {
                                    "Geteilter Text als Notiz gespeichert"
                                } else {
                                    "Saved shared text as note"
                                },
                                false,
                                "",
                            );
                            (open, Some(snap), Some(t))
                        }
                    }
                    Err(e) => (None, None, Some(s.make_err_toast(&e))),
                },
            }
        };
        ui.set_task_edit_open(false);
        ui.set_trash_open(false);
        ui.set_cal_picker_open(false);
        ui.set_active_tab(0);
        if let Some(snap) = ui_snap {
            apply_ui_snapshot(ui, snap);
        }
        if let Some(open) = open_snap {
            apply_open_editor(ui, open);
        }
        if let Some(t) = toast {
            apply_toast(ui, toast_timer, state, t);
        }
        return;
    }

    if let Some(open_task_id) = android_bridge::take_pending_open_task_id() {
        if let Err(toast) = flush_editor_before_switch(ui, state, autosave_timer) {
            apply_toast(ui, toast_timer, state, toast);
        }
        let (task_edit_snap, toast) = {
            let mut s = state.borrow_mut();
            s.editing_note_id = None;
            s.editor_dirty = false;
            s.note_nav_stack.clear();
            let is_de = s.is_de();
            if let Some(snap) = s.build_task_edit_snapshot(open_task_id) {
                if let Some(t) = s.tasks.iter().find(|t| t.id == open_task_id).cloned() {
                    s.task_edit_id = Some(t.id);
                    s.task_edit_due_date = t.due_date;
                    s.task_edit_due_time = t.due_time;
                    s.task_edit_due_label_raw = t.due_label;
                }
                (Some(snap), None)
            } else {
                let t = s.make_toast(
                    if is_de {
                        "Aufgabe nicht mehr vorhanden"
                    } else {
                        "Task is no longer available"
                    },
                    false,
                    "",
                );
                (None, Some(t))
            }
        };
        ui.set_editor_open(false);
        ui.set_trash_open(false);
        ui.set_cal_picker_open(false);
        ui.set_active_tab(1);
        if let Some(snap) = task_edit_snap {
            apply_task_edit(ui, snap);
        }
        if let Some(t) = toast {
            apply_toast(ui, toast_timer, state, t);
        }
        return;
    }

    if let Some(open_event_id) = android_bridge::take_pending_open_event_id() {
        if let Err(toast) = flush_editor_before_switch(ui, state, autosave_timer) {
            apply_toast(ui, toast_timer, state, toast);
        }
        let (event_edit_snap, ui_snap, toast) = {
            let mut s = state.borrow_mut();
            let is_de = s.is_de();
            let snap = s.build_event_edit_snapshot(Some(open_event_id));
            if snap.id >= 0 {
                if let Some((year, month, day)) = calendar::parse_date_ymd(&snap.event_date) {
                    s.event_view_year = year;
                    s.event_view_month = month;
                    s.event_selected_year = year;
                    s.event_selected_month = month;
                    s.event_selected_day = day;
                }
                let ui_snap = s.build_ui_snapshot(ui.get_editor_category_id());
                (Some(snap), Some(ui_snap), None)
            } else {
                let toast = s.make_toast(
                    if is_de {
                        "Termin nicht mehr vorhanden"
                    } else {
                        "Event is no longer available"
                    },
                    false,
                    "",
                );
                (None, None, Some(toast))
            }
        };
        ui.set_editor_open(false);
        ui.set_task_edit_open(false);
        ui.set_trash_open(false);
        ui.set_cal_picker_open(false);
        ui.set_active_tab(2);
        if let Some(snap) = ui_snap {
            apply_ui_snapshot(ui, snap);
        }
        if let Some(snap) = event_edit_snap {
            apply_event_edit(ui, snap);
        }
        if let Some(toast) = toast {
            apply_toast(ui, toast_timer, state, toast);
        }
        return;
    }

    if let Some(action) = android_bridge::take_pending_action() {
        match action.as_str() {
            "new_note" => {
                if let Err(toast) = flush_editor_before_switch(ui, state, autosave_timer) {
                    apply_toast(ui, toast_timer, state, toast);
                }
                let (cat_id, cat_name, cat_color) = {
                    let mut s = state.borrow_mut();
                    s.editing_note_id = None;
                    s.editor_dirty = false;
                    s.editor_edit_seq = s.editor_edit_seq.wrapping_add(1);
                    s.note_nav_stack.clear();
                    let cid = if s.selected_note_category > 0 {
                        s.selected_note_category
                    } else {
                        1
                    };
                    let (cn, cc) = s.category_meta(cid);
                    (cid as i32, cn, cc)
                };
                ui.set_task_edit_open(false);
                ui.set_trash_open(false);
                ui.set_cal_picker_open(false);
                ui.set_active_tab(0);
                ui.set_editor_note_id(-1);
                ui.set_editor_title(SharedString::from(""));
                ui.set_editor_content(SharedString::from(""));
                ui.set_editor_category_id(cat_id);
                ui.set_editor_category_name(SharedString::from(cat_name));
                ui.set_editor_category_color(cat_color);
                ui.set_editor_pinned(false);
                ui.set_editor_cat_picker_open(false);
                ui.set_editor_links_expanded(false);
                ui.set_editor_confirm_delete(false);
                ui.set_editor_preview_mode(false);
                ui.set_editor_preview_blocks(ModelRc::new(VecModel::from(
                    Vec::<MarkdownBlockData>::new(),
                )));
                ui.set_editor_tags(ModelRc::new(VecModel::from(Vec::<SharedString>::new())));
                ui.set_editor_outgoing_links(ModelRc::new(VecModel::from(
                    Vec::<LinkedNoteItem>::new(),
                )));
                ui.set_editor_backlinks(ModelRc::new(VecModel::from(Vec::<LinkedNoteItem>::new())));
                ui.set_can_navigate_back(false);
                ui.set_editor_open(true);
            }
            "new_task" => {
                if let Err(toast) = flush_editor_before_switch(ui, state, autosave_timer) {
                    apply_toast(ui, toast_timer, state, toast);
                }
                {
                    let mut s = state.borrow_mut();
                    s.editing_note_id = None;
                    s.editor_dirty = false;
                    s.note_nav_stack.clear();
                }
                ui.set_editor_open(false);
                ui.set_task_edit_open(false);
                ui.set_trash_open(false);
                ui.set_cal_picker_open(false);
                ui.set_active_tab(1);
                ui.set_task_options_open(true);
            }
            other => {
                log::debug!("Ignoring unknown pending action: {other}");
            }
        }
    }
}

fn sync_insets_and_permissions(ui: &MainWindow, state: &Rc<RefCell<AppState>>) {
    let insets = android_bridge::get_system_insets_dp();
    let perms = (
        android_bridge::has_notification_permission(),
        android_bridge::can_schedule_exact_alarms(),
        android_bridge::can_use_full_screen_intent(),
    );

    let (update_insets, update_perms) = {
        let mut s = state.borrow_mut();
        let ui_in = if s.last_insets != Some(insets) {
            s.last_insets = Some(insets);
            Some(insets)
        } else {
            None
        };
        let ui_p = if s.last_perms != Some(perms) {
            s.last_perms = Some(perms);
            Some(perms)
        } else {
            None
        };
        (ui_in, ui_p)
    };

    if let Some((top, bottom, ime)) = update_insets {
        ui.set_inset_top(top.max(0) as f32);
        ui.set_inset_bottom(bottom.max(0) as f32);
        ui.set_inset_ime(ime.max(0) as f32);
    }
    if let Some((notif, exact, full)) = update_perms {
        ui.set_has_notif_perm(notif);
        ui.set_has_exact_alarm_perm(exact);
        ui.set_has_fullscreen_perm(full);
    }
}

fn finish_vault_import_if_ready(
    ui: &MainWindow,
    state: &Rc<RefCell<AppState>>,
    toast_timer: &Rc<Timer>,
) {
    let result = { state.borrow_mut().poll_import_worker() };
    let Some(result) = result else {
        return;
    };

    let (ui_snap, draft_name, toast, imported) = {
        let mut s = state.borrow_mut();
        match result {
            Ok(summary) => {
                s.note_search.clear();
                s.selected_note_category = 0;
                s.task_filter = TaskFilter::Open;
                s.selected_task_category = 0;
                s.task_search.clear();
                let reload_result = s.reload_after_vault_import();
                let snap = s.build_ui_snapshot(1);
                let is_de = s.is_de();
                let (draft_name, toast) = match reload_result {
                    Ok(()) => {
                        let draft = localize_vault_name(&s.settings.vault_name, is_de);
                        let msg = if is_de {
                            format!(
                                "Importiert: {} Kategorien, {} Notizen, {} Aufgaben, {} Termine",
                                summary.categories, summary.notes, summary.tasks, summary.events
                            )
                        } else {
                            format!(
                                "Imported: {} categories, {} notes, {} tasks, {} events",
                                summary.categories, summary.notes, summary.tasks, summary.events
                            )
                        };
                        let msg = if summary.reminder_cleanup_failures > 0 {
                            if is_de {
                                format!(
                                    "{msg} · {} alte Erinnerungen konnten noch nicht storniert werden",
                                    summary.reminder_cleanup_failures
                                )
                            } else {
                                format!(
                                    "{msg} · {} stale reminders could not be cancelled yet",
                                    summary.reminder_cleanup_failures
                                )
                            }
                        } else {
                            msg
                        };
                        (Some(draft), s.make_toast(msg, false, ""))
                    }
                    Err(msg) => (None, s.make_toast(msg, true, "")),
                };
                (Some(snap), draft_name, toast, true)
            }
            Err(err) => {
                let reload_result = s.reload_after_vault_import();
                let snap = s.build_ui_snapshot(1);
                let toast = match reload_result {
                    Ok(()) => s.make_err_toast(&err),
                    Err(msg) => s.make_toast(msg, true, ""),
                };
                (Some(snap), None, toast, false)
            }
        }
    };

    ui.set_import_in_progress(false);
    if let Some(snap) = ui_snap {
        apply_ui_snapshot(ui, snap);
    }
    if imported {
        close_editors_for_vault_replacement(ui);
        reset_vault_filter_ui(ui);
    }
    if let Some(draft) = draft_name {
        ui.set_vault_name_draft(SharedString::from(draft));
    }
    apply_toast(ui, toast_timer, state, toast);
}

fn poll_saf_operations(ui: &MainWindow, state: &Rc<RefCell<AppState>>, toast_timer: &Rc<Timer>) {
    let (export_pending, import_pending) = {
        let s = state.borrow();
        (s.saf_export_pending, s.saf_import_pending)
    };

    if export_pending {
        if let Some(status) = android_bridge::poll_saf_export_status() {
            let toast = {
                let mut s = state.borrow_mut();
                s.saf_export_pending = false;
                let is_de = s.is_de();
                match status {
                    1 => s.make_toast(
                        if is_de {
                            "Backup erfolgreich exportiert"
                        } else {
                            "Backup exported successfully"
                        },
                        false,
                        "",
                    ),
                    -1 => s.make_toast(
                        if is_de {
                            "Backup-Export abgebrochen"
                        } else {
                            "Backup export cancelled"
                        },
                        false,
                        "",
                    ),
                    _ => s.make_toast(
                        if is_de {
                            "Backup-Export fehlgeschlagen"
                        } else {
                            "Backup export failed"
                        },
                        true,
                        "",
                    ),
                }
            };
            apply_toast(ui, toast_timer, state, toast);
        }
    }

    if import_pending {
        if let Some(status) = android_bridge::poll_saf_import_status() {
            match status {
                1 => {
                    let raw_opt = android_bridge::poll_saf_import_result();
                    let (confirm_message, toast) = {
                        let mut s = state.borrow_mut();
                        s.saf_import_pending = false;
                        match raw_opt {
                            None => {
                                let is_de = s.is_de();
                                (
                                    None,
                                    Some(s.make_toast(
                                        if is_de {
                                            "Importierte Datei konnte nicht gelesen werden"
                                        } else {
                                            "Could not read imported file"
                                        },
                                        true,
                                        "",
                                    )),
                                )
                            }
                            Some(raw_json) => match s.stage_vault_import(raw_json) {
                                Ok(summary) => {
                                    let msg = if s.is_de() {
                                        format!(
                                            "Das Backup enthält {} Kategorien, {} Notizen, {} Aufgaben und {} Termine. Der Import ersetzt alle aktuellen Vault-Daten. Fortfahren?",
                                            summary.categories,
                                            summary.notes,
                                            summary.tasks,
                                            summary.events
                                        )
                                    } else {
                                        format!(
                                            "This backup contains {} categories, {} notes, {} tasks and {} events. Importing will replace all current vault data. Continue?",
                                            summary.categories,
                                            summary.notes,
                                            summary.tasks,
                                            summary.events
                                        )
                                    };
                                    (Some(msg), None)
                                }
                                Err(err) => (None, Some(s.make_err_toast(&err))),
                            },
                        }
                    };
                    if let Some(message) = confirm_message {
                        ui.set_import_confirm_message(SharedString::from(message));
                        ui.set_import_confirm_open(true);
                    } else if let Some(toast) = toast {
                        apply_toast(ui, toast_timer, state, toast);
                    }
                }
                -1 => {
                    let toast = {
                        let mut s = state.borrow_mut();
                        s.saf_import_pending = false;
                        let is_de = s.is_de();
                        s.make_toast(
                            if is_de {
                                "Backup-Import abgebrochen"
                            } else {
                                "Backup import cancelled"
                            },
                            false,
                            "",
                        )
                    };
                    apply_toast(ui, toast_timer, state, toast);
                }
                -2 => {
                    let toast = {
                        let mut s = state.borrow_mut();
                        s.saf_import_pending = false;
                        let is_de = s.is_de();
                        s.make_toast(
                            if is_de {
                                "Backup-Import fehlgeschlagen"
                            } else {
                                "Backup import failed"
                            },
                            true,
                            "",
                        )
                    };
                    apply_toast(ui, toast_timer, state, toast);
                }
                _ => {}
            }
        }
    }
}

pub fn init_and_run_ui(db_path: Option<PathBuf>) {
    let mut db_error: Option<String> = None;
    let db = match db_path {
        Some(p) => match VaultDb::open(&p) {
            Ok(db) => Some(db),
            Err(e) => {
                log::error!("Failed to open VaultDb at {:?}: {}", p, e);
                db_error = Some(format!("Database error: {e}"));
                None
            }
        },
        None => {
            log::error!("No database path provided");
            db_error = Some("Storage path unavailable".to_string());
            None
        }
    };

    let ui = MainWindow::new().expect("Failed to create MainWindow");
    let state = Rc::new(RefCell::new(AppState::new(db)));
    let autosave_timer = Rc::new(Timer::default());
    let toast_timer = Rc::new(Timer::default());
    let poll_timer = Rc::new(Timer::default());

    let (init_snap, init_draft, init_tab, init_compact, init_task_filter, init_task_cat, init_err) = {
        let mut s = state.borrow_mut();
        let startup_err = s.load_startup_state().err();
        if !s.vault_locked {
            s.reschedule_all_pending_reminders();
        }
        let snap = s.build_ui_snapshot(1);
        let draft = localize_vault_name(&s.settings.vault_name, s.is_de());
        let tab = s.active_tab;
        let compact = s.compact_notes;
        let tf = s.task_filter as i32;
        let tcat = s.selected_task_category as i32;
        (snap, draft, tab, compact, tf, tcat, startup_err)
    };

    apply_ui_snapshot(&ui, init_snap);
    ui.set_vault_name_draft(SharedString::from(init_draft));
    ui.set_active_tab(init_tab);
    ui.set_compact_notes(init_compact);
    ui.set_task_filter(init_task_filter);
    ui.set_selected_task_category(init_task_cat);

    sync_insets_and_permissions(&ui, &state);
    process_pending_android_intents(&ui, &state, &autosave_timer, &toast_timer);

    if let Some(err) = db_error.or(init_err) {
        let toast = {
            let mut s = state.borrow_mut();
            s.make_toast(err, true, "")
        };
        apply_toast(&ui, &toast_timer, &state, toast);
    }

    // 250ms timer: insets, permissions, UI prefs persistence, pending Android intents, SAF polling
    {
        let ui_weak = ui.as_weak();
        let state_ref = state.clone();
        let autosave_ref = autosave_timer.clone();
        let toast_ref = toast_timer.clone();
        poll_timer.start(TimerMode::Repeated, Duration::from_millis(250), move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            sync_insets_and_permissions(&ui, &state_ref);
            finish_vault_import_if_ready(&ui, &state_ref, &toast_ref);
            if state_ref.borrow().import_in_progress {
                return;
            }

            // Persist UI preferences modified purely on the Slint side (active-tab, compact-notes)
            let cur_tab = ui.get_active_tab();
            let cur_compact = ui.get_compact_notes();
            let rolled_snap = {
                let mut s = state_ref.borrow_mut();
                if cur_tab != s.active_tab {
                    s.active_tab = cur_tab;
                    s.persist_setting_kv(KV_ACTIVE_TAB, &cur_tab.to_string());
                }
                if cur_compact != s.compact_notes {
                    s.compact_notes = cur_compact;
                    s.persist_setting_kv(KV_COMPACT_NOTES, if cur_compact { "1" } else { "0" });
                }
                // Bei Tageswechsel (ca. alle 30s prüfen) vergangene wiederkehrende Aufgaben weiterrücken.
                s.day_check_ticks = s.day_check_ticks.wrapping_add(1);
                if !s.vault_locked && s.day_check_ticks.is_multiple_of(120) {
                    let now = android_bridge::get_local_date_time();
                    let today = (now.0, now.1, now.2);
                    if today != s.last_checked_ymd {
                        s.last_checked_ymd = today;
                        let advanced = s
                            .db
                            .as_ref()
                            .and_then(|db| db.advance_past_recurring_tasks(now).ok())
                            .unwrap_or(0);
                        if advanced > 0 && s.reload_all().is_ok() {
                            s.reschedule_all_pending_reminders();
                            Some(s.build_ui_snapshot(ui.get_editor_category_id()))
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                }
            };
            if let Some(snap) = rolled_snap {
                apply_ui_snapshot(&ui, snap);
            }

            process_pending_android_intents(&ui, &state_ref, &autosave_ref, &toast_ref);
            poll_saf_operations(&ui, &state_ref, &toast_ref);
        });
    }

    // ---- Note callbacks ----
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_search_notes_changed(move |q| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let ed_cat = ui.get_editor_category_id();
            let snap = {
                let mut s = state.borrow_mut();
                s.note_search = q.to_string();
                s.build_ui_snapshot(ed_cat)
            };
            apply_ui_snapshot(&ui, snap);
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_select_note_category(move |cat_id| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let ed_cat = ui.get_editor_category_id();
            let snap = {
                let mut s = state.borrow_mut();
                s.selected_note_category = cat_id as i64;
                s.build_ui_snapshot(ed_cat)
            };
            ui.set_selected_note_category(cat_id);
            apply_ui_snapshot(&ui, snap);
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_toggle_note_sort(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let ed_cat = ui.get_editor_category_id();
            let snap = {
                let mut s = state.borrow_mut();
                s.note_sort_alpha = !s.note_sort_alpha;
                let flag = if s.note_sort_alpha { "1" } else { "0" };
                s.persist_setting_kv(KV_NOTE_SORT_ALPHA, flag);
                s.build_ui_snapshot(ed_cat)
            };
            apply_ui_snapshot(&ui, snap);
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let toast_timer = toast_timer.clone();
        let autosave_timer = autosave_timer.clone();
        ui.on_select_editor_category(move |cat_id| {
            let Some(ui) = ui_weak.upgrade() else { return };
            autosave_timer.stop();
            let title_raw = ui.get_editor_title().to_string();
            let content = ui.get_editor_content().to_string();
            let pinned = ui.get_editor_pinned();
            let target_cat = cat_id.max(1) as i64;

            let (cat_name, cat_color, saved_id, synced_title, ui_snap, err_toast) = {
                let mut s = state.borrow_mut();
                let (cn, cc) = s.category_meta(target_cat);
                let should_persist = s.editing_note_id.is_some()
                    || !title_raw.trim().is_empty()
                    || !content.trim().is_empty();
                if should_persist {
                    match s.save_editor_fields(&title_raw, &content, target_cat, pinned, false) {
                        Ok(Some((id, synced))) => {
                            let snap = s.build_ui_snapshot(cat_id);
                            (cn, cc, Some(id), synced, Some(snap), None)
                        }
                        Ok(None) => (cn, cc, None, None, None, None),
                        Err(toast) => (cn, cc, None, None, None, Some(toast)),
                    }
                } else {
                    (cn, cc, None, None, None, None)
                }
            };

            ui.set_editor_category_id(cat_id);
            ui.set_editor_category_name(SharedString::from(cat_name));
            ui.set_editor_category_color(cat_color);
            if let Some(t) = synced_title {
                ui.set_editor_title(SharedString::from(t));
            }
            if let Some(id) = saved_id {
                ui.set_editor_note_id(id as i32);
            }
            if let Some(snap) = ui_snap {
                apply_ui_snapshot(&ui, snap);
            }
            if let Some(toast) = err_toast {
                apply_toast(&ui, &toast_timer, &state, toast);
            }
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let autosave_timer = autosave_timer.clone();
        let toast_timer = toast_timer.clone();
        ui.on_create_new_note(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            if let Err(toast) = flush_editor_before_switch(&ui, &state, &autosave_timer) {
                apply_toast(&ui, &toast_timer, &state, toast);
                return;
            }
            let (cat_id, cat_name, cat_color) = {
                let mut s = state.borrow_mut();
                s.editing_note_id = None;
                s.editor_dirty = false;
                s.editor_edit_seq = s.editor_edit_seq.wrapping_add(1);
                s.note_nav_stack.clear();
                let cid = if s.selected_note_category > 0 {
                    s.selected_note_category
                } else {
                    1
                };
                let (cn, cc) = s.category_meta(cid);
                (cid as i32, cn, cc)
            };

            ui.set_editor_note_id(-1);
            ui.set_editor_title(SharedString::from(""));
            ui.set_editor_content(SharedString::from(""));
            ui.set_editor_category_id(cat_id);
            ui.set_editor_category_name(SharedString::from(cat_name));
            ui.set_editor_category_color(cat_color);
            ui.set_editor_pinned(false);
            ui.set_editor_cat_picker_open(false);
            ui.set_editor_links_expanded(false);
            ui.set_editor_confirm_delete(false);
            ui.set_editor_focus_body_on_edit(false);
            ui.set_editor_preview_mode(false);
            ui.set_editor_preview_blocks(ModelRc::new(VecModel::from(
                Vec::<MarkdownBlockData>::new(),
            )));
            ui.set_editor_tags(ModelRc::new(VecModel::from(Vec::<SharedString>::new())));
            ui.set_editor_outgoing_links(ModelRc::new(
                VecModel::from(Vec::<LinkedNoteItem>::new()),
            ));
            ui.set_editor_backlinks(ModelRc::new(VecModel::from(Vec::<LinkedNoteItem>::new())));
            ui.set_can_navigate_back(false);
            ui.set_editor_save_state(0);
            ui.set_editor_open(true);
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let autosave_timer = autosave_timer.clone();
        let toast_timer = toast_timer.clone();
        ui.on_open_note(move |note_id| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let target_id = note_id as i64;
            let was_open = ui.get_editor_open();

            if was_open {
                let same_note = { state.borrow().editing_note_id == Some(target_id) };
                if same_note {
                    return;
                }
                if let Err(toast) = flush_editor_before_switch(&ui, &state, &autosave_timer) {
                    apply_toast(&ui, &toast_timer, &state, toast);
                    return;
                }
            }

            let (open_snap, err_toast) = {
                let mut s = state.borrow_mut();
                if was_open {
                    if let Some(prev_id) = s.editing_note_id {
                        if prev_id != target_id && s.note_nav_stack.last().copied() != Some(prev_id)
                        {
                            s.note_nav_stack.push(prev_id);
                        }
                    }
                } else {
                    s.note_nav_stack.clear();
                }

                if let Some(snap) = s.prepare_open_note(target_id) {
                    (Some(snap), None)
                } else {
                    let is_de = s.is_de();
                    let t = s.make_toast(
                        if is_de {
                            "Notiz nicht gefunden"
                        } else {
                            "Note not found"
                        },
                        true,
                        "",
                    );
                    (None, Some(t))
                }
            };

            if let Some(snap) = open_snap {
                apply_open_editor(&ui, snap);
            }
            if let Some(toast) = err_toast {
                apply_toast(&ui, &toast_timer, &state, toast);
            }
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let autosave_timer = autosave_timer.clone();
        let toast_timer = toast_timer.clone();
        ui.on_open_or_create_linked_note(move |target_title| {
            let Some(ui) = ui_weak.upgrade() else { return };
            if let Err(toast) = flush_editor_before_switch(&ui, &state, &autosave_timer) {
                apply_toast(&ui, &toast_timer, &state, toast);
                return;
            }
            let ed_cat = ui.get_editor_category_id();
            let target = target_title.trim().to_string();
            if target.is_empty() {
                return;
            }

            let (open_snap, ui_snap, toast) = {
                let mut s = state.borrow_mut();
                let is_de = s.is_de();
                let prev_id = s.editing_note_id;
                let target_lower = target.to_lowercase();
                let existing_id = s
                    .notes
                    .iter()
                    .find(|n| n.title.to_lowercase() == target_lower)
                    .map(|n| n.id);

                if let Some(id) = existing_id {
                    if let Some(prev) = prev_id {
                        if prev != id && s.note_nav_stack.last().copied() != Some(prev) {
                            s.note_nav_stack.push(prev);
                        }
                    }
                    (s.prepare_open_note(id), None, None)
                } else {
                    let created = match s.db.as_ref() {
                        None => Err(s.make_toast(db_unavailable_msg(is_de), true, "")),
                        Some(db) => {
                            let body = format!("# {target}\n\n");
                            db.create_note(&target, &body, 1)
                                .map_err(|e| s.make_err_toast(&e))
                        }
                    };
                    match created {
                        Ok(new_id) => {
                            if let Err(msg) = s.reload_all() {
                                (None, None, Some(s.make_toast(msg, true, "")))
                            } else {
                                if let Some(prev) = prev_id {
                                    if prev != new_id
                                        && s.note_nav_stack.last().copied() != Some(prev)
                                    {
                                        s.note_nav_stack.push(prev);
                                    }
                                }
                                let open = s.prepare_open_note(new_id);
                                let snap = s.build_ui_snapshot(ed_cat);
                                let msg = if is_de {
                                    format!("Verknüpfte Notiz '{target}' erstellt")
                                } else {
                                    format!("Created linked note '{target}'")
                                };
                                let t = s.make_toast(msg, false, "");
                                (open, Some(snap), Some(t))
                            }
                        }
                        Err(err_toast) => (None, None, Some(err_toast)),
                    }
                }
            };

            if let Some(snap) = ui_snap {
                apply_ui_snapshot(&ui, snap);
            }
            if let Some(open) = open_snap {
                apply_open_editor(&ui, open);
            }
            if let Some(t) = toast {
                apply_toast(&ui, &toast_timer, &state, t);
            }
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let autosave_timer = autosave_timer.clone();
        let toast_timer = toast_timer.clone();
        ui.on_navigate_back_note(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            if let Err(toast) = flush_editor_before_switch(&ui, &state, &autosave_timer) {
                apply_toast(&ui, &toast_timer, &state, toast);
                return;
            }
            let (open_snap, can_back) = {
                let mut s = state.borrow_mut();
                let mut found_snap = None;
                while let Some(prev_id) = s.note_nav_stack.pop() {
                    if let Some(snap) = s.prepare_open_note(prev_id) {
                        found_snap = Some(snap);
                        break;
                    }
                }
                let can_back = !s.note_nav_stack.is_empty();
                (found_snap, can_back)
            };

            if let Some(snap) = open_snap {
                apply_open_editor(&ui, snap);
            } else {
                ui.set_can_navigate_back(can_back);
            }
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let autosave_timer = autosave_timer.clone();
        let toast_timer = toast_timer.clone();
        ui.on_save_editor_note(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            autosave_timer.stop();
            let title_raw = ui.get_editor_title().to_string();
            let content = ui.get_editor_content().to_string();
            let category_id = ui.get_editor_category_id().max(1) as i64;
            let pinned = ui.get_editor_pinned();
            let preview_mode = ui.get_editor_preview_mode();

            let (saved_id, synced_title, ui_snap, links_snap, toast) = {
                let mut s = state.borrow_mut();
                let is_de = s.is_de();
                match s.save_editor_fields(&title_raw, &content, category_id, pinned, true) {
                    Ok(Some((id, synced))) => {
                        let effective_title = synced.as_deref().unwrap_or(title_raw.trim());
                        let links = s.build_editor_links_snapshot(
                            Some(id),
                            effective_title,
                            &content,
                            true,
                        );
                        let snap = s.build_ui_snapshot(category_id as i32);
                        let msg = if is_de {
                            "Notiz gespeichert"
                        } else {
                            "Note saved to vault"
                        };
                        let t = s.make_toast(msg, false, "");
                        (Some(id), synced, Some(snap), Some(links), t)
                    }
                    Ok(None) => (None, None, None, None, s.make_toast("", false, "")),
                    Err(err_toast) => (None, None, None, None, err_toast),
                }
            };

            if let Some(t) = synced_title {
                ui.set_editor_title(SharedString::from(t));
            }
            if let Some(id) = saved_id {
                ui.set_editor_note_id(id as i32);
            }
            if let Some(snap) = ui_snap {
                apply_ui_snapshot(&ui, snap);
            }
            if let Some(links) = links_snap {
                apply_editor_links(&ui, links, true);
            }
            if preview_mode {
                let blocks = blocks_to_preview_data(&parse_markdown_blocks(&content));
                ui.set_editor_preview_blocks(ModelRc::new(VecModel::from(blocks)));
            }
            ui.set_editor_save_state(if toast.is_error { 2 } else { 0 });
            if !toast.text.is_empty() {
                apply_toast(&ui, &toast_timer, &state, toast);
            }
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let autosave_timer = autosave_timer.clone();
        let toast_timer = toast_timer.clone();
        ui.on_close_editor(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            autosave_timer.stop();
            let title_raw = ui.get_editor_title().to_string();
            let content = ui.get_editor_content().to_string();
            let category_id = ui.get_editor_category_id().max(1) as i64;
            let pinned = ui.get_editor_pinned();

            let (should_close, synced_title, ui_snap, err_toast) = {
                let mut s = state.borrow_mut();
                s.editor_edit_seq = s.editor_edit_seq.wrapping_add(1);
                let is_empty_draft = s.editing_note_id.is_none()
                    && title_raw.trim().is_empty()
                    && content.trim().is_empty()
                    && !pinned;

                if is_empty_draft {
                    s.editing_note_id = None;
                    s.editor_dirty = false;
                    s.note_nav_stack.clear();
                    (true, None, None, None)
                } else if s.editor_dirty {
                    let db_missing = s.db.is_none();
                    match s.save_editor_fields(&title_raw, &content, category_id, pinned, false) {
                        Ok(res) => {
                            let synced = res.and_then(|(_, st)| st);
                            s.editing_note_id = None;
                            s.editor_dirty = false;
                            s.note_nav_stack.clear();
                            let snap = s.build_ui_snapshot(category_id as i32);
                            (true, synced, Some(snap), None)
                        }
                        Err(toast) => {
                            // If DB is completely missing at startup, let user exit the editor rather than trapping them.
                            if db_missing {
                                s.editing_note_id = None;
                                s.editor_dirty = false;
                                s.note_nav_stack.clear();
                                (true, None, None, Some(toast))
                            } else {
                                (false, None, None, Some(toast))
                            }
                        }
                    }
                } else {
                    s.editing_note_id = None;
                    s.note_nav_stack.clear();
                    (true, None, None, None)
                }
            };

            if let Some(t) = synced_title {
                ui.set_editor_title(SharedString::from(t));
            }
            if let Some(snap) = ui_snap {
                apply_ui_snapshot(&ui, snap);
            }
            ui.set_editor_save_state(if err_toast.is_some() { 2 } else { 0 });
            if should_close {
                ui.set_editor_preview_mode(false);
                ui.set_editor_preview_blocks(ModelRc::new(VecModel::from(
                    Vec::<MarkdownBlockData>::new(),
                )));
                ui.set_can_navigate_back(false);
                ui.set_editor_open(false);
            }
            if let Some(toast) = err_toast {
                apply_toast(&ui, &toast_timer, &state, toast);
            }
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let autosave_timer = autosave_timer.clone();
        let toast_timer = toast_timer.clone();
        ui.on_toggle_editor_pin(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            autosave_timer.stop();
            let new_pinned = !ui.get_editor_pinned();
            ui.set_editor_pinned(new_pinned);

            let title_raw = ui.get_editor_title().to_string();
            let content = ui.get_editor_content().to_string();
            let category_id = ui.get_editor_category_id().max(1) as i64;

            let (saved_id, synced_title, ui_snap, err_toast) = {
                let mut s = state.borrow_mut();
                let should_persist = s.editing_note_id.is_some()
                    || !title_raw.trim().is_empty()
                    || !content.trim().is_empty();
                if should_persist {
                    match s.save_editor_fields(&title_raw, &content, category_id, new_pinned, false)
                    {
                        Ok(Some((id, synced))) => {
                            let snap = s.build_ui_snapshot(category_id as i32);
                            (Some(id), synced, Some(snap), None)
                        }
                        Ok(None) => (None, None, None, None),
                        Err(toast) => (None, None, None, Some(toast)),
                    }
                } else {
                    (None, None, None, None)
                }
            };

            if let Some(t) = synced_title {
                ui.set_editor_title(SharedString::from(t));
            }
            if let Some(id) = saved_id {
                ui.set_editor_note_id(id as i32);
            }
            if let Some(snap) = ui_snap {
                apply_ui_snapshot(&ui, snap);
            }
            if let Some(toast) = err_toast {
                apply_toast(&ui, &toast_timer, &state, toast);
            }
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let autosave_timer = autosave_timer.clone();
        let toast_timer = toast_timer.clone();
        ui.on_delete_editor_note(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            autosave_timer.stop();
            let ed_cat = ui.get_editor_category_id();

            let (closed, ui_snap, toast) = {
                let mut s = state.borrow_mut();
                s.editor_edit_seq = s.editor_edit_seq.wrapping_add(1);
                let is_de = s.is_de();
                match s.editing_note_id {
                    None => {
                        // Unsaved draft -> discard cleanly
                        s.editor_dirty = false;
                        s.note_nav_stack.clear();
                        (true, None, None)
                    }
                    Some(id) => match s.db.as_ref() {
                        None => (
                            false,
                            None,
                            Some(s.make_toast(db_unavailable_msg(is_de), true, "")),
                        ),
                        Some(db) => match db.soft_delete_note(id) {
                            Ok(()) => {
                                s.editing_note_id = None;
                                s.editor_dirty = false;
                                s.note_nav_stack.clear();
                                s.pending_undo = Some(UndoAction::RestoreNote(id));
                                match s.reload_all() {
                                    Ok(()) => {
                                        let snap = s.build_ui_snapshot(ed_cat);
                                        let msg = if is_de {
                                            "Notiz in Papierkorb verschoben"
                                        } else {
                                            "Note moved to Trash"
                                        };
                                        let undo_lbl = if is_de { "Rückgängig" } else { "Undo" };
                                        let t = s.make_toast(msg, false, undo_lbl);
                                        (true, Some(snap), Some(t))
                                    }
                                    Err(msg) => (true, None, Some(s.make_toast(msg, true, ""))),
                                }
                            }
                            Err(e) => (false, None, Some(s.make_err_toast(&e))),
                        },
                    },
                }
            };

            if closed {
                ui.set_editor_preview_mode(false);
                ui.set_editor_preview_blocks(ModelRc::new(VecModel::from(
                    Vec::<MarkdownBlockData>::new(),
                )));
                ui.set_can_navigate_back(false);
                ui.set_editor_open(false);
            }
            if let Some(snap) = ui_snap {
                apply_ui_snapshot(&ui, snap);
            }
            if let Some(t) = toast {
                apply_toast(&ui, &toast_timer, &state, t);
            }
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let autosave_timer = autosave_timer.clone();
        let toast_timer = toast_timer.clone();
        ui.on_insert_markdown_snippet(move |snippet| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let existing = ui.get_editor_content().to_string();
            let content = append_markdown_snippet(&existing, &snippet);
            ui.set_editor_content(SharedString::from(&content));
            let title = ui.get_editor_title().to_string();

            let (links, edit_seq) = {
                let mut s = state.borrow_mut();
                s.editor_dirty = true;
                s.editor_edit_seq = s.editor_edit_seq.wrapping_add(1);
                let seq = s.editor_edit_seq;
                let ed_id = s.editing_note_id;
                let l = s.build_editor_links_snapshot(ed_id, &title, &content, false);
                (l, seq)
            };

            apply_editor_links(&ui, links, false);
            schedule_debounced_autosave(&ui, &state, &autosave_timer, &toast_timer, edit_seq);
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let autosave_timer = autosave_timer.clone();
        let toast_timer = toast_timer.clone();
        ui.on_editor_content_changed(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let title = ui.get_editor_title().to_string();
            let content = ui.get_editor_content().to_string();

            // O(current note) only — no O(N) backlink scan per keystroke!
            let (links, edit_seq) = {
                let mut s = state.borrow_mut();
                s.editor_dirty = true;
                s.editor_edit_seq = s.editor_edit_seq.wrapping_add(1);
                let seq = s.editor_edit_seq;
                let ed_id = s.editing_note_id;
                let l = s.build_editor_links_snapshot(ed_id, &title, &content, false);
                (l, seq)
            };

            apply_editor_links(&ui, links, false);
            schedule_debounced_autosave(&ui, &state, &autosave_timer, &toast_timer, edit_seq);
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let autosave_timer = autosave_timer.clone();
        let toast_timer = toast_timer.clone();
        ui.on_toggle_editor_preview(move |preview_mode| {
            let Some(ui) = ui_weak.upgrade() else { return };
            if !preview_mode {
                return;
            }
            if let Err(toast) = flush_editor_before_switch(&ui, &state, &autosave_timer) {
                apply_toast(&ui, &toast_timer, &state, toast);
            }
            let content = ui.get_editor_content().to_string();
            let blocks = blocks_to_preview_data(&parse_markdown_blocks(&content));
            ui.set_editor_preview_blocks(ModelRc::new(VecModel::from(blocks)));
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let autosave_timer = autosave_timer.clone();
        let toast_timer = toast_timer.clone();
        ui.on_toggle_preview_checkbox(move |line_idx| {
            if line_idx < 0 {
                return;
            }
            let Some(ui) = ui_weak.upgrade() else { return };
            let content = ui.get_editor_content().to_string();
            let Some(updated_content) = toggle_markdown_checkbox(&content, line_idx as usize)
            else {
                return;
            };
            ui.set_editor_content(SharedString::from(&updated_content));

            let blocks = blocks_to_preview_data(&parse_markdown_blocks(&updated_content));
            ui.set_editor_preview_blocks(ModelRc::new(VecModel::from(blocks)));

            autosave_timer.stop();
            let title_raw = ui.get_editor_title().to_string();
            let category_id = ui.get_editor_category_id().max(1) as i64;
            let pinned = ui.get_editor_pinned();

            let (saved_id, synced_title, ui_snap, links_snap, err_toast) = {
                let mut s = state.borrow_mut();
                match s.save_editor_fields(&title_raw, &updated_content, category_id, pinned, false)
                {
                    Ok(Some((id, synced))) => {
                        let effective_title = synced.as_deref().unwrap_or(title_raw.trim());
                        let links = s.build_editor_links_snapshot(
                            Some(id),
                            effective_title,
                            &updated_content,
                            true,
                        );
                        let snap = s.build_ui_snapshot(category_id as i32);
                        (Some(id), synced, Some(snap), Some(links), None)
                    }
                    Ok(None) => (None, None, None, None, None),
                    Err(toast) => (None, None, None, None, Some(toast)),
                }
            };

            if let Some(t) = synced_title {
                ui.set_editor_title(SharedString::from(t));
            }
            if let Some(id) = saved_id {
                ui.set_editor_note_id(id as i32);
            }
            if let Some(snap) = ui_snap {
                apply_ui_snapshot(&ui, snap);
            }
            if let Some(links) = links_snap {
                apply_editor_links(&ui, links, true);
            }
            ui.set_editor_save_state(if err_toast.is_some() { 2 } else { 0 });
            if let Some(toast) = err_toast {
                apply_toast(&ui, &toast_timer, &state, toast);
            }
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let autosave_timer = autosave_timer.clone();
        let toast_timer = toast_timer.clone();
        ui.on_share_current_note(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            if let Err(toast) = flush_editor_before_switch(&ui, &state, &autosave_timer) {
                apply_toast(&ui, &toast_timer, &state, toast);
                return;
            }
            let title = ui.get_editor_title().trim().to_string();
            let content = ui.get_editor_content().to_string();
            let (is_de, empty_toast) = {
                let mut s = state.borrow_mut();
                let is_de = s.is_de();
                if title.is_empty() && content.trim().is_empty() {
                    let msg = if is_de {
                        "Notiz ist leer — nichts zum Teilen"
                    } else {
                        "Note is empty — nothing to share"
                    };
                    (is_de, Some(s.make_toast(msg, false, "")))
                } else {
                    (is_de, None)
                }
            };
            if let Some(t) = empty_toast {
                apply_toast(&ui, &toast_timer, &state, t);
                return;
            }

            let share_title = if title.is_empty() {
                if is_de {
                    "VaultNotes Notiz".to_string()
                } else {
                    "VaultNotes Note".to_string()
                }
            } else {
                title.clone()
            };
            let share_body = if content.trim().is_empty() {
                share_title.clone()
            } else if title.is_empty() || content.trim_start().starts_with(&format!("# {title}")) {
                content
            } else {
                format!("{title}\n\n{content}")
            };
            android_bridge::share_text(&share_title, &share_body);
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let autosave_timer = autosave_timer.clone();
        let toast_timer = toast_timer.clone();
        ui.on_extract_todos_from_note(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            if let Err(toast) = flush_editor_before_switch(&ui, &state, &autosave_timer) {
                apply_toast(&ui, &toast_timer, &state, toast);
                return;
            }
            let content = ui.get_editor_content().to_string();
            let cat_id = ui.get_editor_category_id().max(1) as i64;
            let todos = extract_markdown_todos(&content);

            let (ui_snap, toast) = {
                let mut s = state.borrow_mut();
                let is_de = s.is_de();
                if todos.is_empty() {
                    let msg = if is_de {
                        "Keine neuen '- [ ]' Aufgaben in dieser Notiz gefunden"
                    } else {
                        "No new '- [ ]' tasks found in this note"
                    };
                    (None, s.make_toast(msg, false, ""))
                } else {
                    let mut existing_open: HashSet<String> = s
                        .tasks
                        .iter()
                        .filter(|t| !t.is_done)
                        .map(|t| t.title.to_lowercase())
                        .collect();

                    let res: Result<usize, ToastRequest> = match s.db.as_ref() {
                        None => Err(s.make_toast(db_unavailable_msg(is_de), true, "")),
                        Some(db) => {
                            let mut added = 0usize;
                            let mut err_out = None;
                            for todo in todos {
                                let key = todo.to_lowercase();
                                if existing_open.insert(key) {
                                    match db.add_task(&todo, Priority::Medium, "Today", cat_id) {
                                        Ok(_) => added += 1,
                                        Err(e) => {
                                            err_out = Some(s.make_err_toast(&e));
                                            break;
                                        }
                                    }
                                }
                            }
                            if let Some(et) = err_out {
                                Err(et)
                            } else {
                                Ok(added)
                            }
                        }
                    };

                    match res {
                        Err(et) => {
                            let _ = s.reload_all();
                            let snap = s.build_ui_snapshot(cat_id as i32);
                            (Some(snap), et)
                        }
                        Ok(added) => {
                            if let Err(msg) = s.reload_all() {
                                (None, s.make_toast(msg, true, ""))
                            } else {
                                let snap = s.build_ui_snapshot(cat_id as i32);
                                let msg = if added > 0 {
                                    if is_de {
                                        format!("{added} offene Aufgabe(n) zu Aufgaben hinzugefügt")
                                    } else {
                                        format!("Sent {added} open task(s) to Task Planner")
                                    }
                                } else if is_de {
                                    "Keine neuen '- [ ]' Aufgaben in dieser Notiz gefunden"
                                        .to_string()
                                } else {
                                    "No new '- [ ]' tasks found in this note".to_string()
                                };
                                (Some(snap), s.make_toast(msg, false, ""))
                            }
                        }
                    }
                }
            };

            if let Some(snap) = ui_snap {
                apply_ui_snapshot(&ui, snap);
            }
            apply_toast(&ui, &toast_timer, &state, toast);
        });
    }

    // ---- Task callbacks ----
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_set_task_filter(move |f| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let ed_cat = ui.get_editor_category_id();
            let snap = {
                let mut s = state.borrow_mut();
                s.task_filter = TaskFilter::from_i32(f);
                s.persist_setting_kv(KV_TASK_FILTER, &f.to_string());
                s.build_ui_snapshot(ed_cat)
            };
            ui.set_task_filter(f);
            apply_ui_snapshot(&ui, snap);
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_select_task_category(move |cat_id| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let ed_cat = ui.get_editor_category_id();
            let snap = {
                let mut s = state.borrow_mut();
                s.selected_task_category = cat_id as i64;
                s.persist_setting_kv(KV_TASK_CATEGORY_ID, &cat_id.to_string());
                s.build_ui_snapshot(ed_cat)
            };
            ui.set_selected_task_category(cat_id);
            apply_ui_snapshot(&ui, snap);
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_task_search_changed(move |q| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let ed_cat = ui.get_editor_category_id();
            let snap = {
                let mut s = state.borrow_mut();
                s.task_search = q.to_string();
                s.build_ui_snapshot(ed_cat)
            };
            apply_ui_snapshot(&ui, snap);
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let toast_timer = toast_timer.clone();
        ui.on_add_task(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let title = ui.get_new_task_title().to_string();
            if title.trim().is_empty() {
                return;
            }
            let prio = Priority::from_i32(ui.get_new_task_priority());
            let due = ui.get_new_task_due().to_string();
            let cat_id = ui.get_new_task_category_id().max(1) as i64;
            let ed_cat = ui.get_editor_category_id();

            let (clear_form, ui_snap, toast) = {
                let mut s = state.borrow_mut();
                let is_de = s.is_de();
                let quick_sched = s.quick_schedule.clone();

                let add_res = match s.db.as_ref() {
                    None => Err(s.make_toast(db_unavailable_msg(is_de), true, "")),
                    Some(db) => {
                        if let Some(ref qs) = quick_sched {
                            let due_date = format!("{:04}-{:02}-{:02}", qs.year, qs.month, qs.day);
                            let due_time = format!("{:02}:{:02}", qs.hour, qs.minute);
                            let is_alarm = prio == Priority::High && qs.lead_min >= 0;
                            db.add_task_full(
                                &title,
                                prio,
                                &due_date,
                                cat_id,
                                &due_date,
                                &due_time,
                                qs.lead_min,
                                TaskRecurrence::None,
                                0,
                                is_alarm,
                            )
                            .map(|id| (id, quick_sched.clone()))
                            .map_err(|e| s.make_err_toast(&e))
                        } else {
                            db.add_task(&title, prio, &due, cat_id)
                                .map(|id| (id, None))
                                .map_err(|e| s.make_err_toast(&e))
                        }
                    }
                };

                match add_res {
                    Err(err_toast) => (false, None, err_toast),
                    Ok((task_id, used_sched)) => {
                        let mut reminder_wanted = false;
                        let mut scheduled_ok = false;
                        if let Some(ref qs) = used_sched {
                            if qs.lead_min >= 0 {
                                reminder_wanted = true;
                                scheduled_ok = android_bridge::schedule_reminder(
                                    task_id,
                                    title.trim(),
                                    qs.year,
                                    qs.month,
                                    qs.day,
                                    qs.hour,
                                    qs.minute,
                                    qs.lead_min,
                                    is_de,
                                    prio == Priority::High,
                                    TaskRecurrence::None as i32,
                                    0,
                                );
                            }
                        }
                        s.quick_schedule = None;
                        if let Err(msg) = s.reload_all() {
                            (true, None, s.make_toast(msg, true, ""))
                        } else {
                            let snap = s.build_ui_snapshot(ed_cat);
                            let t = if reminder_wanted && !scheduled_ok {
                                s.make_toast(reminder_not_scheduled_msg(is_de), true, "")
                            } else if scheduled_ok {
                                let msg = if prio == Priority::High {
                                    if is_de {
                                        "Aufgabe + Alarm geplant"
                                    } else {
                                        "Task + alarm scheduled"
                                    }
                                } else if is_de {
                                    "Aufgabe + Erinnerung geplant"
                                } else {
                                    "Task + reminder scheduled"
                                };
                                s.make_toast(msg, false, "")
                            } else {
                                let msg = if is_de {
                                    "Aufgabe hinzugefügt"
                                } else {
                                    "Task added"
                                };
                                s.make_toast(msg, false, "")
                            };
                            (true, Some(snap), t)
                        }
                    }
                }
            };

            if clear_form {
                ui.set_new_task_title(SharedString::from(""));
            }
            if let Some(snap) = ui_snap {
                apply_ui_snapshot(&ui, snap);
            }
            apply_toast(&ui, &toast_timer, &state, toast);
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let toast_timer = toast_timer.clone();
        ui.on_toggle_task(move |task_id| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let ed_cat = ui.get_editor_category_id();
            let (ty, tm, td, _, _) = android_bridge::get_local_date_time();
            let today_ymd = format!("{ty:04}-{tm:02}-{td:02}");

            let (ui_snap, opt_toast) = {
                let mut s = state.borrow_mut();
                let is_de = s.is_de();
                let res = match s.db.as_ref() {
                    None => Err(s.make_toast(db_unavailable_msg(is_de), true, "")),
                    Some(db) => db
                        .complete_task_and_recur_from_date(task_id as i64, &today_ymd)
                        .map_err(|e| s.make_err_toast(&e)),
                };

                match res {
                    Err(err_toast) => (None, Some(err_toast)),
                    Ok((new_done, next_id)) => {
                        if new_done {
                            android_bridge::cancel_reminder(task_id as i64);
                        }
                        if let Err(msg) = s.reload_all() {
                            (None, Some(s.make_toast(msg, true, "")))
                        } else {
                            let mut toast_out = None;
                            if new_done {
                                if let Some(nid) = next_id {
                                    if let Some(next_task) =
                                        s.tasks.iter().find(|t| t.id == nid).cloned()
                                    {
                                        let sched_res =
                                            s.schedule_task_reminder_if_needed(&next_task);
                                        if sched_res == Some(false) {
                                            toast_out = Some(s.make_toast(
                                                reminder_not_scheduled_msg(is_de),
                                                true,
                                                "",
                                            ));
                                        } else {
                                            let msg = if is_de {
                                                "Erledigt · Nächste Wiederholung geplant"
                                            } else {
                                                "Completed · Next occurrence created"
                                            };
                                            toast_out = Some(s.make_toast(msg, false, ""));
                                        }
                                    }
                                }
                            } else if let Some(task) =
                                s.tasks.iter().find(|t| t.id == task_id as i64).cloned()
                            {
                                if s.schedule_task_reminder_if_needed(&task) == Some(false) {
                                    toast_out = Some(s.make_toast(
                                        reminder_not_scheduled_msg(is_de),
                                        true,
                                        "",
                                    ));
                                }
                            }
                            let snap = s.build_ui_snapshot(ed_cat);
                            (Some(snap), toast_out)
                        }
                    }
                }
            };

            if let Some(snap) = ui_snap {
                apply_ui_snapshot(&ui, snap);
            }
            if let Some(t) = opt_toast {
                apply_toast(&ui, &toast_timer, &state, t);
            }
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let toast_timer = toast_timer.clone();
        ui.on_delete_task(move |task_id| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let ed_cat = ui.get_editor_category_id();
            let id = task_id as i64;

            let (ui_snap, toast) = {
                let mut s = state.borrow_mut();
                let is_de = s.is_de();
                let res = match s.db.as_ref() {
                    None => Err(s.make_toast(db_unavailable_msg(is_de), true, "")),
                    Some(db) => db.soft_delete_task(id).map_err(|e| s.make_err_toast(&e)),
                };
                match res {
                    Err(et) => (None, et),
                    Ok(()) => {
                        android_bridge::cancel_reminder(id);
                        s.pending_undo = Some(UndoAction::RestoreTask(id));
                        if let Err(msg) = s.reload_all() {
                            (None, s.make_toast(msg, true, ""))
                        } else {
                            let snap = s.build_ui_snapshot(ed_cat);
                            let msg = if is_de {
                                "Aufgabe in Papierkorb verschoben"
                            } else {
                                "Task moved to Trash"
                            };
                            let undo_lbl = if is_de { "Rückgängig" } else { "Undo" };
                            (Some(snap), s.make_toast(msg, false, undo_lbl))
                        }
                    }
                }
            };

            if let Some(snap) = ui_snap {
                apply_ui_snapshot(&ui, snap);
            }
            apply_toast(&ui, &toast_timer, &state, toast);
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let toast_timer = toast_timer.clone();
        ui.on_clear_completed_tasks(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let ed_cat = ui.get_editor_category_id();

            let (ui_snap, toast) = {
                let mut s = state.borrow_mut();
                let is_de = s.is_de();
                let res = match s.db.as_ref() {
                    None => Err(s.make_toast(db_unavailable_msg(is_de), true, "")),
                    Some(db) => db.clear_completed_tasks().map_err(|e| s.make_err_toast(&e)),
                };
                match res {
                    Err(et) => (None, et),
                    Ok(ids) => {
                        for id in &ids {
                            android_bridge::cancel_reminder(*id);
                        }
                        if !ids.is_empty() {
                            s.pending_undo = Some(UndoAction::RestoreTasks(ids.clone()));
                        }
                        if let Err(msg) = s.reload_all() {
                            (None, s.make_toast(msg, true, ""))
                        } else {
                            let snap = s.build_ui_snapshot(ed_cat);
                            let t = if ids.is_empty() {
                                s.make_toast(
                                    if is_de {
                                        "Keine erledigten Aufgaben vorhanden"
                                    } else {
                                        "No completed tasks to clear"
                                    },
                                    false,
                                    "",
                                )
                            } else {
                                let msg = if is_de {
                                    format!("{} erledigte Aufgabe(n) gelöscht", ids.len())
                                } else {
                                    format!("Cleared {} completed task(s)", ids.len())
                                };
                                let undo_lbl = if is_de { "Rückgängig" } else { "Undo" };
                                s.make_toast(msg, false, undo_lbl)
                            };
                            (Some(snap), t)
                        }
                    }
                }
            };

            if let Some(snap) = ui_snap {
                apply_ui_snapshot(&ui, snap);
            }
            apply_toast(&ui, &toast_timer, &state, toast);
        });
    }

    // ---- Task Edit Modal callbacks ----
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let toast_timer = toast_timer.clone();
        ui.on_open_task_edit(move |task_id| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let id = task_id as i64;
            let (edit_snap, err_toast) = {
                let mut s = state.borrow_mut();
                let is_de = s.is_de();
                if let Some(snap) = s.build_task_edit_snapshot(id) {
                    if let Some(t) = s.tasks.iter().find(|t| t.id == id).cloned() {
                        s.task_edit_id = Some(t.id);
                        s.task_edit_due_date = t.due_date;
                        s.task_edit_due_time = t.due_time;
                        s.task_edit_due_label_raw = t.due_label;
                    }
                    (Some(snap), None)
                } else {
                    (
                        None,
                        Some(s.make_toast(
                            if is_de {
                                "Aufgabe nicht gefunden"
                            } else {
                                "Task not found"
                            },
                            true,
                            "",
                        )),
                    )
                }
            };

            if let Some(snap) = edit_snap {
                apply_task_edit(&ui, snap);
            }
            if let Some(t) = err_toast {
                apply_toast(&ui, &toast_timer, &state, t);
            }
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_close_task_edit(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            {
                let mut s = state.borrow_mut();
                s.task_edit_id = None;
                s.task_edit_due_date.clear();
                s.task_edit_due_time.clear();
                s.task_edit_due_label_raw.clear();
            }
            ui.set_task_edit_open(false);
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_clear_task_edit_due(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            {
                let mut s = state.borrow_mut();
                s.task_edit_due_date.clear();
                s.task_edit_due_time.clear();
                s.task_edit_due_label_raw.clear();
            }
            ui.set_task_edit_due_label(SharedString::from(""));
            ui.set_task_edit_lead_min(-1);
            ui.set_task_edit_is_alarm(false);
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_open_task_edit_calendar(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let cur_due_label = ui.get_task_edit_due_label().to_string();
            let cur_lead = ui.get_task_edit_lead_min();
            let cur_alarm = ui.get_task_edit_is_alarm();
            let now = android_bridge::get_local_date_time();

            let cal_snap = {
                let mut s = state.borrow_mut();
                s.take_cal_snapshot(
                    CalendarTarget::TaskEdit,
                    &cur_due_label,
                    cur_lead,
                    cur_alarm,
                );
                s.cal_target = CalendarTarget::TaskEdit;
                s.cal_selection_cleared = false;

                if let (Some((y, m, d)), Some((h, min))) = (
                    calendar::parse_date_ymd(&s.task_edit_due_date),
                    calendar::parse_time_hm(&s.task_edit_due_time),
                ) {
                    s.cal_view_year = y;
                    s.cal_view_month = m;
                    s.cal_sel_year = y;
                    s.cal_sel_month = m;
                    s.cal_sel_day = d;
                    s.cal_hour = h;
                    s.cal_minute = min;
                    s.cal_lead_min = cur_lead;
                } else {
                    let (ny, nm, nd, nh, nmin) =
                        calendar::add_minutes(now.0, now.1, now.2, now.3, now.4, 15);
                    s.cal_view_year = ny;
                    s.cal_view_month = nm;
                    s.cal_sel_year = ny;
                    s.cal_sel_month = nm;
                    s.cal_sel_day = nd;
                    s.cal_hour = nh;
                    s.cal_minute = nmin;
                    s.cal_lead_min = if cur_lead >= 0 { cur_lead } else { 10 };
                }
                s.build_calendar_snapshot(now)
            };

            apply_calendar_ui(&ui, cal_snap);
            ui.set_cal_picker_open(true);
        });
    }

    {
        let ui_weak = ui.as_weak();
        ui.on_toggle_task_edit_day(move |bit| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let cur = task_edit_days_mask(&ui);
            let next = cur ^ (1 << bit);
            // Keep at least one weekday selected.
            if next != 0 {
                set_task_edit_days(&ui, next);
            }
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let toast_timer = toast_timer.clone();
        ui.on_save_task_edit(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let task_id = ui.get_task_edit_id() as i64;
            let title_raw = ui.get_task_edit_title().to_string();
            let prio = Priority::from_i32(ui.get_task_edit_priority());
            let cat_idx = ui.get_task_edit_category_idx();
            let recurrence = TaskRecurrence::from_i32(ui.get_task_edit_recurrence());
            let recur_days = task_edit_days_mask(&ui);
            let lead_min = ui.get_task_edit_lead_min();
            let is_alarm = lead_min >= 0 && ui.get_task_edit_is_alarm();
            let ed_cat = ui.get_editor_category_id();

            let (close_modal, ui_snap, toast) = {
                let mut s = state.borrow_mut();
                let is_de = s.is_de();
                let trimmed = title_raw.trim().to_string();
                if trimmed.is_empty() {
                    let msg = if is_de {
                        "Aufgabentitel darf nicht leer sein"
                    } else {
                        "Task title cannot be empty"
                    };
                    (false, None, s.make_toast(msg, true, ""))
                } else {
                    let raw_due_date = s.task_edit_due_date.clone();
                    let due_date = if recurrence == TaskRecurrence::Days && !raw_due_date.is_empty()
                    {
                        calendar::align_date_to_recur_days(&raw_due_date, recur_days)
                            .unwrap_or(raw_due_date)
                    } else {
                        raw_due_date
                    };
                    let due_time = s.task_edit_due_time.clone();
                    let parsed_due =
                        calendar::parse_date_ymd(&due_date).zip(calendar::parse_time_hm(&due_time));

                    if lead_min >= 0 && parsed_due.is_none() {
                        let msg = if is_de {
                            "Bitte Datum & Uhrzeit für die Erinnerung wählen"
                        } else {
                            "Please pick a date and time for the reminder"
                        };
                        (false, None, s.make_toast(msg, true, ""))
                    } else {
                        let cat_id = if cat_idx >= 0 {
                            s.categories
                                .get(cat_idx as usize)
                                .map(|c| c.id)
                                .unwrap_or(1)
                        } else {
                            1
                        };
                        let due_label = if !due_date.is_empty() {
                            due_date.clone()
                        } else {
                            s.task_edit_due_label_raw.clone()
                        };
                        let existing_done = s
                            .tasks
                            .iter()
                            .find(|t| t.id == task_id)
                            .map(|t| t.is_done)
                            .unwrap_or(false);

                        let upd_res = match s.db.as_ref() {
                            None => Err(s.make_toast(db_unavailable_msg(is_de), true, "")),
                            Some(db) => db
                                .update_task(
                                    task_id, &trimmed, prio, &due_label, cat_id, &due_date,
                                    &due_time, lead_min, recurrence, recur_days, is_alarm,
                                )
                                .map_err(|e| s.make_err_toast(&e)),
                        };

                        match upd_res {
                            Err(et) => (false, None, et),
                            Ok(()) => {
                                let mut reminder_failed = false;
                                if existing_done || lead_min < 0 {
                                    android_bridge::cancel_reminder(task_id);
                                } else if let Some(((y, m, d), (h, min))) = parsed_due {
                                    let ok = android_bridge::schedule_reminder(
                                        task_id,
                                        &trimmed,
                                        y,
                                        m,
                                        d,
                                        h,
                                        min,
                                        lead_min,
                                        is_de,
                                        is_alarm || prio == Priority::High,
                                        recurrence as i32,
                                        recur_days,
                                    );
                                    if !ok {
                                        reminder_failed = true;
                                    }
                                }

                                s.task_edit_id = None;
                                s.task_edit_due_date.clear();
                                s.task_edit_due_time.clear();
                                s.task_edit_due_label_raw.clear();

                                if let Err(msg) = s.reload_all() {
                                    (true, None, s.make_toast(msg, true, ""))
                                } else {
                                    let snap = s.build_ui_snapshot(ed_cat);
                                    let t = if reminder_failed {
                                        s.make_toast(reminder_not_scheduled_msg(is_de), true, "")
                                    } else {
                                        s.make_toast(
                                            if is_de {
                                                "Aufgabe aktualisiert"
                                            } else {
                                                "Task updated"
                                            },
                                            false,
                                            "",
                                        )
                                    };
                                    (true, Some(snap), t)
                                }
                            }
                        }
                    }
                }
            };

            if close_modal {
                ui.set_task_edit_open(false);
            }
            if let Some(snap) = ui_snap {
                apply_ui_snapshot(&ui, snap);
            }
            apply_toast(&ui, &toast_timer, &state, toast);
        });
    }

    // ---- Event callbacks ----
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_event_prev_month(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let snap = {
                let mut s = state.borrow_mut();
                s.move_event_month(-1);
                s.build_ui_snapshot(ui.get_editor_category_id())
            };
            apply_ui_snapshot(&ui, snap);
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_event_next_month(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let snap = {
                let mut s = state.borrow_mut();
                s.move_event_month(1);
                s.build_ui_snapshot(ui.get_editor_category_id())
            };
            apply_ui_snapshot(&ui, snap);
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_event_select_day(move |day| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let snap = {
                let mut s = state.borrow_mut();
                s.select_event_day(day);
                s.build_ui_snapshot(ui.get_editor_category_id())
            };
            apply_ui_snapshot(&ui, snap);
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_event_jump_today(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let now = android_bridge::get_local_date_time();
            let snap = {
                let mut s = state.borrow_mut();
                s.jump_event_today((now.0, now.1, now.2));
                s.build_ui_snapshot(ui.get_editor_category_id())
            };
            apply_ui_snapshot(&ui, snap);
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_open_new_event(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let snap = state.borrow().build_event_edit_snapshot(None);
            apply_event_edit(&ui, snap);
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let toast_timer = toast_timer.clone();
        ui.on_open_event(move |event_id| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let edit = state
                .borrow()
                .build_event_edit_snapshot(Some(event_id as i64));
            if edit.id < 0 {
                let is_de = state.borrow().is_de();
                let toast = state.borrow_mut().make_toast(
                    if is_de {
                        "Termin nicht gefunden"
                    } else {
                        "Event not found"
                    },
                    true,
                    "",
                );
                apply_toast(&ui, &toast_timer, &state, toast);
                return;
            }
            apply_event_edit(&ui, edit);
        });
    }
    {
        let ui_weak = ui.as_weak();
        ui.on_close_event(move || {
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_event_editor_open(false);
                ui.set_delete_event_confirm_open(false);
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let toast_timer = toast_timer.clone();
        ui.on_save_event(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let event_id = (ui.get_event_edit_id() >= 0).then_some(ui.get_event_edit_id() as i64);
            let title = ui.get_event_edit_title().to_string();
            let date = ui.get_event_edit_date().to_string();
            let time = ui.get_event_edit_time().to_string();
            let category_id = ui.get_event_edit_category_id() as i64;
            let lead = ui.get_event_edit_lead_min();
            let ed_cat = ui.get_editor_category_id();
            let (snap, toast, saved) = {
                let mut s = state.borrow_mut();
                let is_de = s.is_de();
                match s.save_event_fields(event_id, &title, &date, &time, category_id, lead) {
                    Ok((_, reminder)) => {
                        let snap = s.build_ui_snapshot(ed_cat);
                        let toast = if reminder == Some(false) {
                            s.make_toast(event_reminder_not_scheduled_msg(is_de), true, "")
                        } else {
                            s.make_toast(
                                if is_de {
                                    "Termin gespeichert"
                                } else {
                                    "Event saved"
                                },
                                false,
                                "",
                            )
                        };
                        (Some(snap), toast, true)
                    }
                    Err(toast) => (None, toast, false),
                }
            };
            if saved {
                ui.set_event_editor_open(false);
                ui.set_delete_event_confirm_open(false);
            }
            if let Some(snap) = snap {
                apply_ui_snapshot(&ui, snap);
            }
            apply_toast(&ui, &toast_timer, &state, toast);
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let toast_timer = toast_timer.clone();
        ui.on_delete_event(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let event_id = ui.get_event_edit_id() as i64;
            if event_id < 0 {
                return;
            }
            let ed_cat = ui.get_editor_category_id();
            let (snap, toast) = {
                let mut s = state.borrow_mut();
                let is_de = s.is_de();
                match s.delete_event_fields(event_id) {
                    Ok(()) => {
                        s.pending_undo = Some(UndoAction::RestoreEvent(event_id));
                        let snap = s.build_ui_snapshot(ed_cat);
                        let toast = s.make_toast(
                            if is_de {
                                "Termin gelöscht"
                            } else {
                                "Event deleted"
                            },
                            false,
                            if is_de { "Rückgängig" } else { "Undo" },
                        );
                        (Some(snap), toast)
                    }
                    Err(toast) => (None, toast),
                }
            };
            ui.set_event_editor_open(false);
            ui.set_delete_event_confirm_open(false);
            if let Some(snap) = snap {
                apply_ui_snapshot(&ui, snap);
            }
            apply_toast(&ui, &toast_timer, &state, toast);
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_event_adjust_date(move |delta| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let shifted = shift_event_date(&ui.get_event_edit_date(), delta);
            let is_de = state.borrow().is_de();
            let label = format_event_date_label(&shifted, is_de);
            ui.set_event_edit_date(SharedString::from(shifted));
            ui.set_event_edit_date_label(SharedString::from(label));
        });
    }
    {
        let ui_weak = ui.as_weak();
        ui.on_event_adjust_time(move |delta| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let shifted = shift_event_time(&ui.get_event_edit_time(), delta);
            apply_event_time_to_ui(&ui, &shifted);
        });
    }
    {
        let ui_weak = ui.as_weak();
        ui.on_event_set_time(move |time_str| {
            let Some(ui) = ui_weak.upgrade() else { return };
            if calendar::parse_time_hm(&time_str).is_some() {
                apply_event_time_to_ui(&ui, &time_str);
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_event_select_category(move |category_id| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let (name, color) = state.borrow().category_meta(category_id as i64);
            ui.set_event_edit_category_id(category_id);
            ui.set_event_edit_category_name(SharedString::from(name));
            ui.set_event_edit_category_color(color);
        });
    }
    {
        let ui_weak = ui.as_weak();
        ui.on_event_set_lead(move |lead| {
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_event_edit_lead_min(lead);
            }
        });
    }

    // ---- Calendar & Reminder Picker callbacks ----
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_open_calendar_picker(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let now = android_bridge::get_local_date_time();
            let cal_snap = {
                let mut s = state.borrow_mut();
                let lead = s.cal_lead_min;
                s.take_cal_snapshot(CalendarTarget::QuickAdd, "", lead, false);
                s.cal_target = CalendarTarget::QuickAdd;
                s.cal_selection_cleared = false;
                if let Some(qs) = s.quick_schedule.clone() {
                    s.cal_view_year = qs.year;
                    s.cal_view_month = qs.month;
                    s.cal_sel_year = qs.year;
                    s.cal_sel_month = qs.month;
                    s.cal_sel_day = qs.day;
                    s.cal_hour = qs.hour;
                    s.cal_minute = qs.minute;
                    s.cal_lead_min = qs.lead_min;
                } else {
                    let (ny, nm, nd, nh, nmin) =
                        calendar::add_minutes(now.0, now.1, now.2, now.3, now.4, 15);
                    s.cal_view_year = ny;
                    s.cal_view_month = nm;
                    s.cal_sel_year = ny;
                    s.cal_sel_month = nm;
                    s.cal_sel_day = nd;
                    s.cal_hour = nh;
                    s.cal_minute = nmin;
                    s.cal_lead_min = 10;
                }
                s.build_calendar_snapshot(now)
            };
            apply_calendar_ui(&ui, cal_snap);
            ui.set_cal_picker_open(true);
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_cal_prev_month(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let now = android_bridge::get_local_date_time();
            let cal_snap = {
                let mut s = state.borrow_mut();
                if s.cal_view_month == 1 {
                    s.cal_view_month = 12;
                    s.cal_view_year -= 1;
                } else {
                    s.cal_view_month -= 1;
                }
                s.build_calendar_snapshot(now)
            };
            apply_calendar_ui(&ui, cal_snap);
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_cal_next_month(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let now = android_bridge::get_local_date_time();
            let cal_snap = {
                let mut s = state.borrow_mut();
                if s.cal_view_month == 12 {
                    s.cal_view_month = 1;
                    s.cal_view_year += 1;
                } else {
                    s.cal_view_month += 1;
                }
                s.build_calendar_snapshot(now)
            };
            apply_calendar_ui(&ui, cal_snap);
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_cal_select_day(move |day| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let now = android_bridge::get_local_date_time();
            let cal_snap = {
                let mut s = state.borrow_mut();
                let max_d = calendar::days_in_month(s.cal_view_year, s.cal_view_month);
                s.cal_sel_year = s.cal_view_year;
                s.cal_sel_month = s.cal_view_month;
                s.cal_sel_day = day.clamp(1, max_d);
                s.cal_selection_cleared = false;
                s.build_calendar_snapshot(now)
            };
            apply_calendar_ui(&ui, cal_snap);
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_cal_adjust_hour(move |delta| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let now = android_bridge::get_local_date_time();
            let cal_snap = {
                let mut s = state.borrow_mut();
                s.cal_hour = (s.cal_hour + delta).rem_euclid(24);
                if s.cal_selection_cleared || s.cal_sel_day <= 0 {
                    s.cal_sel_year = s.cal_view_year;
                    s.cal_sel_month = s.cal_view_month;
                    s.cal_sel_day = now.2.clamp(
                        1,
                        calendar::days_in_month(s.cal_view_year, s.cal_view_month),
                    );
                    s.cal_selection_cleared = false;
                }
                s.build_calendar_snapshot(now)
            };
            apply_calendar_ui(&ui, cal_snap);
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_cal_adjust_minute(move |delta| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let now = android_bridge::get_local_date_time();
            let cal_snap = {
                let mut s = state.borrow_mut();
                s.cal_minute = (s.cal_minute + delta).rem_euclid(60);
                if s.cal_selection_cleared || s.cal_sel_day <= 0 {
                    s.cal_sel_year = s.cal_view_year;
                    s.cal_sel_month = s.cal_view_month;
                    s.cal_sel_day = now.2.clamp(
                        1,
                        calendar::days_in_month(s.cal_view_year, s.cal_view_month),
                    );
                    s.cal_selection_cleared = false;
                }
                s.build_calendar_snapshot(now)
            };
            apply_calendar_ui(&ui, cal_snap);
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_cal_quick_offset(move |offset_min| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let now = android_bridge::get_local_date_time();
            let cal_snap = {
                let mut s = state.borrow_mut();
                let (ny, nm, nd, nh, nmin) =
                    calendar::add_minutes(now.0, now.1, now.2, now.3, now.4, offset_min);
                s.cal_view_year = ny;
                s.cal_view_month = nm;
                s.cal_sel_year = ny;
                s.cal_sel_month = nm;
                s.cal_sel_day = nd;
                s.cal_hour = nh;
                s.cal_minute = nmin;
                s.cal_selection_cleared = false;
                if offset_min <= 1 {
                    s.cal_lead_min = 0;
                }
                s.build_calendar_snapshot(now)
            };
            apply_calendar_ui(&ui, cal_snap);
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_cal_set_lead(move |lead| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let now = android_bridge::get_local_date_time();
            let cal_snap = {
                let mut s = state.borrow_mut();
                s.cal_lead_min = lead;
                s.build_calendar_snapshot(now)
            };
            apply_calendar_ui(&ui, cal_snap);
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_cal_apply(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let now = android_bridge::get_local_date_time();
            let today = (now.0, now.1, now.2);

            let (cal_snap, task_edit_update) = {
                let mut s = state.borrow_mut();
                let is_de = s.is_de();
                s.cal_snapshot = None;
                let cleared = s.cal_selection_cleared || s.cal_sel_day <= 0;

                match s.cal_target {
                    CalendarTarget::QuickAdd => {
                        s.quick_schedule = if cleared {
                            None
                        } else {
                            Some(QuickSchedule {
                                year: s.cal_sel_year,
                                month: s.cal_sel_month,
                                day: s.cal_sel_day,
                                hour: s.cal_hour,
                                minute: s.cal_minute,
                                lead_min: s.cal_lead_min,
                            })
                        };
                        (s.build_calendar_snapshot(now), None)
                    }
                    CalendarTarget::TaskEdit => {
                        let upd = if cleared {
                            s.task_edit_due_date.clear();
                            s.task_edit_due_time.clear();
                            s.task_edit_due_label_raw.clear();
                            (String::new(), -1, Some(false))
                        } else {
                            let d = format!(
                                "{:04}-{:02}-{:02}",
                                s.cal_sel_year, s.cal_sel_month, s.cal_sel_day
                            );
                            let t = format!("{:02}:{:02}", s.cal_hour, s.cal_minute);
                            let short = calendar::format_due_short(
                                s.cal_sel_year,
                                s.cal_sel_month,
                                s.cal_sel_day,
                                s.cal_hour,
                                s.cal_minute,
                                today,
                                is_de,
                            );
                            s.task_edit_due_date = d.clone();
                            s.task_edit_due_time = t;
                            s.task_edit_due_label_raw = d;
                            let alarm_off = if s.cal_lead_min < 0 {
                                Some(false)
                            } else {
                                None
                            };
                            (short, s.cal_lead_min, alarm_off)
                        };
                        (s.build_calendar_snapshot(now), Some(upd))
                    }
                }
            };

            apply_calendar_ui(&ui, cal_snap);
            if let Some((lbl, lead, alarm_opt)) = task_edit_update {
                ui.set_task_edit_due_label(SharedString::from(lbl));
                ui.set_task_edit_lead_min(lead);
                if let Some(a) = alarm_opt {
                    ui.set_task_edit_is_alarm(a);
                }
            }
            ui.set_cal_picker_open(false);
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_cal_clear(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let picker_open = ui.get_cal_picker_open();
            let now = android_bridge::get_local_date_time();

            let cal_snap = {
                let mut s = state.borrow_mut();
                s.cal_sel_year = 0;
                s.cal_sel_month = 0;
                s.cal_sel_day = 0;
                s.cal_lead_min = -1;
                s.cal_selection_cleared = true;
                // If called from the Quick-Add schedule chip's `✕` button (outside the modal), clear schedule directly.
                if !picker_open {
                    s.quick_schedule = None;
                }
                s.build_calendar_snapshot(now)
            };
            // Note: Do NOT close `cal_picker_open` here! User can still Cancel (rollback) or pick a new date & Apply.
            apply_calendar_ui(&ui, cal_snap);
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_cal_cancel(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let now = android_bridge::get_local_date_time();
            let (cal_snap, restored_task_edit) = {
                let mut s = state.borrow_mut();
                let restored = s.restore_cal_snapshot();
                let te = restored.and_then(|snap| {
                    if snap.target == CalendarTarget::TaskEdit {
                        Some((
                            snap.task_edit_due_label_display,
                            snap.task_edit_lead_min,
                            snap.task_edit_is_alarm,
                        ))
                    } else {
                        None
                    }
                });
                (s.build_calendar_snapshot(now), te)
            };

            apply_calendar_ui(&ui, cal_snap);
            if let Some((due_lbl, lead, alarm)) = restored_task_edit {
                ui.set_task_edit_due_label(SharedString::from(due_lbl));
                ui.set_task_edit_lead_min(lead);
                ui.set_task_edit_is_alarm(alarm);
            }
            ui.set_cal_picker_open(false);
        });
    }

    // ---- Personalization callbacks ----
    fn update_app_setting(
        ui: &MainWindow,
        state: &Rc<RefCell<AppState>>,
        toast_timer: &Rc<Timer>,
        mutate: impl FnOnce(&mut AppSettings) -> Box<dyn FnOnce(&mut AppSettings)>,
    ) {
        let ed_cat = ui.get_editor_category_id();
        let (ui_snap, err_toast) = {
            let mut s = state.borrow_mut();
            let rollback = mutate(&mut s.settings);
            let is_de = s.is_de();
            let save_res = match s.db.as_ref() {
                None => Err(s.make_toast(db_unavailable_msg(is_de), true, "")),
                Some(db) => db
                    .save_settings(&s.settings)
                    .map_err(|e| s.make_err_toast(&e)),
            };
            if let Err(et) = save_res {
                rollback(&mut s.settings);
                (Some(s.build_ui_snapshot(ed_cat)), Some(et))
            } else {
                (Some(s.build_ui_snapshot(ed_cat)), None)
            }
        };
        if let Some(snap) = ui_snap {
            apply_ui_snapshot(ui, snap);
        }
        if let Some(et) = err_toast {
            apply_toast(ui, toast_timer, state, et);
        }
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let toast_timer = toast_timer.clone();
        ui.on_set_dark_mode(move |dark| {
            let Some(ui) = ui_weak.upgrade() else { return };
            update_app_setting(&ui, &state, &toast_timer, |settings| {
                let prev = settings.dark_mode;
                settings.dark_mode = dark;
                Box::new(move |s| s.dark_mode = prev)
            });
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let toast_timer = toast_timer.clone();
        ui.on_set_accent_index(move |idx| {
            let Some(ui) = ui_weak.upgrade() else { return };
            update_app_setting(&ui, &state, &toast_timer, |settings| {
                let prev = settings.accent_index;
                settings.accent_index = idx;
                Box::new(move |s| s.accent_index = prev)
            });
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let toast_timer = toast_timer.clone();
        ui.on_set_font_scale(move |scale| {
            let Some(ui) = ui_weak.upgrade() else { return };
            update_app_setting(&ui, &state, &toast_timer, |settings| {
                let prev = settings.font_scale_index;
                settings.font_scale_index = scale;
                Box::new(move |s| s.font_scale_index = prev)
            });
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let toast_timer = toast_timer.clone();
        ui.on_set_language_index(move |lang| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let ed_cat = ui.get_editor_category_id();
            let cur_draft = ui.get_vault_name_draft().to_string();

            let (ui_snap, new_draft, err_toast) = {
                let mut s = state.borrow_mut();
                let prev_lang = s.settings.language_index;
                let prev_displayed = localize_vault_name(&s.settings.vault_name, prev_lang == 1);
                s.settings.language_index = lang;
                let is_de = s.is_de();
                let save_res = match s.db.as_ref() {
                    None => Err(s.make_toast(db_unavailable_msg(is_de), true, "")),
                    Some(db) => db
                        .save_settings(&s.settings)
                        .map_err(|e| s.make_err_toast(&e)),
                };
                if let Err(et) = save_res {
                    s.settings.language_index = prev_lang;
                    (Some(s.build_ui_snapshot(ed_cat)), None, Some(et))
                } else {
                    // Explicit choice stops the system-locale auto-follow.
                    s.persist_setting_kv(KV_LANGUAGE_EXPLICIT, "1");
                    let next_draft = if cur_draft == prev_displayed {
                        Some(localize_vault_name(&s.settings.vault_name, is_de))
                    } else {
                        None
                    };
                    if !s.vault_locked {
                        s.reschedule_all_pending_reminders();
                    }
                    (Some(s.build_ui_snapshot(ed_cat)), next_draft, None)
                }
            };
            if let Some(snap) = ui_snap {
                apply_ui_snapshot(&ui, snap);
            }
            if let Some(d) = new_draft {
                ui.set_vault_name_draft(SharedString::from(d));
            }
            if let Some(et) = err_toast {
                apply_toast(&ui, &toast_timer, &state, et);
            }
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let toast_timer = toast_timer.clone();
        ui.on_save_vault_name(move |name| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let ed_cat = ui.get_editor_category_id();
            let trimmed = name.trim().to_string();

            let (new_draft, ui_snap, toast) = {
                let mut s = state.borrow_mut();
                let is_de = s.is_de();
                if trimmed.is_empty() {
                    let restored_draft = localize_vault_name(&s.settings.vault_name, is_de);
                    let msg = if is_de {
                        "Notizbuchname darf nicht leer sein"
                    } else {
                        "Vault name cannot be empty"
                    };
                    (Some(restored_draft), None, s.make_toast(msg, true, ""))
                } else {
                    let prev_name = s.settings.vault_name.clone();
                    s.settings.vault_name = trimmed;
                    let save_res = match s.db.as_ref() {
                        None => Err(s.make_toast(db_unavailable_msg(is_de), true, "")),
                        Some(db) => db
                            .save_settings(&s.settings)
                            .map_err(|e| s.make_err_toast(&e)),
                    };
                    match save_res {
                        Err(et) => {
                            s.settings.vault_name = prev_name;
                            (None, None, et)
                        }
                        Ok(()) => {
                            let localized = localize_vault_name(&s.settings.vault_name, is_de);
                            let snap = s.build_ui_snapshot(ed_cat);
                            let msg = if is_de {
                                "Notizbuchname aktualisiert"
                            } else {
                                "Vault name updated"
                            };
                            (Some(localized), Some(snap), s.make_toast(msg, false, ""))
                        }
                    }
                }
            };

            if let Some(d) = new_draft {
                ui.set_vault_name_draft(SharedString::from(d));
            }
            if let Some(snap) = ui_snap {
                apply_ui_snapshot(&ui, snap);
            }
            apply_toast(&ui, &toast_timer, &state, toast);
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let toast_timer = toast_timer.clone();
        ui.on_add_category(move |name, color_idx| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let trimmed = name.trim().to_string();
            if trimmed.is_empty() {
                return;
            }
            let hex = SWATCH_HEXES[(color_idx.clamp(0, 5)) as usize];
            let ed_cat = ui.get_editor_category_id();

            let (clear_input, ui_snap, toast) = {
                let mut s = state.borrow_mut();
                let is_de = s.is_de();
                let trimmed_lower = trimmed.to_lowercase();
                let duplicate = s.categories.iter().any(|c| {
                    c.name.to_lowercase() == trimmed_lower
                        || localize_category_name(&c.name, is_de).to_lowercase() == trimmed_lower
                });
                if duplicate {
                    let msg = if is_de {
                        format!("Kategorie '{trimmed}' existiert bereits")
                    } else {
                        format!("Category '{trimmed}' already exists")
                    };
                    (false, None, s.make_toast(msg, true, ""))
                } else {
                    let add_res = match s.db.as_ref() {
                        None => Err(s.make_toast(db_unavailable_msg(is_de), true, "")),
                        Some(db) => db
                            .add_category(&trimmed, hex)
                            .map_err(|e| s.make_err_toast(&e)),
                    };
                    match add_res {
                        Err(et) => (false, None, et),
                        Ok(_) => {
                            if let Err(msg) = s.reload_all() {
                                (true, None, s.make_toast(msg, true, ""))
                            } else {
                                let snap = s.build_ui_snapshot(ed_cat);
                                let msg = if is_de {
                                    format!("Kategorie '{trimmed}' hinzugefügt")
                                } else {
                                    format!("Category '{trimmed}' added")
                                };
                                (true, Some(snap), s.make_toast(msg, false, ""))
                            }
                        }
                    }
                }
            };

            if clear_input {
                ui.set_new_cat_name(SharedString::from(""));
            }
            if let Some(snap) = ui_snap {
                apply_ui_snapshot(&ui, snap);
            }
            apply_toast(&ui, &toast_timer, &state, toast);
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let toast_timer = toast_timer.clone();
        ui.on_delete_category(move |cat_id| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let reset_new_task_cat = ui.get_new_task_category_id() == cat_id;
            let reset_ed_cat = ui.get_editor_category_id() == cat_id;
            let ed_cat = if reset_ed_cat {
                1
            } else {
                ui.get_editor_category_id()
            };

            let (reset_note_filter, reset_task_filter, ui_snap, toast) = {
                let mut s = state.borrow_mut();
                let is_de = s.is_de();
                let del_res = match s.db.as_ref() {
                    None => Err(s.make_toast(db_unavailable_msg(is_de), true, "")),
                    Some(db) => db
                        .delete_category(cat_id as i64)
                        .map_err(|e| s.make_err_toast(&e)),
                };
                match del_res {
                    Err(et) => (false, false, None, et),
                    Ok(()) => {
                        let rn = if s.selected_note_category == cat_id as i64 {
                            s.selected_note_category = 0;
                            true
                        } else {
                            false
                        };
                        let rt = if s.selected_task_category == cat_id as i64 {
                            s.selected_task_category = 0;
                            s.persist_setting_kv(KV_TASK_CATEGORY_ID, "0");
                            true
                        } else {
                            false
                        };
                        if let Err(msg) = s.reload_all() {
                            (rn, rt, None, s.make_toast(msg, true, ""))
                        } else {
                            let snap = s.build_ui_snapshot(ed_cat);
                            let msg = if is_de {
                                "Kategorie entfernt"
                            } else {
                                "Category removed"
                            };
                            (rn, rt, Some(snap), s.make_toast(msg, false, ""))
                        }
                    }
                }
            };

            if reset_note_filter {
                ui.set_selected_note_category(0);
            }
            if reset_task_filter {
                ui.set_selected_task_category(0);
            }
            if reset_new_task_cat {
                ui.set_new_task_category_id(1);
            }
            if reset_ed_cat {
                ui.set_editor_category_id(1);
            }
            if let Some(snap) = ui_snap {
                apply_ui_snapshot(&ui, snap);
            }
            apply_toast(&ui, &toast_timer, &state, toast);
        });
    }

    // ---- Status / Undo callbacks ----
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let toast_timer = toast_timer.clone();
        ui.on_dismiss_banner(move || {
            if let Some(ui) = ui_weak.upgrade() {
                clear_status_ui(&ui, &toast_timer, &state);
            }
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let toast_timer = toast_timer.clone();
        ui.on_dismiss_status(move || {
            if let Some(ui) = ui_weak.upgrade() {
                clear_status_ui(&ui, &toast_timer, &state);
            }
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let toast_timer = toast_timer.clone();
        ui.on_status_action(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            toast_timer.stop();
            let ed_cat = ui.get_editor_category_id();
            let trash_open = ui.get_trash_open();

            let (ui_snap, trash_snap, follow_up_toast) = {
                let mut s = state.borrow_mut();
                let is_de = s.is_de();
                let Some(action) = s.pending_undo.take() else {
                    return;
                };
                let res: Result<Option<ToastRequest>, ToastRequest> = match s.db.as_ref() {
                    None => Err(s.make_toast(db_unavailable_msg(is_de), true, "")),
                    Some(db) => match action {
                        UndoAction::RestoreNote(id) => db
                            .restore_note(id)
                            .map(|()| None)
                            .map_err(|e| s.make_err_toast(&e)),
                        UndoAction::RestoreTask(id) => {
                            if let Err(e) = db.restore_task(id) {
                                Err(s.make_err_toast(&e))
                            } else {
                                Ok(None)
                            }
                        }
                        UndoAction::RestoreTasks(ids) => {
                            let mut err = None;
                            for id in ids {
                                if let Err(e) = db.restore_task(id) {
                                    err = Some(s.make_err_toast(&e));
                                    break;
                                }
                            }
                            if let Some(et) = err {
                                Err(et)
                            } else {
                                Ok(None)
                            }
                        }
                        UndoAction::RestoreEvent(id) => db
                            .restore_event(id)
                            .map(|()| None)
                            .map_err(|e| s.make_err_toast(&e)),
                    },
                };

                match res {
                    Err(et) => (None, None, Some(et)),
                    Ok(_) => {
                        if let Err(msg) = s.reload_all() {
                            (None, None, Some(s.make_toast(msg, true, "")))
                        } else {
                            // Reschedule reminders for any open tasks restored
                            s.reschedule_all_pending_reminders();
                            let snap = s.build_ui_snapshot(ed_cat);
                            let t_snap = if trash_open {
                                s.build_trash_snapshot().ok()
                            } else {
                                None
                            };
                            let msg = if is_de {
                                "Wiederhergestellt"
                            } else {
                                "Restored"
                            };
                            (Some(snap), t_snap, Some(s.make_toast(msg, false, "")))
                        }
                    }
                }
            };

            ui.set_status_action_label(SharedString::from(""));
            ui.set_status_is_error(false);
            if let Some(snap) = ui_snap {
                apply_ui_snapshot(&ui, snap);
            }
            if let Some(ts) = trash_snap {
                apply_trash_snapshot(&ui, ts);
            }

            // app.slint clears `root.status-banner = ""` immediately after `status-action()` returns.
            // Schedule post-undo toast on the next event loop tick so it isn't wiped out.
            if let Some(toast) = follow_up_toast {
                let ui_weak2 = ui.as_weak();
                let toast_timer2 = toast_timer.clone();
                let state2 = state.clone();
                Timer::single_shot(Duration::from_millis(10), move || {
                    if let Some(ui2) = ui_weak2.upgrade() {
                        apply_toast(&ui2, &toast_timer2, &state2, toast);
                    }
                });
            }
        });
    }

    // ---- Trash (Papierkorb) callbacks ----
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let toast_timer = toast_timer.clone();
        ui.on_open_trash(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let res = {
                let s = state.borrow();
                s.build_trash_snapshot()
            };
            match res {
                Ok(snap) => {
                    apply_trash_snapshot(&ui, snap);
                    ui.set_trash_open(true);
                }
                Err(toast) => {
                    let mut s = state.borrow_mut();
                    s.toast_seq = toast.seq;
                    drop(s);
                    apply_toast(&ui, &toast_timer, &state, toast);
                }
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        ui.on_close_trash(move || {
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_trash_open(false);
            }
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let toast_timer = toast_timer.clone();
        ui.on_restore_trash_item(move |kind, id| {
            let Some(ui) = ui_weak.upgrade() else { return };
            if !(0..=2).contains(&kind) {
                return;
            }
            let ed_cat = ui.get_editor_category_id();
            let item_id = id as i64;

            let (ui_snap, trash_snap, toast) = {
                let mut s = state.borrow_mut();
                let is_de = s.is_de();
                let res = match s.db.as_ref() {
                    None => Err(s.make_toast(db_unavailable_msg(is_de), true, "")),
                    Some(db) => match kind {
                        0 => db.restore_note(item_id).map_err(|e| s.make_err_toast(&e)),
                        1 => db.restore_task(item_id).map_err(|e| s.make_err_toast(&e)),
                        _ => db.restore_event(item_id).map_err(|e| s.make_err_toast(&e)),
                    },
                };
                match res {
                    Err(et) => (None, None, et),
                    Ok(()) => {
                        if let Err(msg) = s.reload_all() {
                            (None, None, s.make_toast(msg, true, ""))
                        } else {
                            let mut reminder_failed = false;
                            match kind {
                                1 => {
                                    if let Some(task) =
                                        s.tasks.iter().find(|t| t.id == item_id).cloned()
                                    {
                                        if s.schedule_task_reminder_if_needed(&task) == Some(false)
                                        {
                                            reminder_failed = true;
                                        }
                                    }
                                }
                                2 => {
                                    if let Some(event) =
                                        s.events.iter().find(|event| event.id == item_id).cloned()
                                    {
                                        if s.schedule_event_reminder_if_needed(&event)
                                            == Some(false)
                                        {
                                            reminder_failed = true;
                                        }
                                    }
                                }
                                _ => {}
                            }
                            let snap = s.build_ui_snapshot(ed_cat);
                            let ts = s.build_trash_snapshot().ok();
                            let t = if reminder_failed {
                                s.make_toast(reminder_not_scheduled_msg(is_de), true, "")
                            } else {
                                s.make_toast(
                                    if is_de {
                                        "Element wiederhergestellt"
                                    } else {
                                        "Item restored"
                                    },
                                    false,
                                    "",
                                )
                            };
                            (Some(snap), ts, t)
                        }
                    }
                }
            };

            if let Some(snap) = ui_snap {
                apply_ui_snapshot(&ui, snap);
            }
            if let Some(ts) = trash_snap {
                apply_trash_snapshot(&ui, ts);
            }
            apply_toast(&ui, &toast_timer, &state, toast);
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let toast_timer = toast_timer.clone();
        ui.on_purge_trash_item(move |kind, id| {
            let Some(ui) = ui_weak.upgrade() else { return };
            if !(0..=2).contains(&kind) {
                return;
            }
            let ed_cat = ui.get_editor_category_id();
            let item_id = id as i64;

            let (ui_snap, trash_snap, toast) = {
                let mut s = state.borrow_mut();
                let is_de = s.is_de();
                let res = match s.db.as_ref() {
                    None => Err(s.make_toast(db_unavailable_msg(is_de), true, "")),
                    Some(db) => match kind {
                        0 => db.purge_note(item_id).map_err(|e| s.make_err_toast(&e)),
                        1 => {
                            android_bridge::cancel_reminder(item_id);
                            db.purge_task(item_id).map_err(|e| s.make_err_toast(&e))
                        }
                        _ => {
                            android_bridge::cancel_event_reminder(item_id);
                            db.purge_event(item_id).map_err(|e| s.make_err_toast(&e))
                        }
                    },
                };
                match res {
                    Err(et) => (None, None, et),
                    Ok(()) => {
                        if let Err(msg) = s.reload_all() {
                            (None, None, s.make_toast(msg, true, ""))
                        } else {
                            let snap = s.build_ui_snapshot(ed_cat);
                            let ts = s.build_trash_snapshot().ok();
                            let t = s.make_toast(
                                if is_de {
                                    "Endgültig gelöscht"
                                } else {
                                    "Deleted permanently"
                                },
                                false,
                                "",
                            );
                            (Some(snap), ts, t)
                        }
                    }
                }
            };

            if let Some(snap) = ui_snap {
                apply_ui_snapshot(&ui, snap);
            }
            if let Some(ts) = trash_snap {
                apply_trash_snapshot(&ui, ts);
            }
            apply_toast(&ui, &toast_timer, &state, toast);
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let toast_timer = toast_timer.clone();
        ui.on_empty_trash(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let ed_cat = ui.get_editor_category_id();

            let (ui_snap, trash_snap, toast) = {
                let mut s = state.borrow_mut();
                let is_de = s.is_de();
                let res = match s.db.as_ref() {
                    None => Err(s.make_toast(db_unavailable_msg(is_de), true, "")),
                    Some(db) => {
                        if let Ok(deleted_tasks) = db.list_deleted_tasks() {
                            for dt in deleted_tasks {
                                android_bridge::cancel_reminder(dt.id);
                            }
                        }
                        if let Ok(deleted_events) = db.list_deleted_events() {
                            for event in deleted_events {
                                android_bridge::cancel_event_reminder(event.id);
                            }
                        }
                        db.empty_trash().map_err(|e| s.make_err_toast(&e))
                    }
                };
                match res {
                    Err(et) => (None, None, et),
                    Ok((n_cnt, t_cnt, e_cnt)) => {
                        if let Err(msg) = s.reload_all() {
                            (None, None, s.make_toast(msg, true, ""))
                        } else {
                            let total = n_cnt + t_cnt + e_cnt;
                            let snap = s.build_ui_snapshot(ed_cat);
                            let ts = TrashUiSnapshot {
                                items: Vec::new(),
                                count: 0,
                            };
                            let msg = if is_de {
                                format!("{total} Element(e) endgültig gelöscht")
                            } else {
                                format!("Permanently deleted {total} item(s)")
                            };
                            (Some(snap), Some(ts), s.make_toast(msg, false, ""))
                        }
                    }
                }
            };

            if let Some(snap) = ui_snap {
                apply_ui_snapshot(&ui, snap);
            }
            if let Some(ts) = trash_snap {
                apply_trash_snapshot(&ui, ts);
            }
            apply_toast(&ui, &toast_timer, &state, toast);
        });
    }

    // ---- Vault Lock & Security callbacks ----
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let autosave_timer = autosave_timer.clone();
        let toast_timer = toast_timer.clone();
        ui.on_unlock_vault(move |pw| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let ed_cat = ui.get_editor_category_id();
            let (unlocked, lock_err, ui_snap, draft_name) = {
                let mut s = state.borrow_mut();
                let is_de = s.is_de();
                let res = match s.db.as_mut() {
                    None => Err(db_unavailable_msg(is_de)),
                    Some(db) => db
                        .unlock_vault(&pw)
                        .map_err(|e| format_vault_error(&e, is_de)),
                };
                match res {
                    Err(err_msg) => (false, Some(err_msg), None, None),
                    Ok(()) => {
                        s.vault_locked = false;
                        let now = android_bridge::get_local_date_time();
                        s.last_checked_ymd = (now.0, now.1, now.2);
                        if let Some(ref db) = s.db {
                            let failures = drain_pending_reminder_cancellations(db, 500, 40);
                            if failures > 0 {
                                log::warn!(
                                    "Some stale reminder cancellations will be retried on a later start"
                                );
                            }
                            if let Err(e) = db.advance_past_recurring_tasks(now) {
                                log::warn!("Failed to advance past recurring tasks on unlock: {e}");
                            }
                        }
                        match s.reload_all() {
                            Err(msg) => (true, Some(msg), None, None),
                            Ok(()) => {
                                s.reschedule_all_pending_reminders();
                                let snap = s.build_ui_snapshot(ed_cat);
                                let draft = localize_vault_name(&s.settings.vault_name, s.is_de());
                                (true, None, Some(snap), Some(draft))
                            }
                        }
                    }
                }
            };

            if unlocked {
                ui.set_vault_lock_error(SharedString::from(""));
                ui.set_lock_password_draft(SharedString::from(""));
                ui.set_vault_locked(false);
                if let Some(snap) = ui_snap {
                    apply_ui_snapshot(&ui, snap);
                }
                if let Some(d) = draft_name {
                    ui.set_vault_name_draft(SharedString::from(d));
                }
                process_pending_android_intents(&ui, &state, &autosave_timer, &toast_timer);
            } else if let Some(err) = lock_err {
                ui.set_vault_lock_error(SharedString::from(err));
            }
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let autosave_timer = autosave_timer.clone();
        let toast_timer = toast_timer.clone();
        ui.on_lock_vault_now(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            if let Err(toast) = flush_editor_before_switch(&ui, &state, &autosave_timer) {
                apply_toast(&ui, &toast_timer, &state, toast);
            }
            autosave_timer.stop();
            clear_status_ui(&ui, &toast_timer, &state);

            let (ui_snap, err_toast) = {
                let mut s = state.borrow_mut();
                let is_de = s.is_de();
                let has_lock =
                    s.db.as_ref()
                        .and_then(|db| db.has_vault_lock().ok())
                        .unwrap_or(false);
                if !has_lock {
                    let msg = if is_de {
                        "Bitte zuerst ein Passwort festlegen"
                    } else {
                        "Please set a passphrase first"
                    };
                    (None, Some(s.make_toast(msg, true, "")))
                } else {
                    if let Some(ref mut db) = s.db {
                        db.lock_vault();
                    }
                    s.vault_locked = true;
                    s.vault_lock_enabled = true;
                    s.clear_decrypted_memory();
                    (Some(s.build_ui_snapshot(1)), None)
                }
            };

            if let Some(err) = err_toast {
                apply_toast(&ui, &toast_timer, &state, err);
                return;
            }

            ui.set_editor_open(false);
            ui.set_editor_note_id(-1);
            ui.set_editor_title(SharedString::from(""));
            ui.set_editor_content(SharedString::from(""));
            ui.set_editor_preview_mode(false);
            ui.set_editor_preview_blocks(ModelRc::new(VecModel::from(
                Vec::<MarkdownBlockData>::new(),
            )));
            ui.set_editor_tags(ModelRc::new(VecModel::from(Vec::<SharedString>::new())));
            ui.set_editor_outgoing_links(ModelRc::new(
                VecModel::from(Vec::<LinkedNoteItem>::new()),
            ));
            ui.set_editor_backlinks(ModelRc::new(VecModel::from(Vec::<LinkedNoteItem>::new())));
            ui.set_can_navigate_back(false);
            ui.set_task_edit_open(false);
            ui.set_trash_open(false);
            ui.set_trash_items(ModelRc::new(VecModel::from(Vec::<TrashItemData>::new())));
            ui.set_cal_picker_open(false);
            ui.set_import_confirm_open(false);
            ui.set_vault_lock_error(SharedString::from(""));
            ui.set_lock_password_draft(SharedString::from(""));
            if let Some(snap) = ui_snap {
                apply_ui_snapshot(&ui, snap);
            }
            ui.set_vault_locked(true);
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let toast_timer = toast_timer.clone();
        ui.on_enable_vault_lock(move |pw| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let ed_cat = ui.get_editor_category_id();
            let (ui_snap, toast) = {
                let mut s = state.borrow_mut();
                let is_de = s.is_de();
                let res = match s.db.as_mut() {
                    None => Err(s.make_toast(db_unavailable_msg(is_de), true, "")),
                    Some(db) => db.enable_vault_lock(&pw).map_err(|e| s.make_err_toast(&e)),
                };
                match res {
                    Err(et) => (None, et),
                    Ok(()) => {
                        if let Err(msg) = s.reload_all() {
                            (None, s.make_toast(msg, true, ""))
                        } else {
                            let snap = s.build_ui_snapshot(ed_cat);
                            let msg = if is_de {
                                "Tresor-Verschlüsselung aktiviert"
                            } else {
                                "Vault encryption enabled"
                            };
                            (Some(snap), s.make_toast(msg, false, ""))
                        }
                    }
                }
            };
            if let Some(snap) = ui_snap {
                apply_ui_snapshot(&ui, snap);
            }
            apply_toast(&ui, &toast_timer, &state, toast);
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let toast_timer = toast_timer.clone();
        ui.on_change_vault_passphrase(move |old_pw, new_pw| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let ed_cat = ui.get_editor_category_id();
            let (ui_snap, toast) = {
                let mut s = state.borrow_mut();
                let is_de = s.is_de();
                let res = match s.db.as_mut() {
                    None => Err(s.make_toast(db_unavailable_msg(is_de), true, "")),
                    Some(db) => db
                        .change_vault_passphrase(&old_pw, &new_pw)
                        .map_err(|e| s.make_err_toast(&e)),
                };
                match res {
                    Err(et) => (None, et),
                    Ok(()) => {
                        if let Err(msg) = s.reload_all() {
                            (None, s.make_toast(msg, true, ""))
                        } else {
                            let snap = s.build_ui_snapshot(ed_cat);
                            let msg = if is_de {
                                "Passwort erfolgreich geändert"
                            } else {
                                "Passphrase updated"
                            };
                            (Some(snap), s.make_toast(msg, false, ""))
                        }
                    }
                }
            };
            if let Some(snap) = ui_snap {
                apply_ui_snapshot(&ui, snap);
            }
            apply_toast(&ui, &toast_timer, &state, toast);
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let toast_timer = toast_timer.clone();
        ui.on_disable_vault_lock(move |pw| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let ed_cat = ui.get_editor_category_id();
            let (ui_snap, toast) = {
                let mut s = state.borrow_mut();
                let is_de = s.is_de();
                let res = match s.db.as_mut() {
                    None => Err(s.make_toast(db_unavailable_msg(is_de), true, "")),
                    Some(db) => db.disable_vault_lock(&pw).map_err(|e| s.make_err_toast(&e)),
                };
                match res {
                    Err(et) => (None, et),
                    Ok(()) => {
                        s.vault_locked = false;
                        s.vault_lock_enabled = false;
                        if let Err(msg) = s.reload_all() {
                            (None, s.make_toast(msg, true, ""))
                        } else {
                            let snap = s.build_ui_snapshot(ed_cat);
                            let msg = if is_de {
                                "Tresor-Sperre entfernt"
                            } else {
                                "Vault lock removed"
                            };
                            (Some(snap), s.make_toast(msg, false, ""))
                        }
                    }
                }
            };
            if let Some(snap) = ui_snap {
                apply_ui_snapshot(&ui, snap);
            }
            apply_toast(&ui, &toast_timer, &state, toast);
        });
    }

    // ---- Backup Export / Import & Android Permission Settings ----
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let toast_timer = toast_timer.clone();
        ui.on_export_vault_backup(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let (y, m, d, _, _) = android_bridge::get_local_date_time();

            let (export_payload, err_toast) = {
                let mut s = state.borrow_mut();
                let is_de = s.is_de();
                match s.db.as_ref() {
                    None => (
                        None,
                        Some(s.make_toast(db_unavailable_msg(is_de), true, "")),
                    ),
                    Some(db) => match db.export_vault_json() {
                        Ok(json) => {
                            let filename = format!("vaultnotes-backup-{y:04}-{m:02}-{d:02}.json");
                            (Some((filename, json, is_de)), None)
                        }
                        Err(e) => (None, Some(s.make_err_toast(&e))),
                    },
                }
            };

            if let Some(et) = err_toast {
                apply_toast(&ui, &toast_timer, &state, et);
                return;
            }
            if let Some((filename, json, is_de)) = export_payload {
                let started = android_bridge::start_export_document(&filename, &json);
                let toast = {
                    let mut s = state.borrow_mut();
                    if started {
                        s.saf_export_pending = true;
                        s.make_toast(
                            if is_de {
                                "Speicherort für Backup wählen..."
                            } else {
                                "Choose export location..."
                            },
                            false,
                            "",
                        )
                    } else {
                        let _ = android_bridge::poll_saf_export_status();
                        s.saf_export_pending = false;
                        s.make_toast(
                            if is_de {
                                "Dokument-Export auf diesem Gerät nicht verfügbar"
                            } else {
                                "Document export unavailable on this platform"
                            },
                            true,
                            "",
                        )
                    }
                };
                apply_toast(&ui, &toast_timer, &state, toast);
            }
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let toast_timer = toast_timer.clone();
        ui.on_import_vault_backup(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let is_de = { state.borrow().is_de() };
            let started = android_bridge::start_import_document();
            let toast = {
                let mut s = state.borrow_mut();
                if started {
                    s.saf_import_pending = true;
                    s.make_toast(
                        if is_de {
                            "Backup-Datei auswählen..."
                        } else {
                            "Choose backup file..."
                        },
                        false,
                        "",
                    )
                } else {
                    let _ = android_bridge::poll_saf_import_status();
                    s.saf_import_pending = false;
                    s.make_toast(
                        if is_de {
                            "Dokument-Import auf diesem Gerät nicht verfügbar"
                        } else {
                            "Document import unavailable on this platform"
                        },
                        true,
                        "",
                    )
                }
            };
            apply_toast(&ui, &toast_timer, &state, toast);
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let autosave_timer = autosave_timer.clone();
        let toast_timer = toast_timer.clone();
        ui.on_confirm_import_backup(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let toast = {
                let mut s = state.borrow_mut();
                match s.start_pending_import_worker() {
                    Ok(()) => None,
                    Err(err) => Some(s.make_err_toast(&err)),
                }
            };
            if state.borrow().import_in_progress {
                autosave_timer.stop();
                close_editors_for_vault_replacement(&ui);
                ui.set_import_in_progress(true);
            }
            if let Some(toast) = toast {
                apply_toast(&ui, &toast_timer, &state, toast);
            }
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let toast_timer = toast_timer.clone();
        ui.on_cancel_import_backup(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let toast = {
                let mut s = state.borrow_mut();
                s.cancel_pending_import();
                let is_de = s.is_de();
                s.make_toast(
                    if is_de {
                        "Backup-Import abgebrochen"
                    } else {
                        "Backup import cancelled"
                    },
                    false,
                    "",
                )
            };
            apply_toast(&ui, &toast_timer, &state, toast);
        });
    }

    {
        ui.on_open_notification_settings(move || {
            if !android_bridge::has_notification_permission() {
                let _ = android_bridge::request_notification_permission();
            } else {
                android_bridge::open_notification_settings();
            }
        });
    }

    {
        ui.on_open_exact_alarm_settings(move || {
            android_bridge::open_exact_alarm_settings();
        });
    }

    {
        ui.on_open_fullscreen_settings(move || {
            android_bridge::open_fullscreen_intent_settings();
        });
    }

    let _ = ui.run();
}

#[cfg(target_os = "android")]
#[no_mangle]
pub fn android_main(app: slint::android::AndroidApp) {
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("VaultNotes"),
    );
    log::info!("Starting VaultNotes (Rust + Slint)");

    android_bridge::init(&app);

    let db_path = app.internal_data_path().map(|dir| {
        if let Err(e) = std::fs::create_dir_all(&dir) {
            log::error!("Failed to create internal data directory {:?}: {}", dir, e);
        }
        dir.join("vaultnotes.db")
    });

    if let Err(e) = slint::android::init(app) {
        log::error!("Failed to initialize Slint Android backend: {:?}", e);
        return;
    }

    init_and_run_ui(db_path);
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::Model;

    #[test]
    fn test_localization_helpers() {
        assert_eq!(localize_vault_name("My Vault", true), "Mein Notizbuch");
        assert_eq!(localize_vault_name("Mein Notizbuch", false), "My Vault");
        assert_eq!(localize_vault_name("Custom", true), "Custom");

        assert_eq!(localize_category_name("General", true), "Allgemein");
        assert_eq!(localize_category_name("Work", false), "Work");
        assert_eq!(localize_due_label("Tomorrow", true), "Morgen");
    }

    #[test]
    fn test_draft_note_avoids_phantom_write_and_syncs_fallback_title() {
        let db = VaultDb::open_in_memory().unwrap();
        let initial_count = db.list_notes().unwrap().len();
        let mut s = AppState::new(Some(db));
        s.reload_all().unwrap();

        // Untouched empty draft is discarded without DB write
        assert_eq!(
            s.save_editor_fields("", "   \n ", 1, false, false).unwrap(),
            None
        );
        assert_eq!(s.notes.len(), initial_count);

        // Editing content with empty title saves fallback title and returns it for UI sync
        let res = s
            .save_editor_fields(
                "  ",
                "Body with #rust and [[Daily Planning]]",
                1,
                false,
                false,
            )
            .unwrap()
            .unwrap();
        assert_eq!(res.1, Some("Untitled Note".to_string()));
        assert_eq!(s.notes.len(), initial_count + 1);
        assert_eq!(s.editing_note_id, Some(res.0));
    }

    #[test]
    fn test_backup_import_stages_without_replacing_vault() {
        let source = VaultDb::open_in_memory().unwrap();
        source
            .create_note("Staged Import Note", "Imported body", 1)
            .unwrap();
        let json = source.export_vault_json().unwrap();

        let target = VaultDb::open_in_memory().unwrap();
        let existing_id = target
            .create_note("Existing Protected Note", "Keep until confirmation", 1)
            .unwrap();
        let mut state = AppState::new(Some(target));
        state.reload_all().unwrap();
        let before_notes = state.notes.clone();

        let summary = state.stage_vault_import(json).unwrap();

        assert_eq!(summary.notes, source.list_notes().unwrap().len());
        assert!(state.pending_import_json.is_some());
        assert_eq!(state.notes, before_notes);
        assert!(state
            .db
            .as_ref()
            .unwrap()
            .list_notes()
            .unwrap()
            .iter()
            .any(|note| note.id == existing_id));
    }

    #[test]
    fn test_backup_import_invalid_retry_clears_previous_pending_json() {
        let source = VaultDb::open_in_memory().unwrap();
        let json = source.export_vault_json().unwrap();
        let mut state = AppState::new(Some(VaultDb::open_in_memory().unwrap()));
        state.reload_all().unwrap();
        state.stage_vault_import(json).unwrap();
        assert!(state.pending_import_json.is_some());

        assert!(state.stage_vault_import("{}".to_string()).is_err());

        assert!(state.pending_import_json.is_none());
    }

    #[test]
    fn test_backup_import_worker_missing_db_preserves_pending_json() {
        let source = VaultDb::open_in_memory().unwrap();
        let mut state = AppState::new(Some(VaultDb::open_in_memory().unwrap()));
        state.reload_all().unwrap();
        state
            .stage_vault_import(source.export_vault_json().unwrap())
            .unwrap();
        state.db = None;

        assert!(state.start_pending_import_worker().is_err());
        assert!(state.pending_import_json.is_some());
        assert!(!state.import_in_progress);
    }

    #[test]
    fn test_backup_import_worker_replaces_vault_and_restores_db() {
        let source = VaultDb::open_in_memory().unwrap();
        source
            .create_note("Worker Import Note", "Imported off the UI thread", 1)
            .unwrap();
        let target = VaultDb::open_in_memory().unwrap();
        target
            .create_note("Old Worker Note", "Old body", 1)
            .unwrap();
        let mut state = AppState::new(Some(target));
        state.reload_all().unwrap();
        state
            .stage_vault_import(source.export_vault_json().unwrap())
            .unwrap();

        state.start_pending_import_worker().unwrap();
        assert!(state.import_in_progress);
        assert!(state.db.is_none());
        let deadline = std::time::Instant::now() + Duration::from_secs(5);

        let result = loop {
            if let Some(result) = state.poll_import_worker() {
                break Some(result);
            }
            if std::time::Instant::now() >= deadline {
                break None;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let result = result.expect("import worker did not finish in time");
        assert!(result.is_ok());
        assert!(!state.import_in_progress);
        assert!(state.db.is_some());
        state.reload_all().unwrap();
        assert!(state
            .notes
            .iter()
            .any(|note| note.title == "Worker Import Note"));
        assert!(!state
            .notes
            .iter()
            .any(|note| note.title == "Old Worker Note"));
    }

    #[test]
    fn test_backup_import_confirm_replaces_vault_and_clears_pending_json() {
        let source = VaultDb::open_in_memory().unwrap();
        source
            .create_note("Confirmed Import Note", "Imported body", 1)
            .unwrap();
        let json = source.export_vault_json().unwrap();

        let target = VaultDb::open_in_memory().unwrap();
        target
            .create_note("Old Note", "Removed only after confirmation", 1)
            .unwrap();
        let mut state = AppState::new(Some(target));
        state.reload_all().unwrap();
        state.editing_note_id = Some(42);
        state.editor_dirty = true;
        state.note_nav_stack.push(42);
        state.task_edit_id = Some(84);
        state.stage_vault_import(json).unwrap();
        let old_seq = state.editor_edit_seq;

        let summary = state.confirm_pending_import().unwrap();

        assert_eq!(summary.notes, source.list_notes().unwrap().len());
        assert!(state.pending_import_json.is_none());
        assert_eq!(state.editor_edit_seq, old_seq.wrapping_add(1));
        assert!(state.editing_note_id.is_none());
        assert!(!state.editor_dirty);
        assert!(state.note_nav_stack.is_empty());
        assert!(state.task_edit_id.is_none());
        let notes = state.db.as_ref().unwrap().list_notes().unwrap();
        assert!(!notes.iter().any(|note| note.title == "Old Note"));
        assert!(notes
            .iter()
            .any(|note| note.title == "Confirmed Import Note"));
    }

    #[test]
    fn test_backup_import_confirm_clears_stale_state_and_filters_before_reload() {
        let source = VaultDb::open_in_memory().unwrap();
        source
            .create_note("Imported Note", "Imported body", 1)
            .unwrap();
        source
            .add_task_scheduled(
                "Imported Task",
                Priority::High,
                "",
                1,
                "2099-01-01",
                "09:00",
                10,
            )
            .unwrap();
        source
            .add_event("Imported Event", "2099-01-02", "09:00", 1, 10)
            .unwrap();
        let json = source.export_vault_json().unwrap();

        let target = VaultDb::open_in_memory().unwrap();
        target.create_note("Old Note", "Old body", 1).unwrap();
        target
            .add_task("Old Task", Priority::Low, "Today", 1)
            .unwrap();
        target
            .add_event("Old Event", "2026-12-03", "14:00", 1, -1)
            .unwrap();
        target.set_setting(KV_TASK_FILTER, "2").unwrap();
        target.set_setting(KV_TASK_CATEGORY_ID, "2").unwrap();
        let mut state = AppState::new(Some(target));
        state.reload_all().unwrap();
        state.note_search = "old".to_string();
        state.selected_note_category = 2;
        state.task_filter = TaskFilter::Done;
        state.selected_task_category = 2;
        state.task_search = "old".to_string();
        state.stage_vault_import(json).unwrap();

        state.confirm_pending_import().unwrap();

        assert!(state.notes.is_empty());
        assert!(state.tasks.is_empty());
        assert!(state.events.is_empty());
        assert!(state.categories.is_empty());
        assert_eq!(state.deleted_notes_count, 0);
        assert_eq!(state.deleted_tasks_count, 0);
        assert_eq!(state.deleted_events_count, 0);
        assert!(state.note_search.is_empty());
        assert_eq!(state.selected_note_category, 0);
        assert_eq!(state.task_filter, TaskFilter::Open);
        assert_eq!(state.selected_task_category, 0);
        assert!(state.task_search.is_empty());
        let db = state.db.as_ref().unwrap();
        assert_eq!(
            db.get_setting(KV_TASK_FILTER).unwrap().as_deref(),
            Some("0")
        );
        assert_eq!(
            db.get_setting(KV_TASK_CATEGORY_ID).unwrap().as_deref(),
            Some("0")
        );
        assert!(db
            .list_notes()
            .unwrap()
            .iter()
            .any(|note| note.title == "Imported Note"));
    }

    #[test]
    fn test_reload_after_vault_import_failure_discards_all_in_memory_data() {
        let source = VaultDb::open_in_memory().unwrap();
        source
            .create_note("Imported Note", "Imported body", 1)
            .unwrap();
        let target = VaultDb::open_in_memory().unwrap();
        target.create_note("Old Note", "Old body", 1).unwrap();
        let mut state = AppState::new(Some(target));
        state.reload_all().unwrap();
        state
            .stage_vault_import(source.export_vault_json().unwrap())
            .unwrap();
        state.confirm_pending_import().unwrap();

        // Simuliere alten oder teilweise geladenen State nach bereits committetem Import.
        state.notes.push(Note::default());
        state.categories.push(Category {
            id: 99,
            name: "Stale".to_string(),
            color_hex: "#9B7EDE".to_string(),
        });
        state.tasks.push(TaskItem::default());
        state.events.push(EventItem::default());
        state.db = None;

        assert!(state.reload_after_vault_import().is_err());

        assert!(state.notes.is_empty());
        assert!(state.categories.is_empty());
        assert!(state.tasks.is_empty());
        assert!(state.events.is_empty());
        assert!(state.note_search.is_empty());
        let snap = state.build_ui_snapshot(1);
        assert_eq!(snap.total_notes_count, 0);
        assert_eq!(snap.open_tasks_count, 0);
        assert!(snap.categories.is_empty());
    }

    #[test]
    fn test_reminder_cancel_drain_continues_after_failure() {
        let source = VaultDb::open_in_memory().unwrap();
        let json = source.export_vault_json().unwrap();
        let db = VaultDb::open_in_memory().unwrap();
        db.add_task("Queued One", Priority::Low, "Today", 1)
            .unwrap();
        db.add_task("Queued Two", Priority::Low, "Today", 1)
            .unwrap();
        db.add_task("Queued Three", Priority::Low, "Today", 1)
            .unwrap();
        let mut queued_ids = db
            .list_tasks()
            .unwrap()
            .into_iter()
            .map(|task| task.id)
            .collect::<Vec<_>>();
        queued_ids.sort_unstable();
        db.import_vault_json(&json).unwrap();

        android_bridge::clear_test_cancelled_reminders();
        android_bridge::clear_test_cancel_failures();
        android_bridge::set_test_cancel_failure(false, queued_ids[0]);

        let failures = drain_pending_reminder_cancellations(&db, 1, queued_ids.len() + 1);
        assert_eq!(failures, 1);
        assert_eq!(
            android_bridge::take_test_cancelled_reminders(),
            queued_ids
                .iter()
                .copied()
                .map(|id| (false, id))
                .collect::<Vec<_>>()
        );
        assert_eq!(db.pending_reminder_cancellation_count().unwrap(), 1);
        assert_eq!(
            db.take_pending_reminder_cancellations(10).unwrap(),
            vec![(false, queued_ids[0])]
        );
        android_bridge::clear_test_cancel_failures();
    }

    #[test]
    fn test_reschedule_all_pending_reminders_uses_imported_db_events() {
        let db = VaultDb::open_in_memory().unwrap();
        let task_id = db
            .add_task_scheduled(
                "DB Task Reminder",
                Priority::High,
                "",
                1,
                "2099-01-01",
                "09:00",
                10,
            )
            .unwrap();
        let event_id = db
            .add_event("DB Event Reminder", "2099-01-02", "09:00", 1, 10)
            .unwrap();
        let mut state = AppState::new(Some(db));
        state.reload_all().unwrap();
        state.events.clear();
        android_bridge::clear_test_scheduled_reminders();

        state.reschedule_all_pending_reminders();

        let scheduled = android_bridge::take_test_scheduled_reminders();
        assert!(scheduled.contains(&(false, task_id)));
        assert!(scheduled.contains(&(true, event_id)));
    }

    #[test]
    fn test_backup_import_cancel_keeps_vault_and_clears_pending_json() {
        let source = VaultDb::open_in_memory().unwrap();
        source
            .create_note("Cancelled Import Note", "Never applied", 1)
            .unwrap();
        let json = source.export_vault_json().unwrap();

        let target = VaultDb::open_in_memory().unwrap();
        target
            .create_note("Surviving Note", "Keep after cancellation", 1)
            .unwrap();
        let mut state = AppState::new(Some(target));
        state.reload_all().unwrap();
        let before_notes = state.notes.clone();
        state.stage_vault_import(json).unwrap();

        state.cancel_pending_import();

        assert!(state.pending_import_json.is_none());
        assert_eq!(state.notes, before_notes);
        assert!(state
            .db
            .as_ref()
            .unwrap()
            .list_notes()
            .unwrap()
            .iter()
            .any(|note| note.title == "Surviving Note"));
    }

    #[test]
    fn test_clear_decrypted_memory_preserves_vault_filters() {
        let mut state = AppState::new(Some(VaultDb::open_in_memory().unwrap()));
        state.reload_all().unwrap();
        state.note_search = "keep note search".to_string();
        state.selected_note_category = 2;
        state.task_filter = TaskFilter::Done;
        state.selected_task_category = 2;
        state.task_search = "keep task search".to_string();

        state.clear_decrypted_memory();

        assert_eq!(state.note_search, "keep note search");
        assert_eq!(state.selected_note_category, 2);
        assert_eq!(state.task_filter, TaskFilter::Done);
        assert_eq!(state.selected_task_category, 2);
        assert_eq!(state.task_search, "keep task search");
    }

    #[test]
    fn test_prepare_for_vault_replacement_invalidates_editor_autosave() {
        let mut state = AppState::new(Some(VaultDb::open_in_memory().unwrap()));
        state.reload_all().unwrap();
        state.editing_note_id = Some(42);
        state.editor_dirty = true;
        state.note_nav_stack.push(42);
        state.task_edit_id = Some(84);
        state.task_edit_due_date = "2026-12-03".to_string();
        state.task_edit_due_time = "14:00".to_string();
        state.task_edit_due_label_raw = "Tomorrow".to_string();
        let old_seq = state.editor_edit_seq;

        state.prepare_for_vault_replacement();

        assert_eq!(state.editor_edit_seq, old_seq.wrapping_add(1));
        assert!(state.editing_note_id.is_none());
        assert!(!state.editor_dirty);
        assert!(state.note_nav_stack.is_empty());
        assert!(state.task_edit_id.is_none());
        assert!(state.task_edit_due_date.is_empty());
        assert!(state.task_edit_due_time.is_empty());
        assert!(state.task_edit_due_label_raw.is_empty());
    }

    #[test]
    fn test_calendar_snapshot_rollback_and_clear_semantics() {
        let db = VaultDb::open_in_memory().unwrap();
        let mut s = AppState::new(Some(db));
        s.reload_all().unwrap();

        // Pre-existing QuickAdd schedule
        s.quick_schedule = Some(QuickSchedule {
            year: 2026,
            month: 11,
            day: 25,
            hour: 9,
            minute: 30,
            lead_min: 10,
        });
        s.cal_view_year = 2026;
        s.cal_view_month = 11;
        s.cal_sel_year = 2026;
        s.cal_sel_month = 11;
        s.cal_sel_day = 25;
        s.cal_hour = 9;
        s.cal_minute = 30;
        s.cal_lead_min = 10;

        // Open picker -> take snapshot -> user clears selection -> changes mind -> cancel restores!
        let lead = s.cal_lead_min;
        s.take_cal_snapshot(CalendarTarget::QuickAdd, "", lead, false);
        s.cal_sel_year = 0;
        s.cal_sel_month = 0;
        s.cal_sel_day = 0;
        s.cal_lead_min = -1;
        s.cal_selection_cleared = true;

        let grid_cleared = s.build_calendar_snapshot((2026, 11, 21, 10, 0));
        assert!(grid_cleared.days.iter().all(|c| !c.is_selected));
        assert!(grid_cleared.new_task_has_schedule);

        let restored = s.restore_cal_snapshot().unwrap();
        assert_eq!(restored.target, CalendarTarget::QuickAdd);
        assert!(s.quick_schedule.is_some());
        assert_eq!(s.cal_sel_day, 25);
        assert_eq!(s.cal_hour, 9);
        assert_eq!(s.cal_minute, 30);
        assert_eq!(s.cal_lead_min, 10);
        assert!(!s.cal_selection_cleared);
    }

    #[test]
    fn test_task_edit_recurrence_overdue_and_filter_counts() {
        let db = VaultDb::open_in_memory().unwrap();
        let tid = db
            .add_task_full(
                "Daily Standup",
                Priority::High,
                "2020-01-01",
                2,
                "2020-01-01",
                "09:00",
                5,
                TaskRecurrence::Daily,
                0,
                true,
            )
            .unwrap();

        let mut s = AppState::new(Some(db));
        s.reload_all().unwrap();
        s.selected_task_category = 2;
        s.task_search = "Standup".into();

        let snap = s.build_ui_snapshot(1);
        assert_eq!(snap.selected_task_category_name, "Work");
        assert_eq!(snap.filtered_open_tasks_count, 1);
        assert_eq!(snap.high_tasks_count, 1);
        assert_eq!(snap.tasks.len(), 1);
        assert!(snap.tasks[0].is_overdue);
        assert_eq!(snap.tasks[0].recurrence_label, "Daily");

        let te = s.build_task_edit_snapshot(tid).unwrap();
        assert_eq!(te.id, tid as i32);
        assert_eq!(te.recurrence, TaskRecurrence::Daily as i32);
        assert!(te.is_alarm);
        assert_eq!(te.lead_min, 5);

        let (done, next_id) =
            s.db.as_ref()
                .unwrap()
                .complete_task_and_recur_from_date(tid, "2026-11-21")
                .unwrap();
        assert!(done);
        assert!(next_id.is_some());
    }

    #[test]
    fn test_event_month_snapshot_and_navigation() {
        let db = VaultDb::open_in_memory().unwrap();
        db.add_event("Afternoon", "2026-12-03", "14:00", 2, -1)
            .unwrap();
        db.add_event("Morning", "2026-12-03", "09:30", 1, 10)
            .unwrap();
        db.add_event("Later", "2026-12-20", "11:00", 3, 0).unwrap();

        let mut s = AppState::new(Some(db));
        s.reload_all().unwrap();
        s.settings.language_index = 1;
        s.event_view_year = 2026;
        s.event_view_month = 12;
        s.event_selected_year = 2026;
        s.event_selected_month = 12;
        s.event_selected_day = 3;

        let snap = s.build_ui_snapshot(1);
        assert_eq!(snap.events.month_label, "Dezember 2026");
        assert_eq!(snap.events.month_event_count, 3);
        assert_eq!(snap.events.today_event_count, 0);
        assert_eq!(snap.events.selected_date_label, "Do, 03.12.2026");
        assert_eq!(snap.events.selected_events.len(), 2);
        assert_eq!(snap.events.selected_events[0].title, "Morning");
        assert_eq!(snap.events.selected_events[0].time, "09:30");
        assert_eq!(snap.events.selected_events[0].category_name, "Allgemein");
        assert_eq!(snap.events.selected_events[0].reminder_label, "🔔 -10m");
        assert_eq!(snap.events.selected_events[1].category_name, "Arbeit");
        assert_eq!(
            snap.events
                .days
                .iter()
                .find(|day| day.in_month && day.day == 3)
                .unwrap()
                .event_count,
            2
        );

        s.move_event_month(1);
        assert_eq!((s.event_view_year, s.event_view_month), (2027, 1));
        assert_eq!(s.event_selected_day, 1);
        s.select_event_day(20);
        let snap = s.build_ui_snapshot(1);
        assert_eq!(snap.events.month_event_count, 0);
        assert!(snap.events.selected_events.is_empty());
    }

    #[test]
    fn test_event_editor_save_update_and_delete() {
        let db = VaultDb::open_in_memory().unwrap();
        let mut settings = db.load_settings().unwrap();
        settings.language_index = 1;
        db.save_settings(&settings).unwrap();
        let mut s = AppState::new(Some(db));
        s.reload_all().unwrap();
        s.event_selected_year = 2026;
        s.event_selected_month = 12;
        s.event_selected_day = 3;

        let draft = s.build_event_edit_snapshot(None);
        assert_eq!(draft.id, -1);
        assert_eq!(draft.event_date, "2026-12-03");
        assert_eq!(draft.event_time, "09:00");
        assert_eq!(draft.category_id, 1);
        assert_eq!(draft.remind_lead_min, -1);

        let (id, reminder) = s
            .save_event_fields(None, "Planning", "2026-12-03", "09:30", 2, -1)
            .unwrap();
        assert!(reminder.is_none());
        assert_eq!(s.events.len(), 1);
        assert_eq!(s.event_selected_day, 3);

        let edit = s.build_event_edit_snapshot(Some(id));
        assert_eq!(edit.title, "Planning");
        assert_eq!(edit.category_name, "Arbeit");
        let (same_id, reminder) = s
            .save_event_fields(Some(id), "Planning updated", "2026-12-04", "10:15", 3, 10)
            .unwrap();
        assert_eq!(same_id, id);
        assert_eq!(reminder, Some(false));
        assert_eq!(s.events[0].title, "Planning updated");
        assert_eq!(s.event_selected_day, 4);

        s.delete_event_fields(id).unwrap();
        assert!(s.events.is_empty());
        assert_eq!(s.deleted_events_count, 1);
    }

    #[test]
    fn test_event_date_and_time_adjustment() {
        assert_eq!(shift_event_date("2026-12-31", 1), "2027-01-01");
        assert_eq!(shift_event_date("2026-03-01", -1), "2026-02-28");
        assert_eq!(shift_event_date("invalid", 1), "invalid");
        assert_eq!(shift_event_time("23:45", 30), "00:15");
        assert_eq!(shift_event_time("00:10", -15), "23:55");
        assert_eq!(shift_event_time("invalid", 15), "invalid");
    }

    #[test]
    fn test_trash_snapshot_includes_events() {
        let db = VaultDb::open_in_memory().unwrap();
        let event_id = db
            .add_event("Trashed event", "2026-12-08", "13:00", 2, -1)
            .unwrap();
        db.delete_event(event_id).unwrap();
        let mut s = AppState::new(Some(db));
        s.reload_all().unwrap();

        let trash = s.build_trash_snapshot().unwrap();
        assert_eq!(trash.count, 1);
        assert!(trash.items[0].is_event);
        assert!(!trash.items[0].is_note);
        assert_eq!(trash.items[0].title, "Trashed event");
    }

    #[test]
    fn test_blocks_to_preview_data_and_backlink_stack() {
        let md = "# Title [[Alpha|A]]\n- [ ] Check me\n- [x] Done";
        let blocks = blocks_to_preview_data(&parse_markdown_blocks(md));
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0].kind, 1);
        assert_eq!(blocks[0].text.as_str(), "Title A");
        assert_eq!(blocks[0].links.row_count(), 1);
        assert_eq!(blocks[1].kind, 4);
        assert!(!blocks[1].checked);
        assert_eq!(blocks[1].line_idx, 1);
        assert!(blocks[2].checked);
        assert_eq!(blocks[2].line_idx, 2);
    }

    #[test]
    fn test_ui_prefs_fts_backlinks_soft_delete_and_vault_lock() {
        let db = VaultDb::open_in_memory().unwrap();
        let mut s = AppState::new(Some(db));
        s.reload_all().unwrap();

        // Persistent UI prefs roundtrip
        s.persist_setting_kv(KV_ACTIVE_TAB, "1");
        s.persist_setting_kv(KV_COMPACT_NOTES, "1");
        s.persist_setting_kv(KV_NOTE_SORT_ALPHA, "1");
        s.persist_setting_kv(KV_TASK_FILTER, "2");
        s.persist_setting_kv(KV_TASK_CATEGORY_ID, "2");

        let mut s2 = AppState::new(s.db.take());
        s2.load_startup_state().unwrap();
        assert_eq!(s2.active_tab, 1);
        assert!(s2.compact_notes);
        assert!(s2.note_sort_alpha);
        assert_eq!(s2.task_filter, TaskFilter::Done);
        assert_eq!(s2.selected_task_category, 2);

        // Search via FTS5 + Trash count + Soft delete
        let first_note_id = s2.notes[0].id;
        s2.note_search = s2.notes[0].title.clone();
        let snap = s2.build_ui_snapshot(1);
        assert!(snap.visible_notes_count >= 1);
        assert_eq!(snap.selected_task_category_name, "Work");

        s2.db
            .as_ref()
            .unwrap()
            .soft_delete_note(first_note_id)
            .unwrap();
        s2.reload_all().unwrap();
        assert_eq!(s2.deleted_notes_count, 1);
        let trash = s2.build_trash_snapshot().unwrap();
        assert_eq!(trash.count, 1);
        assert!(trash.items[0].is_note);

        // Vault lock hides decrypted state on startup until unlocked
        s2.db
            .as_mut()
            .unwrap()
            .enable_vault_lock("secret123")
            .unwrap();
        s2.db.as_mut().unwrap().lock_vault();
        let mut locked_state = AppState::new(s2.db.take());
        locked_state.load_startup_state().unwrap();
        assert!(locked_state.vault_locked);
        assert!(locked_state.vault_lock_enabled);
        assert!(locked_state.notes.is_empty());
        assert!(locked_state.tasks.is_empty());

        locked_state
            .db
            .as_mut()
            .unwrap()
            .unlock_vault("secret123")
            .unwrap();
        locked_state.reload_all().unwrap();
        assert!(!locked_state.vault_locked);
        assert!(!locked_state.notes.is_empty());
    }

    #[test]
    fn test_open_note_preview_mode_and_card_checklist_counts() {
        let db = VaultDb::open_in_memory().unwrap();
        let rich_id = db
            .create_note(
                "Einkauf",
                "# Einkauf\n- [x] Milch\n- [ ] Brot\n#haushalt #woche #dringend",
                1,
            )
            .unwrap();
        let stub_id = db
            .create_note("Neues Thema", "# Neues Thema\n\n", 1)
            .unwrap();

        let mut s = AppState::new(Some(db));
        s.reload_all().unwrap();

        let snap = s.build_ui_snapshot(1);
        let rich_card = snap
            .other_notes
            .iter()
            .chain(snap.pinned_notes.iter())
            .find(|c| c.id == rich_id as i32)
            .unwrap();
        assert_eq!(rich_card.snippet, "Milch · Brot");
        assert_eq!((rich_card.todo_done, rich_card.todo_total), (1, 2));
        assert_eq!(rich_card.tags.len(), 2);
        assert_eq!(rich_card.extra_tags_count, 1);

        let stub_card = snap
            .other_notes
            .iter()
            .find(|c| c.id == stub_id as i32)
            .unwrap();
        assert_eq!(stub_card.snippet, "");

        let open_rich = s.prepare_open_note(rich_id).unwrap();
        assert!(open_rich.start_in_preview);
        assert!(!open_rich.preview_blocks.is_empty());

        let open_stub = s.prepare_open_note(stub_id).unwrap();
        assert!(!open_stub.start_in_preview);
        assert!(open_stub.preview_blocks.is_empty());
    }

    #[test]
    fn test_today_agenda_events_and_event_jump_today() {
        let db = VaultDb::open_in_memory().unwrap();
        let now = android_bridge::get_local_date_time();
        let today = (now.0, now.1, now.2);
        let today_ymd = format!("{:04}-{:02}-{:02}", today.0, today.1, today.2);
        let other = calendar::add_days(today.0, today.1, today.2, 2);
        let other_ymd = format!("{:04}-{:02}-{:02}", other.0, other.1, other.2);

        db.add_event("Nachmittag", &today_ymd, "15:30", 1, -1)
            .unwrap();
        db.add_event("Morgenmeeting", &today_ymd, "09:00", 1, 10)
            .unwrap();
        db.add_event("Übermorgen", &other_ymd, "12:00", 1, -1)
            .unwrap();

        let mut s = AppState::new(Some(db));
        s.settings.language_index = 1;
        s.reload_all().unwrap();
        s.jump_event_today(today);

        let snap = s.build_ui_snapshot(1);
        assert!(snap.events.is_today_selected);
        assert_eq!(snap.agenda_events.len(), 2);
        assert_eq!(snap.agenda_events[0].title, "Morgenmeeting");
        assert_eq!(snap.agenda_events[0].time, "09:00");
        assert_eq!(snap.agenda_events[1].title, "Nachmittag");

        // Monatswechsel setzt is_today_selected zurück, jump_event_today stellt es her
        s.move_event_month(1);
        let moved = s.build_ui_snapshot(1);
        assert!(!moved.events.is_today_selected);
        s.jump_event_today(today);
        assert!(s.build_ui_snapshot(1).events.is_today_selected);

        // Event-Edit-Snapshot enthält lokalisiertes Datum
        let edit = s.build_event_edit_snapshot(Some(s.events[0].id));
        assert!(edit.event_date_label.contains('.'));
        assert_ne!(edit.event_date_label, edit.event_date);

        // Gesperrter Tresor blendet Agenda-Events aus
        s.vault_locked = true;
        let locked_snap = s.build_ui_snapshot(1);
        assert!(locked_snap.agenda_events.is_empty());
    }

    #[test]
    fn test_reschedule_db_reminders_prunes_orphaned_ids() {
        let db = VaultDb::open_in_memory().unwrap();
        let now = android_bridge::get_local_date_time();
        let future = calendar::add_days(now.0, now.1, now.2, 3);
        let future_ymd = format!("{:04}-{:02}-{:02}", future.0, future.1, future.2);

        let tid = db
            .add_task_full(
                "Aktive Aufgabe",
                Priority::Medium,
                "Zukunft",
                1,
                &future_ymd,
                "10:00",
                0,
                TaskRecurrence::None,
                0,
                true,
            )
            .unwrap();
        let eid = db
            .add_event("Aktiver Termin", &future_ymd, "14:00", 1, 15)
            .unwrap();

        let mut s = AppState::new(Some(db));
        s.reload_all().unwrap();

        android_bridge::clear_test_pruned_snapshots();
        android_bridge::clear_test_scheduled_reminders();
        s.reschedule_all_pending_reminders();

        let pruned = android_bridge::take_test_pruned_snapshots();
        assert_eq!(pruned.len(), 1);
        assert_eq!(pruned[0].0, vec![tid]);
        assert_eq!(pruned[0].1, vec![eid]);

        let scheduled = android_bridge::take_test_scheduled_reminders();
        assert!(scheduled.contains(&(false, tid)));
        assert!(scheduled.contains(&(true, eid)));
    }

    #[test]
    fn test_today_agenda_excludes_non_matching_weekday_recurring_tasks() {
        let db = VaultDb::open_in_memory().unwrap();
        let now = android_bridge::get_local_date_time();
        let today = (now.0, now.1, now.2);
        let today_dow = calendar::weekday_mon0(today.0, today.1, today.2) as u32;
        let other_dow = (today_dow + 2) % 7;
        let past_other = calendar::add_days(today.0, today.1, today.2, -5);
        let past_other_ymd = format!(
            "{:04}-{:02}-{:02}",
            past_other.0, past_other.1, past_other.2
        );
        let past_today_dow = calendar::add_days(today.0, today.1, today.2, -7);
        let past_today_ymd = format!(
            "{:04}-{:02}-{:02}",
            past_today_dow.0, past_today_dow.1, past_today_dow.2
        );

        // Überfällige Wochentags-Aufgabe für einen anderen Wochentag: nicht in HEUTE-Agenda
        let non_matching_id = db
            .add_task_full(
                "Anderer Wochentag",
                Priority::Medium,
                "Alt",
                1,
                &past_other_ymd,
                "10:00",
                0,
                TaskRecurrence::Days,
                1 << other_dow,
                true,
            )
            .unwrap();
        // Überfällige Wochentags-Aufgabe für heutigen Wochentag: sichtbar in HEUTE-Agenda
        let matching_id = db
            .add_task_full(
                "Heutiger Wochentag",
                Priority::Medium,
                "Alt",
                1,
                &past_today_ymd,
                "10:00",
                0,
                TaskRecurrence::Days,
                1 << today_dow,
                true,
            )
            .unwrap();
        // Normale (nicht-wiederkehrende) überfällige Aufgabe: sichtbar in HEUTE-Agenda
        let plain_overdue_id = db
            .add_task_full(
                "Einmalig überfällig",
                Priority::Medium,
                "Alt",
                1,
                &past_other_ymd,
                "10:00",
                0,
                TaskRecurrence::None,
                0,
                false,
            )
            .unwrap();

        let mut s = AppState::new(Some(db));
        s.reload_all().unwrap();

        let snap = s.build_ui_snapshot(1);
        let agenda_ids: Vec<i32> = snap.agenda_tasks.iter().map(|t| t.id).collect();
        assert!(!agenda_ids.contains(&(non_matching_id as i32)));
        assert!(agenda_ids.contains(&(matching_id as i32)));
        assert!(agenda_ids.contains(&(plain_overdue_id as i32)));

        // load_startup_state rückt beide alten wiederkehrenden Aufgaben in die Zukunft vor
        s.load_startup_state().unwrap();
        let non_matching = s.tasks.iter().find(|t| t.id == non_matching_id).unwrap();
        let (ny, nm, nd) = calendar::parse_date_ymd(&non_matching.due_date).unwrap();
        assert!(calendar::matches_weekday_mask(ny, nm, nd, 1 << other_dow));
        assert!(
            non_matching.due_date.as_str()
                > format!("{:04}-{:02}-{:02}", today.0, today.1, today.2).as_str()
        );
    }
}
