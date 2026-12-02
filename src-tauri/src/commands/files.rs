// Copyright (C) 2026 Benjamin Bonneton and the Cairn Foundry contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Filesystem access for the editor: directory trees honouring `.gitignore`,
//! fuzzy path search, content search, and the read/write/rename primitives.

use crate::child_env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use grep_matcher::Matcher;
use grep_regex::RegexMatcherBuilder;
use grep_searcher::{BinaryDetection, SearcherBuilder, Sink, SinkMatch};
use ignore::WalkBuilder;
use ignore::overrides::OverrideBuilder;
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher as NucleoMatcher};
use serde::{Deserialize, Serialize};

const SEARCH_RESULT_CAP: usize = 2000;

/// One node of the file tree, with `path` relative to the tree root.
#[derive(Serialize)]
pub struct FileNode {
    pub name: String,
    pub path: String,
    #[serde(rename = "isDir")]
    pub is_dir: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub children: Option<Vec<FileNode>>,
}

/// Intermediate tree keyed by name, so walked paths can be assembled in any order.
#[derive(Default)]
struct TreeBuilder {
    is_dir: bool,
    rel: String,
    children: std::collections::BTreeMap<String, TreeBuilder>,
}

/// Walks the tree honouring ignore rules unless `show_ignored`; `.git` is always skipped.
fn build_gitignore_tree(root: &PathBuf, show_ignored: bool) -> Vec<FileNode> {
    let mut builder = WalkBuilder::new(root);
    builder
        .hidden(false)
        .git_ignore(!show_ignored)
        .git_global(!show_ignored)
        .git_exclude(!show_ignored)
        .ignore(!show_ignored)
        .parents(!show_ignored)
        .filter_entry(|e| e.file_name() != ".git");

    // Walking in parallel and assembling afterwards: with `show_ignored` the walk
    // descends into dependency directories and is what the whole call costs, while
    // the assembly below is a single pass over the paths it found.
    let collected = Mutex::new(Vec::new());
    builder.build_parallel().run(|| {
        Box::new(|entry| {
            if let Ok(entry) = entry {
                let is_dir = entry.file_type().is_some_and(|ft| ft.is_dir());
                if let Ok(mut out) = collected.lock() {
                    out.push((entry.into_path(), is_dir));
                }
            }
            ignore::WalkState::Continue
        })
    });

    let mut entries = collected.into_inner().unwrap_or_default();
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    let mut tree = TreeBuilder::default();
    for (path, is_dir) in &entries {
        let rel = match path.strip_prefix(root) {
            Ok(r) if !r.as_os_str().is_empty() => r,
            _ => continue,
        };
        let is_dir = *is_dir;

        let components: Vec<_> = rel.components().collect();
        let last = components.len().saturating_sub(1);
        let mut partial = PathBuf::new();
        let mut cursor = &mut tree;
        for (i, comp) in components.iter().enumerate() {
            partial.push(comp);
            let name = comp.as_os_str().to_string_lossy().to_string();
            cursor = cursor.children.entry(name).or_default();
            cursor.rel = partial.to_string_lossy().to_string();
            cursor.is_dir = if i == last { is_dir } else { true };
        }
    }

    if !show_ignored {
        drop_emptied_dirs(&mut tree.children, root);
    }
    to_file_nodes(tree.children)
}

/// Removes directories whose content was entirely ignored (a nested `.gitignore` holding `*`):
/// they are not ignored themselves, so the walk yields them, but they would open onto nothing.
/// A directory that is empty on disk is kept.
fn drop_emptied_dirs(children: &mut std::collections::BTreeMap<String, TreeBuilder>, root: &Path) {
    children.retain(|_, node| {
        if !node.is_dir {
            return true;
        }
        drop_emptied_dirs(&mut node.children, root);
        if !node.children.is_empty() {
            return true;
        }
        fs::read_dir(root.join(&node.rel)).map_or(true, |mut entries| entries.next().is_none())
    });
}

/// Turns the builder map into the serialized tree, directories first then case-insensitive by name.
fn to_file_nodes(children: std::collections::BTreeMap<String, TreeBuilder>) -> Vec<FileNode> {
    let mut nodes: Vec<FileNode> = children
        .into_iter()
        .map(|(name, node)| {
            let child_nodes = if node.is_dir { Some(to_file_nodes(node.children)) } else { None };
            FileNode { name, path: node.rel, is_dir: node.is_dir, children: child_nodes }
        })
        .collect();

    nodes.sort_by(|a, b| match (a.is_dir, b.is_dir) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
    });
    nodes
}

/// Flat list of every file and directory under `root`, used as the quick-search index.
fn collect_entries(root: &PathBuf, include_ignored: bool) -> Vec<QuickSearchHit> {
    let mut builder = WalkBuilder::new(root);
    builder
        .hidden(false)
        .git_ignore(!include_ignored)
        .git_global(!include_ignored)
        .git_exclude(!include_ignored)
        .ignore(!include_ignored)
        .parents(!include_ignored)
        .filter_entry(|e| e.file_name() != ".git");

    let mut entries = Vec::new();
    for entry in builder.build().flatten() {
        let Some(ft) = entry.file_type() else { continue };
        if !ft.is_file() && !ft.is_dir() {
            continue;
        }
        if let Ok(rel) = entry.path().strip_prefix(root) {
            let path = rel.to_string_lossy().to_string();
            if path.is_empty() {
                continue;
            }
            entries.push(QuickSearchHit { path, is_dir: ft.is_dir() });
        }
    }
    entries
}

