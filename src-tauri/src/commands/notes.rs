// Copyright (C) 2026 Benjamin Bonneton and the Cairn Foundry contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Notes taken away from the desk, turned into agent sessions later.
//!
//! A folder of markdown files, one per group (a meeting, a demo), one list item
//! per point. The folder is meant to be shared with a phone by a sync tool such
//! as Syncthing, so the files are the contract: another app writes them too.
//! Cairn only ever rewrites the lines it is asked to change and leaves every
//! other byte as it found it, and refuses a change when the line it was shown
//! is no longer the one on disk.
//!
//! ```markdown
//! ---
//! format: 1
//! title: Daily
//! date: 2026-12-17
//! ---
//! - [ ] Reprioritise the watcher fix #cairn ^k3f9a
//!   a continuation line belongs to the item above
//! - [x] Already handled
//! ```

use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};
use tauri::{Emitter, Manager};
use crate::commands::settings::read_settings;
use crate::storage::{self, write_json_atomic};

pub const FORMAT_VERSION: u32 = 1;
const CONFLICT_MARK: &str = ".sync-conflict-";

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct NoteItem {
    /// Zero-based line of the item in its file.
    pub line: usize,
    /// The line as read, handed back with every change to detect a stale view.
    pub raw: String,
    pub id: Option<String>,
    pub text: String,
    /// Indented lines below the item, joined.
    pub detail: String,
    /// What the user wrote, tags included and id left out, detail lines after
    /// the first: the text an edit starts from.
    pub source: String,
    pub done: bool,
    pub tags: Vec<String>,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct NoteGroup {
    pub file: String,
    pub title: String,
    /// `YYYY-MM-DD`, from the frontmatter, else the file name, else the mtime.
    pub date: String,
    pub modified: u64,
    /// The project the group belongs to, by name, from `project:` in the frontmatter.
    pub project: String,
    pub items: Vec<NoteItem>,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct NotesListing {
    pub dir: String,
    pub groups: Vec<NoteGroup>,
    /// Copies a sync tool left beside a file both sides changed.
    pub conflicts: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct NoteLink {
    #[serde(default)]
    pub project_id: String,
    #[serde(default)]
    pub instance_id: String,
    #[serde(default)]
    pub conversation_id: String,
    #[serde(default)]
    pub ticket: String,
}

fn expand_home(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => dirs::home_dir().map(|h| h.join(rest)).unwrap_or_else(|| PathBuf::from(path)),
        None => PathBuf::from(path),
    }
}

pub fn notes_dir() -> Result<PathBuf, String> {
    let custom = read_settings().map(|s| s.notes_dir).unwrap_or_default();
    let custom = custom.trim();
    if custom.is_empty() { storage::default_notes_dir() } else { Ok(expand_home(custom)) }
}

/// A file name inside the notes folder, never a path leading out of it.
fn note_path(dir: &Path, file: &str) -> Result<PathBuf, String> {
    let safe = !file.is_empty()
        && file.ends_with(".md")
        && !file.contains(['/', '\\'])
        && !file.starts_with('.');
    if safe { Ok(dir.join(file)) } else { Err(format!("invalid note file: {file}")) }
}

fn split_frontmatter(lines: &[&str]) -> (HashMap<String, String>, usize) {
    let mut meta = HashMap::new();
    if lines.first().map(|l| l.trim()) != Some("---") {
        return (meta, 0);
    }
    for (i, line) in lines.iter().enumerate().skip(1) {
        if line.trim() == "---" {
            return (meta, i + 1);
        }
        if let Some((k, v)) = line.split_once(':') {
            let v = v.trim();
            let v = ['"', '\''].iter()
                .find_map(|&q| v.strip_prefix(q).and_then(|r| r.strip_suffix(q)))
                .unwrap_or(v);
            meta.insert(k.trim().to_ascii_lowercase(), v.to_string());
        }
    }
    (HashMap::new(), 0)
}

fn is_id(s: &str) -> bool {
    (4..=12).contains(&s.len()) && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

fn split_id(text: &str) -> (&str, Option<String>) {
    if let Some((before, id)) = text.rsplit_once(" ^") {
        if is_id(id) {
            return (before.trim_end(), Some(id.to_string()));
        }
    }
    (text, None)
}

fn is_tag_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '/')
}

/// `#tags` out of the text, the rest with its spacing collapsed.
fn split_tags(text: &str) -> (String, Vec<String>) {
    let mut tags = Vec::new();
    let mut words = Vec::new();
    for word in text.split_whitespace() {
        match word.strip_prefix('#') {
            Some(tag) if !tag.is_empty() && tag.chars().all(is_tag_char) => {
                tags.push(tag.trim_end_matches('.').to_string())
            }
            _ => words.push(word),
        }
    }
    (words.join(" "), tags)
}

/// `- [ ] text`, `- [x] text` or a plain `- text`, at the start of the line.
fn parse_item_line(line: &str) -> Option<(bool, &str)> {
    let rest = line.strip_prefix("- ").or_else(|| line.strip_prefix("* "))?;
    if let Some(after) = rest.strip_prefix("[ ] ") {
        return Some((false, after));
    }
    if let Some(after) = rest.strip_prefix("[x] ").or_else(|| rest.strip_prefix("[X] ")) {
        return Some((true, after));
    }
    if rest.starts_with('[') && rest.len() <= 3 {
        return None;
    }
    let text = rest.trim();
    (!text.is_empty()).then_some((false, text))
}

fn file_date(file: &str) -> Option<String> {
    let prefix = file.get(..10)?;
    chrono::NaiveDate::parse_from_str(prefix, "%Y-%m-%d").ok().map(|_| prefix.to_string())
}

pub fn parse_note(file: &str, content: &str, modified: u64) -> NoteGroup {
    let lines: Vec<&str> = content.lines().collect();
    let (meta, body_start) = split_frontmatter(&lines);
    let mut heading = None;
    let mut items: Vec<NoteItem> = Vec::new();
    let mut in_item = false;
    for (i, line) in lines.iter().enumerate().skip(body_start) {
        if let Some((done, rest)) = parse_item_line(line) {
            let (rest, id) = split_id(rest.trim());
            let (text, tags) = split_tags(rest);
            items.push(NoteItem { line: i, raw: line.to_string(), id, text, detail: String::new(), source: rest.to_string(), done, tags });
            in_item = true;
            continue;
        }
        let indented = line.starts_with(' ') || line.starts_with('\t');
        if in_item && indented && !line.trim().is_empty() {
            if let Some(item) = items.last_mut() {
                if !item.detail.is_empty() { item.detail.push('\n'); }
                item.detail.push_str(line.trim());
                item.source.push('\n');
                item.source.push_str(line.trim());
            }
            continue;
        }
        in_item = false;
        if heading.is_none() {
            if let Some(h) = line.strip_prefix("# ") { heading = Some(h.trim().to_string()); }
        }
    }
    let stem = file.trim_end_matches(".md");
    let title = meta.get("title").filter(|t| !t.is_empty()).cloned()
        .or(heading)
        .unwrap_or_else(|| {
            let without_date = if file_date(file).is_some() { stem.get(10..).unwrap_or("") } else { stem };
            let cleaned = without_date.trim_matches(|c| c == '-' || c == '_' || c == ' ').replace(['-', '_'], " ");
            if cleaned.is_empty() { stem.to_string() } else { cleaned }
        });
    let date = meta.get("date").filter(|d| !d.is_empty()).cloned()
        .or_else(|| file_date(file))
        .unwrap_or_else(|| {
            chrono::DateTime::from_timestamp_millis(modified as i64)
                .map(|d| d.with_timezone(&chrono::Local).format("%Y-%m-%d").to_string())
                .unwrap_or_default()
        });
    let project = meta.get("project").cloned().unwrap_or_default();
    NoteGroup { file: file.to_string(), title, date, modified, project, items }
}

fn modified_ms(path: &Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn list_dir(dir: &Path) -> Result<NotesListing, String> {
    let mut groups = Vec::new();
    let mut conflicts = Vec::new();
    if dir.is_dir() {
        let entries = std::fs::read_dir(dir).map_err(|e| e.to_string())?;
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || !name.ends_with(".md") || !entry.path().is_file() {
                continue;
            }
            if name.contains(CONFLICT_MARK) {
                conflicts.push(name);
                continue;
            }
            let Ok(content) = std::fs::read_to_string(entry.path()) else { continue };
            groups.push(parse_note(&name, &content, modified_ms(&entry.path())));
        }
    }
    // Not the mtime: every edit rewrites a file, and the list would reshuffle under the user.
    groups.sort_by(|a, b| b.date.cmp(&a.date).then_with(|| a.file.cmp(&b.file)));
    conflicts.sort();
    Ok(NotesListing { dir: dir.to_string_lossy().into_owned(), groups, conflicts })
}

fn mint_id() -> String {
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    let mut n = hasher.finish();
    let alphabet = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut id = String::from("n");
    for _ in 0..5 {
        id.push(alphabet[(n % 36) as usize] as char);
        n /= 36;
    }
    id
}

fn slug(title: &str) -> String {
    let mut out = String::new();
    for c in title.to_lowercase().chars() {
        let c = match c {
            'à' | 'â' | 'ä' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'î' | 'ï' => 'i',
            'ô' | 'ö' => 'o',
            'ù' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            c => c,
        };
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let trimmed = out.trim_end_matches('-');
    trimmed.chars().take(40).collect::<String>().trim_end_matches('-').to_string()
}

/// Temp file then rename, so a sync tool never picks up half a file.
fn write_atomic(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = path.with_file_name(format!(".{name}.tmp.{}", std::process::id()));
    std::fs::write(&tmp, content).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })
}

