use crate::models::{
    BlockKind, ImportedNote, MarkdownBlock, Note, Priority, TaskFilter, TaskItem, TextSegment,
};
use std::collections::HashSet;

/// Detects a CommonMark fenced code block opening or closing marker (` ``` ` or `~~~`).
fn parse_fence_marker(line: &str) -> Option<(char, usize, &str)> {
    let trimmed = line.trim_start();
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == first).count();
    if count < 3 {
        return None;
    }
    let rest = trimmed[count..].trim();
    if first == '`' && rest.contains('`') {
        return None;
    }
    Some((first, count, rest))
}

fn is_fence_close(line: &str, open_ch: char, open_len: usize) -> bool {
    let trimmed = line.trim_start();
    let count = trimmed.chars().take_while(|&c| c == open_ch).count();
    count >= open_len && trimmed[count..].trim().is_empty()
}

/// Extracts Obsidian-style `[[WikiLinks]]` from markdown content, ignoring fenced code blocks.
/// Supports both `[[Target Note]]` and `[[Target Note|Display Alias]]`.
pub fn extract_wikilinks(content: &str) -> Vec<String> {
    let mut links = Vec::new();
    let mut seen = HashSet::new();
    let mut fence: Option<(char, usize)> = None;

    for raw_line in content.lines() {
        let line = raw_line.trim_end_matches('\r');
        if let Some((fch, flen)) = fence {
            if is_fence_close(line, fch, flen) {
                fence = None;
            }
            continue;
        }
        if let Some((fch, flen, _)) = parse_fence_marker(line) {
            fence = Some((fch, flen));
            continue;
        }

        let mut rest = line;
        while let Some(start) = rest.find("[[") {
            let after_open = &rest[start + 2..];
            if let Some(end) = after_open.find("]]") {
                let raw = &after_open[..end];
                let target = raw.split('|').next().unwrap_or("").trim();
                if !target.is_empty() && !target.contains('\n') {
                    let key = target.to_lowercase();
                    if seen.insert(key) {
                        links.push(target.to_string());
                    }
                }
                rest = &after_open[end + 2..];
            } else {
                break;
            }
        }
    }

    links
}

/// Extracts unchecked Markdown task items (`- [ ] ...` or `* [ ] ...`) from a note,
/// ignoring fenced code blocks (` ``` ` / `~~~`).
pub fn extract_markdown_todos(content: &str) -> Vec<String> {
    let mut todos = Vec::new();
    let mut fence: Option<(char, usize)> = None;

    for raw_line in content.lines() {
        let line = raw_line.trim_end_matches('\r');
        if let Some((fch, flen)) = fence {
            if is_fence_close(line, fch, flen) {
                fence = None;
            }
            continue;
        }
        if let Some((fch, flen, _)) = parse_fence_marker(line) {
            fence = Some((fch, flen));
            continue;
        }

        let trimmed = line.trim();
        let rest = trimmed
            .strip_prefix("- [ ] ")
            .or_else(|| trimmed.strip_prefix("* [ ] "));
        if let Some(task_text) = rest {
            let cleaned = task_text.trim();
            if !cleaned.is_empty() {
                todos.push(cleaned.to_string());
            }
        }
    }
    todos
}

/// Extracts `#tag` markers from markdown content, ignoring fenced code blocks,
/// inline code spans, ATX headings, URL fragments, and pure numeric tokens like `#123`.
pub fn extract_tags(content: &str) -> Vec<String> {
    let mut tags = Vec::new();
    let mut seen = HashSet::new();
    let mut fence: Option<(char, usize)> = None;

    for raw_line in content.lines() {
        let mut line = raw_line.trim_end_matches('\r');
        if let Some((fch, flen)) = fence {
            if is_fence_close(line, fch, flen) {
                fence = None;
            }
            continue;
        }
        if let Some((fch, flen, _)) = parse_fence_marker(line) {
            fence = Some((fch, flen));
            continue;
        }

        // Strip leading ATX heading markers (e.g. "## Heading #tag")
        let trimmed_start = line.trim_start();
        let hashes = trimmed_start.bytes().take_while(|&b| b == b'#').count();
        if hashes > 0 && hashes <= 6 {
            let after = &trimmed_start[hashes..];
            if after.is_empty() || after.starts_with(char::is_whitespace) {
                line = after;
            }
        }

        let mut chars = line.char_indices().peekable();
        let mut in_inline_code = false;
        let mut prev_char: Option<char> = None;

        while let Some((idx, ch)) = chars.next() {
            if ch == '`' {
                in_inline_code = !in_inline_code;
                prev_char = Some(ch);
                continue;
            }
            if in_inline_code {
                prev_char = Some(ch);
                continue;
            }

            if ch == '#' {
                let boundary_ok = match prev_char {
                    None => true,
                    Some(p) => p.is_whitespace() || matches!(p, '(' | '[' | '{' | ',' | ';'),
                };
                if boundary_ok {
                    let rest = &line[idx + 1..];
                    let mut tag_len = 0usize;
                    for (off, tc) in rest.char_indices() {
                        if tc.is_alphanumeric() || matches!(tc, '_' | '-' | '/') {
                            tag_len = off + tc.len_utf8();
                        } else {
                            break;
                        }
                    }
                    let candidate = rest[..tag_len].trim_end_matches(['-', '/']);
                    if !candidate.is_empty() && candidate.chars().any(|c| c.is_alphabetic()) {
                        let key = candidate.to_lowercase();
                        if seen.insert(key) {
                            tags.push(candidate.to_string());
                        }
                    }
                }
            }
            prev_char = Some(ch);
        }
    }

    tags
}

