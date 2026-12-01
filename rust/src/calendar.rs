//! Pure-Rust calendar date math and localized formatting (no external date crates needed).

use crate::models::TaskRecurrence;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CalCell {
    pub day: i32,
    pub in_month: bool,
    pub is_today: bool,
    pub is_selected: bool,
}

pub fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

pub fn days_in_month(year: i32, month: i32) -> i32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

/// Returns weekday where Monday = 0, Tuesday = 1, ..., Sunday = 6.
pub fn weekday_mon0(year: i32, month: i32, day: i32) -> i32 {
    const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let m = month.clamp(1, 12);
    let y = if m < 3 { year - 1 } else { year };
    let sun0 = (y
        + y.div_euclid(4)
        - y.div_euclid(100)
        + y.div_euclid(400)
        + T[(m - 1) as usize]
        + day)
        .rem_euclid(7);
    (sun0 + 6).rem_euclid(7)
}

pub fn month_name(month: i32, is_de: bool) -> &'static str {
    match (month, is_de) {
        (1, true) => "Januar",
        (2, true) => "Februar",
        (3, true) => "März",
        (4, true) => "April",
        (5, true) => "Mai",
        (6, true) => "Juni",
        (7, true) => "Juli",
        (8, true) => "August",
        (9, true) => "September",
        (10, true) => "Oktober",
        (11, true) => "November",
        (12, true) => "Dezember",
        (1, false) => "January",
        (2, false) => "February",
        (3, false) => "March",
        (4, false) => "April",
        (5, false) => "May",
        (6, false) => "June",
        (7, false) => "July",
        (8, false) => "August",
        (9, false) => "September",
        (10, false) => "October",
        (11, false) => "November",
        (12, false) => "December",
        _ => "",
    }
}

/// Builds a 42-cell (6 rows x 7 columns, Mon..Sun) calendar grid.
pub fn build_month_grid(
    view_year: i32,
    view_month: i32,
    today: (i32, i32, i32),
    selected: (i32, i32, i32),
) -> Vec<CalCell> {
    let first_wd = weekday_mon0(view_year, view_month, 1);
    let dim = days_in_month(view_year, view_month);

    let (prev_y, prev_m) = if view_month == 1 {
        (view_year - 1, 12)
    } else {
        (view_year, view_month - 1)
    };
    let prev_dim = days_in_month(prev_y, prev_m);

    let mut cells = Vec::with_capacity(42);
    for idx in 0..42 {
        if idx < first_wd {
            let d = prev_dim - (first_wd - 1 - idx);
            cells.push(CalCell {
                day: d,
                in_month: false,
                is_today: false,
                is_selected: false,
            });
        } else if idx < first_wd + dim {
            let d = idx - first_wd + 1;
            cells.push(CalCell {
                day: d,
                in_month: true,
                is_today: today == (view_year, view_month, d),
                is_selected: selected == (view_year, view_month, d),
            });
        } else {
            let d = idx - (first_wd + dim) + 1;
            cells.push(CalCell {
                day: d,
                in_month: false,
                is_today: false,
                is_selected: false,
            });
        }
    }
    cells
}

/// Adds `delta_days` days to `(year, month, day)`, rolling cleanly across months and years.
pub fn add_days(mut year: i32, mut month: i32, mut day: i32, delta_days: i32) -> (i32, i32, i32) {
    day += delta_days;
    while day > days_in_month(year, month) {
        day -= days_in_month(year, month);
        month += 1;
        if month > 12 {
            month = 1;
            year += 1;
        }
    }
    while day < 1 {
        month -= 1;
        if month < 1 {
            month = 12;
            year -= 1;
        }
        day += days_in_month(year, month);
    }
    (year, month, day)
}