fn line_ending(content: &str) -> &'static str {
    if content.contains("\r\n") { "\r\n" } else { "\n" }
}

/// Rewrites one item, after checking its line still reads as the caller saw it.
/// `Keep` changes the line alone, `Replace` swaps the item and its indented
/// lines for new lines, `Remove` drops both.
enum Edit {
    Keep(String),
    Replace(Vec<String>),
    Remove,
}

fn edit_line(path: &Path, line: usize, raw: &str, edit: impl FnOnce(&str) -> Edit) -> Result<(), String> {
    let content = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let eol = line_ending(&content);
    let mut lines: Vec<String> = content.lines().map(str::to_string).collect();
    if lines.get(line).map(String::as_str) != Some(raw) {
        return Err("stale".into());
    }
    let mut end = line + 1;
    while lines.get(end).is_some_and(|l| (l.starts_with(' ') || l.starts_with('\t')) && !l.trim().is_empty()) {
        end += 1;
    }
    match edit(raw) {
        Edit::Keep(new_line) => lines[line] = new_line,
        Edit::Replace(new_lines) => { lines.splice(line..end, new_lines); }
        Edit::Remove => { lines.drain(line..end); }
    }
    let mut out = lines.join(eol);
    if content.ends_with('\n') || lines.is_empty() { out.push_str(eol); }
    write_atomic(path, &out)
}

fn set_done_in(raw: &str, done: bool) -> String {
    let (marker, rest) = raw.split_at(2);
    let rest = rest.strip_prefix("[ ] ").or_else(|| rest.strip_prefix("[x] ")).or_else(|| rest.strip_prefix("[X] ")).unwrap_or(rest);
    format!("{marker}[{}] {rest}", if done { 'x' } else { ' ' })
}