/// Toggles a Markdown checkbox (`- [ ]` <-> `- [x]`, `* [ ]` <-> `* [x]`) at `target_line_idx` (0-based).
/// Returns `None` if the line index is out of bounds, inside a fenced code block, or not a checkbox.
pub fn toggle_markdown_checkbox(content: &str, target_line_idx: usize) -> Option<String> {
    let mut lines: Vec<String> = content.split('\n').map(|s| s.to_string()).collect();
    if target_line_idx >= lines.len() {
        return None;
    }

    let mut fence: Option<(char, usize)> = None;
    for (idx, raw) in lines.iter().enumerate() {
        let line = raw.trim_end_matches('\r');
        if let Some((fch, flen)) = fence {
            if is_fence_close(line, fch, flen) {
                fence = None;
            }
            if idx == target_line_idx {
                return None;
            }
            continue;
        }
        if let Some((fch, flen, _)) = parse_fence_marker(line) {
            fence = Some((fch, flen));
            if idx == target_line_idx {
                return None;
            }
            continue;
        }
        if idx == target_line_idx {
            break;
        }
    }

    let raw = &lines[target_line_idx];
    let has_cr = raw.ends_with('\r');
    let body = if has_cr { &raw[..raw.len() - 1] } else { raw };
    let indent_len = body.len() - body.trim_start().len();
    let (indent, rest) = body.split_at(indent_len);

    let toggled = if let Some(after) = rest.strip_prefix("- [ ]") {
        if after.is_empty() || after.starts_with(' ') || after.starts_with('\t') {
            format!("{indent}- [x]{after}")
        } else {
            return None;
        }
    } else if let Some(after) = rest.strip_prefix("* [ ]") {
        if after.is_empty() || after.starts_with(' ') || after.starts_with('\t') {
            format!("{indent}* [x]{after}")
        } else {
            return None;
        }
    } else if let Some(after) = rest
        .strip_prefix("- [x]")
        .or_else(|| rest.strip_prefix("- [X]"))
    {
        if after.is_empty() || after.starts_with(' ') || after.starts_with('\t') {
            format!("{indent}- [ ]{after}")
        } else {
            return None;
        }
    } else if let Some(after) = rest
        .strip_prefix("* [x]")
        .or_else(|| rest.strip_prefix("* [X]"))
    {
        if after.is_empty() || after.starts_with(' ') || after.starts_with('\t') {
            format!("{indent}* [ ]{after}")
        } else {
            return None;
        }
    } else {
        return None;
    };

    lines[target_line_idx] = if has_cr {
        format!("{toggled}\r")
    } else {
        toggled
    };
    Some(lines.join("\n"))
}

/// Parses inline `[[WikiLink]]` and `[[Target|Alias]]` segments out of a text string.
pub fn parse_inline_segments(text: &str) -> Vec<TextSegment> {
    let mut segments: Vec<TextSegment> = Vec::new();
    let mut rest = text;

    fn push_plain(segments: &mut Vec<TextSegment>, s: &str) {
        if s.is_empty() {
            return;
        }
        if let Some(TextSegment::Plain(prev)) = segments.last_mut() {
            prev.push_str(s);
        } else {
            segments.push(TextSegment::Plain(s.to_string()));
        }
    }

    while let Some(start) = rest.find("[[") {
        push_plain(&mut segments, &rest[..start]);
        let after_open = &rest[start + 2..];
        if let Some(end) = after_open.find("]]") {
            let raw = &after_open[..end];
            if !raw.contains('\n') {
                let mut parts = raw.splitn(2, '|');
                let target = parts.next().unwrap_or("").trim();
                let display = parts
                    .next()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(target);
                if !target.is_empty() {
                    segments.push(TextSegment::WikiLink {
                        target: target.to_string(),
                        display: display.to_string(),
                    });
                    rest = &after_open[end + 2..];
                    continue;
                }
            }
        }
        push_plain(&mut segments, "[[");
        rest = after_open;
    }

    push_plain(&mut segments, rest);
    segments
}