/// Path separators become atom separators, so "src/foo" matches the same as "src foo".
fn parse_query(query: &str) -> Pattern {
    let atoms = query.replace(['/', '\\'], " ");
    Pattern::parse(&atoms, CaseMatching::Ignore, Normalization::Smart)
}

/// A quick-search entry, matched on its root-relative path.
#[derive(Clone, Serialize)]
pub struct QuickSearchHit {
    pub path: String,
    #[serde(rename = "isDir")]
    pub is_dir: bool,
}

impl AsRef<str> for QuickSearchHit {
    fn as_ref(&self) -> &str {
        &self.path
    }
}

/// Cached entry list; `key` pairs the root with the ignore setting it was built for.
pub struct QuickSearchIndex {
    key: String,
    entries: Arc<Vec<QuickSearchHit>>,
}

/// Managed state holding the last quick-search index, rebuilt when the key changes.
#[derive(Default)]
pub struct QuickSearchCache(Mutex<Option<QuickSearchIndex>>);

#[tauri::command]
/// Fuzzy path search over a cached index, rebuilt when the root, the ignore flag or `refresh` demand it.
pub async fn quick_search(
    state: tauri::State<'_, QuickSearchCache>,
    path: String,
    query: String,
    include_ignored: bool,
    refresh: bool,
    limit: usize,
) -> Result<Vec<QuickSearchHit>, String> {
    let expanded = shellexpand::tilde(&path).into_owned();
    let key = format!("{}::{}", expanded, include_ignored);

    // The index is cloned out and the lock released before matching: a fuzzy match
    // over the whole entry list would otherwise serialise concurrent keystrokes.
    let entries = {
        let mut guard = state.0.lock().map_err(|e| e.to_string())?;
        let stale = refresh || guard.as_ref().map(|c| c.key != key).unwrap_or(true);
        if stale {
            let root = PathBuf::from(&expanded);
            if !root.exists() { return Err(format!("Path does not exist: {}", path)); }
            let entries = Arc::new(collect_entries(&root, include_ignored));
            *guard = Some(QuickSearchIndex { key, entries });
        }
        match guard.as_ref() {
            Some(index) => Arc::clone(&index.entries),
            None => return Ok(Vec::new()),
        }
    };

    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Ok(entries.iter().take(limit).cloned().collect());
    }

    let mut matcher = NucleoMatcher::new(Config::DEFAULT.match_paths());
    let pattern = parse_query(trimmed);
    let mut matches = pattern.match_list(entries.iter(), &mut matcher);
    matches.truncate(limit);
    Ok(matches.into_iter().map(|(hit, _)| hit.clone()).collect())
}

/// The tree as one string plus one parent index per entry, in display order:
/// a fraction of the nested JSON, and the webview rebuilds the hierarchy in a
/// single pass. Directories carry a trailing separator in `names`.
#[derive(Serialize, Deserialize, Clone)]
pub struct FlatTree {
    pub names:   String,
    pub parents: Vec<i32>,
    pub sep:     String,
}

fn flatten_tree(nodes: &[FileNode]) -> FlatTree {
    fn walk(nodes: &[FileNode], parent: i32, names: &mut String, parents: &mut Vec<i32>) {
        for node in nodes {
            if !names.is_empty() {
                names.push('\n');
            }
            names.push_str(&node.name);
            if node.is_dir {
                names.push('/');
            }
            parents.push(parent);
            let index = parents.len() as i32 - 1;
            if let Some(children) = &node.children {
                walk(children, index, names, parents);
            }
        }
    }
    let mut names = String::new();
    let mut parents = Vec::new();
    walk(nodes, -1, &mut names, &mut parents);
    FlatTree { names, parents, sep: std::path::MAIN_SEPARATOR.to_string() }
}

fn tree_cache_path(root: &Path, show_ignored: bool) -> Result<PathBuf, String> {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    root.hash(&mut hasher);
    Ok(crate::storage::cairn_dir()?
        .join("tree-cache")
        .join(format!("{:016x}-{}.json", hasher.finish(), u8::from(show_ignored))))
}

#[tauri::command]
/// Full recursive tree of the directory. The result is also written to the
/// tree cache, so the next launch paints it before any walk.
pub async fn read_dir_tree(path: String, show_ignored: bool) -> Result<FlatTree, String> {
    let expanded = shellexpand::tilde(&path).into_owned();
    let root = PathBuf::from(&expanded);
    if !root.exists() { return Err(format!("Path does not exist: {}", path)); }
    let flat = flatten_tree(&build_gitignore_tree(&root, show_ignored));
    if let Ok(cache) = tree_cache_path(&root, show_ignored) {
        let snapshot = flat.clone();
        std::thread::spawn(move || {
            let _ = crate::storage::write_json_atomic(&cache, &snapshot);
        });
    }
    Ok(flat)
}

#[tauri::command]
/// The last tree walked for this directory, from disk; `None` when never walked.
pub async fn read_dir_tree_cached(path: String, show_ignored: bool) -> Result<Option<FlatTree>, String> {
    let expanded = shellexpand::tilde(&path).into_owned();
    let cache = tree_cache_path(&PathBuf::from(&expanded), show_ignored)?;
    let Ok(text) = fs::read_to_string(&cache) else { return Ok(None) };
    Ok(serde_json::from_str(&text).ok())
}