fn with_id(raw: &str, id: &str) -> String {
    format!("{} ^{id}", raw.trim_end())
}

fn new_group_content(title: &str, date: &str) -> String {
    format!("---\nformat: {FORMAT_VERSION}\ntitle: {title}\ndate: {date}\n---\n\n")
}

fn unique_file(dir: &Path, date: &str, title: &str) -> String {
    let base = match slug(title) {
        s if s.is_empty() => date.to_string(),
        s => format!("{date}-{s}"),
    };
    let mut name = format!("{base}.md");
    let mut n = 2;
    while dir.join(&name).exists() {
        name = format!("{base}-{n}.md");
        n += 1;
    }
    name
}

/// The first line of a point and its other lines, each with its spacing collapsed.
fn point_lines(text: &str) -> Vec<String> {
    text.lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|l| !l.is_empty())
        .collect()
}

pub fn add_items(dir: &Path, file: Option<&str>, title: &str, texts: &[String]) -> Result<String, String> {
    let texts: Vec<Vec<String>> = texts.iter().map(|t| point_lines(t)).filter(|l| !l.is_empty()).collect();
    let file = match file {
        Some(f) => f.to_string(),
        None => {
            let today = chrono::Local::now().format("%Y-%m-%d").to_string();
            let title = if title.trim().is_empty() { "Notes" } else { title.trim() };
            let name = unique_file(dir, &today, title);
            write_atomic(&note_path(dir, &name)?, &new_group_content(title, &today))?;
            name
        }
    };
    if texts.is_empty() {
        return Ok(file);
    }
    let path = note_path(dir, &file)?;
    let mut content = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let eol = line_ending(&content);
    if !content.is_empty() && !content.ends_with('\n') { content.push_str(eol); }
    for lines in texts {
        content.push_str(&format!("- [ ] {} ^{}{eol}", lines[0], mint_id()));
        for more in &lines[1..] {
            content.push_str(&format!("  {more}{eol}"));
        }
    }
    write_atomic(&path, &content)?;
    Ok(file)
}

/// The item rewritten from new text: same box, same id, the lines after the
/// first indented below it. None when the text is empty.
fn rewritten(raw: &str, text: &str) -> Option<Vec<String>> {
    let (done, rest) = parse_item_line(raw)?;
    let (_, id) = split_id(rest.trim());
    let lines = point_lines(text);
    let (first, more) = lines.split_first()?;
    let mut head = format!("{}[{}] {first}", &raw[..2], if done { 'x' } else { ' ' });
    if let Some(id) = id { head.push_str(&format!(" ^{id}")); }
    Some(std::iter::once(head).chain(more.iter().map(|l| format!("  {l}"))).collect())
}

/// Sets one frontmatter key, adding the frontmatter if the file has none; an
/// empty value removes the key. Every other line stays as it was.
fn set_frontmatter_key(content: &str, key: &str, value: &str) -> String {
    let eol = line_ending(content);
    let mut lines: Vec<String> = content.lines().map(str::to_string).collect();
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    let (_, body_start) = split_frontmatter(&refs);
    let entry = format!("{key}: {value}");
    if body_start == 0 {
        if value.is_empty() { return content.to_string(); }
        let mut head = vec!["---".to_string(), format!("format: {FORMAT_VERSION}"), entry, "---".to_string()];
        if lines.first().is_some_and(|l| !l.trim().is_empty()) { head.push(String::new()); }
        head.append(&mut lines);
        lines = head;
    } else {
        let close = body_start - 1;
        let found = (1..close).find(|&i| {
            lines[i].split_once(':').is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case(key))
        });
        match (found, value.is_empty()) {
            (Some(i), true) => { lines.remove(i); }
            (Some(i), false) => lines[i] = entry,
            (None, false) => lines.insert(close, entry),
            (None, true) => {}
        }
    }
    let mut out = lines.join(eol);
    if content.ends_with('\n') || content.is_empty() { out.push_str(eol); }
    out
}