fn parse_checkbox_line(trimmed: &str) -> Option<(bool, &str)> {
    if let Some(rest) = trimmed
        .strip_prefix("- [ ] ")
        .or_else(|| trimmed.strip_prefix("* [ ] "))
    {
        return Some((false, rest.trim()));
    }
    if trimmed == "- [ ]" || trimmed == "* [ ]" {
        return Some((false, ""));
    }
    if let Some(rest) = trimmed
        .strip_prefix("- [x] ")
        .or_else(|| trimmed.strip_prefix("- [X] "))
        .or_else(|| trimmed.strip_prefix("* [x] "))
        .or_else(|| trimmed.strip_prefix("* [X] "))
    {
        return Some((true, rest.trim()));
    }
    if matches!(trimmed, "- [x]" | "- [X]" | "* [x]" | "* [X]") {
        return Some((true, ""));
    }
    None
}

fn parse_numbered_line(trimmed: &str) -> Option<(usize, &str)> {
    let dot = trimmed.find(". ")?;
    if dot == 0 {
        return None;
    }
    let num_str = &trimmed[..dot];
    if !num_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let num = num_str.parse::<usize>().ok()?;
    Some((num, trimmed[dot + 2..].trim()))
}

fn is_horizontal_rule(trimmed: &str) -> bool {
    let mut marker: Option<char> = None;
    let mut count = 0usize;
    for ch in trimmed.chars() {
        if ch == ' ' || ch == '\t' {
            continue;
        }
        if !matches!(ch, '-' | '*' | '_') {
            return false;
        }
        match marker {
            None => {
                marker = Some(ch);
                count = 1;
            }
            Some(m) if m == ch => count += 1,
            Some(_) => return false,
        }
    }
    count >= 3
}

/// Fügt ein Markdown-Snippet sauber an bestehenden Text an, ohne doppelte Leerzeilen
/// oder fehlende Leerzeichen bei Inline-Snippets (z. B. `[[Notiztitel]]`).
pub fn append_markdown_snippet(existing: &str, snippet: &str) -> String {
    if snippet.is_empty() {
        return existing.to_string();
    }
    if let Some(rest) = snippet.strip_prefix('\n') {
        if existing.trim().is_empty() {
            return rest.to_string();
        }
        if existing.ends_with('\n') {
            return format!("{existing}{rest}");
        }
        return format!("{existing}\n{rest}");
    }
    if existing.is_empty() || existing.ends_with(char::is_whitespace) {
        format!("{existing}{snippet}")
    } else {
        format!("{existing} {snippet}")
    }
}