#[tauri::command]
/// Non-recursive entry names; a missing path yields an empty list rather than an error.
pub async fn list_dir_names(path: String) -> Result<Vec<String>, String> {
    let expanded = shellexpand::tilde(&path).into_owned();
    let p = PathBuf::from(&expanded);
    if !p.exists() {
        return Ok(Vec::new());
    }
    let mut names = Vec::new();
    for entry in fs::read_dir(&p).map_err(|e| e.to_string())?.flatten() {
        if let Some(n) = entry.file_name().to_str() {
            names.push(n.to_string());
        }
    }
    Ok(names)
}

/// Directories a sweep never needs to descend into: dependencies, build output, VCS metadata.
const SWEEP_SKIP_DIRS: &[&str] = &[
    "node_modules", "target", ".git", "dist", "build", "out", ".next", ".svelte-kit", "vendor", ".venv", "venv",
    "__pycache__",
];

fn read_names(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .map(|it| it.flatten().filter_map(|e| e.file_name().to_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

#[tauri::command]
/// Entry names of `path` and of every non-hidden sub-directory down to `depth`,
/// keyed by the path relative to `path` (the root is the empty key). Descent skips
/// hidden directories, `SWEEP_SKIP_DIRS` and whatever the `.gitignore` files met on
/// the way exclude. One round trip replaces the listing-per-directory sweep the
/// test runner detection made.
pub async fn list_dir_names_deep(path: String, depth: u32) -> std::collections::HashMap<String, Vec<String>> {
    let root = PathBuf::from(shellexpand::tilde(&path).into_owned());
    let mut out = std::collections::HashMap::new();
    let mut frontier = vec![(String::new(), root.clone(), Vec::<Arc<ignore::gitignore::Gitignore>>::new())];
    for _ in 0..=depth {
        let mut next = Vec::new();
        for (rel, dir, inherited) in frontier {
            let names = read_names(&dir);
            let mut matchers = inherited;
            if names.iter().any(|n| n == ".gitignore") {
                let mut builder = ignore::gitignore::GitignoreBuilder::new(&dir);
                builder.add(dir.join(".gitignore"));
                if let Ok(matcher) = builder.build() {
                    matchers.push(Arc::new(matcher));
                }
            }
            for name in &names {
                if name.starts_with('.') || SWEEP_SKIP_DIRS.contains(&name.as_str()) {
                    continue;
                }
                let child = dir.join(name);
                let ignored = matchers
                    .iter()
                    .any(|m| m.matched_path_or_any_parents(&child, true).is_ignore());
                if !ignored && child.is_dir() {
                    next.push((
                        if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") },
                        child,
                        matchers.clone(),
                    ));
                }
            }
            out.insert(rel, names);
        }
        frontier = next;
    }
    out
}

/// Past this, a file is not something the editor can usefully hold: the bytes cross
/// the IPC boundary as JSON and land in the webview heap whole. A stray build artifact
/// left untracked in a worktree would otherwise freeze the window on its own.
pub const MAX_TEXT_FILE_BYTES: u64 = 10 * 1024 * 1024;

#[tauri::command]
/// Last-modified time in milliseconds for each path; a path that is not a
/// readable file (missing, or a directory) simply has no entry.
pub async fn file_mtimes(paths: Vec<String>) -> Result<std::collections::HashMap<String, u64>, String> {
    let mut out = std::collections::HashMap::new();
    for path in paths {
        let expanded = shellexpand::tilde(&path).into_owned();
        let Ok(meta) = fs::metadata(&expanded) else { continue };
        if !meta.is_file() { continue }
        let Ok(modified) = meta.modified() else { continue };
        let Ok(dur) = modified.duration_since(std::time::UNIX_EPOCH) else { continue };
        out.insert(path, dur.as_millis() as u64);
    }
    Ok(out)
}

const PREVIEW_HEAD_BYTES: usize = 1024;

/// Size plus the first bytes as hex, enough for the frontend to sniff the type.
#[derive(Serialize)]
pub struct FilePreview {
    pub size: u64,
    #[serde(rename = "headHex")]
    pub head_hex: String,
}

#[tauri::command]
/// Size and the first kilobyte hex-encoded, for detecting a binary file's kind.
pub async fn read_file_preview(path: String) -> Result<FilePreview, String> {
    use std::io::Read;
    let expanded = shellexpand::tilde(&path).into_owned();
    let p = PathBuf::from(&expanded);
    let meta = fs::metadata(&p).map_err(|e| e.to_string())?;
    let mut head = vec![0u8; PREVIEW_HEAD_BYTES];
    let mut file = fs::File::open(&p).map_err(|e| e.to_string())?;
    let mut read = 0usize;
    while read < head.len() {
        match file.read(&mut head[read..]).map_err(|e| e.to_string())? {
            0 => break,
            n => read += n,
        }
    }
    let head_hex = head[..read].iter().map(|b| format!("{:02x}", b)).collect();
    Ok(FilePreview { size: meta.len(), head_hex })
}

const MAX_INLINE_PREVIEW_BYTES: u64 = 64 * 1024 * 1024;

#[tauri::command]
/// Whole file base64-encoded for inline display; refuses anything over 64 MB.
pub async fn read_file_base64(path: String) -> Result<String, String> {
    use base64::Engine;
    let expanded = shellexpand::tilde(&path).into_owned();
    let p = PathBuf::from(&expanded);
    let meta = fs::metadata(&p).map_err(|e| e.to_string())?;
    if meta.len() > MAX_INLINE_PREVIEW_BYTES {
        return Err(format!("File too large to inline: {} bytes", meta.len()));
    }
    let bytes = fs::read(&p).map_err(|e| e.to_string())?;
    Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
}

/// The version stamp of a file: modification time, size and inode, in the exact
/// shape the `cairn://` protocol puts in its ETag. Both sides must build it the
/// same way, or a file read through the protocol could never be written back.
/// `None` when the file does not exist.
///
/// The inode is part of it because the mtime alone is not enough to notice a
/// change. Its resolution is a property of the filesystem, not of the clock:
/// ext4 stores nanoseconds, but a FAT, exFAT or SMB mount - a worktree in a
/// synchronised folder, say - rounds to the second or worse. A formatter that
/// rewrites one character within that window leaves mtime and length untouched,
/// and the overwrite guard would wave the write through. Every tool that
/// rewrites through a temporary file and renames it lands on a new inode, which
/// catches exactly that case.
pub fn file_version(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Some(format!("\"{modified:x}-{:x}-{:x}\"", meta.len(), inode_of(&meta)))
}

/// The inode on unix, where the stamp gains from it. Windows has no cheap
/// equivalent in `Metadata`, so the stamp there stays mtime and size.
#[cfg(unix)]
fn inode_of(meta: &fs::Metadata) -> u64 {
    std::os::unix::fs::MetadataExt::ino(meta)
}

#[cfg(not(unix))]
fn inode_of(_meta: &fs::Metadata) -> u64 {
    0
}

/// Refusal of a write whose target moved since the caller last read it. `actual`
/// is what is on disk now, so the frontend can adopt it once the user has decided.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteConflict {
    pub kind: String,
    pub expected_version: Option<String>,
    pub actual_version: Option<String>,
}

/// What a write answers: the new version to remember, or the conflict that stopped it.
#[derive(Serialize)]
#[serde(rename_all = "camelCase", untagged)]
pub enum WriteOutcome {
    Written { version: Option<String> },
    Conflict(WriteConflict),
}

#[tauri::command]
/// Writes the file, creating missing parent directories.
///
/// `expected_version` is the stamp the caller believes the file still carries -
/// the one it got when it read the file, or from its own last write. When it does
/// not match what is on disk, the file changed underneath the editor and the write
/// is refused rather than silently overwriting someone else's work; the caller
/// then asks the user what to do. Passing `None` writes unconditionally, which is
/// what a brand new file and an explicit overwrite both want.
///
/// The check and the write happen here, in one command, so nothing can slip in
/// between them. Stat'ing from the frontend and writing in a second call would
/// leave exactly that window open.
pub async fn write_file(
    path: String,
    content: String,
    expected_version: Option<String>,
    check_only: Option<bool>,
) -> Result<WriteOutcome, String> {
    let expanded = shellexpand::tilde(&path).into_owned();
    let p = PathBuf::from(&expanded);
    if let Some(expected) = expected_version {
        let actual = file_version(&p);
        // A file that vanished is a conflict too: writing would resurrect something
        // the user may have deleted on purpose.
        if actual.as_deref() != Some(expected.as_str()) {
            return Ok(WriteOutcome::Conflict(WriteConflict {
                kind: "conflict".to_string(),
                expected_version: Some(expected),
                actual_version: actual,
            }));
        }
    }
    // `check_only` answers the version question without writing, for a caller that
    // must know whether the save can go through before it changes the document -
    // formatting on save, which would otherwise rewrite a buffer it then cannot
    // persist. It reports what a real write would have found, nothing more.
    if check_only == Some(true) {
        return Ok(WriteOutcome::Written { version: file_version(&p) });
    }
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::write(&p, content).map_err(|e| e.to_string())?;
    Ok(WriteOutcome::Written { version: file_version(&p) })
}

#[tauri::command]
/// Deletes a file, or a directory and its contents.
pub async fn delete_path(path: String) -> Result<(), String> {
    let expanded = shellexpand::tilde(&path).into_owned();
    let p = PathBuf::from(&expanded);
    if !p.exists() { return Err(format!("Path does not exist: {}", path)); }
    if p.is_dir() {
        fs::remove_dir_all(&p).map_err(|e| e.to_string())
    } else {
        fs::remove_file(&p).map_err(|e| e.to_string())
    }
}

/// True when both paths resolve to the same entry, as a case-only rename does on a
/// case-insensitive filesystem (macOS, Windows).
fn is_same_entry(a: &Path, b: &Path) -> bool {
    matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(x), Ok(y)) if x == y)
}