/// Adds minutes to a (year, month, day, hour, minute) tuple, rolling over day/month/year.
pub fn add_minutes(
    year: i32,
    month: i32,
    day: i32,
    hour: i32,
    minute: i32,
    delta_min: i32,
) -> (i32, i32, i32, i32, i32) {
    let total_min = hour * 60 + minute + delta_min;
    let day_carry = total_min.div_euclid(1440);
    let rem_min = total_min.rem_euclid(1440);
    let next_hour = rem_min / 60;
    let next_minute = rem_min % 60;

    let (ny, nm, nd) = add_days(year, month, day, day_carry);
    (ny, nm, nd, next_hour, next_minute)
}

fn parse_ascii_u32(part: &str) -> Option<i32> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    part.parse::<i32>().ok()
}

/// Parses and validates a Gregorian calendar date in `"YYYY-MM-DD"` format.
/// Rejects out-of-range months, days beyond the month's length (including leap years), and extra segments.
pub fn parse_date_ymd(s: &str) -> Option<(i32, i32, i32)> {
    let trimmed = s.trim();
    let mut parts = trimmed.split('-');
    let y = parse_ascii_u32(parts.next()?)?;
    let m = parse_ascii_u32(parts.next()?)?;
    let d = parse_ascii_u32(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    if !(1..=9999).contains(&y) || !(1..=12).contains(&m) {
        return None;
    }
    let max_d = days_in_month(y, m);
    if !(1..=max_d).contains(&d) {
        return None;
    }
    Some((y, m, d))
}

/// Parses and validates a 24-hour clock time in `"HH:MM"` format (`00..=23`, `00..=59`).
pub fn parse_time_hm(s: &str) -> Option<(i32, i32)> {
    let trimmed = s.trim();
    let mut parts = trimmed.split(':');
    let h = parse_ascii_u32(parts.next()?)?;
    let m = parse_ascii_u32(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    if !(0..=23).contains(&h) || !(0..=59).contains(&m) {
        return None;
    }
    Some((h, m))
}

/// Returns `true` when `due_date` (and optional `due_time` on the same day) is strictly in the past
/// compared to `(today_y, today_m, today_d, now_h, now_m)`.
pub fn is_overdue(
    due_date: &str,
    due_time: &str,
    today_y: i32,
    today_m: i32,
    today_d: i32,
    now_h: i32,
    now_m: i32,
) -> bool {
    let Some((dy, dm, dd)) = parse_date_ymd(due_date) else {
        return false;
    };
    match (dy, dm, dd).cmp(&(today_y, today_m, today_d)) {
        std::cmp::Ordering::Less => true,
        std::cmp::Ordering::Greater => false,
        std::cmp::Ordering::Equal => {
            if let Some((dh, dmin)) = parse_time_hm(due_time) {
                (dh, dmin) < (now_h, now_m)
            } else {
                false
            }
        }
    }
}

/// Wandelt ein gregorianisches Datum in fortlaufende Tage seit 1970-01-01 um (Howard Hinnant).
fn days_from_civil(year: i32, month: i32, day: i32) -> i64 {
    let y = i64::from(year) - if month <= 2 { 1 } else { 0 };
    let era = y.div_euclid(400);
    let yoe = y - era * 400; // [0, 399]
    let m = i64::from(month);
    let d = i64::from(day);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146_097 + doe - 719_468
}

/// Prüft, ob das Datum `(year, month, day)` in der Montag-zuerst-Bitmaske `recur_days` liegt.
pub fn matches_weekday_mask(year: i32, month: i32, day: i32, recur_days: i32) -> bool {
    let mask = recur_days & crate::models::ALL_WEEKDAYS_MASK;
    if mask == 0 {
        return false;
    }
    let wd = weekday_mon0(year, month, day);
    (mask & (1 << wd)) != 0
}

/// Richtet `due_date` für `TaskRecurrence::Days` am nächsten gültigen Wochentag aus.
/// Liegt `due_date` bereits auf einem ausgewählten Wochentag, bleibt es unverändert.
pub fn align_date_to_recur_days(due_date: &str, recur_days: i32) -> Option<String> {
    let (y, m, d) = parse_date_ymd(due_date)?;
    if matches_weekday_mask(y, m, d, recur_days) {
        return Some(format!("{y:04}-{m:02}-{d:02}"));
    }
    next_occurrence(due_date, TaskRecurrence::Days, recur_days)
}

/// Computes the next `"YYYY-MM-DD"` occurrence for a recurring task.
/// Monthly recurrence clamps to the target month's end (e.g., Jan 31 -> Feb 28/29).
/// `recur_days` is a Monday-first weekday bitmask used by `TaskRecurrence::Days`.
pub fn next_occurrence(
    due_date: &str,
    recurrence: TaskRecurrence,
    recur_days: i32,
) -> Option<String> {
    if recurrence == TaskRecurrence::None {
        return None;
    }
    let (y, m, d) = parse_date_ymd(due_date)?;
    let (ny, nm, nd) = match recurrence {
        TaskRecurrence::None => return None,
        TaskRecurrence::Daily => add_days(y, m, d, 1),
        TaskRecurrence::Weekly => add_days(y, m, d, 7),
        TaskRecurrence::Monthly => {
            let (ty, tm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
            let td = d.min(days_in_month(ty, tm));
            (ty, tm, td)
        }
        TaskRecurrence::Days => {
            let mask = recur_days & crate::models::ALL_WEEKDAYS_MASK;
            if mask == 0 {
                return None;
            }
            let mut cursor = (y, m, d);
            let mut found = None;
            for _ in 0..7 {
                cursor = add_days(cursor.0, cursor.1, cursor.2, 1);
                if mask & (1 << weekday_mon0(cursor.0, cursor.1, cursor.2)) != 0 {
                    found = Some(cursor);
                    break;
                }
            }
            found?
        }
    };
    Some(format!("{ny:04}-{nm:02}-{nd:02}"))
}

/// Berechnet die nächste gültige Wiederholung strikt nach `due_date` UND strikt nach `min_date`
/// (falls `min_date` ein gültiges `"YYYY-MM-DD"`-Datum ist). Bei `Weekly` und `Monthly` bleiben
/// Wochentag bzw. Monatstag der ursprünglichen Serie erhalten.
pub fn next_occurrence_after(
    due_date: &str,
    min_date: &str,
    recurrence: TaskRecurrence,
    recur_days: i32,
) -> Option<String> {
    if recurrence == TaskRecurrence::None {
        return None;
    }
    let parsed_due = parse_date_ymd(due_date);
    let parsed_min = parse_date_ymd(min_date);
    match (parsed_due, parsed_min) {
        (None, None) => None,
        (None, Some((my, mm, md))) => {
            next_occurrence(&format!("{my:04}-{mm:02}-{md:02}"), recurrence, recur_days)
        }
        (Some(_), None) => next_occurrence(due_date, recurrence, recur_days),
        (Some(due), Some(min_d)) => {
            let after = due.max(min_d);
            let (ny, nm, nd) = match recurrence {
                TaskRecurrence::None => return None,
                TaskRecurrence::Daily => add_days(after.0, after.1, after.2, 1),
                TaskRecurrence::Days => {
                    return next_occurrence(
                        &format!("{:04}-{:02}-{:02}", after.0, after.1, after.2),
                        TaskRecurrence::Days,
                        recur_days,
                    );
                }
                TaskRecurrence::Weekly => {
                    let due_days = days_from_civil(due.0, due.1, due.2);
                    let after_days = days_from_civil(after.0, after.1, after.2);
                    let weeks = ((after_days - due_days) / 7) + 1;
                    let delta = i32::try_from(weeks.saturating_mul(7)).ok()?;
                    add_days(due.0, due.1, due.2, delta)
                }
                TaskRecurrence::Monthly => {
                    let orig_d = due.2;
                    let mut total_months = (due.0 * 12 + (due.1 - 1) + 1)
                        .max(after.0 * 12 + (after.1 - 1));
                    loop {
                        let ty = total_months.div_euclid(12);
                        let tm = total_months.rem_euclid(12) + 1;
                        let td = orig_d.min(days_in_month(ty, tm));
                        if (ty, tm, td) > after {
                            break (ty, tm, td);
                        }
                        total_months += 1;
                    }
                }
            };
            Some(format!("{ny:04}-{nm:02}-{nd:02}"))
        }
    }
}

/// Rückt eine wiederkehrende Aufgabe von einem vergangenen Kalendertag (`due_date < heute`)
/// auf den nächsten passenden Termin weiter. Liegt `due_date` bereits heute oder in der Zukunft,
/// gibt die Funktion `None` zurück, sodass heutige Aufgaben bis zum Tageswechsel sichtbar bleiben.
pub fn next_future_occurrence(
    due_date: &str,
    due_time: &str,
    now: (i32, i32, i32, i32, i32),
    recurrence: TaskRecurrence,
    recur_days: i32,
) -> Option<String> {
    if recurrence == TaskRecurrence::None {
        return None;
    }
    let parsed_due = parse_date_ymd(due_date)?;
    let (ty, tm, td, th, tmin) = now;
    let today = (ty, tm, td);
    if parsed_due >= today {
        return None;
    }
    let (yy, ym, yd) = add_days(ty, tm, td, -1);
    let yesterday_ymd = format!("{yy:04}-{ym:02}-{yd:02}");
    let candidate = next_occurrence_after(due_date, &yesterday_ymd, recurrence, recur_days)?;
    if parse_date_ymd(&candidate) == Some(today) {
        if let Some((dh, dmin)) = parse_time_hm(due_time) {
            if (dh, dmin) <= (th, tmin) {
                let today_ymd = format!("{ty:04}-{tm:02}-{td:02}");
                return next_occurrence_after(due_date, &today_ymd, recurrence, recur_days);
            }
        }
    }
    Some(candidate)
}

pub fn format_date_with_weekday(year: i32, month: i32, day: i32, is_de: bool) -> String {
    let wd = weekday_mon0(year, month, day) as usize;
    let wd_label = if is_de {
        ["Mo", "Di", "Mi", "Do", "Fr", "Sa", "So"][wd]
    } else {
        ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"][wd]
    };
    format!("{wd_label}, {day:02}.{month:02}.{year:04}")
}

pub fn format_due_short(
    year: i32,
    month: i32,
    day: i32,
    hour: i32,
    minute: i32,
    today: (i32, i32, i32),
    is_de: bool,
) -> String {
    let date_part = if (year, month, day) == today {
        if is_de {
            "Heute".to_string()
        } else {
            "Today".to_string()
        }
    } else {
        let tomorrow = add_minutes(today.0, today.1, today.2, 12, 0, 1440);
        if (year, month, day) == (tomorrow.0, tomorrow.1, tomorrow.2) {
            if is_de {
                "Morgen".to_string()
            } else {
                "Tomorrow".to_string()
            }
        } else {
            format!("{day:02}.{month:02}.")
        }
    };
    format!("{date_part} {hour:02}:{minute:02}")
}

pub fn format_reminder_badge(lead_min: i32, is_de: bool) -> String {
    if lead_min < 0 {
        return String::new();
    }
    if lead_min == 0 {
        if is_de {
            "🔔 Pünktlich".to_string()
        } else {
            "🔔 On time".to_string()
        }
    } else if lead_min >= 60 && lead_min % 60 == 0 {
        let h = lead_min / 60;
        if is_de {
            format!("🔔 -{h} Std")
        } else {
            format!("🔔 -{h}h")
        }
    } else {
        format!("🔔 -{lead_min}m")
    }
}

/// Formats a Unix timestamp (seconds) relative to `now_ts` in English or German.
pub fn format_relative_ts(ts: i64, now_ts: i64, is_de: bool) -> String {
    if ts <= 0 {
        return if is_de {
            "Heute".to_string()
        } else {
            "Today".to_string()
        };
    }
    let diff = now_ts.saturating_sub(ts);
    if diff < 60 {
        if is_de {
            "Gerade eben".to_string()
        } else {
            "Just now".to_string()
        }
    } else if diff < 3600 {
        let mins = diff / 60;
        if is_de {
            format!("vor {mins} Min.")
        } else {
            format!("{mins}m ago")
        }
    } else if diff < 86_400 {
        let hours = diff / 3600;
        if is_de {
            format!("vor {hours} Std.")
        } else {
            format!("{hours}h ago")
        }
    } else if diff < 172_800 {
        if is_de {
            "Gestern".to_string()
        } else {
            "Yesterday".to_string()
        }
    } else {
        let days = diff / 86_400;
        if is_de {
            format!("vor {days} T.")
        } else {
            format!("{days}d ago")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_leap_years_and_days_in_month() {
        assert!(is_leap_year(2024));
        assert!(is_leap_year(2000));
        assert!(!is_leap_year(1900));
        assert!(!is_leap_year(2026));
        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(2026, 2), 28);
        assert_eq!(days_in_month(2026, 4), 30);
        assert_eq!(days_in_month(2026, 12), 31);
    }

    #[test]
    fn test_weekday_mon0_non_negative() {
        // 2026-11-21 is Saturday -> 5
        assert_eq!(weekday_mon0(2026, 11, 21), 5);
        // 2026-11-22 is Sunday -> 6
        assert_eq!(weekday_mon0(2026, 11, 22), 6);
        // 2026-11-23 is Monday -> 0
        assert_eq!(weekday_mon0(2026, 11, 23), 0);
        // Negative / ancient years stay in 0..=6
        for y in [-100, -1, 0, 1] {
            let wd = weekday_mon0(y, 1, 1);
            assert!((0..7).contains(&wd));
        }
    }

    #[test]
    fn test_parse_date_and_time_validation() {
        assert_eq!(parse_date_ymd("2024-02-29"), Some((2024, 2, 29)));
        assert_eq!(parse_date_ymd("2026-02-29"), None);
        assert_eq!(parse_date_ymd("2026-04-31"), None);
        assert_eq!(parse_date_ymd("2026-13-01"), None);
        assert_eq!(parse_date_ymd("2026-00-10"), None);
        assert_eq!(parse_date_ymd("2026-01-00"), None);
        assert_eq!(parse_date_ymd("0000-01-01"), None);
        assert_eq!(parse_date_ymd("-2026-01-01"), None);
        assert_eq!(parse_date_ymd("2026-11-21-01"), None);

        assert_eq!(parse_time_hm("00:00"), Some((0, 0)));
        assert_eq!(parse_time_hm("23:59"), Some((23, 59)));
        assert_eq!(parse_time_hm("24:00"), None);
        assert_eq!(parse_time_hm("12:60"), None);
        assert_eq!(parse_time_hm("-1:30"), None);
        assert_eq!(parse_time_hm("12:30:00"), None);
    }

    #[test]
    fn test_is_overdue() {
        assert!(is_overdue("2026-11-20", "23:59", 2026, 11, 21, 10, 0));
        assert!(is_overdue("2026-11-20", "", 2026, 11, 21, 10, 0));
        assert!(is_overdue("2026-11-21", "09:59", 2026, 11, 21, 10, 0));
        assert!(!is_overdue("2026-11-21", "10:00", 2026, 11, 21, 10, 0));
        assert!(!is_overdue("2026-11-21", "", 2026, 11, 21, 23, 59));
        assert!(!is_overdue("2026-11-22", "08:00", 2026, 11, 21, 23, 59));
        assert!(!is_overdue("", "", 2026, 11, 21, 12, 0));
    }

    #[test]
    fn test_next_occurrence() {
        assert_eq!(next_occurrence("2026-11-21", TaskRecurrence::None, 0), None);
        assert_eq!(
            next_occurrence("2026-12-31", TaskRecurrence::Daily, 0),
            Some("2027-01-01".to_string())
        );
        assert_eq!(
            next_occurrence("2026-11-28", TaskRecurrence::Weekly, 0),
            Some("2026-12-05".to_string())
        );
        // Month-end clamping across leap and non-leap February and 30-day months
        assert_eq!(
            next_occurrence("2026-01-31", TaskRecurrence::Monthly, 0),
            Some("2026-02-28".to_string())
        );
        assert_eq!(
            next_occurrence("2024-01-31", TaskRecurrence::Monthly, 0),
            Some("2024-02-29".to_string())
        );
        assert_eq!(
            next_occurrence("2026-03-31", TaskRecurrence::Monthly, 0),
            Some("2026-04-30".to_string())
        );
        assert_eq!(
            next_occurrence("2026-12-15", TaskRecurrence::Monthly, 0),
            Some("2027-01-15".to_string())
        );
        assert_eq!(next_occurrence("invalid", TaskRecurrence::Daily, 0), None);

        // Weekday mask: 2026-11-21 is a Saturday.
        // Mon–Fri mask skips the weekend to Monday 23.11.
        assert_eq!(
            next_occurrence("2026-11-21", TaskRecurrence::Days, 0b001_1111),
            Some("2026-11-23".to_string())
        );
        // Sunday-only mask moves to the next day.
        assert_eq!(
            next_occurrence("2026-11-21", TaskRecurrence::Days, 0b100_0000),
            Some("2026-11-22".to_string())
        );
        // Monday-only mask from a Monday jumps a full week.
        assert_eq!(
            next_occurrence("2026-11-23", TaskRecurrence::Days, 0b000_0001),
            Some("2026-11-30".to_string())
        );
        // Empty mask means no recurrence.
        assert_eq!(next_occurrence("2026-11-21", TaskRecurrence::Days, 0), None);
    }

    #[test]
    fn test_add_minutes_and_grid() {
        assert_eq!(add_minutes(2026, 12, 31, 23, 45, 30), (2027, 1, 1, 0, 15));
        assert_eq!(add_minutes(2026, 1, 1, 0, 10, -30), (2025, 12, 31, 23, 40));
        let grid = build_month_grid(2026, 11, (2026, 11, 21), (2026, 11, 21));
        assert_eq!(grid.len(), 42);
        assert_eq!(grid.iter().filter(|c| c.in_month).count(), 30);
        assert_eq!(grid.iter().filter(|c| c.is_today).count(), 1);
    }

    #[test]
    fn test_format_relative_ts() {
        assert_eq!(format_relative_ts(1000, 1020, false), "Just now");
        assert_eq!(format_relative_ts(1000, 1020, true), "Gerade eben");
        assert_eq!(format_relative_ts(1000, 1300, false), "5m ago");
        assert_eq!(format_relative_ts(1000, 1300, true), "vor 5 Min.");
        assert_eq!(format_relative_ts(1000, 8200, false), "2h ago");
        assert_eq!(format_relative_ts(1000, 101_000, true), "Gestern");
    }

    #[test]
    fn test_format_date_with_weekday() {
        assert_eq!(format_date_with_weekday(2026, 11, 24, true), "Di, 24.11.2026");
        assert_eq!(
            format_date_with_weekday(2026, 11, 24, false),
            "Tue, 24.11.2026"
        );
    }

    #[test]
    fn test_align_date_to_recur_days() {
        // 2026-11-28 ist Samstag (bit 5 = 32); Montag-Maske (bit 0 = 1) springt auf Mo 30.11.
        assert_eq!(
            align_date_to_recur_days("2026-11-28", 0b000_0001),
            Some("2026-11-30".to_string())
        );
        // Mittwoch-Maske (bit 2 = 4) springt auf Mi 02.12.
        assert_eq!(
            align_date_to_recur_days("2026-11-28", 0b000_0100),
            Some("2026-12-02".to_string())
        );
        // Passt der Wochentag bereits (Samstag in Sa/So), bleibt das Datum unverändert.
        assert_eq!(
            align_date_to_recur_days("2026-11-28", 0b110_0000),
            Some("2026-11-28".to_string())
        );
        assert_eq!(align_date_to_recur_days("2026-11-28", 0), None);
    }

    #[test]
    fn test_next_occurrence_after_skips_overdue_days_and_preserves_series() {
        // Überfällige Wochentags-Aufgabe (Di 24.11., Mo/Di/Mi) am Sa 28.11. abgehakt -> Mo 30.11.
        assert_eq!(
            next_occurrence_after("2026-11-24", "2026-11-28", TaskRecurrence::Days, 0b000_0111),
            Some("2026-11-30".to_string())
        );
        // Überfällige tägliche Aufgabe (Mi 25.11.) am Sa 28.11. abgehakt -> So 29.11.
        assert_eq!(
            next_occurrence_after("2026-11-25", "2026-11-28", TaskRecurrence::Daily, 0),
            Some("2026-11-29".to_string())
        );
        // Überfällige wöchentliche Aufgabe (Di 17.11.) am Sa 28.11. -> Di 01.12. (Dienstag bleibt)
        assert_eq!(
            next_occurrence_after("2026-11-17", "2026-11-28", TaskRecurrence::Weekly, 0),
            Some("2026-12-01".to_string())
        );
        // Überfällige monatliche Aufgabe (31.01.) am 05.03. -> 31.03. (Monatsende-Anker bleibt)
        assert_eq!(
            next_occurrence_after("2026-01-31", "2026-03-05", TaskRecurrence::Monthly, 0),
            Some("2026-03-31".to_string())
        );
        // Vorzeitig abgehakte zukünftige Aufgabe (Mo 30.11. am Sa 28.11.) -> Mo 07.12.
        assert_eq!(
            next_occurrence_after("2026-11-30", "2026-11-28", TaskRecurrence::Days, 0b000_0001),
            Some("2026-12-07".to_string())
        );
    }

    #[test]
    fn test_next_future_occurrence_for_past_recurring_tasks() {
        let now = (2026, 11, 28, 10, 39); // Samstag 10:39
        // Mittagessen (Mo,Di,Do,Fr,Sa,So = 123) 11:30 von Do 26.11. -> landet auf heute Sa 28.11.
        assert_eq!(
            next_future_occurrence("2026-11-26", "11:30", now, TaskRecurrence::Days, 123),
            Some("2026-11-28".to_string())
        );
        // Frühstück (Täglich) 07:30 von Mi 25.11. -> 07:30 heute vorbei -> So 29.11.
        assert_eq!(
            next_future_occurrence("2026-11-25", "07:30", now, TaskRecurrence::Daily, 0),
            Some("2026-11-29".to_string())
        );
        // Abendrunde (Mo,Di,Mi = 7) 17:30 von Di 24.11. -> Sa passt nicht -> Mo 30.11.
        assert_eq!(
            next_future_occurrence("2026-11-24", "17:30", now, TaskRecurrence::Days, 7),
            Some("2026-11-30".to_string())
        );
        // Musik (Mi = 4) 09:00 von Mi 25.11. -> Mi 02.12.
        assert_eq!(
            next_future_occurrence("2026-11-25", "09:00", now, TaskRecurrence::Days, 4),
            Some("2026-12-02".to_string())
        );
        // Heutige Aufgabe bleibt unberührt, damit sie bis zum Tageswechsel sichtbar bleibt.
        assert_eq!(
            next_future_occurrence("2026-11-28", "07:30", now, TaskRecurrence::Daily, 0),
            None
        );
    }
}