/// Parses Markdown note content into structured blocks for the editor preview mode,
/// including `[[WikiLink]]` inline segments and interactive checkbox line indices.
pub fn parse_markdown_blocks(content: &str) -> Vec<MarkdownBlock> {
    let mut blocks = Vec::new();
    let mut paragraph_lines: Vec<String> = Vec::new();
    let mut quote_lines: Vec<String> = Vec::new();
    let mut code_state: Option<(char, usize, String, Vec<String>)> = None;

    let flush_paragraph = |blocks: &mut Vec<MarkdownBlock>, paragraph_lines: &mut Vec<String>| {
        if !paragraph_lines.is_empty() {
            let text = paragraph_lines.join("\n");
            paragraph_lines.clear();
            let segments = parse_inline_segments(&text);
            blocks.push(MarkdownBlock {
                kind: BlockKind::Paragraph { text },
                segments,
            });
        }
    };

    let flush_quote = |blocks: &mut Vec<MarkdownBlock>, quote_lines: &mut Vec<String>| {
        if !quote_lines.is_empty() {
            let text = quote_lines.join("\n");
            quote_lines.clear();
            let segments = parse_inline_segments(&text);
            blocks.push(MarkdownBlock {
                kind: BlockKind::Quote { text },
                segments,
            });
        }
    };

    for (line_idx, raw_line) in content.split('\n').enumerate() {
        let line = raw_line.trim_end_matches('\r');

        if let Some((fch, flen, lang, mut buf)) = code_state.take() {
            if is_fence_close(line, fch, flen) {
                let code = buf.join("\n");
                blocks.push(MarkdownBlock {
                    segments: vec![TextSegment::Plain(code.clone())],
                    kind: BlockKind::Code {
                        language: lang,
                        code,
                    },
                });
            } else {
                buf.push(line.to_string());
                code_state = Some((fch, flen, lang, buf));
            }
            continue;
        }

        if let Some((fch, flen, lang)) = parse_fence_marker(line) {
            flush_paragraph(&mut blocks, &mut paragraph_lines);
            flush_quote(&mut blocks, &mut quote_lines);
            code_state = Some((fch, flen, lang.to_string(), Vec::new()));
            continue;
        }

        let trimmed = line.trim();
        if trimmed.is_empty() {
            flush_paragraph(&mut blocks, &mut paragraph_lines);
            flush_quote(&mut blocks, &mut quote_lines);
            continue;
        }

        // Blockquotes
        if let Some(q_rest) = trimmed
            .strip_prefix("> ")
            .or_else(|| (trimmed == ">").then_some(""))
        {
            flush_paragraph(&mut blocks, &mut paragraph_lines);
            quote_lines.push(q_rest.trim().to_string());
            continue;
        } else {
            flush_quote(&mut blocks, &mut quote_lines);
        }

        // ATX headings (# .. ######)
        let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
        if (1..=6).contains(&hashes) {
            let after = &trimmed[hashes..];
            if after.is_empty() || after.starts_with(char::is_whitespace) {
                flush_paragraph(&mut blocks, &mut paragraph_lines);
                let text = after.trim().to_string();
                let segments = parse_inline_segments(&text);
                blocks.push(MarkdownBlock {
                    kind: BlockKind::Heading {
                        level: hashes as u8,
                        text,
                    },
                    segments,
                });
                continue;
            }
        }

        // Horizontale Trennlinie (---, ***, ___) vor Listen prüfen
        if is_horizontal_rule(trimmed) {
            flush_paragraph(&mut blocks, &mut paragraph_lines);
            blocks.push(MarkdownBlock {
                kind: BlockKind::Divider,
                segments: Vec::new(),
            });
            continue;
        }

        // Checkboxes (checked before bullets)
        if let Some((checked, cb_text)) = parse_checkbox_line(trimmed) {
            flush_paragraph(&mut blocks, &mut paragraph_lines);
            let text = cb_text.to_string();
            let segments = parse_inline_segments(&text);
            blocks.push(MarkdownBlock {
                kind: BlockKind::Checkbox {
                    line_idx,
                    checked,
                    text,
                },
                segments,
            });
            continue;
        }

        // Bullet lists
        if let Some(b_rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            flush_paragraph(&mut blocks, &mut paragraph_lines);
            let text = b_rest.trim().to_string();
            let segments = parse_inline_segments(&text);
            blocks.push(MarkdownBlock {
                kind: BlockKind::Bullet { text },
                segments,
            });
            continue;
        }

        // Numbered lists
        if let Some((number, n_rest)) = parse_numbered_line(trimmed) {
            flush_paragraph(&mut blocks, &mut paragraph_lines);
            let text = n_rest.to_string();
            let segments = parse_inline_segments(&text);
            blocks.push(MarkdownBlock {
                kind: BlockKind::Numbered { number, text },
                segments,
            });
            continue;
        }

        paragraph_lines.push(trimmed.to_string());
    }

    if let Some((_, _, lang, buf)) = code_state {
        let code = buf.join("\n");
        blocks.push(MarkdownBlock {
            segments: vec![TextSegment::Plain(code.clone())],
            kind: BlockKind::Code {
                language: lang,
                code,
            },
        });
    }
    flush_quote(&mut blocks, &mut quote_lines);
    flush_paragraph(&mut blocks, &mut paragraph_lines);

    blocks
}

/// Finds all active notes that contain a `[[WikiLink]]` pointing to `target_title`.
pub fn find_backlinks(target_title: &str, target_id: i64, notes: &[Note]) -> Vec<Note> {
    let target_lower = target_title.trim().to_lowercase();
    if target_lower.is_empty() {
        return Vec::new();
    }

    notes
        .iter()
        .filter(|n| {
            n.deleted_ts == 0
                && n.id != target_id
                && extract_wikilinks(&n.content)
                    .iter()
                    .any(|link| link.to_lowercase() == target_lower)
        })
        .cloned()
        .collect()
}

fn clean_snippet_line(raw: &str) -> String {
    let mut s = raw.trim();
    loop {
        let before = s;
        s = s.trim();

        // Strip ATX heading hashes only when followed by whitespace or end-of-line (preserve #tags).
        let hashes = s.bytes().take_while(|&b| b == b'#').count();
        if hashes > 0 {
            let after = &s[hashes..];
            if after.is_empty() || after.starts_with(char::is_whitespace) {
                s = after.trim_start();
            }
        }

        for prefix in [
            "- [ ] ", "- [x] ", "- [X] ", "* [ ] ", "* [x] ", "* [X] ", "- [ ]", "- [x]",
            "- [X]", "* [ ]", "* [x]", "* [X]", "- ", "* ", "> ",
        ] {
            if let Some(rest) = s.strip_prefix(prefix) {
                s = rest.trim_start();
            }
        }

        if s == before {
            break;
        }
    }
    s.trim().to_string()
}

fn flatten_inline_wikilinks(text: &str) -> String {
    let mut out = String::new();
    for seg in parse_inline_segments(text) {
        match seg {
            TextSegment::Plain(p) => out.push_str(&p),
            TextSegment::WikiLink { display, .. } => out.push_str(&display),
        }
    }
    out
}