pub fn read_links() -> HashMap<String, NoteLink> {
    storage::notes_links_file()
        .ok()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

#[tauri::command]
pub async fn notes_list() -> Result<NotesListing, String> {
    list_dir(&notes_dir()?)
}

/// Appends items to a group, or to a new group named `title` when `file` is none.
#[tauri::command]
pub async fn notes_add(file: Option<String>, title: String, texts: Vec<String>) -> Result<String, String> {
    add_items(&notes_dir()?, file.as_deref(), &title, &texts)
}

#[tauri::command]
pub async fn notes_set_done(file: String, line: usize, raw: String, done: bool) -> Result<(), String> {
    let path = note_path(&notes_dir()?, &file)?;
    edit_line(&path, line, &raw, |r| Edit::Keep(set_done_in(r, done)))
}

#[tauri::command]
pub async fn notes_remove(file: String, line: usize, raw: String) -> Result<(), String> {
    let path = note_path(&notes_dir()?, &file)?;
    edit_line(&path, line, &raw, |_| Edit::Remove)
}

/// The item's id, written at the end of its line if it had none.
#[tauri::command]
pub async fn notes_ensure_id(file: String, line: usize, raw: String) -> Result<String, String> {
    let (_, existing) = parse_item_line(&raw).map(|(_, rest)| split_id(rest.trim())).ok_or("not an item")?;
    if let Some(id) = existing {
        return Ok(id);
    }
    let id = mint_id();
    let path = note_path(&notes_dir()?, &file)?;
    edit_line(&path, line, &raw, |r| Edit::Keep(with_id(r, &id)))?;
    Ok(id)
}

/// Replaces the text of an item, keeping its box and its id.
#[tauri::command]
pub async fn notes_update(file: String, line: usize, raw: String, text: String) -> Result<(), String> {
    let new_lines = rewritten(&raw, &text).ok_or("empty")?;
    let path = note_path(&notes_dir()?, &file)?;
    edit_line(&path, line, &raw, |_| Edit::Replace(new_lines))
}

fn read_lines(path: &Path) -> Result<(String, Vec<String>, bool), String> {
    let content = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let eol = line_ending(&content).to_string();
    let trailing = content.ends_with('\n');
    Ok((eol, content.lines().map(str::to_string).collect(), trailing))
}

fn join_lines(lines: &[String], eol: &str, trailing: bool) -> String {
    let mut out = lines.join(eol);
    if trailing || lines.is_empty() { out.push_str(eol); }
    out
}

/// End (exclusive) of the item starting at `line`: its indented lines follow it.
fn block_end(lines: &[String], line: usize) -> usize {
    let mut end = line + 1;
    while lines.get(end).is_some_and(|l| (l.starts_with(' ') || l.starts_with('\t')) && !l.trim().is_empty()) {
        end += 1;
    }
    end
}

/// Where a moved item lands: before the item at `before` (checked against its
/// raw line), or after the last item of the file, or at its end.
fn insert_at(lines: &[String], before: Option<(usize, &str)>) -> Result<usize, String> {
    match before {
        Some((line, raw)) => {
            if lines.get(line).map(String::as_str) != Some(raw) { return Err("stale".into()); }
            Ok(line)
        }
        None => {
            let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
            let (_, body) = split_frontmatter(&refs);
            let last_item = (body..lines.len()).rev().find(|&i| parse_item_line(&lines[i]).is_some());
            Ok(match last_item {
                Some(i) => block_end(lines, i),
                None => {
                    let mut end = lines.len();
                    while end > body && lines[end - 1].trim().is_empty() { end -= 1; }
                    end
                }
            })
        }
    }
}

/// Moves an item, with its indented lines, before another item or to the end
/// of the items, in the same file or another one. Both lines are checked
/// against what the caller saw.
pub fn move_item(dir: &Path, file: &str, line: usize, raw: &str, to_file: &str, before: Option<(usize, &str)>) -> Result<(), String> {
    let from = note_path(dir, file)?;
    let (eol, mut lines, trailing) = read_lines(&from)?;
    if lines.get(line).map(String::as_str) != Some(raw) { return Err("stale".into()); }
    let end = block_end(&lines, line);
    if file == to_file {
        if let Some((b, _)) = before {
            if b >= line && b < end { return Ok(()); }
        }
        let at = insert_at(&lines, before)?;
        let block: Vec<String> = lines.drain(line..end).collect();
        let at = if at > line { at - block.len() } else { at };
        lines.splice(at..at, block);
        return write_atomic(&from, &join_lines(&lines, &eol, trailing));
    }
    let to = note_path(dir, to_file)?;
    let (to_eol, mut to_lines, to_trailing) = read_lines(&to)?;
    let at = insert_at(&to_lines, before)?;
    let block: Vec<String> = lines.drain(line..end).collect();
    to_lines.splice(at..at, block);
    write_atomic(&to, &join_lines(&to_lines, &to_eol, to_trailing))?;
    write_atomic(&from, &join_lines(&lines, &eol, trailing))
}

#[tauri::command]
pub async fn notes_move(
    file: String,
    line: usize,
    raw: String,
    to_file: String,
    before_line: Option<usize>,
    before_raw: Option<String>,
) -> Result<(), String> {
    let before = before_line.zip(before_raw.as_deref());
    move_item(&notes_dir()?, &file, line, &raw, &to_file, before)
}

/// Names the project of a group in its frontmatter; empty forgets it.
#[tauri::command]
pub async fn notes_set_group_project(file: String, project: String) -> Result<(), String> {
    let path = note_path(&notes_dir()?, &file)?;
    let content = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let value = project.lines().next().unwrap_or("").trim();
    write_atomic(&path, &set_frontmatter_key(&content, "project", value))
}

/// A YAML scalar for a free-text title: quoted as soon as YAML could read it as
/// something else.
fn yaml_text(value: &str) -> String {
    let needs_quotes = value.contains(": ") || value.contains(" #")
        || value.starts_with(|c: char| "#&*!|>'\"%@`[]{},-?".contains(c));
    if needs_quotes { format!("\"{}\"", value.replace('"', "'")) } else { value.to_string() }
}

/// Renames a group: its frontmatter title. The file keeps its name, so links,
/// the sync on other devices and the order of the list are untouched.
#[tauri::command]
pub async fn notes_set_group_title(file: String, title: String) -> Result<(), String> {
    let path = note_path(&notes_dir()?, &file)?;
    let value = title.lines().next().unwrap_or("").trim();
    if value.is_empty() { return Err("empty title".into()); }
    let content = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    write_atomic(&path, &set_frontmatter_key(&content, "title", &yaml_text(value)))
}

#[tauri::command]
pub async fn notes_delete_group(file: String) -> Result<(), String> {
    let path = note_path(&notes_dir()?, &file)?;
    std::fs::remove_file(path).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn notes_links() -> HashMap<String, NoteLink> {
    read_links()
}

/// Ties item ids to what they were turned into; an empty link forgets it.
#[tauri::command]
pub fn notes_set_links(ids: Vec<String>, link: NoteLink) -> Result<(), String> {
    let mut links = read_links();
    for id in ids {
        if link == NoteLink::default() { links.remove(&id); } else { links.insert(id, link.clone()); }
    }
    write_json_atomic(&storage::notes_links_file()?, &links)
}

#[derive(Default)]
pub struct NotesWatchState(Mutex<Option<(PathBuf, RecommendedWatcher)>>);

/// Watches the notes folder (not recursive) and emits `notes-changed`. Called
/// again after the folder setting changes, which moves the watch.
#[tauri::command]
pub async fn notes_watch(app: tauri::AppHandle) -> Result<String, String> {
    let dir = notes_dir()?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let state = app.state::<NotesWatchState>();
    let mut guard = state.0.lock().unwrap_or_else(|e| e.into_inner());
    if guard.as_ref().is_some_and(|(d, _)| d == &dir) {
        return Ok(dir.to_string_lossy().into_owned());
    }
    let emitter = app.clone();
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        let Ok(event) = res else { return };
        if matches!(event.kind, notify::EventKind::Access(_)) {
            return;
        }
        let relevant = event.paths.iter().any(|p| {
            p.file_name().map(|n| n.to_string_lossy()).is_some_and(|n| n.ends_with(".md") && !n.starts_with('.'))
        });
        if relevant {
            let _ = emitter.emit("notes-changed", ());
        }
    })
    .map_err(|e| e.to_string())?;
    watcher.watch(&dir, RecursiveMode::NonRecursive).map_err(|e| e.to_string())?;
    *guard = Some((dir.clone(), watcher));
    Ok(dir.to_string_lossy().into_owned())
}