#[tauri::command]
/// Renames, refusing to overwrite an existing destination.
pub async fn rename_path(from: String, to: String) -> Result<(), String> {
    let from_expanded = shellexpand::tilde(&from).into_owned();
    let to_expanded = shellexpand::tilde(&to).into_owned();
    let from_p = PathBuf::from(&from_expanded);
    let to_p = PathBuf::from(&to_expanded);
    if !from_p.exists() { return Err(format!("Path does not exist: {}", from)); }
    if to_p.exists() && !is_same_entry(&from_p, &to_p) {
        return Err(format!("Destination already exists: {}", to));
    }
    if git_mv(&from_p, &to_p) {
        return Ok(());
    }
    fs::rename(&from_p, &to_p).map_err(|e| e.to_string())
}

/// Renames through `git mv` when `from` is tracked, so the index follows the new
/// name even where git ignores case. False means nothing was moved.
fn git_mv(from: &Path, to: &Path) -> bool {
    let Some(parent) = from.parent().filter(|p| p.is_dir()) else { return false };
    let is_tracked = child_env::command("git")
        .current_dir(parent)
        .args(["ls-files", "--error-unmatch", "--"])
        .arg(from)
        .output()
        .is_ok_and(|o| o.status.success());
    is_tracked
        && child_env::command("git")
            .current_dir(parent)
            .args(["mv", "--"])
            .arg(from)
            .arg(to)
            .output()
            .is_ok_and(|o| o.status.success())
}