/// Erzeugt ein sauberes Vorschau-Snippet für eine Notizkarte:
/// überspringt eine redundante führende Titelzeile (z. B. `# Titel`) und glättet `[[WikiLinks]]`.
pub fn make_note_snippet(title: &str, content: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let title_norm = flatten_inline_wikilinks(&clean_snippet_line(title))
        .trim()
        .to_lowercase();
    let mut seen_first_non_empty = false;
    let mut parts = Vec::new();

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if parse_fence_marker(line).is_some() {
            continue;
        }
        let cleaned = flatten_inline_wikilinks(&clean_snippet_line(line))
            .trim()
            .to_string();
        if cleaned.is_empty() {
            continue;
        }
        if !seen_first_non_empty {
            seen_first_non_empty = true;
            if !title_norm.is_empty() && cleaned.to_lowercase() == title_norm {
                continue;
            }
        }
        parts.push(cleaned);
        if parts.len() >= 2 {
            break;
        }
    }

    let joined = parts.join(" · ");
    if joined.is_empty() {
        return String::new();
    }

    let char_count = joined.chars().count();
    if char_count > max_chars {
        let truncated: String = joined.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{truncated}…")
    } else {
        joined
    }
}

/// Generates a clean single-line preview snippet from Markdown note content.
/// Returns `""` when the note has no visible text (no hardcoded localized fallback).
pub fn make_snippet(content: &str, max_chars: usize) -> String {
    make_note_snippet("", content, max_chars)
}

/// Zählt abgehakte und gesamte Markdown-Checkboxen (`(done, total)`) außerhalb von Code-Blöcken.
pub fn count_markdown_checkboxes(content: &str) -> (usize, usize) {
    let mut done = 0usize;
    let mut total = 0usize;
    let mut fence: Option<(char, usize)> = None;

    for raw_line in content.lines() {
        let line = raw_line.trim_end_matches('\r');
        if let Some((fch, flen)) = fence {
            if is_fence_close(line, fch, flen) {
                fence = None;
            }
            continue;
        }
        if let Some((fch, flen, _)) = parse_fence_marker(line) {
            fence = Some((fch, flen));
            continue;
        }
        if let Some((checked, _)) = parse_checkbox_line(line.trim()) {
            total += 1;
            if checked {
                done += 1;
            }
        }
    }
    (done, total)
}

/// Prüft, ob eine Notiz substanziellen Inhalt für den Start im Lesemodus besitzt
/// (leere Notizen oder reine `# Titel`-Stubs öffnen direkt im Bearbeitungsmodus).
pub fn has_meaningful_body_for_reading(title: &str, content: &str) -> bool {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return false;
    }

    let non_empty: Vec<&str> = content
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if non_empty.len() == 1 {
        let only = non_empty[0];
        let hashes = only.bytes().take_while(|&b| b == b'#').count();
        if (1..=6).contains(&hashes) {
            let after = only[hashes..].trim();
            if after.is_empty() || after.eq_ignore_ascii_case(title.trim()) {
                return false;
            }
        }
    }
    true
}

/// Filters and sorts active notes (pinned first, then most recently updated).
pub fn filter_notes(notes: &[Note], query: &str, category_id: i64) -> Vec<Note> {
    let q = query.trim().to_lowercase();
    let mut filtered: Vec<Note> = notes
        .iter()
        .filter(|n| {
            let active_ok = n.deleted_ts == 0;
            let cat_ok = category_id <= 0 || n.category_id == category_id;
            let q_ok = q.is_empty()
                || n.title.to_lowercase().contains(&q)
                || n.content.to_lowercase().contains(&q)
                || n.tags.iter().any(|t| t.to_lowercase().contains(&q));
            active_ok && cat_ok && q_ok
        })
        .cloned()
        .collect();

    filtered.sort_by(|a, b| {
        b.pinned
            .cmp(&a.pinned)
            .then_with(|| b.updated_ts.cmp(&a.updated_ts))
            .then_with(|| b.id.cmp(&a.id))
    });
    filtered
}

/// Filters and sorts active tasks (open before done, then High -> Medium -> Low priority).
pub fn filter_tasks(
    tasks: &[TaskItem],
    filter: TaskFilter,
    category_id: i64,
    query: &str,
) -> Vec<TaskItem> {
    let q = query.trim().to_lowercase();
    let mut filtered: Vec<TaskItem> = tasks
        .iter()
        .filter(|t| {
            let active_ok = t.deleted_ts == 0;
            let cat_ok = category_id <= 0 || t.category_id == category_id;
            let status_ok = match filter {
                TaskFilter::Open => !t.is_done,
                TaskFilter::HighPriority => !t.is_done && t.priority == Priority::High,
                TaskFilter::Done => t.is_done,
                TaskFilter::All => true,
            };
            let q_ok = q.is_empty()
                || t.title.to_lowercase().contains(&q)
                || t.due_label.to_lowercase().contains(&q)
                || t.due_date.to_lowercase().contains(&q);
            active_ok && cat_ok && status_ok && q_ok
        })
        .cloned()
        .collect();

    filtered.sort_by(|a, b| {
        a.is_done
            .cmp(&b.is_done)
            .then_with(|| (b.priority as i32).cmp(&(a.priority as i32)))
            .then_with(|| b.id.cmp(&a.id))
    });
    filtered
}