/// One point of a sync conflict, as both versions have it.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ConflictEntry {
    /// `same` (identical on both sides), `mine` or `theirs` (only on that
    /// side), `changed` (the same point, written differently).
    pub kind: &'static str,
    pub mine: Option<NoteItem>,
    pub theirs: Option<NoteItem>,
    /// The point's lines, its detail included: what a resolution writes back.
    pub mine_lines: Vec<String>,
    pub theirs_lines: Vec<String>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct NoteConflict {
    pub file: String,
    pub conflict: String,
    /// Short id of the device whose change Syncthing set aside.
    pub device: String,
    pub title: String,
    /// The group as it stands, handed back to refuse a resolution made on a stale view.
    pub content: String,
    pub entries: Vec<ConflictEntry>,
}

/// `daily.sync-conflict-20261218-235600-QX7RT2M.md` → (`daily.md`, `QX7RT2M`).
fn conflict_parts(conflict: &str) -> Option<(String, String)> {
    let (stem, rest) = conflict.split_once(CONFLICT_MARK)?;
    let device = rest.strip_suffix(".md")?.rsplit('-').next()?.to_string();
    Some((format!("{stem}.md"), device))
}

fn item_blocks(content: &str) -> Vec<(NoteItem, Vec<String>)> {
    let lines: Vec<String> = content.lines().map(str::to_string).collect();
    parse_note("x.md", content, 0).items.into_iter().map(|item| {
        let block = lines[item.line..block_end(&lines, item.line)].to_vec();
        (item, block)
    }).collect()
}

/// Lines out of the longest common subsequence of `a` and `b`, as index pairs.
fn common_blocks(a: &[Vec<String>], b: &[Vec<String>]) -> Vec<(usize, usize)> {
    let (n, m) = (a.len(), b.len());
    let mut len = vec![vec![0usize; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            len[i][j] = if a[i] == b[j] { len[i + 1][j + 1] + 1 } else { len[i + 1][j].max(len[i][j + 1]) };
        }
    }
    let (mut i, mut j, mut pairs) = (0, 0, Vec::new());
    while i < n && j < m {
        if a[i] == b[j] { pairs.push((i, j)); i += 1; j += 1; }
        else if len[i + 1][j] >= len[i][j + 1] { i += 1; }
        else { j += 1; }
    }
    pairs
}

/// Lines the two versions up point by point. Between two points both share,
/// what differs is paired as the same point rewritten - by id first, then by
/// position - and what is left over exists on one side only.
pub fn diff_conflict(mine: &str, theirs: &str) -> Vec<ConflictEntry> {
    let a = item_blocks(mine);
    let b = item_blocks(theirs);
    let ka: Vec<Vec<String>> = a.iter().map(|(_, l)| l.clone()).collect();
    let kb: Vec<Vec<String>> = b.iter().map(|(_, l)| l.clone()).collect();
    let mut anchors = common_blocks(&ka, &kb);
    anchors.push((a.len(), b.len()));
    let entry = |kind, x: Option<&(NoteItem, Vec<String>)>, y: Option<&(NoteItem, Vec<String>)>| ConflictEntry {
        kind,
        mine: x.map(|(i, _)| i.clone()),
        theirs: y.map(|(i, _)| i.clone()),
        mine_lines: x.map(|(_, l)| l.clone()).unwrap_or_default(),
        theirs_lines: y.map(|(_, l)| l.clone()).unwrap_or_default(),
    };
    let (mut i, mut j, mut out) = (0, 0, Vec::new());
    for (ai, bj) in anchors {
        let mut left: Vec<usize> = (j..bj).collect();
        let mut leftover_mine = Vec::new();
        for x in i..ai {
            let by_id = a[x].0.id.as_ref().and_then(|id| left.iter().position(|&y| b[y].0.id.as_ref() == Some(id)));
            match by_id {
                Some(k) => out.push(entry("changed", Some(&a[x]), Some(&b[left.remove(k)]))),
                None => leftover_mine.push(x),
            }
        }
        for x in leftover_mine {
            let without_id: Option<usize> = left.iter().position(|&y| b[y].0.id.is_none() || a[x].0.id.is_none());
            match without_id {
                Some(k) => out.push(entry("changed", Some(&a[x]), Some(&b[left.remove(k)]))),
                None => out.push(entry("mine", Some(&a[x]), None)),
            }
        }
        for y in left { out.push(entry("theirs", None, Some(&b[y]))); }
        if ai < a.len() { out.push(entry("same", Some(&a[ai]), Some(&b[bj]))); }
        i = ai + 1;
        j = bj + 1;
    }
    out
}