#[tauri::command]
/// Creates an empty file or a directory; errors if the path is taken.
pub async fn create_file_or_dir(path: String, is_dir: bool) -> Result<(), String> {
    let expanded = shellexpand::tilde(&path).into_owned();
    let p = PathBuf::from(&expanded);
    if p.exists() { return Err(format!("Already exists: {}", path)); }
    if is_dir {
        fs::create_dir_all(&p).map_err(|e| e.to_string())
    } else {
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        fs::File::create(&p).map(|_| ()).map_err(|e| e.to_string())
    }
}

/// One match, with byte offsets of the match inside `text`.
#[derive(Serialize)]
pub struct SearchMatch {
    pub path: String,
    pub line: u32,
    pub col: u32,
    pub text: String,
    #[serde(rename = "matchStart")]
    pub match_start: u32,
    #[serde(rename = "matchEnd")]
    pub match_end: u32,
}

/// A file whose name matches the query, with UTF-16 offsets of the match inside
/// its name, the unit the frontend slices strings in.
#[derive(Serialize)]
pub struct NameMatch {
    pub path: String,
    #[serde(rename = "matchStart")]
    pub match_start: u32,
    #[serde(rename = "matchEnd")]
    pub match_end: u32,
}

/// What a search found: the files named after the query, then the lines holding it.
#[derive(Serialize, Default)]
pub struct SearchResults {
    pub names: Vec<NameMatch>,
    pub matches: Vec<SearchMatch>,
}

fn match_name<M: Matcher>(matcher: &M, rel: &str) -> Option<NameMatch> {
    let name = rel.rsplit(['/', '\\']).next().unwrap_or(rel);
    let m = matcher.find(name.as_bytes()).ok().flatten().filter(|m| m.end() > m.start())?;
    let utf16 = |end: usize| name[..end].encode_utf16().count() as u32;
    Some(NameMatch { path: rel.to_string(), match_start: utf16(m.start()), match_end: utf16(m.end()) })
}

/// Collects every match on a line, sharing the global result cap across walker threads.
struct MatchSink<'a, M: Matcher> {
    matcher: &'a M,
    rel: &'a str,
    results: &'a mut Vec<SearchMatch>,
    count: &'a AtomicUsize,
}

/// Merges a walker thread's buffer into the shared list when the thread ends,
/// whichever way it ends - the walk running out of entries, or the cap quitting it.
struct ThreadResults {
    local: SearchResults,
    collected: Arc<Mutex<SearchResults>>,
}

impl Drop for ThreadResults {
    fn drop(&mut self) {
        if self.local.names.is_empty() && self.local.matches.is_empty() {
            return;
        }
        if let Ok(mut all) = self.collected.lock() {
            all.names.append(&mut self.local.names);
            all.matches.append(&mut self.local.matches);
        }
    }
}

impl<'a, M: Matcher> Sink for MatchSink<'a, M> {
    type Error = std::io::Error;

    fn matched(&mut self, _searcher: &grep_searcher::Searcher, mat: &SinkMatch) -> Result<bool, std::io::Error> {
        let line_num = mat.line_number().unwrap_or(0) as u32;
        let bytes = mat.bytes();
        let end = bytes.iter().rposition(|&b| b != b'\n' && b != b'\r').map_or(0, |i| i + 1);
        let line_bytes = &bytes[..end];
        let line_text = String::from_utf8_lossy(line_bytes).into_owned();

        let mut start = 0usize;
        while start <= line_bytes.len() {
            match self.matcher.find_at(line_bytes, start) {
                Ok(Some(m)) => {
                    if self.count.fetch_add(1, Ordering::Relaxed) >= SEARCH_RESULT_CAP {
                        return Ok(false);
                    }
                    self.results.push(SearchMatch {
                        path: self.rel.to_string(),
                        line: line_num,
                        col: (m.start() + 1) as u32,
                        text: line_text.clone(),
                        match_start: m.start() as u32,
                        match_end: m.end() as u32,
                    });
                    start = if m.end() > m.start() { m.end() } else { m.end() + 1 };
                }
                _ => break,
            }
        }
        Ok(self.count.load(Ordering::Relaxed) < SEARCH_RESULT_CAP)
    }
}