fn escape_yaml_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

fn unquote_yaml_str(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        let inner = &trimmed[1..trimmed.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next() {
                    Some('\\') => out.push('\\'),
                    Some('"') => out.push('"'),
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(ch);
            }
        }
        out
    } else if trimmed.len() >= 2 && trimmed.starts_with('\'') && trimmed.ends_with('\'') {
        trimmed[1..trimmed.len() - 1].replace("''", "'")
    } else {
        trimmed.to_string()
    }
}

fn parse_inline_yaml_array(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    let inner = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    if inner.trim().is_empty() {
        return Vec::new();
    }
    let mut items = Vec::new();
    let mut cur = String::new();
    let mut in_quotes: Option<char> = None;
    let mut escaped = false;

    for ch in inner.chars() {
        if escaped {
            cur.push('\\');
            cur.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' && in_quotes == Some('"') {
            escaped = true;
            continue;
        }
        if let Some(q) = in_quotes {
            cur.push(ch);
            if ch == q {
                in_quotes = None;
            }
        } else if ch == '"' || ch == '\'' {
            in_quotes = Some(ch);
            cur.push(ch);
        } else if ch == ',' {
            let val = unquote_yaml_str(&cur);
            if !val.is_empty() {
                items.push(val);
            }
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    let val = unquote_yaml_str(&cur);
    if !val.is_empty() {
        items.push(val);
    }
    items
}

/// Exports a note as Markdown with YAML frontmatter (`title`, `category`, `pinned`, `tags`, `updated_ts`)
/// while preserving all `[[WikiLinks]]` in the body.
pub fn export_note_markdown(note: &Note, category_name: &str) -> String {
    let mut combined_tags: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    for tag in note
        .tags
        .iter()
        .cloned()
        .chain(extract_tags(&note.content).into_iter())
    {
        let clean = tag.trim().trim_start_matches('#');
        if !clean.is_empty() && seen.insert(clean.to_lowercase()) {
            combined_tags.push(clean.to_string());
        }
    }

    let tags_yaml = combined_tags
        .iter()
        .map(|t| escape_yaml_str(t))
        .collect::<Vec<_>>()
        .join(", ");

    format!(
        "---\ntitle: {}\ncategory: {}\npinned: {}\ntags: [{}]\nupdated_ts: {}\n---\n\n{}",
        escape_yaml_str(&note.title),
        escape_yaml_str(category_name),
        note.pinned,
        tags_yaml,
        note.updated_ts,
        note.content
    )
}

/// Imports a Markdown note (with optional YAML frontmatter) while preserving all `[[WikiLinks]]`.
pub fn import_note_markdown(raw: &str) -> ImportedNote {
    let normalized = raw.replace("\r\n", "\n");
    let mut title = String::new();
    let mut category_name = "General".to_string();
    let mut pinned = false;
    let mut tags = Vec::new();
    let mut updated_ts = 0i64;
    let mut body = normalized.as_str();

    if let Some(after_open) = normalized.strip_prefix("---\n") {
        // Locate closing "---" on its own line
        let mut offset = 0usize;
        let mut found_end: Option<(usize, usize)> = None;
        for line in after_open.split('\n') {
            let line_len = line.len();
            if line.trim() == "---" {
                let end_of_line = offset + line_len;
                let next_start = if end_of_line < after_open.len() {
                    end_of_line + 1
                } else {
                    end_of_line
                };
                found_end = Some((offset, next_start));
                break;
            }
            offset += line_len + 1;
        }

        if let Some((fm_end, body_start)) = found_end {
            let frontmatter = &after_open[..fm_end];
            body = after_open[body_start..].strip_prefix('\n').unwrap_or(&after_open[body_start..]);

            let mut reading_tags_list = false;
            for line in frontmatter.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                if reading_tags_list {
                    if let Some(item) = trimmed.strip_prefix("- ") {
                        let val = unquote_yaml_str(item);
                        if !val.is_empty() {
                            tags.push(val);
                        }
                        continue;
                    }
                    reading_tags_list = false;
                }
                if let Some((key, val)) = trimmed.split_once(':') {
                    let key = key.trim();
                    let val = val.trim();
                    match key {
                        "title" => title = unquote_yaml_str(val),
                        "category" => {
                            let c = unquote_yaml_str(val);
                            if !c.is_empty() {
                                category_name = c;
                            }
                        }
                        "pinned" => pinned = val.eq_ignore_ascii_case("true"),
                        "updated_ts" => updated_ts = val.parse::<i64>().unwrap_or(0),
                        "tags" => {
                            if val.is_empty() {
                                reading_tags_list = true;
                            } else {
                                tags = parse_inline_yaml_array(val);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    let content = body.to_string();
    if title.trim().is_empty() {
        title = content
            .lines()
            .find_map(|l| {
                let t = l.trim();
                let hashes = t.bytes().take_while(|&b| b == b'#').count();
                if (1..=6).contains(&hashes) {
                    let after = t[hashes..].trim();
                    (!after.is_empty()).then(|| after.to_string())
                } else {
                    None
                }
            })
            .unwrap_or_else(|| "Imported Note".to_string());
    }

    if tags.is_empty() {
        tags = extract_tags(&content);
    }

    ImportedNote {
        title,
        category_name,
        pinned,
        tags,
        updated_ts,
        content,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_wikilinks() {
        let md = "See [[Daily Planning]] and [[Project Ideas|Ideas]] and [[daily planning]] again.\n```\n[[Inside Code]]\n```";
        let links = extract_wikilinks(md);
        assert_eq!(links, vec!["Daily Planning", "Project Ideas"]);
    }

    #[test]
    fn test_extract_markdown_todos_ignores_fenced_code() {
        let md = "# Today\n- [ ] Write docs\n- [x] Done item\n```markdown\n- [ ] Fake code todo\n```\n~~~\n* [ ] Also in fence\n~~~\n* [ ] Review PR\n";
        let todos = extract_markdown_todos(md);
        assert_eq!(todos, vec!["Write docs", "Review PR"]);
    }

    #[test]
    fn test_extract_tags() {
        let md = "# Heading #rust\nWork on #project-1 and #work/q4.\nIgnore `#inline_code`, #123, https://example.com/#anchor.\n```\n#in_fence\n```\nRepeat #RUST.";
        let tags = extract_tags(md);
        assert_eq!(tags, vec!["rust", "project-1", "work/q4"]);
    }

    #[test]
    fn test_make_snippet_cleans_hashes_and_empty() {
        assert_eq!(make_snippet("", 100), "");
        assert_eq!(make_snippet("   \n#  \n- [ ]  ", 100), "");
        assert_eq!(make_snippet("# - [ ] Foo\n## Bar", 100), "Foo · Bar");
        assert_eq!(make_snippet("#rust #notes", 100), "#rust #notes");
        assert_eq!(make_snippet("1234567890", 5), "1234…");
    }

    #[test]
    fn test_make_note_snippet_dedups_title_and_flattens_wikilinks() {
        assert_eq!(
            make_note_snippet("Einkaufsliste", "# Einkaufsliste\n- [ ] Milch\n- [x] Brot", 100),
            "Milch · Brot"
        );
        assert_eq!(
            make_note_snippet("Roadmap", "# Roadmap\n\n", 100),
            ""
        );
        assert_eq!(
            make_note_snippet("Plan", "Siehe [[Projekt Alpha|Alpha]] und [[Notiz B]]", 100),
            "Siehe Alpha und Notiz B"
        );
    }

    #[test]
    fn test_count_checkboxes_and_meaningful_body() {
        let md = "# Einkauf\n- [ ] Äpfel\n- [x] Hafermilch\n* [X] Kaffee\n```\n- [ ] Nicht zählen\n```";
        assert_eq!(count_markdown_checkboxes(md), (2, 3));
        assert!(has_meaningful_body_for_reading("Einkauf", md));
        assert!(!has_meaningful_body_for_reading("Einkauf", "   \n  "));
        assert!(!has_meaningful_body_for_reading("Einkauf", "# Einkauf\n\n"));
        assert!(has_meaningful_body_for_reading("Einkauf", "Nur eine kurze Zeile"));
    }

    #[test]
    fn test_toggle_markdown_checkbox() {
        let md = "# List\n- [ ] First\n  * [x] Second\n```\n- [ ] Inside code\n```";
        let toggled1 = toggle_markdown_checkbox(md, 1).unwrap();
        assert!(toggled1.contains("- [x] First"));
        let toggled2 = toggle_markdown_checkbox(&toggled1, 2).unwrap();
        assert!(toggled2.contains("  * [ ] Second"));
        // Out of bounds, non-checkbox, and inside fenced code return None
        assert_eq!(toggle_markdown_checkbox(md, 0), None);
        assert_eq!(toggle_markdown_checkbox(md, 4), None);
        assert_eq!(toggle_markdown_checkbox(md, 99), None);
    }

    #[test]
    fn test_parse_markdown_blocks_and_wikilinks() {
        let md = "# Title [[Home]]\n\nIntro line\nSecond line\n- Bullet [[A|Alpha]]\n1. First\n- [ ] Open task\n- [x] Done task\n> Quoted\n```rust\nlet x = \"[[NotLink]]\";\n```";
        let blocks = parse_markdown_blocks(md);
        assert_eq!(blocks.len(), 8);
        assert!(matches!(blocks[0].kind, BlockKind::Heading { level: 1, .. }));
        assert_eq!(blocks[0].wikilinks(), vec!["Home"]);
        assert!(matches!(blocks[1].kind, BlockKind::Paragraph { .. }));
        assert_eq!(
            blocks[2].segments,
            vec![
                TextSegment::Plain("Bullet ".into()),
                TextSegment::WikiLink {
                    target: "A".into(),
                    display: "Alpha".into()
                }
            ]
        );
        assert!(matches!(blocks[3].kind, BlockKind::Numbered { number: 1, .. }));
        assert!(matches!(
            blocks[4].kind,
            BlockKind::Checkbox {
                line_idx: 6,
                checked: false,
                ..
            }
        ));
        assert!(matches!(
            blocks[5].kind,
            BlockKind::Checkbox {
                line_idx: 7,
                checked: true,
                ..
            }
        ));
        assert!(matches!(blocks[6].kind, BlockKind::Quote { .. }));
        assert!(matches!(blocks[7].kind, BlockKind::Code { .. }));
        assert!(blocks[7].wikilinks().is_empty());
    }

    #[test]
    fn test_export_import_markdown_frontmatter_roundtrip() {
        let mut note = Note::new(
            7,
            "Architecture: \"Vault\" v2",
            "# Architecture\nLink to [[Roadmap|The Plan]] and #security.\n- [ ] Verify KDF",
            2,
            true,
            "Today",
            1_700_000_123,
        );
        note.tags = vec!["rust".into()];

        let exported = export_note_markdown(&note, "Work");
        let imported = import_note_markdown(&exported);
        assert_eq!(imported.title, note.title);
        assert_eq!(imported.category_name, "Work");
        assert!(imported.pinned);
        assert_eq!(imported.updated_ts, 1_700_000_123);
        assert_eq!(imported.tags, vec!["rust", "security"]);
        assert_eq!(imported.content, note.content);
        assert!(imported.content.contains("[[Roadmap|The Plan]]"));
    }

    #[test]
    fn test_find_backlinks() {
        let notes = vec![
            Note::new(1, "Home", "Link to [[Roadmap]]", 1, true, "Today", 100),
            Note::new(2, "Roadmap", "Details here", 1, false, "Today", 200),
            Note {
                deleted_ts: 999,
                ..Note::new(3, "Deleted", "[[Roadmap]]", 1, false, "Today", 300)
            },
        ];
        let backlinks = find_backlinks("Roadmap", 2, &notes);
        assert_eq!(backlinks.len(), 1);
        assert_eq!(backlinks[0].title, "Home");
    }

    #[test]
    fn test_filter_notes_and_tasks() {
        let notes = vec![
            Note::new(1, "Alpha", "Body", 1, false, "Today", 100),
            Note {
                tags: vec!["urgent".into()],
                ..Note::new(2, "Beta", "Details", 2, true, "Today", 50)
            },
            Note {
                deleted_ts: 123,
                ..Note::new(3, "Trashed", "Beta", 2, true, "Today", 300)
            },
        ];
        let res = filter_notes(&notes, "urgent", 0);
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].id, 2);

        let tasks = vec![
            TaskItem {
                id: 1,
                title: "Low open".into(),
                priority: Priority::Low,
                due_date: "2026-11-22".into(),
                ..Default::default()
            },
            TaskItem {
                id: 2,
                title: "High open".into(),
                priority: Priority::High,
                due_label: "Today".into(),
                ..Default::default()
            },
            TaskItem {
                id: 3,
                title: "Done task".into(),
                is_done: true,
                ..Default::default()
            },
        ];
        let open = filter_tasks(&tasks, TaskFilter::Open, 0, "");
        assert_eq!(open.iter().map(|t| t.id).collect::<Vec<_>>(), vec![2, 1]);
        let search = filter_tasks(&tasks, TaskFilter::All, 0, "2026-11-22");
        assert_eq!(search.len(), 1);
        assert_eq!(search[0].id, 1);
    }

    #[test]
    fn test_markdown_divider_and_append_snippet() {
        let blocks = parse_markdown_blocks("Oben\n---\n- Punkt\n***\n___\n- - -\nUnten");
        assert_eq!(blocks.len(), 7);
        assert_eq!(blocks[1].kind, BlockKind::Divider);
        assert_eq!(blocks[3].kind, BlockKind::Divider);
        assert_eq!(blocks[4].kind, BlockKind::Divider);
        assert_eq!(blocks[5].kind, BlockKind::Divider);
        assert_eq!(blocks[1].plain_text(), "");

        assert_eq!(append_markdown_snippet("", "\n# "), "# ");
        assert_eq!(append_markdown_snippet("Zeile\n", "\n- [ ] "), "Zeile\n- [ ] ");
        assert_eq!(append_markdown_snippet("Zeile", "\n- "), "Zeile\n- ");
        assert_eq!(append_markdown_snippet("Text", "[[Link]]"), "Text [[Link]]");
        assert_eq!(append_markdown_snippet("Text ", "[[Link]]"), "Text [[Link]]");
        assert_eq!(append_markdown_snippet("", "[[Link]]"), "[[Link]]");
    }
}
