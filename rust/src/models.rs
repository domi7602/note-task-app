use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Category {
    pub id: i64,
    pub name: String,
    pub color_hex: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Note {
    pub id: i64,
    pub title: String,
    pub content: String,
    pub category_id: i64,
    pub pinned: bool,
    pub updated_at: String,
    #[serde(default)]
    pub updated_ts: i64,
    #[serde(default)]
    pub created_ts: i64,
    #[serde(default)]
    pub deleted_ts: i64,
    #[serde(default)]
    pub tags: Vec<String>,
}

impl Default for Note {
    fn default() -> Self {
        Self {
            id: 0,
            title: String::new(),
            content: String::new(),
            category_id: 1,
            pinned: false,
            updated_at: String::new(),
            updated_ts: 0,
            created_ts: 0,
            deleted_ts: 0,
            tags: Vec::new(),
        }
    }
}

impl Note {
    /// Convenience constructor for creating a note with core fields and sensible defaults for extended metadata.
    pub fn new(
        id: i64,
        title: impl Into<String>,
        content: impl Into<String>,
        category_id: i64,
        pinned: bool,
        updated_at: impl Into<String>,
        updated_ts: i64,
    ) -> Self {
        Self {
            id,
            title: title.into(),
            content: content.into(),
            category_id,
            pinned,
            updated_at: updated_at.into(),
            updated_ts,
            created_ts: updated_ts,
            deleted_ts: 0,
            tags: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum Priority {
    Low = 0,
    #[default]
    Medium = 1,
    High = 2,
}

impl Priority {
    pub fn from_i32(v: i32) -> Self {
        match v {
            0 => Priority::Low,
            2 => Priority::High,
            _ => Priority::Medium,
        }
    }

    pub fn label(self) -> &'static str {
        self.label_localized(false)
    }

    pub fn label_localized(self, is_de: bool) -> &'static str {
        match (self, is_de) {
            (Priority::Low, false) => "Low",
            (Priority::Medium, false) => "Medium",
            (Priority::High, false) => "High",
            (Priority::Low, true) => "Niedrig",
            (Priority::Medium, true) => "Mittel",
            (Priority::High, true) => "Hoch",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskFilter {
    Open = 0,
    HighPriority = 1,
    Done = 2,
    All = 3,
}

impl TaskFilter {
    pub fn from_i32(v: i32) -> Self {
        match v {
            1 => TaskFilter::HighPriority,
            2 => TaskFilter::Done,
            3 => TaskFilter::All,
            _ => TaskFilter::Open,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum TaskRecurrence {
    #[default]
    None = 0,
    Daily = 1,
    Weekly = 2,
    Monthly = 3,
    Days = 4,
}

impl TaskRecurrence {
    pub fn from_i32(v: i32) -> Self {
        match v {
            1 => TaskRecurrence::Daily,
            2 => TaskRecurrence::Weekly,
            3 => TaskRecurrence::Monthly,
            4 => TaskRecurrence::Days,
            _ => TaskRecurrence::None,
        }
    }

    pub fn from_db_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "daily" => TaskRecurrence::Daily,
            "weekly" => TaskRecurrence::Weekly,
            "monthly" => TaskRecurrence::Monthly,
            "days" => TaskRecurrence::Days,
            _ => TaskRecurrence::None,
        }
    }

    pub fn as_db_str(self) -> &'static str {
        match self {
            TaskRecurrence::None => "none",
            TaskRecurrence::Daily => "daily",
            TaskRecurrence::Weekly => "weekly",
            TaskRecurrence::Monthly => "monthly",
            TaskRecurrence::Days => "days",
        }
    }

    pub fn label(self) -> &'static str {
        self.label_localized(false)
    }

    pub fn label_localized(self, is_de: bool) -> &'static str {
        match (self, is_de) {
            (TaskRecurrence::None, false) => "None",
            (TaskRecurrence::Daily, false) => "Daily",
            (TaskRecurrence::Weekly, false) => "Weekly",
            (TaskRecurrence::Monthly, false) => "Monthly",
            (TaskRecurrence::Days, false) => "Days",
            (TaskRecurrence::None, true) => "Keine",
            (TaskRecurrence::Daily, true) => "Täglich",
            (TaskRecurrence::Weekly, true) => "Wöchentlich",
            (TaskRecurrence::Monthly, true) => "Monatlich",
            (TaskRecurrence::Days, true) => "Tage",
        }
    }
}

/// Bitmask helpers: Monday = bit 0 … Sunday = bit 6.
pub const ALL_WEEKDAYS_MASK: i32 = 0b111_1111;

pub fn format_weekday_mask(mask: i32, is_de: bool) -> String {
    let mask = mask & ALL_WEEKDAYS_MASK;
    if mask == ALL_WEEKDAYS_MASK {
        return if is_de { "Täglich" } else { "Daily" }.to_string();
    }
    let names = if is_de {
        ["Mo", "Di", "Mi", "Do", "Fr", "Sa", "So"]
    } else {
        ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]
    };
    let parts: Vec<&str> = names
        .iter()
        .enumerate()
        .filter(|(i, _)| mask & (1 << i) != 0)
        .map(|(_, n)| *n)
        .collect();
    parts.join(", ")
}

/// Human-readable repeat label; for `Days` the weekday mask is formatted.
pub fn recurrence_badge(recurrence: TaskRecurrence, recur_days: i32, is_de: bool) -> String {
    match recurrence {
        TaskRecurrence::None => String::new(),
        TaskRecurrence::Days => format_weekday_mask(recur_days, is_de),
        other => other.label_localized(is_de).to_string(),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TaskItem {
    pub id: i64,
    pub title: String,
    pub is_done: bool,
    pub priority: Priority,
    pub due_label: String,
    pub category_id: i64,
    #[serde(default)]
    pub due_date: String,
    #[serde(default)]
    pub due_time: String,
    #[serde(default = "default_remind_off")]
    pub remind_lead_min: i32,
    #[serde(default)]
    pub recurrence: TaskRecurrence,
    /// Weekday bitmask for `TaskRecurrence::Days` (Monday = bit 0 … Sunday = bit 6).
    #[serde(default)]
    pub recur_days: i32,
    #[serde(default)]
    pub deleted_ts: i64,
    #[serde(default)]
    pub is_alarm: bool,
    #[serde(default)]
    pub updated_ts: i64,
}

impl Default for TaskItem {
    fn default() -> Self {
        Self {
            id: 0,
            title: String::new(),
            is_done: false,
            priority: Priority::Medium,
            due_label: String::new(),
            category_id: 1,
            due_date: String::new(),
            due_time: String::new(),
            remind_lead_min: -1,
            recurrence: TaskRecurrence::None,
            recur_days: 0,
            deleted_ts: 0,
            is_alarm: false,
            updated_ts: 0,
        }
    }
}

fn default_remind_off() -> i32 {
    -1
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EventItem {
    pub id: i64,
    pub title: String,
    pub category_id: i64,
    pub event_date: String,
    pub event_time: String,
    #[serde(default = "default_remind_off")]
    pub remind_lead_min: i32,
    #[serde(default)]
    pub deleted_ts: i64,
    #[serde(default)]
    pub created_ts: i64,
    #[serde(default)]
    pub updated_ts: i64,
}

impl Default for EventItem {
    fn default() -> Self {
        Self {
            id: 0,
            title: String::new(),
            category_id: 1,
            event_date: String::new(),
            event_time: String::new(),
            remind_lead_min: -1,
            deleted_ts: 0,
            created_ts: 0,
            updated_ts: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AppSettings {
    pub dark_mode: bool,
    pub accent_index: i32,
    pub font_scale_index: i32, // 0 = Compact, 1 = Default, 2 = Large
    pub vault_name: String,
    pub language_index: i32, // 0 = English, 1 = Deutsch
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            dark_mode: true,
            accent_index: 0, // Obsidian Violet
            font_scale_index: 1,
            vault_name: "My Vault".to_string(),
            language_index: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum TextSegment {
    Plain(String),
    WikiLink { target: String, display: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum BlockKind {
    Heading {
        level: u8,
        text: String,
    },
    Paragraph {
        text: String,
    },
    Bullet {
        text: String,
    },
    Numbered {
        number: usize,
        text: String,
    },
    Checkbox {
        line_idx: usize,
        checked: bool,
        text: String,
    },
    Quote {
        text: String,
    },
    Code {
        language: String,
        code: String,
    },
    Divider,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MarkdownBlock {
    pub kind: BlockKind,
    pub segments: Vec<TextSegment>,
}

impl MarkdownBlock {
    pub fn plain_text(&self) -> &str {
        match &self.kind {
            BlockKind::Heading { text, .. }
            | BlockKind::Paragraph { text }
            | BlockKind::Bullet { text }
            | BlockKind::Numbered { text, .. }
            | BlockKind::Checkbox { text, .. }
            | BlockKind::Quote { text } => text,
            BlockKind::Code { code, .. } => code,
            BlockKind::Divider => "",
        }
    }

    pub fn wikilinks(&self) -> Vec<&str> {
        self.segments
            .iter()
            .filter_map(|seg| match seg {
                TextSegment::WikiLink { target, .. } => Some(target.as_str()),
                TextSegment::Plain(_) => None,
            })
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedNote {
    pub title: String,
    pub category_name: String,
    pub pinned: bool,
    pub tags: Vec<String>,
    pub updated_ts: i64,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingReminder {
    pub task_id: i64,
    pub title: String,
    pub due_date: String,
    pub due_time: String,
    pub remind_lead_min: i32,
    pub is_high_priority: bool,
    pub is_alarm: bool,
    pub recurrence: TaskRecurrence,
    #[serde(default)]
    pub recur_days: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VaultBackup {
    pub version: u32,
    pub exported_ts: i64,
    pub categories: Vec<Category>,
    pub notes: Vec<Note>,
    pub tasks: Vec<TaskItem>,
    #[serde(default)]
    pub events: Vec<EventItem>,
    pub settings: AppSettings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImportSummary {
    pub categories: usize,
    pub notes: usize,
    pub tasks: usize,
    pub events: usize,
    pub reminder_cleanup_failures: usize,
}

pub fn parse_hex_color(hex: &str) -> (u8, u8, u8) {
    let trimmed = hex.trim().trim_start_matches('#');
    if trimmed.is_ascii() && trimmed.len() == 6 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        if let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&trimmed[0..2], 16),
            u8::from_str_radix(&trimmed[2..4], 16),
            u8::from_str_radix(&trimmed[4..6], 16),
        ) {
            return (r, g, b);
        }
    }
    (155, 126, 222) // Default Obsidian Violet
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_hex_color_valid_and_invalid() {
        assert_eq!(parse_hex_color("#9B7EDE"), (155, 126, 222));
        assert_eq!(parse_hex_color("3b82f6"), (59, 130, 246));
        assert_eq!(parse_hex_color("  #10B981  "), (16, 185, 129));
        // 6-byte multi-byte UTF-8 string must never panic on byte slicing
        assert_eq!(parse_hex_color("äöü"), (155, 126, 222));
        assert_eq!(parse_hex_color("#äöü"), (155, 126, 222));
        assert_eq!(parse_hex_color("🚀ab"), (155, 126, 222));
        // Plus sign must not sneak past u8::from_str_radix
        assert_eq!(parse_hex_color("+A+B+C"), (155, 126, 222));
        assert_eq!(parse_hex_color("#12345"), (155, 126, 222));
        assert_eq!(parse_hex_color("#GGGGGG"), (155, 126, 222));
    }

    #[test]
    fn test_task_recurrence_roundtrip() {
        for (idx, val, db_str) in [
            (0, TaskRecurrence::None, "none"),
            (1, TaskRecurrence::Daily, "daily"),
            (2, TaskRecurrence::Weekly, "weekly"),
            (3, TaskRecurrence::Monthly, "monthly"),
        ] {
            assert_eq!(TaskRecurrence::from_i32(idx), val);
            assert_eq!(TaskRecurrence::from_db_str(db_str), val);
            assert_eq!(TaskRecurrence::from_db_str(&db_str.to_uppercase()), val);
            assert_eq!(val.as_db_str(), db_str);
        }
        assert_eq!(TaskRecurrence::from_i32(99), TaskRecurrence::None);
        assert_eq!(TaskRecurrence::from_db_str("unknown"), TaskRecurrence::None);
        assert_eq!(recurrence_badge(TaskRecurrence::None, 0, true), "");
        assert_eq!(
            recurrence_badge(TaskRecurrence::Weekly, 0, true),
            "Wöchentlich"
        );
        assert_eq!(recurrence_badge(TaskRecurrence::Weekly, 0, false), "Weekly");
        assert_eq!(
            recurrence_badge(TaskRecurrence::Days, 0b001_1111, true),
            "Mo, Di, Mi, Do, Fr"
        );
        assert_eq!(
            recurrence_badge(TaskRecurrence::Days, 0b100_0000, false),
            "Sun"
        );
        assert_eq!(
            recurrence_badge(TaskRecurrence::Days, ALL_WEEKDAYS_MASK, true),
            "Täglich"
        );
    }

    #[test]
    fn test_legacy_serde_defaults() {
        let old_note_json = r#"{"id":1,"title":"A","content":"B","category_id":1,"pinned":false,"updated_at":"Today"}"#;
        let note: Note = serde_json::from_str(old_note_json).unwrap();
        assert_eq!(note.updated_ts, 0);
        assert_eq!(note.created_ts, 0);
        assert_eq!(note.deleted_ts, 0);
        assert!(note.tags.is_empty());

        let old_task_json = r#"{"id":2,"title":"T","is_done":false,"priority":"High","due_label":"Today","category_id":1}"#;
        let task: TaskItem = serde_json::from_str(old_task_json).unwrap();
        assert_eq!(task.remind_lead_min, -1);
        assert_eq!(task.recurrence, TaskRecurrence::None);
        assert_eq!(task.deleted_ts, 0);
        assert!(!task.is_alarm);
    }

    #[test]
    fn test_priority_and_filter_mapping() {
        assert_eq!(Priority::from_i32(0), Priority::Low);
        assert_eq!(Priority::from_i32(1), Priority::Medium);
        assert_eq!(Priority::from_i32(2), Priority::High);
        assert_eq!(Priority::from_i32(-5), Priority::Medium);
        assert_eq!(Priority::High.label_localized(true), "Hoch");
        assert_eq!(Priority::High.label(), "High");

        assert_eq!(TaskFilter::from_i32(0), TaskFilter::Open);
        assert_eq!(TaskFilter::from_i32(1), TaskFilter::HighPriority);
        assert_eq!(TaskFilter::from_i32(2), TaskFilter::Done);
        assert_eq!(TaskFilter::from_i32(3), TaskFilter::All);
        assert_eq!(TaskFilter::from_i32(42), TaskFilter::Open);
    }
}