#[tauri::command]
/// File name and content search across the tree, run on a blocking thread.
/// `include_glob` and `exclude_glob` are comma-separated; name and line hits share
/// a cap of 2000 and are sorted by path and position.
pub async fn search_in_files(
    root: String,
    query: String,
    case_sensitive: bool,
    is_regex: bool,
    include_glob: String,
    exclude_glob: String,
) -> Result<SearchResults, String> {
    tauri::async_runtime::spawn_blocking(move || {
        if query.trim().is_empty() { return Ok(SearchResults::default()); }
        let expanded = shellexpand::tilde(&root).into_owned();
        let root_path = PathBuf::from(&expanded);

        let pattern = if is_regex { query.clone() } else { regex::escape(&query) };
        let matcher = Arc::new(
            RegexMatcherBuilder::new()
                .case_insensitive(!case_sensitive)
                .build(&pattern)
                .map_err(|e| format!("Invalid regex: {}", e))?,
        );

        let mut override_builder = OverrideBuilder::new(&root_path);
        for inc in include_glob.split(',') {
            let inc = inc.trim();
            if !inc.is_empty() {
                override_builder.add(inc).map_err(|e| e.to_string())?;
            }
        }
        for exc in exclude_glob.split(',') {
            let exc = exc.trim();
            if !exc.is_empty() {
                override_builder.add(&format!("!{}", exc)).map_err(|e| e.to_string())?;
                override_builder.add(&format!("!**/{}/**", exc)).map_err(|e| e.to_string())?;
            }
        }
        let overrides = override_builder.build().map_err(|e| e.to_string())?;

        // Each walker thread fills its own buffer and merges once at the end: a
        // shared Mutex locked per match had every thread contending on a hot
        // search, which cost more than the walk itself.
        let collected: Arc<Mutex<SearchResults>> = Arc::new(Mutex::new(SearchResults::default()));
        let count = Arc::new(AtomicUsize::new(0));

        WalkBuilder::new(&root_path)
            .overrides(overrides)
            .build_parallel()
            .run(|| {
                let matcher = Arc::clone(&matcher);
                let collected = Arc::clone(&collected);
                let count = Arc::clone(&count);
                let root_path = root_path.clone();
                let mut buffer = ThreadResults { local: SearchResults::default(), collected };
                // Built once per thread rather than once per file.
                let mut searcher = SearcherBuilder::new()
                    .binary_detection(BinaryDetection::quit(0))
                    .line_number(true)
                    .build();
                Box::new(move |entry| {
                    use ignore::WalkState;
                    if count.load(Ordering::Relaxed) >= SEARCH_RESULT_CAP {
                        return WalkState::Quit;
                    }
                    let entry = match entry { Ok(e) => e, Err(_) => return WalkState::Continue };
                    if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                        return WalkState::Continue;
                    }
                    let path = entry.path();
                    let rel = path.strip_prefix(&root_path).unwrap_or(path).to_string_lossy().into_owned();
                    if let Some(hit) = match_name(matcher.as_ref(), &rel) {
                        if count.fetch_add(1, Ordering::Relaxed) >= SEARCH_RESULT_CAP {
                            return WalkState::Quit;
                        }
                        buffer.local.names.push(hit);
                    }
                    let sink = MatchSink { matcher: matcher.as_ref(), rel: &rel, results: &mut buffer.local.matches, count: &count };
                    let _ = searcher.search_path(matcher.as_ref(), path, sink);
                    if count.load(Ordering::Relaxed) >= SEARCH_RESULT_CAP {
                        WalkState::Quit
                    } else {
                        WalkState::Continue
                    }
                })
            });

        let mut results = Arc::try_unwrap(collected)
            .map(|m| m.into_inner().unwrap())
            .unwrap_or_default();
        results.names.sort_by(|a, b| a.path.cmp(&b.path));
        results.matches.sort_by(|a, b| a.path.cmp(&b.path).then(a.line.cmp(&b.line)).then(a.col.cmp(&b.col)));
        results.matches.truncate(SEARCH_RESULT_CAP.saturating_sub(results.names.len()));
        Ok(results)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod write_conflict_tests {
    use super::*;

    fn temp() -> PathBuf {
        static N: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "cairn-write-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[tokio::test]
    async fn writes_and_reports_the_new_version_when_nothing_moved() {
        let dir = temp();
        let file = dir.join("a.txt");
        fs::write(&file, "one").unwrap();
        let before = file_version(&file).unwrap();

        let out = write_file(file.to_string_lossy().into(), "two".into(), Some(before), None)
            .await
            .unwrap();
        match out {
            WriteOutcome::Written { version } => assert!(version.is_some()),
            WriteOutcome::Conflict(_) => panic!("an untouched file must not conflict"),
        }
        assert_eq!(fs::read_to_string(&file).unwrap(), "two");
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn refuses_to_write_over_a_file_that_moved() {
        let dir = temp();
        let file = dir.join("a.txt");
        fs::write(&file, "one").unwrap();
        let stale = file_version(&file).unwrap();
        // Rewriting from outside is what an agent or another editor would do.
        std::thread::sleep(std::time::Duration::from_millis(10));
        fs::write(&file, "someone else's work").unwrap();

        let out = write_file(file.to_string_lossy().into(), "mine".into(), Some(stale.clone()), None)
            .await
            .unwrap();
        match out {
            WriteOutcome::Conflict(c) => {
                assert_eq!(c.expected_version, Some(stale));
                assert!(c.actual_version.is_some());
            }
            WriteOutcome::Written { .. } => panic!("a moved file must not be overwritten"),
        }
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "someone else's work",
            "the disk version must survive"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_deleted_file_is_a_conflict_rather_than_a_resurrection() {
        let dir = temp();
        let file = dir.join("gone.txt");

        let out = write_file(file.to_string_lossy().into(), "back".into(), Some("\"1-2\"".into()), None)
            .await
            .unwrap();
        match out {
            WriteOutcome::Conflict(c) => assert_eq!(c.actual_version, None),
            WriteOutcome::Written { .. } => panic!("a vanished file must not be silently recreated"),
        }
        assert!(!file.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn no_expected_version_writes_unconditionally() {
        let dir = temp();
        let file = dir.join("new.txt");

        let out = write_file(file.to_string_lossy().into(), "fresh".into(), None, None).await.unwrap();
        assert!(matches!(out, WriteOutcome::Written { .. }));
        assert_eq!(fs::read_to_string(&file).unwrap(), "fresh");
        let _ = fs::remove_dir_all(&dir);
    }

    /// The frontend tells the two apart by the presence of `kind`, so the shapes
    /// must not drift into each other.
    #[test]
    fn the_two_outcomes_serialize_to_distinguishable_shapes() {
        let written =
            serde_json::to_value(WriteOutcome::Written { version: Some("v".into()) }).unwrap();
        assert_eq!(written["version"], "v");
        assert!(written.get("kind").is_none());

        let conflict = serde_json::to_value(WriteOutcome::Conflict(WriteConflict {
            kind: "conflict".into(),
            expected_version: Some("a".into()),
            actual_version: Some("b".into()),
        }))
        .unwrap();
        assert_eq!(conflict["kind"], "conflict");
        assert_eq!(conflict["actualVersion"], "b");
    }

    #[tokio::test]
    async fn check_only_reports_the_verdict_without_touching_the_file() {
        let dir = temp();
        let file = dir.join("a.txt");
        fs::write(&file, "one").unwrap();
        let good = file_version(&file).unwrap();

        let ok = write_file(file.to_string_lossy().into(), "ignored".into(), Some(good), Some(true))
            .await
            .unwrap();
        assert!(matches!(ok, WriteOutcome::Written { .. }));
        assert_eq!(fs::read_to_string(&file).unwrap(), "one", "a check must not write");

        let bad = write_file(
            file.to_string_lossy().into(),
            "ignored".into(),
            Some("\"0-0\"".into()),
            Some(true),
        )
        .await
        .unwrap();
        assert!(matches!(bad, WriteOutcome::Conflict(_)));
        assert_eq!(fs::read_to_string(&file).unwrap(), "one");
        let _ = fs::remove_dir_all(&dir);
    }

    /// The frontend reads a file through the `cairn://` protocol and hands its
    /// ETag straight back as the expected version. If the two formulas ever drift
    /// apart, every save would look like a conflict - or worse, none would.
    #[test]
    fn the_version_matches_the_etag_the_protocol_serves() {
        let dir = temp();
        let file = dir.join("a.txt");
        fs::write(&file, "hello").unwrap();

        let request = tauri::http::Request::builder()
            .uri(format!("cairn://localhost/{}", file.to_string_lossy().replace('/', "%2F")))
            .body(Vec::new())
            .unwrap();
        let response = crate::commands::file_protocol::respond(&request);
        let served = response
            .headers()
            .get(tauri::http::header::ETAG)
            .unwrap()
            .to_str()
            .unwrap();

        assert_eq!(file_version(&file).as_deref(), Some(served));
        let _ = fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    /// A throwaway directory tree, torn down with the guard.
    struct TempTree {
        path: PathBuf,
    }

    impl TempTree {
        fn new() -> Self {
            static COUNTER: AtomicU32 = AtomicU32::new(0);
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir()
                .join(format!("cairn-files-test-{}-{}", std::process::id(), n));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            TempTree { path }
        }

        fn write(&self, rel: &str, content: &str) {
            let full = self.path.join(rel);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(full, content).unwrap();
        }

        fn mkdir(&self, rel: &str) {
            fs::create_dir_all(self.path.join(rel)).unwrap();
        }
    }

    impl Drop for TempTree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn mtimes_answer_files_only() {
        let tree = TempTree::new();
        tree.write("src/a.ts", "a");
        let file = tree.path.join("src/a.ts").to_string_lossy().into_owned();
        let dir = tree.path.join("src").to_string_lossy().into_owned();
        let missing = tree.path.join("nope.ts").to_string_lossy().into_owned();
        let out = tauri::async_runtime::block_on(file_mtimes(vec![file.clone(), dir, missing])).unwrap();
        assert_eq!(out.keys().collect::<Vec<_>>(), vec![&file]);
    }

    fn names(nodes: &[FileNode]) -> Vec<&str> {
        nodes.iter().map(|n| n.name.as_str()).collect()
    }

    #[test]
    fn tree_sorts_directories_first_then_case_insensitively() {
        let tree = TempTree::new();
        tree.write("Zeta.txt", "z");
        tree.write("alpha.txt", "a");
        tree.mkdir("src");
        tree.write("src/main.rs", "fn main() {}");
        tree.mkdir("Docs");

        let nodes = build_gitignore_tree(&tree.path, true);
        assert_eq!(names(&nodes), vec!["Docs", "src", "alpha.txt", "Zeta.txt"]);
    }

    #[test]
    fn tree_nests_children_under_their_directory_with_relative_paths() {
        let tree = TempTree::new();
        tree.write("src/lib/deep.rs", "x");

        let nodes = build_gitignore_tree(&tree.path, true);
        let src = &nodes[0];
        assert_eq!(src.name, "src");
        assert!(src.is_dir);

        let lib = &src.children.as_ref().unwrap()[0];
        assert_eq!(lib.path, "src/lib");

        let deep = &lib.children.as_ref().unwrap()[0];
        assert_eq!(deep.path, "src/lib/deep.rs");
        assert!(!deep.is_dir);
        assert!(deep.children.is_none());
    }

    #[test]
    fn deep_listing_skips_gitignored_and_skip_dirs_but_lists_the_rest() {
        let tree = TempTree::new();
        tree.write(".gitignore", "generated/\n");
        tree.write("generated/package.json", "{}");
        tree.write("node_modules/x/package.json", "{}");
        tree.write("packages/app/package.json", "{}");
        tree.write("packages/app/src/deep/package.json", "{}");
        tree.write("Cargo.toml", "");

        let keys = |depth| {
            let mut k: Vec<String> =
                tauri::async_runtime::block_on(list_dir_names_deep(tree.path.to_string_lossy().into_owned(), depth))
                    .into_keys()
                    .collect();
            k.sort();
            k
        };
        assert_eq!(keys(2), vec!["", "packages", "packages/app"]);
        assert_eq!(keys(0), vec![""]);
    }

    #[test]
    fn tree_honours_gitignore_unless_show_ignored() {
        let tree = TempTree::new();
        // `ignore` only applies a .gitignore inside a repository.
        tree.mkdir(".git");
        tree.write(".gitignore", "ignored/\n");
        tree.write("ignored/secret.txt", "s");
        tree.write("kept.txt", "k");

        let hidden = build_gitignore_tree(&tree.path, false);
        assert!(!names(&hidden).contains(&"ignored"));
        assert!(names(&hidden).contains(&"kept.txt"));

        let shown = build_gitignore_tree(&tree.path, true);
        assert!(names(&shown).contains(&"ignored"));
    }

    #[test]
    fn tree_hides_a_directory_whose_content_is_wholly_ignored() {
        let tree = TempTree::new();
        tree.mkdir(".git");
        tree.write("out/.gitignore", "*\n");
        tree.write("out/build.bin", "b");
        tree.write("kept/a.txt", "a");
        tree.mkdir("empty");

        let hidden = build_gitignore_tree(&tree.path, false);
        assert_eq!(names(&hidden), vec!["empty", "kept"]);

        let shown = build_gitignore_tree(&tree.path, true);
        assert!(names(&shown).contains(&"out"));
    }

    #[test]
    fn tree_always_skips_the_git_directory() {
        let tree = TempTree::new();
        tree.write(".git/config", "[core]");
        tree.write("a.txt", "a");

        for show_ignored in [false, true] {
            let nodes = build_gitignore_tree(&tree.path, show_ignored);
            assert!(!names(&nodes).contains(&".git"));
        }
    }

    #[test]
    fn tree_of_an_empty_directory_is_empty() {
        let tree = TempTree::new();
        assert!(build_gitignore_tree(&tree.path, true).is_empty());
    }

    #[test]
    fn rename_accepts_a_case_only_change() {
        let tree = TempTree::new();
        tree.write("readme.md", "x");
        let from = tree.path.join("readme.md").to_string_lossy().into_owned();
        let to = tree.path.join("README.md").to_string_lossy().into_owned();

        tauri::async_runtime::block_on(rename_path(from, to)).unwrap();

        let entries: Vec<String> = fs::read_dir(&tree.path)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["README.md"]);
    }

    #[test]
    fn rename_of_a_tracked_file_updates_the_index_case() {
        let tree = TempTree::new();
        tree.write("readme.md", "x");
        let git = |args: &[&str]| {
            let out = child_env::command("git").current_dir(&tree.path).args(args).output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        git(&["init", "-q"]);
        git(&["add", "readme.md"]);
        let from = tree.path.join("readme.md").to_string_lossy().into_owned();
        let to = tree.path.join("README.MD").to_string_lossy().into_owned();

        tauri::async_runtime::block_on(rename_path(from, to)).unwrap();

        assert_eq!(git(&["ls-files"]).trim(), "README.MD");
    }

    #[test]
    fn rename_still_refuses_a_distinct_destination() {
        let tree = TempTree::new();
        tree.write("a.txt", "a");
        tree.write("b.txt", "b");
        let from = tree.path.join("a.txt").to_string_lossy().into_owned();
        let to = tree.path.join("b.txt").to_string_lossy().into_owned();

        assert!(tauri::async_runtime::block_on(rename_path(from, to)).is_err());
    }
}

#[cfg(test)]
mod search_tests {
    use super::*;

    fn tree(files: &[(&str, &str)]) -> PathBuf {
        static N: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "cairn-search-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&root);
        for (rel, content) in files {
            let path = root.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        root
    }

    async fn search(root: &Path, query: &str, case_sensitive: bool) -> SearchResults {
        search_in_files(root.to_string_lossy().into(), query.into(), case_sensitive, false, String::new(), String::new())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn finds_files_by_name_as_well_as_by_content() {
        let root = tree(&[
            ("src/SearchPanel.svelte", "<div></div>"),
            ("src/other.ts", "import SearchPanel from './x';"),
            ("docs/readme.md", "nothing here"),
        ]);

        let out = search(&root, "searchpanel", false).await;

        let names: Vec<_> = out.names.iter().map(|n| (n.path.as_str(), n.match_start, n.match_end)).collect();
        assert_eq!(names, [("src/SearchPanel.svelte", 0, 11)]);
        let lines: Vec<_> = out.matches.iter().map(|m| (m.path.as_str(), m.line)).collect();
        assert_eq!(lines, [("src/other.ts", 1)]);
        let _ = fs::remove_dir_all(root);
    }


    #[tokio::test]
    async fn name_offsets_count_utf16_units() {
        let root = tree(&[("été-notes.md", "")]);

        let out = search(&root, "notes", true).await;

        assert_eq!(out.names.len(), 1);
        assert_eq!((out.names[0].match_start, out.names[0].match_end), (4, 9));
        let _ = fs::remove_dir_all(root);
    }

}