fn conflict_paths(dir: &Path, conflict: &str) -> Result<(PathBuf, PathBuf, String, String), String> {
    let (file, device) = conflict_parts(conflict).ok_or_else(|| format!("not a conflict copy: {conflict}"))?;
    Ok((note_path(dir, &file)?, note_path(dir, conflict)?, file, device))
}

pub fn read_conflict(dir: &Path, conflict: &str) -> Result<NoteConflict, String> {
    let (path, copy, file, device) = conflict_paths(dir, conflict)?;
    let content = std::fs::read_to_string(&path).unwrap_or_default();
    let theirs = std::fs::read_to_string(&copy).map_err(|e| e.to_string())?;
    let title = parse_note(&file, if content.is_empty() { &theirs } else { &content }, 0).title;
    let entries = diff_conflict(&content, &theirs);
    Ok(NoteConflict { file, conflict: conflict.to_string(), device, title, content, entries })
}

/// Writes the points kept, in order, where the group's points stood (the rest
/// of the file is left as it is), then deletes the conflict copy.
pub fn resolve_conflict(dir: &Path, conflict: &str, expected: &str, blocks: &[Vec<String>]) -> Result<(), String> {
    let (path, copy, _, _) = conflict_paths(dir, conflict)?;
    let current = std::fs::read_to_string(&path).unwrap_or_default();
    if current != expected { return Err("stale".into()); }
    let base = if current.is_empty() { std::fs::read_to_string(&copy).map_err(|e| e.to_string())? } else { current };
    let eol = line_ending(&base).to_string();
    let trailing = base.ends_with('\n');
    let lines: Vec<String> = base.lines().map(str::to_string).collect();
    let items = parse_note("x.md", &base, 0).items;
    let mut kept = Vec::new();
    let mut at = None;
    let mut skip_to = 0;
    for (i, line) in lines.iter().enumerate() {
        if i < skip_to { continue; }
        if let Some(item) = items.iter().find(|it| it.line == i) {
            at.get_or_insert(kept.len());
            skip_to = block_end(&lines, item.line);
            continue;
        }
        kept.push(line.clone());
    }
    let at = match at {
        Some(at) => at,
        None => insert_at(&kept, None)?,
    };
    kept.splice(at..at, blocks.iter().flatten().cloned());
    write_atomic(&path, &join_lines(&kept, &eol, trailing))?;
    std::fs::remove_file(copy).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn notes_conflict(conflict: String) -> Result<NoteConflict, String> {
    read_conflict(&notes_dir()?, &conflict)
}

#[tauri::command]
pub async fn notes_resolve_conflict(conflict: String, expected: String, blocks: Vec<Vec<String>>) -> Result<(), String> {
    resolve_conflict(&notes_dir()?, &conflict, &expected, &blocks)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cairn-notes-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    const SAMPLE: &str = "---\nformat: 1\ntitle: Daily\ndate: 2026-12-17\nmood: calm\n---\n\nIntro line\n\n- [ ] Reprioritise the watcher fix #cairn-app ^k3f9a\n  ask Bob first\n- [x] Already handled\n- plain bullet #other\n* [ ] star item\n";

    #[test]
    fn a_group_reads_its_frontmatter_items_ids_tags_and_details() {
        let g = parse_note("2026-12-17-daily.md", SAMPLE, 0);
        assert_eq!(g.title, "Daily");
        assert_eq!(g.date, "2026-12-17");
        assert_eq!(g.items.len(), 4);
        let first = &g.items[0];
        assert_eq!(first.text, "Reprioritise the watcher fix");
        assert_eq!(first.id.as_deref(), Some("k3f9a"));
        assert_eq!(first.tags, vec!["cairn-app"]);
        assert_eq!(first.detail, "ask Bob first");
        assert_eq!(first.line, 9);
        assert!(g.items[1].done);
        assert_eq!(g.items[2].text, "plain bullet");
        assert_eq!(g.items[2].tags, vec!["other"]);
        assert!(!g.items[3].done);
    }

    #[test]
    fn a_bare_file_falls_back_on_its_heading_or_name() {
        let g = parse_note("2026-12-18-point-archi.md", "- one\n", 0);
        assert_eq!(g.title, "point archi");
        assert_eq!(g.date, "2026-12-18");
        let h = parse_note("whatever.md", "# Retro\n- one\n", 0);
        assert_eq!(h.title, "Retro");
    }

    #[test]
    fn an_id_needs_the_caret_and_a_plausible_shape() {
        assert_eq!(split_id("text ^abc12"), ("text", Some("abc12".to_string())));
        assert_eq!(split_id("2^10 is 1024"), ("2^10 is 1024", None));
        assert_eq!(split_id("x ^a"), ("x ^a", None));
    }

    #[test]
    fn adding_creates_a_group_then_appends_with_ids() {
        let dir = temp_dir("add");
        let file = add_items(&dir, None, "Point Archi é", &["first".into()]).unwrap();
        assert!(file.ends_with("-point-archi-e.md"));
        add_items(&dir, Some(&file), "", &["second  point".into(), "  ".into()]).unwrap();
        let listing = list_dir(&dir).unwrap();
        let g = &listing.groups[0];
        assert_eq!(g.title, "Point Archi é");
        assert_eq!(g.items.iter().map(|i| i.text.as_str()).collect::<Vec<_>>(), vec!["first", "second point"]);
        assert!(g.items.iter().all(|i| i.id.is_some()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_point_on_several_lines_keeps_the_others_as_its_detail() {
        let dir = temp_dir("multiline");
        let file = add_items(&dir, None, "Idea", &["A long idea\n\n  with   a second line\nand a third".into()]).unwrap();
        let content = std::fs::read_to_string(dir.join(&file)).unwrap();
        assert!(content.contains("  with a second line\n  and a third\n"));
        let g = &list_dir(&dir).unwrap().groups[0];
        assert_eq!(g.items.len(), 1);
        assert_eq!(g.items[0].text, "A long idea");
        assert_eq!(g.items[0].detail, "with a second line\nand a third");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn edits_keep_every_other_byte_and_refuse_a_stale_line() {
        let dir = temp_dir("edit");
        let path = dir.join("g.md");
        std::fs::write(&path, SAMPLE).unwrap();
        let g = parse_note("g.md", SAMPLE, 0);
        let first = &g.items[0];
        edit_line(&path, first.line, &first.raw, |r| Edit::Keep(set_done_in(r, true))).unwrap();
        let after = std::fs::read_to_string(&path).unwrap();
        assert_eq!(after, SAMPLE.replace("- [ ] Reprioritise", "- [x] Reprioritise"));
        assert_eq!(edit_line(&path, first.line, &first.raw, |_| Edit::Remove), Err("stale".into()));

        let plain = &g.items[2];
        edit_line(&path, plain.line, &plain.raw, |r| Edit::Keep(with_id(&set_done_in(r, true), "abcd1"))).unwrap();
        assert!(std::fs::read_to_string(&path).unwrap().contains("- [x] plain bullet #other ^abcd1\n"));

        let g2 = parse_note("g.md", &std::fs::read_to_string(&path).unwrap(), 0);
        let first = &g2.items[0];
        edit_line(&path, first.line, &first.raw, |_| Edit::Remove).unwrap();
        let removed = std::fs::read_to_string(&path).unwrap();
        assert!(!removed.contains("Reprioritise") && !removed.contains("ask Bob"));
        assert!(removed.contains("mood: calm"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_edit_keeps_the_box_and_the_id_and_replaces_the_detail() {
        let dir = temp_dir("update");
        let path = dir.join("g.md");
        std::fs::write(&path, SAMPLE).unwrap();
        let item = parse_note("g.md", SAMPLE, 0).items[0].clone();
        assert_eq!(item.source, "Reprioritise the watcher fix #cairn-app\nask Bob first");
        let new_lines = rewritten(&item.raw, "Fix it now #cairn-app\nBob agreed").unwrap();
        edit_line(&path, item.line, &item.raw, |_| Edit::Replace(new_lines)).unwrap();
        let after = std::fs::read_to_string(&path).unwrap();
        assert!(after.contains("- [ ] Fix it now #cairn-app ^k3f9a\n  Bob agreed\n- [x] Already handled"));
        assert!(!after.contains("ask Bob"));
        assert!(rewritten(&item.raw, "  \n ").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_group_project_lives_in_the_frontmatter() {
        assert_eq!(parse_note("g.md", "---\nproject: cairn-app\n---\n- a\n", 0).project, "cairn-app");
        let set = set_frontmatter_key(SAMPLE, "project", "cairn-app");
        assert!(set.contains("mood: calm\nproject: cairn-app\n---\n"));
        assert_eq!(set_frontmatter_key(&set, "project", ""), SAMPLE);
        let replaced = set_frontmatter_key(&set, "project", "other");
        assert!(replaced.contains("project: other\n") && !replaced.contains("cairn-app\n---"));
        assert_eq!(set_frontmatter_key("- a\n", "project", "x"), "---\nformat: 1\nproject: x\n---\n\n- a\n");
        assert_eq!(set_frontmatter_key("- a\n", "project", ""), "- a\n");
    }

    #[test]
    fn an_item_moves_with_its_detail_within_a_file_and_across_files() {
        let dir = temp_dir("move");
        std::fs::write(dir.join("a.md"), SAMPLE).unwrap();
        std::fs::write(dir.join("b.md"), "---\ntitle: B\n---\n\n- [ ] b1\n\ntrailing prose\n").unwrap();
        let a = parse_note("a.md", SAMPLE, 0);
        let (first, star) = (&a.items[0], &a.items[3]);

        move_item(&dir, "a.md", first.line, &first.raw, "a.md", Some((star.line, &star.raw))).unwrap();
        let after = std::fs::read_to_string(dir.join("a.md")).unwrap();
        let texts: Vec<String> = parse_note("a.md", &after, 0).items.iter().map(|i| i.text.clone()).collect();
        assert_eq!(texts, vec!["Already handled", "plain bullet", "Reprioritise the watcher fix", "star item"]);
        assert!(after.contains("^k3f9a\n  ask Bob first\n* [ ] star item"));

        let a2 = parse_note("a.md", &after, 0);
        let moved = &a2.items[2];
        move_item(&dir, "a.md", moved.line, &moved.raw, "b.md", None).unwrap();
        let b = std::fs::read_to_string(dir.join("b.md")).unwrap();
        assert_eq!(b, "---\ntitle: B\n---\n\n- [ ] b1\n- [ ] Reprioritise the watcher fix #cairn-app ^k3f9a\n  ask Bob first\n\ntrailing prose\n");
        assert!(!std::fs::read_to_string(dir.join("a.md")).unwrap().contains("ask Bob"));

        assert_eq!(move_item(&dir, "a.md", moved.line, &moved.raw, "b.md", None), Err("stale".into()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_item_lands_after_the_frontmatter_of_an_empty_group() {
        let dir = temp_dir("move-empty");
        std::fs::write(dir.join("a.md"), "- [ ] one\n").unwrap();
        std::fs::write(dir.join("b.md"), "---\ntitle: B\n---\n\n").unwrap();
        move_item(&dir, "a.md", 0, "- [ ] one", "b.md", None).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("b.md")).unwrap(), "---\ntitle: B\n---\n- [ ] one\n\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn groups_keep_their_order_when_one_is_written() {
        let dir = temp_dir("order");
        std::fs::write(dir.join("2026-12-18-b.md"), "- b\n").unwrap();
        std::fs::write(dir.join("2026-12-18-a.md"), "- a\n").unwrap();
        std::fs::write(dir.join("2026-12-17-old.md"), "- old\n").unwrap();
        let order = |d: &Path| list_dir(d).unwrap().groups.into_iter().map(|g| g.file).collect::<Vec<_>>();
        let before = order(&dir);
        assert_eq!(before, vec!["2026-12-18-a.md", "2026-12-18-b.md", "2026-12-17-old.md"]);
        std::thread::sleep(std::time::Duration::from_millis(20));
        add_items(&dir, Some("2026-12-18-b.md"), "", &["more".into()]).unwrap();
        assert_eq!(order(&dir), before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_renamed_title_reads_back_as_typed() {
        for title in ["Daily", "Revue : archi", "Point: client #2", "\"Démo\" client"] {
            let content = set_frontmatter_key("---\ntitle: Old\n---\n- a\n", "title", &yaml_text(title));
            assert_eq!(parse_note("g.md", &content, 0).title, title.replace('"', "'"), "{content}");
        }
    }

    #[test]
    fn a_conflict_is_lined_up_point_by_point() {
        let mine = "---\ntitle: A\n---\n- [ ] one\n- [ ] two ^k1\n- [ ] test 3\n- [ ] mine only ^k9\n";
        let theirs = "---\ntitle: A\n---\n- [ ] one\n- [x] two, ticked ^k1\n  with a detail\n- [ ] test 2\n";
        let kinds: Vec<(&str, String, String)> = diff_conflict(mine, theirs).into_iter()
            .map(|e| (e.kind, e.mine_lines.join("|"), e.theirs_lines.join("|"))).collect();
        assert_eq!(kinds, vec![
            ("same", "- [ ] one".into(), "- [ ] one".into()),
            ("changed", "- [ ] two ^k1".into(), "- [x] two, ticked ^k1|  with a detail".into()),
            ("changed", "- [ ] test 3".into(), "- [ ] test 2".into()),
            ("mine", "- [ ] mine only ^k9".into(), String::new()),
        ]);
    }

    #[test]
    fn a_resolution_writes_the_kept_points_and_drops_the_copy() {
        let dir = temp_dir("resolve");
        let mine = "---\ntitle: A\n---\n\n- [ ] one\n- [ ] test 3\n\nclosing prose\n";
        std::fs::write(dir.join("a.md"), mine).unwrap();
        let copy = "a.sync-conflict-20261218-235600-QX7RT2M.md";
        std::fs::write(dir.join(copy), "---\ntitle: A\n---\n\n- [ ] one\n- [ ] test 2\n").unwrap();

        let conflict = read_conflict(&dir, copy).unwrap();
        assert_eq!((conflict.file.as_str(), conflict.device.as_str()), ("a.md", "QX7RT2M"));
        assert_eq!(resolve_conflict(&dir, copy, "old", &[]), Err("stale".into()));

        let blocks: Vec<Vec<String>> = conflict.entries.iter()
            .flat_map(|e| [e.mine_lines.clone(), e.theirs_lines.clone()])
            .filter(|l| !l.is_empty()).collect::<Vec<_>>();
        let mut unique = blocks.clone();
        unique.dedup();
        resolve_conflict(&dir, copy, &conflict.content, &unique).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("a.md")).unwrap(),
            "---\ntitle: A\n---\n\n- [ ] one\n- [ ] test 3\n- [ ] test 2\n\nclosing prose\n",
        );
        assert!(!dir.join(copy).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_conflict_on_a_deleted_group_restores_it_from_the_copy() {
        let dir = temp_dir("resolve-gone");
        let copy = "b.sync-conflict-20261218-235600-QX7RT2M.md";
        std::fs::write(dir.join(copy), "---\ntitle: B\n---\n- [ ] kept\n").unwrap();
        let conflict = read_conflict(&dir, copy).unwrap();
        assert_eq!(conflict.title, "B");
        resolve_conflict(&dir, copy, "", &[conflict.entries[0].theirs_lines.clone()]).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("b.md")).unwrap(), "---\ntitle: B\n---\n- [ ] kept\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn crlf_files_stay_crlf() {
        let dir = temp_dir("crlf");
        let path = dir.join("w.md");
        std::fs::write(&path, "- [ ] a\r\n- [ ] b\r\n").unwrap();
        edit_line(&path, 1, "- [ ] b", |r| Edit::Keep(set_done_in(r, true))).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "- [ ] a\r\n- [x] b\r\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn conflict_copies_are_reported_not_listed() {
        let dir = temp_dir("conflict");
        std::fs::write(dir.join("a.md"), "- one\n").unwrap();
        std::fs::write(dir.join("a.sync-conflict-20261217-101010-ABCDEF.md"), "- two\n").unwrap();
        std::fs::write(dir.join(".a.md.tmp.1"), "- three\n").unwrap();
        let listing = list_dir(&dir).unwrap();
        assert_eq!(listing.groups.len(), 1);
        assert_eq!(listing.conflicts, vec!["a.sync-conflict-20261217-101010-ABCDEF.md"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn note_files_cannot_escape_the_folder() {
        let dir = PathBuf::from("/tmp/notes");
        assert!(note_path(&dir, "../x.md").is_err());
        assert!(note_path(&dir, ".hidden.md").is_err());
        assert!(note_path(&dir, "a.txt").is_err());
        assert!(note_path(&dir, "2026-12-17-daily.md").is_ok());
    }
}
