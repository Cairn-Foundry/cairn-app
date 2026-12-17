// Copyright (C) 2026 Benjamin Bonneton and the Cairn Foundry contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Git operations for the review, history and branch views. Everything shells out
//! to the `git` binary except a few reads served by `git2`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::{LazyLock, Mutex};
use git2::{Repository, BranchType};
use crate::child_env;
use crate::commands::git_error::GitError;
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

/// One line of a hunk.
#[derive(Serialize, Clone)]
pub struct DiffLine {
    pub kind: String, // "add" | "remove" | "context"
    pub content: String,
}

#[derive(Serialize, Clone)]
/// A hunk with its raw `@@` header.
pub struct GitDiffHunk {
    pub header: String,
    pub lines: Vec<DiffLine>,
}

#[derive(Serialize, Clone)]
/// Every hunk of one file in a diff.
pub struct GitFileDiff {
    #[serde(rename = "filePath")]
    pub file_path: String,
    pub hunks: Vec<GitDiffHunk>,
    /// Set when the file held more lines than `DIFF_MAX_LINES_PER_FILE` and the
    /// rest was dropped, so the view can say so rather than show a partial diff
    /// as if it were the whole change.
    #[serde(rename = "truncated", skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    /// Where the file came from when git detected a rename. A pure rename has no
    /// hunk at all, so without it the view showed an unexplained, empty change.
    #[serde(rename = "oldPath", skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
}

/// A commit as listed in the history view.
#[derive(Serialize)]
pub struct GitCommit {
    pub hash: String,
    #[serde(rename = "shortHash")]
    pub short_hash: String,
    pub author: String,
    pub date: String,
    pub message: String,
}

#[derive(Serialize)]
/// `user.name` / `user.email` as configured for the worktree.
pub struct GitIdentity {
    pub name: String,
    pub email: String,
}

#[derive(Serialize)]
/// Divergence from the upstream branch; all counts are zero when `has_upstream` is false.
pub struct RemoteStatus {
    #[serde(rename = "ahead")]
    pub ahead: usize,
    #[serde(rename = "behind")]
    pub behind: usize,
    #[serde(rename = "remote")]
    pub remote: String,
    #[serde(rename = "hasUpstream")]
    pub has_upstream: bool,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Resolves a leading `~` so paths coming from the frontend work as typed.
fn expand(path: &str) -> String {
    shellexpand::tilde(path).into_owned()
}

/// A `git` invocation rooted in the worktree, with the locale pinned to C.
fn git_cmd(worktree: &str) -> Command {
    let mut cmd = child_env::command("git");
    cmd.current_dir(worktree);
    // Paths are printed raw: quoted octal escapes ("caf\303\251.txt") would reach
    // `parse_diff` and the frontend as garbage file names.
    cmd.args(["-c", "core.quotepath=false"]);
    // Error classification matches git's English messages, so the locale is
    // pinned rather than inherited from the user's environment.
    cmd.env("LC_ALL", "C").env("LANG", "C");
    // Without it, every `status` and `diff` of the poll takes `index.lock` to
    // write back the stat info it refreshed - and any `git add` or `git commit`
    // landing meanwhile, ours or an agent's in a terminal, fails on the lock.
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    cmd
}

/// How long a write keeps trying while another process holds `index.lock`.
const INDEX_LOCK_RETRY_DELAYS_MS: &[u64] = &[50, 100, 200, 400, 800];

fn is_index_lock_busy(out: &std::process::Output) -> bool {
    let stderr = String::from_utf8_lossy(&out.stderr);
    stderr.contains("index.lock") && stderr.contains("File exists")
}

/// Runs a write that takes the index, trying again while `index.lock` is held:
/// another git process usually lets go within milliseconds. Only for commands
/// that take the lock before writing anything, so a retry never replays half
/// an operation. A lock left by a dead process still fails, after the last try.
fn output_retrying_index_lock(cmd: &mut Command) -> std::io::Result<std::process::Output> {
    let mut out = cmd.output()?;
    for delay in INDEX_LOCK_RETRY_DELAYS_MS {
        if out.status.success() || !is_index_lock_busy(&out) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(*delay));
        out = cmd.output()?;
    }
    Ok(out)
}

/// Runs the command and returns stdout, turning a non-zero exit into a classified `GitError`.
fn run(cmd: &mut Command) -> Result<String, GitError> {
    let output = cmd.output()?;
    if !output.status.success() {
        return Err(GitError::from_process(&output));
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

/// Unwraps a scoped thread join: the inner `Result` is the command's own, a
/// join failure means the thread panicked and has no git error to give.
fn join_result<T>(
    joined: Result<Result<T, GitError>, Box<dyn std::any::Any + Send>>,
) -> Result<T, GitError> {
    match joined {
        Ok(result) => result,
        Err(_) => Err(GitError::new("unknown", "git diff panicked")),
    }
}

/// Rejects a value starting with `-`, which git would otherwise read as an
/// option. Used for refs and for the file paths passed to `git rm`.
fn reject_option_like(name: &str) -> Result<(), GitError> {
    if name.starts_with('-') {
        return Err(GitError::new("invalid_ref", format!("Invalid git reference: {name}"))
            .with_context(name));
    }
    Ok(())
}

/// Parses unified diff text into per-file hunks. The path is taken from the `+++ b/`
/// line when present, so renames and quoted paths resolve to the destination.
/// Lines kept per file. The git view polls unstaged and staged diffs every few
/// seconds while it is open, and each one crosses the IPC boundary as JSON: a
/// worktree carrying a generated file, a lockfile or a vendored tree produces
/// megabytes nobody reads past the first screen of. Whatever sits beyond this
/// is dropped and the file is flagged truncated.
const DIFF_MAX_LINES_PER_FILE: usize = 20_000;

fn parse_diff(raw: &str) -> Vec<GitFileDiff> {
    let mut files: Vec<GitFileDiff> = Vec::new();
    let mut current_file: Option<GitFileDiff> = None;
    let mut current_hunk: Option<GitDiffHunk> = None;
    let mut lines_in_file: usize = 0;

    for line in raw.lines() {
        if line.starts_with("diff --git ") {
            lines_in_file = 0;
            // Flush previous hunk/file
            if let Some(hunk) = current_hunk.take()
                && let Some(ref mut f) = current_file {
                    f.hunks.push(hunk);
                }
            if let Some(f) = current_file.take() {
                files.push(f);
            }

            let path = line
                .split(" b/")
                .last()
                .unwrap_or("")
                .to_string();
            current_file =
                Some(GitFileDiff { file_path: path, hunks: Vec::new(), truncated: false, old_path: None });
        } else if line.starts_with("@@ ") {
            if let Some(hunk) = current_hunk.take()
                && let Some(ref mut f) = current_file {
                    f.hunks.push(hunk);
                }
            current_hunk = Some(GitDiffHunk {
                header: line.to_string(),
                lines: Vec::new(),
            });
        } else if current_hunk.is_none() {
            if let (Some(f), Some(path)) = (current_file.as_mut(), line.strip_prefix("+++ b/")) {
                // git ends the name with a tab when it contains a space.
                f.file_path = path.trim_end_matches('\t').to_string();
            } else if let (Some(f), Some(path)) = (current_file.as_mut(), line.strip_prefix("rename from ")) {
                f.old_path = Some(path.to_string());
            } else if let (Some(f), Some(path)) = (current_file.as_mut(), line.strip_prefix("rename to ")) {
                f.file_path = path.to_string();
            }
        } else if line.starts_with('\\') {
            // "\ No newline at end of file" marker inside a hunk: not a real line.
        } else if let Some(ref mut hunk) = current_hunk {
            if lines_in_file >= DIFF_MAX_LINES_PER_FILE {
                if let Some(ref mut f) = current_file {
                    f.truncated = true;
                }
                continue;
            }
            lines_in_file += 1;
            let kind = if line.starts_with('+') {
                "add"
            } else if line.starts_with('-') {
                "remove"
            } else {
                "context"
            };
            let content = if line.is_empty() { "" } else { &line[1..] };
            hunk.lines.push(DiffLine { kind: kind.to_string(), content: content.to_string() });
        }
    }

    // Flush last hunk/file
    if let Some(hunk) = current_hunk.take()
        && let Some(ref mut f) = current_file {
            f.hunks.push(hunk);
        }
    if let Some(f) = current_file.take() {
        files.push(f);
    }

    files
}

// ---------------------------------------------------------------------------
// Existing commands
// ---------------------------------------------------------------------------

#[tauri::command]
/// Local branch names.
pub async fn list_branches(project_path: String) -> Result<Vec<String>, GitError> {
    let expanded = expand(&project_path);
    let repo = Repository::open(&expanded)?;
    let branches = repo.branches(Some(BranchType::Local))?;
    let names = branches
        .filter_map(|b| b.ok())
        .filter_map(|(b, _)| b.name().ok().flatten().map(|n| n.to_string()))
        .collect();
    Ok(names)
}

/// Local and remote branch names, `origin/HEAD` excluded.
#[derive(Serialize)]
pub struct BranchList {
    pub local: Vec<String>,
    pub remote: Vec<String>,
}

#[tauri::command]
/// Local and remote branches, for pickers that offer a remote base.
pub async fn list_branches_detailed(project_path: String) -> Result<BranchList, GitError> {
    let expanded = expand(&project_path);
    let repo = Repository::open(&expanded)?;

    let local = repo
        .branches(Some(BranchType::Local))?
        .filter_map(|b| b.ok())
        .filter_map(|(b, _)| b.name().ok().flatten().map(|n| n.to_string()))
        .collect();

    let remote = repo
        .branches(Some(BranchType::Remote))?
        .filter_map(|b| b.ok())
        .filter_map(|(b, _)| b.name().ok().flatten().map(|n| n.to_string()))
        // `origin/HEAD` is a symbolic pointer, not a real base branch.
        .filter(|n| !n.ends_with("/HEAD"))
        .collect();

    Ok(BranchList { local, remote })
}

/// A candidate base branch for an existing branch, and why it was proposed.
#[derive(Serialize)]
pub struct BaseSuggestion {
    /// The branch name, as it would be stored on the instance.
    pub branch: String,
    /// `created` when the branch's reflog records it was created from it,
    /// `merge` when a merge commit names it, `fork` when only the fork point
    /// points at it. The caller shows the stronger one first.
    pub reason: String,
    /// Commits the branch carries since it forked from this candidate: the
    /// smaller, the closer the fork.
    pub distance: usize,
}

struct RankedBase {
    suggestion: BaseSuggestion,
    rank: u8,
    ahead: usize,
    tip: String,
    is_default: bool,
    is_demoted: bool,
    /// Layers of other candidates at the same distance built on top of it.
    layers_above: usize,
}

/// What to do with a candidate that contains the branch's tip and moved past it.
enum DescendantPolicy {
    /// The branch has nothing of its own: its base may simply have moved on.
    Keep,
    /// The branch has commits of its own, so a branch containing it merged it
    /// or is stacked on it.
    Drop,
    /// Git cannot tell a base that moved on from a branch stacked on this one.
    Demote,
}

/// Where a branch was created, as its oldest reflog entry records it
/// (`branch: Created from origin/develop`). A reflog that expired or started
/// with a clone has no such entry.
struct BranchCreation {
    /// The commit the branch pointed at when it was created.
    commit: String,
    /// The branch it was created from, when the reflog names one.
    from: Option<String>,
}

fn strip_ref_prefix(name: &str) -> &str {
    ["refs/heads/", "refs/remotes/", "heads/", "remotes/"]
        .iter()
        .find_map(|p| name.strip_prefix(p))
        .unwrap_or(name)
}

fn is_object_id(name: &str) -> bool {
    matches!(name.len(), 40 | 64) && name.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A reflog line read with `--format=%H %gd %gs --date=unix`: the commit, the
/// time of the entry and its subject.
fn parse_reflog_line(line: &str) -> Option<(&str, i64, &str)> {
    let (commit, rest) = line.trim().split_once(' ')?;
    let (selector, subject) = rest.split_once(' ')?;
    let time = selector.rsplit_once("@{")?.1.strip_suffix('}')?.parse().ok()?;
    Some((commit, time, subject))
}

fn branch_creation(path: &str, branch: &str) -> Option<BranchCreation> {
    let log = run(git_cmd(path).args([
        "reflog", "show", "--date=unix", "--format=%H %gd %gs",
        &format!("refs/heads/{branch}"), "--",
    ]))
    .ok()?;
    let (commit, time, subject) = parse_reflog_line(log.lines().last()?)?;
    let from = strip_ref_prefix(subject.strip_prefix("branch: Created from ")?.trim());
    // libgit2 (and so Cairn adopting a remote branch) records the commit id
    // instead of the ref: the creation commit may be the branch's own remote
    // copy, which says nothing about commits of its own.
    if is_object_id(from) {
        return None;
    }
    let from = match from {
        "" => None,
        "HEAD" => created_from_head(path, branch, commit, time),
        named => Some(named.to_string()),
    };
    Some(BranchCreation { commit: commit.to_string(), from })
}

/// `git checkout -b` and `git switch -c` record `Created from HEAD`; the branch
/// HEAD was on is in the HEAD reflog of the worktree it happened in, as the
/// `checkout: moving from <base> to <branch>` written with the creation entry.
/// A later checkout of the branch before its first commit has the same shape,
/// so the entry must also share the creation time.
fn created_from_head(path: &str, branch: &str, commit: &str, created_at: i64) -> Option<String> {
    let worktrees = run(git_cmd(path).args(["worktree", "list", "--porcelain"])).ok()?;
    let suffix = format!(" to {branch}");
    worktrees
        .lines()
        .filter_map(|l| l.strip_prefix("worktree "))
        .find_map(|worktree| {
            let log = run(git_cmd(worktree).args([
                "reflog", "show", "--date=unix", "--format=%H %gd %gs", "HEAD", "--",
            ]))
            .ok()?;
            log.lines()
                .rev()
                .filter_map(parse_reflog_line)
                // Both entries are written by one command, a second apart at most.
                .filter(|(sha, time, _)| *sha == commit && (0..=1).contains(&(time - created_at)))
                .find_map(|(_, _, s)| s.strip_prefix("checkout: moving from ")?.strip_suffix(&suffix))
                .map(|from| strip_ref_prefix(from.trim()).to_string())
        })
        .filter(|from| !from.is_empty() && from != branch)
}

/// How many layers of other candidates of the same rank and distance are
/// built on each candidate: `merge-base --independent` gives the tips no other
/// tip reaches, which are peeled off until one tip is left.
fn mark_layers_above(path: &str, bases: &mut [RankedBase]) {
    let mut groups: HashMap<(bool, u8, usize), Vec<usize>> = HashMap::new();
    for (i, b) in bases.iter().enumerate() {
        groups.entry((b.is_demoted, b.rank, b.suggestion.distance)).or_default().push(i);
    }
    for members in groups.values() {
        let mut layers: HashMap<String, usize> = HashMap::new();
        let mut remaining: HashSet<String> = members.iter().map(|&i| bases[i].tip.clone()).collect();
        while remaining.len() > 1 {
            let Ok(out) = run(git_cmd(path).args(["merge-base", "--independent"]).args(&remaining))
            else {
                break;
            };
            let independent: HashSet<&str> = out.lines().map(str::trim).collect();
            remaining.retain(|tip| !independent.contains(tip.as_str()));
            for tip in &remaining {
                *layers.entry(tip.clone()).or_default() += 1;
            }
        }
        for &i in members {
            bases[i].layers_above = layers.get(&bases[i].tip).copied().unwrap_or(0);
        }
    }
}

/// Candidate bases for `branch`, best first.
///
/// Git does not record where a branch was cut from, so this is mostly
/// inference: the caller offers the result as a prefill the user can overrule,
/// and must not store it silently. Three signals are used, strongest first -
/// the branch's own reflog creation entry, a `Merge branch 'x'` commit on the
/// branch, and the fork point.
#[tauri::command]
pub async fn suggest_base_branches(
    project_path: String,
    branch: String,
) -> Result<Vec<BaseSuggestion>, GitError> {
    reject_option_like(&branch)?;
    let expanded = expand(&project_path);

    let remotes: Vec<String> = run(git_cmd(&expanded).args(["remote"]))
        .unwrap_or_default()
        .lines()
        .map(|r| r.trim().to_string())
        .filter(|r| !r.is_empty())
        .collect();

    let local_name = remotes
        .iter()
        .find_map(|r| branch.strip_prefix(&format!("{r}/")))
        .unwrap_or(&branch)
        .to_string();
    // Adopting a remote branch whose local copy exists takes the local one,
    // whose reflog also knows where it was created.
    let branch = if local_name != branch
        && run(git_cmd(&expanded).args([
            "rev-parse", "--verify", "--quiet", &format!("refs/heads/{local_name}"),
        ]))
        .is_ok()
    {
        local_name.clone()
    } else {
        branch
    };

    let merged: Vec<String> = run(git_cmd(&expanded).args([
        "log", "--merges", "--pretty=%s", "-n", "50", &branch,
    ]))
    .unwrap_or_default()
    .lines()
    .filter_map(|line| {
        let rest = line.strip_prefix("Merge branch '")?;
        let name = rest.split('\'').next()?;
        (!name.is_empty() && name != branch).then(|| name.to_string())
    })
    .collect();

    let is_own_copy = |candidate: &str| {
        candidate == branch
            || candidate == local_name
            || remotes.iter().any(|r| candidate == format!("{r}/{local_name}"))
    };

    let creation = branch_creation(&expanded, &branch);
    let created_from = creation.as_ref().and_then(|c| c.from.clone());

    let defaults: Vec<String> = run(git_cmd(&expanded).args([
        "for-each-ref", "--format=%(symref:short)", "refs/remotes",
    ]))
    .unwrap_or_default()
    .lines()
    .map(|l| l.trim().to_string())
    .filter(|l| !l.is_empty())
    .collect();

    // The reflog tells outright whether the branch carries commits of its own.
    // A branch checked out from its own remote copy was created at that copy's
    // tip, so its reflog cannot tell; without one, a tip on a remote's default
    // branch has nothing of its own, and a tip on no remote branch has. Another
    // remote branch containing it is either its base moving on or a branch
    // stacked on it, which git cannot tell apart: such candidates are kept but
    // ranked last. Without any remote default branch they are simply kept.
    let descendants = match creation
        .as_ref()
        .filter(|c| !c.from.as_deref().is_some_and(|from| is_own_copy(from)))
    {
        Some(c) => {
            let has_own_commits = run(git_cmd(&expanded).args([
                "rev-list", "--count", &format!("{}..{branch}", c.commit),
            ]))
            .is_ok_and(|n| n.trim() != "0");
            if has_own_commits { DescendantPolicy::Drop } else { DescendantPolicy::Keep }
        }
        None => match run(git_cmd(&expanded).args([
            "for-each-ref", "--format=%(refname:short)", "--contains", &branch, "refs/remotes",
        ])) {
            Ok(out) => {
                let containing: Vec<&str> = out
                    .lines()
                    .map(str::trim)
                    .filter(|r| !r.is_empty() && !r.ends_with("/HEAD") && !is_own_copy(r))
                    .collect();
                if containing.is_empty() {
                    DescendantPolicy::Drop
                } else if defaults.is_empty() || containing.iter().any(|r| defaults.iter().any(|d| d == r)) {
                    DescendantPolicy::Keep
                } else {
                    DescendantPolicy::Demote
                }
            }
            Err(_) => DescendantPolicy::Keep,
        },
    };

    let candidates = run(git_cmd(&expanded).args([
        "for-each-ref", "--format=%(objectname) %(refname:short)",
        "refs/heads", "refs/remotes",
    ]))
    .unwrap_or_default();

    let mut out: Vec<RankedBase> = Vec::new();
    for line in candidates.lines() {
        let Some((tip, candidate)) = line.trim().split_once(' ') else { continue };
        // A bare remote name (`origin`) is the remote's own HEAD alias.
        if candidate.is_empty()
            || candidate.ends_with("/HEAD")
            || !candidate.contains('/') && remotes.iter().any(|r| r == candidate)
            || is_own_copy(candidate)
        {
            continue;
        }
        // An unrelated line shares no history worth calling a base.
        if run(git_cmd(&expanded).args(["merge-base", candidate, &branch]))
            .map(|mb| mb.trim().is_empty())
            .unwrap_or(true)
        {
            continue;
        }
        let Ok(counts) = run(git_cmd(&expanded).args([
            "rev-list", "--left-right", "--count", &format!("{candidate}...{branch}"),
        ])) else {
            continue;
        };
        let mut counts = counts.split_whitespace().map(|n| n.parse::<usize>());
        let (Some(Ok(ahead)), Some(Ok(distance))) = (counts.next(), counts.next()) else {
            continue;
        };
        let is_created = created_from.as_deref() == Some(candidate);
        // A branch that merged this one, or is stacked on it, is a descendant.
        let is_descendant = distance == 0 && ahead > 0 && !is_created;
        if is_descendant && matches!(descendants, DescendantPolicy::Drop) {
            continue;
        }
        let short = candidate.trim_start_matches("origin/");
        let (reason, rank) = if is_created {
            ("created", 0)
        } else if merged.iter().any(|m| m == short || m == candidate) {
            ("merge", 1)
        } else {
            ("fork", 2)
        };
        out.push(RankedBase {
            suggestion: BaseSuggestion {
                branch: candidate.to_string(),
                reason: reason.to_string(),
                distance,
            },
            rank,
            ahead,
            tip: tip.to_string(),
            is_default: defaults.iter().any(|d| d == candidate),
            is_demoted: is_descendant && matches!(descendants, DescendantPolicy::Demote),
            layers_above: 0,
        });
    }
    mark_layers_above(&expanded, &mut out);

    out.sort_by(|a, b| {
        a.is_demoted
            .cmp(&b.is_demoted)
            .then(a.rank.cmp(&b.rank))
            .then(a.suggestion.distance.cmp(&b.suggestion.distance))
            .then(b.is_default.cmp(&a.is_default))
            // At equal distance every candidate shares the fork point. A sibling
            // cut later, or an integration branch, carries the base's commits
            // on top of its own, so the line others are built on comes first;
            // otherwise the one that moved on most, not a sibling cut beside it.
            .then(b.layers_above.cmp(&a.layers_above))
            .then(b.ahead.cmp(&a.ahead))
    });
    Ok(out.into_iter().take(5).map(|r| r.suggestion).collect())
}

/// Paths already proven to be worktree roots. The status poll revalidates on every
/// tick a property that only changes when the worktree is created or removed, and
/// each check costs a git process plus two canonicalisations. Only the positive is
/// cached: a path becomes a root when its instance is created, so caching a "no"
/// would leave that instance without git for the rest of the session. A root that
/// is later removed fails its `is_dir` guard here.
static REPO_ROOTS: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

/// True only when the path is itself a worktree root, not merely nested in a parent repository.
fn is_repo_root(expanded: &str) -> Result<bool, GitError> {
    if !Path::new(expanded).is_dir() {
        forget_repo_root(expanded);
        return Ok(false);
    }

    if REPO_ROOTS
        .lock()
        .is_ok_and(|roots| roots.contains(expanded))
    {
        return Ok(true);
    }

    let output = git_cmd(expanded)
        .args(["rev-parse", "--show-toplevel"])
        .output()?;

    if !output.status.success() {
        return Ok(false);
    }

    let toplevel = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if toplevel.is_empty() {
        return Ok(false);
    }

    // The path is a repository only when it is the repo/worktree root itself,
    // not merely nested inside a parent repository (git walks up by default).
    let is_root = match (fs::canonicalize(expanded), fs::canonicalize(&toplevel)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    if is_root
        && let Ok(mut roots) = REPO_ROOTS.lock()
    {
        roots.insert(expanded.to_string());
    }
    Ok(is_root)
}

/// Drops a path from the proven-roots set, so a worktree that goes away is rechecked.
fn forget_repo_root(expanded: &str) {
    if let Ok(mut roots) = REPO_ROOTS.lock() {
        roots.remove(expanded);
    }
}

#[tauri::command]
/// Drops every proven root belonging to a removed project: its own repository
/// and the worktrees the app cut from it.
///
/// The set is otherwise append-only: a path that stopped being a worktree is
/// only rechecked when something asks about it again, and nothing asks about a
/// project that is gone, so its entries would sit there for the rest of the
/// session. The repository path is passed in because `projects.json` no longer
/// holds it by the time the teardown runs.
pub fn git_forget_repo_roots(project_id: String, project_path: String) -> Result<(), GitError> {
    let mut prefixes: Vec<String> = Vec::new();
    // An empty path expands to a prefix every root starts with: the project is
    // unknown, not "all of them".
    if !project_path.trim().is_empty() {
        prefixes.push(expand(&project_path));
    }
    if let Ok(dir) = crate::storage::worktrees_dir(&project_id) {
        prefixes.push(dir.to_string_lossy().into_owned());
    }
    if let Ok(mut roots) = REPO_ROOTS.lock() {
        roots.retain(|root| !belongs_to(root, &prefixes));
    }
    Ok(())
}

/// Whether a proven root sits at, or under, one of the removed project's paths.
/// The comparison is on path boundaries: `/repos/cairn-legacy` is a different
/// project from `/repos/cairn`, and a plain `starts_with` would take it down too.
fn belongs_to(root: &str, prefixes: &[String]) -> bool {
    prefixes.iter().any(|prefix| {
        let trimmed = prefix.trim_end_matches('/');
        root == trimmed || root.starts_with(&format!("{trimmed}/"))
    })
}

#[tauri::command]
/// Whether the path is a worktree root.
pub async fn is_git_repo(worktree_path: String) -> Result<bool, GitError> {
    is_repo_root(&expand(&worktree_path))
}

/// Reads `status --porcelain -u` once. Both the category map and the changed
/// paths derive from this single output, so a caller wanting both pays for one
/// git process instead of two.
fn read_porcelain(worktree_path: &str) -> Result<Option<String>, GitError> {
    let expanded = expand(worktree_path);
    let output = git_cmd(&expanded)
        .args(["status", "--porcelain", "-u"])
        .output()?;

    if !output.status.success() {
        return Ok(None);
    }

    Ok(Some(String::from_utf8_lossy(&output.stdout).into_owned()))
}

/// Maps porcelain lines to one category per file (untracked, deleted, conflicted,
/// staged-*, modified). Renames are reported under their destination path.
fn parse_status(text: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();

    for line in text.lines() {
        if line.len() < 4 { continue; }
        let x = line.chars().next().unwrap_or(' ');
        let y = line.chars().nth(1).unwrap_or(' ');
        let path = line[3..].trim_end().to_string();
        let file_path = if path.contains(" -> ") {
            path.split(" -> ").last().unwrap_or(&path).to_string()
        } else {
            path
        };

        let is_conflict = x == 'U'
            || y == 'U'
            || (x == 'A' && y == 'A')
            || (x == 'D' && y == 'D');

        let category = if is_conflict {
            "conflicted"
        } else if x == '?' && y == '?' {
            "untracked"
        } else if y == 'D' {
            "deleted"
        } else if y != ' ' {
            "modified"
        } else if x != ' ' && x != '?' {
            match x {
                'A' => "staged-added",
                'D' => "staged-deleted",
                'R' => "staged-renamed",
                'C' => "staged-copied",
                _   => "staged-modified",
            }
        } else {
            "modified"
        };

        map.insert(file_path, category.to_string());
    }

    map
}

#[tauri::command]
/// Porcelain status mapped to one category per file.
pub async fn git_status(worktree_path: String) -> Result<HashMap<String, String>, GitError> {
    Ok(read_porcelain(&worktree_path)?
        .map(|text| parse_status(&text))
        .unwrap_or_default())
}

/// Which paths have staged and unstaged changes, without any diff content.
#[derive(Serialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct GitChangedPaths {
    pub staged: Vec<String>,
    pub unstaged: Vec<String>,
    /// The index column of each staged path (`A`, `M`, `D`, `R`, `C`...).
    pub staged_codes: HashMap<String, String>,
    /// Staged renames and copies, destination to source.
    pub renames: HashMap<String, String>,
}

/// The paths behind the change badges. `parse_status` collapses the index and the
/// worktree column into one category, so a file that is both staged and
/// modified would be counted once; this keeps the two columns apart while
/// staying far cheaper than reading both full diffs.
fn parse_changed_paths(text: &str) -> GitChangedPaths {
    let mut changed = GitChangedPaths::default();

    for line in text.lines() {
        if line.len() < 4 { continue; }
        let x = line.chars().next().unwrap_or(' ');
        let y = line.chars().nth(1).unwrap_or(' ');
        let path = line[3..].trim_end();
        let file_path = path.split(" -> ").last().unwrap_or(path).to_string();

        if x == '?' && y == '?' {
            changed.unstaged.push(file_path);
            continue;
        }
        if x != ' ' {
            if let Some((source, _)) = path.split_once(" -> ")
                && matches!(x, 'R' | 'C')
            {
                changed.renames.insert(file_path.clone(), source.to_string());
            }
            changed.staged_codes.insert(file_path.clone(), x.to_string());
            changed.staged.push(file_path.clone());
        }
        if y != ' ' {
            changed.unstaged.push(file_path);
        }
    }

    changed
}

#[tauri::command]
/// The paths behind the change badges, on their own.
pub async fn git_changed_paths(worktree_path: String) -> Result<GitChangedPaths, GitError> {
    Ok(read_porcelain(&worktree_path)?
        .map(|text| parse_changed_paths(&text))
        .unwrap_or_default())
}

/// Everything the status poll needs, from a single `status --porcelain -u`.
#[derive(Serialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct GitStatusFull {
    pub is_git_repo: bool,
    pub status: HashMap<String, String>,
    pub changed_paths: GitChangedPaths,
}

#[tauri::command]
/// Status, changed paths and the repository check in one call. The poll runs
/// every few seconds and used to spawn three git processes for this, two of them
/// running the very same porcelain command.
pub async fn git_status_full(worktree_path: String) -> Result<GitStatusFull, GitError> {
    if !is_repo_root(&expand(&worktree_path))? {
        return Ok(GitStatusFull::default());
    }

    let Some(text) = read_porcelain(&worktree_path)? else {
        return Ok(GitStatusFull { is_git_repo: true, ..Default::default() });
    };

    Ok(GitStatusFull {
        is_git_repo: true,
        status: parse_status(&text),
        changed_paths: parse_changed_paths(&text),
    })
}

/// Everything the status poll needs, in one round trip. Branch and upstream
/// counts come from git2 without a process; the status itself still goes
/// through porcelain so its codes stay exactly what parse_status expects.
/// `version` hashes the content: a caller passing the version it already
/// holds gets `None` back when nothing changed, and parses nothing.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitSnapshot {
    pub version:         String,
    /// The commit HEAD points at. Part of the version, so a commit made outside
    /// the app is seen even when it leaves the status as it was.
    pub head:            String,
    pub status:          GitStatusFull,
    pub current_branch:  String,
    pub remote_status:   RemoteStatus,
    pub operation_state: GitOperationState,
}

fn head_branch_git2(expanded: &str) -> Option<String> {
    let repo = git2::Repository::open(expanded).ok()?;
    let head = repo.find_reference("HEAD").ok()?;
    let target = head.symbolic_target().ok().flatten()?;
    Some(target.strip_prefix("refs/heads/").unwrap_or(target).to_string())
}

fn head_oid_git2(expanded: &str) -> Option<String> {
    let repo = git2::Repository::open(expanded).ok()?;
    let oid = repo.head().ok()?.target()?;
    Some(oid.to_string())
}

fn remote_status_git2(expanded: &str) -> RemoteStatus {
    let none = RemoteStatus { ahead: 0, behind: 0, remote: String::new(), has_upstream: false };
    let Ok(repo) = git2::Repository::open(expanded) else { return none };
    let Ok(head) = repo.head() else { return none };
    if !head.is_branch() {
        return none;
    }
    let branch = git2::Branch::wrap(head);
    let Ok(upstream) = branch.upstream() else { return none };
    let remote = upstream.name().ok().flatten().unwrap_or("").to_string();
    let (Some(local), Some(up)) = (branch.get().target(), upstream.get().target()) else { return none };
    match repo.graph_ahead_behind(local, up) {
        Ok((ahead, behind)) => RemoteStatus { ahead, behind, remote, has_upstream: true },
        Err(_) => none,
    }
}

#[tauri::command]
pub async fn git_snapshot(worktree_path: String, known_version: String) -> Result<Option<GitSnapshot>, GitError> {
    let expanded = expand(&worktree_path);
    let status = git_status_full(worktree_path.clone()).await?;
    let mut snapshot = GitSnapshot {
        version:         String::new(),
        head:            if status.is_git_repo { head_oid_git2(&expanded).unwrap_or_default() } else { String::new() },
        current_branch:  if status.is_git_repo { head_branch_git2(&expanded).unwrap_or_default() } else { String::new() },
        remote_status:   if status.is_git_repo { remote_status_git2(&expanded) } else { remote_status_git2("") },
        operation_state: git_operation_state(worktree_path).await?,
        status,
    };
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    std::hash::Hash::hash(&serde_json::to_string(&snapshot).unwrap_or_default(), &mut hasher);
    snapshot.version = std::hash::Hasher::finish(&hasher).to_string();
    Ok((snapshot.version != known_version).then_some(snapshot))
}

#[tauri::command]
/// Subset of the given paths that git ignores.
pub async fn git_check_ignore(worktree_path: String, paths: Vec<String>) -> Result<Vec<String>, GitError> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let expanded = expand(&worktree_path);
    let mut child = git_cmd(&expanded)
        .args(["check-ignore", "--stdin", "-z"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().ok_or_else(|| GitError::new("io", "check-ignore has no stdin"))?;
    let writer = std::thread::spawn(move || {
        use std::io::Write;
        for p in &paths {
            stdin.write_all(p.as_bytes())?;
            stdin.write_all(b"\0")?;
        }
        Ok::<(), std::io::Error>(())
    });
    let out = child.wait_with_output()?;
    writer.join().map_err(|_| GitError::new("io", "check-ignore writer panicked"))??;
    if out.status.code().is_none_or(|c| c > 1) {
        return Err(GitError::from_process(&out));
    }
    Ok(out.stdout.split(|&b| b == 0).filter(|p| !p.is_empty()).map(|p| String::from_utf8_lossy(p).into_owned()).collect())
}

// ---------------------------------------------------------------------------
// Exclude (.git/info/exclude)
// ---------------------------------------------------------------------------

/// Absolute path of `info/exclude` in the repository's common git dir, so it
/// resolves to the same file from any worktree of the repo.
fn exclude_path(worktree_path: &str) -> Result<std::path::PathBuf, GitError> {
    let expanded = expand(worktree_path);
    let common = run(git_cmd(&expanded).args(["rev-parse", "--path-format=absolute", "--git-common-dir"]))?
        .trim()
        .to_string();
    if common.is_empty() {
        return Err(GitError::new("not_a_repo", format!("Not a git repository: {worktree_path}")));
    }
    Ok(Path::new(&common).join("info").join("exclude"))
}

#[tauri::command]
/// Contents of the repository-local ignore file, empty when it does not exist yet.
pub async fn git_read_exclude(worktree_path: String) -> Result<String, GitError> {
    let path = exclude_path(&worktree_path)?;
    match fs::read_to_string(&path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e.into()),
    }
}

#[tauri::command]
/// Turns a plain folder into a repository.
pub async fn git_init(worktree_path: String) -> Result<(), GitError> {
    run(git_cmd(&expand(&worktree_path)).args(["init", "-q"]))?;
    crate::commands::projects::apply_profile_at(&worktree_path)?;
    Ok(())
}

#[tauri::command]
/// Replaces the repository-local ignore file, creating `info/` if needed.
pub async fn git_write_exclude(worktree_path: String, content: String) -> Result<(), GitError> {
    let path = exclude_path(&worktree_path)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut next = content;
    if !next.is_empty() && !next.ends_with('\n') {
        next.push('\n');
    }
    fs::write(&path, next)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Diff
// ---------------------------------------------------------------------------

#[tauri::command]
/// Worktree changes against the index.
pub async fn git_diff_unstaged(worktree_path: String) -> Result<Vec<GitFileDiff>, GitError> {
    let expanded = expand(&worktree_path);
    let raw = run(git_cmd(&expanded).args(["diff", "--no-color", "--unified=3"]))?;
    Ok(parse_diff(&raw))
}

/// A staged path to diff, with the path it was renamed from: git only pairs
/// the two ends of a rename when both are in the pathspec.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StagedPath {
    pub path:     String,
    pub old_path: Option<String>,
}

/// The diffs of the cards on screen, on both sides of the index.
#[derive(Serialize)]
pub struct GitFileDiffs {
    pub unstaged: Vec<GitFileDiff>,
    pub staged:   Vec<GitFileDiff>,
}

/// Paths per git process: a pathspec travels as arguments, which the system caps.
const PATHSPEC_CHUNK: usize = 500;

fn diff_paths(expanded: &str, cached: bool, groups: &[Vec<&str>]) -> Result<Vec<GitFileDiff>, GitError> {
    let mut files = Vec::new();
    for chunk in groups.chunks(PATHSPEC_CHUNK) {
        let mut cmd = git_cmd(expanded);
        // A file named `*.ts` or `:x` is a file, not a pattern.
        cmd.arg("--literal-pathspecs").arg("diff");
        if cached {
            cmd.arg("--cached");
        }
        cmd.args(["--no-color", "--unified=3", "--"]);
        cmd.args(chunk.iter().flatten());
        files.extend(parse_diff(&run(&mut cmd)?));
    }
    Ok(files)
}

#[tauri::command]
/// The diffs of the given paths only. Diffing the whole worktree on every poll
/// cost seconds on a large change set, for cards nobody had scrolled to.
pub async fn git_file_diffs(
    worktree_path: String,
    unstaged: Vec<String>,
    staged: Vec<StagedPath>,
) -> Result<GitFileDiffs, GitError> {
    let expanded = expand(&worktree_path);
    let unstaged: Vec<Vec<&str>> = unstaged.iter().map(|p| vec![p.as_str()]).collect();
    let staged: Vec<Vec<&str>> = staged
        .iter()
        .map(|p| std::iter::once(p.path.as_str()).chain(p.old_path.as_deref()).collect())
        .collect();
    let (unstaged, staged) = std::thread::scope(|scope| {
        let unstaged = scope.spawn(|| if unstaged.is_empty() { Ok(Vec::new()) } else { diff_paths(&expanded, false, &unstaged) });
        let staged = scope.spawn(|| if staged.is_empty() { Ok(Vec::new()) } else { diff_paths(&expanded, true, &staged) });
        (join_result(unstaged.join()), join_result(staged.join()))
    });
    Ok(GitFileDiffs { unstaged: unstaged?, staged: staged? })
}

/// Lines added and removed across the whole index.
#[derive(Serialize, Debug, PartialEq)]
pub struct DiffTotals {
    pub added:   usize,
    pub removed: usize,
}

/// One `diff --numstat -z` record per file: its path and its counts, a binary
/// counting as nothing. A rename record carries an empty path followed by its two
/// paths as separate fields; the destination is the one kept.
fn parse_numstat(raw: &str) -> Vec<(String, usize, usize)> {
    let mut records = Vec::new();
    let mut fields = raw.split('\0');
    while let Some(field) = fields.next() {
        let mut parts = field.splitn(3, '\t');
        let (Some(added), Some(removed), Some(path)) = (parts.next(), parts.next(), parts.next()) else { continue };
        let path = if path.is_empty() {
            fields.next();
            fields.next().unwrap_or_default()
        } else {
            path
        };
        records.push((path.to_string(), added.parse().unwrap_or(0), removed.parse().unwrap_or(0)));
    }
    records
}

fn parse_numstat_totals(raw: &str) -> DiffTotals {
    parse_numstat(raw)
        .into_iter()
        .fold(DiffTotals { added: 0, removed: 0 }, |t, (_, added, removed)| DiffTotals {
            added: t.added + added,
            removed: t.removed + removed,
        })
}

#[tauri::command]
/// The line counts of everything staged. Kept apart from the per-card diffs:
/// it needs the whole index, which is the one read that grows with it.
pub async fn git_staged_totals(worktree_path: String) -> Result<DiffTotals, GitError> {
    let expanded = expand(&worktree_path);
    let raw = run(git_cmd(&expanded).args(["diff", "--cached", "--numstat", "-z"]))?;
    Ok(parse_numstat_totals(&raw))
}

/// What a file looked like when it was counted: not following a symlink, and
/// `None` once the file is gone.
#[derive(Clone, Copy, PartialEq)]
struct FileStamp(Option<(std::time::SystemTime, u64)>);

impl FileStamp {
    fn of(path: &Path) -> Self {
        FileStamp(fs::symlink_metadata(path).ok().and_then(|m| Some((m.modified().ok()?, m.len()))))
    }
}

struct CountedFile {
    stamp:   FileStamp,
    added:   usize,
    removed: usize,
}

/// The unstaged counts of a worktree per file, valid while the index is unchanged.
struct WorktreeCounts {
    index: FileStamp,
    files: HashMap<String, CountedFile>,
}

static UNSTAGED_COUNTS: LazyLock<Mutex<HashMap<String, WorktreeCounts>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn index_stamp(expanded: &str) -> FileStamp {
    Repository::open(expanded)
        .map(|repo| FileStamp::of(&repo.path().join("index")))
        .unwrap_or(FileStamp(None))
}

#[tauri::command]
/// The line counts of everything not staged: the modified paths against the
/// index, plus the untracked ones, which `diff` never sees. Both lists come from
/// the status the caller already holds. Read on every poll, so a file is only
/// counted again once its stat or the index moved: an unchanged change set costs
/// one stat per file and no git process.
pub async fn git_unstaged_totals(
    worktree_path: String,
    modified: Vec<String>,
    untracked: Vec<String>,
) -> Result<DiffTotals, GitError> {
    let expanded = expand(&worktree_path);
    let root = Path::new(&expanded);
    let index = index_stamp(&expanded);
    let held = UNSTAGED_COUNTS.lock().unwrap_or_else(|e| e.into_inner()).remove(&expanded);
    let mut known = match held {
        Some(counts) if counts.index == index => counts.files,
        _ => HashMap::new(),
    };
    let mut files = HashMap::with_capacity(modified.len() + untracked.len());

    let mut stale = Vec::new();
    for path in modified {
        let stamp = FileStamp::of(&root.join(&path));
        match known.remove(&path) {
            Some(counted) if counted.stamp == stamp => {
                files.insert(path, counted);
            }
            _ => stale.push((path, stamp)),
        }
    }
    for chunk in stale.chunks(PATHSPEC_CHUNK) {
        let mut cmd = git_cmd(&expanded);
        cmd.arg("--literal-pathspecs").args(["diff", "--numstat", "-z", "--"]);
        cmd.args(chunk.iter().map(|(path, _)| path));
        let counts: HashMap<String, (usize, usize)> = parse_numstat(&run(&mut cmd)?)
            .into_iter()
            .map(|(path, added, removed)| (path, (added, removed)))
            .collect();
        for (path, stamp) in chunk {
            let (added, removed) = counts.get(path).copied().unwrap_or((0, 0));
            files.insert(path.clone(), CountedFile { stamp: *stamp, added, removed });
        }
    }

    for path in untracked {
        let full = root.join(&path);
        let stamp = FileStamp::of(&full);
        let counted = match known.remove(&path) {
            Some(counted) if counted.stamp == stamp => counted,
            _ => CountedFile { stamp, added: text_line_count(&full), removed: 0 },
        };
        files.insert(path, counted);
    }

    let totals = files.values().fold(DiffTotals { added: 0, removed: 0 }, |t, c| DiffTotals {
        added: t.added + c.added,
        removed: t.removed + c.removed,
    });
    UNSTAGED_COUNTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(expanded, WorktreeCounts { index, files });
    Ok(totals)
}

/// Lines of a text file as `diff --numstat` counts them; a binary file counts as
/// nothing. Streamed, so a large untracked file is never held in memory, and only
/// a regular file is read: a symlink is not followed.
fn text_line_count(path: &Path) -> usize {
    use std::io::{BufRead, BufReader};
    const BINARY_SNIFF_BYTES: usize = 8000;
    let is_file = fs::symlink_metadata(path).is_ok_and(|m| m.is_file());
    let Some(file) = is_file.then(|| fs::File::open(path).ok()).flatten() else { return 0 };
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let (mut read, mut newlines, mut last) = (0, 0, None);
    while let Ok(buf) = reader.fill_buf() {
        if buf.is_empty() {
            break;
        }
        if read < BINARY_SNIFF_BYTES && buf[..buf.len().min(BINARY_SNIFF_BYTES - read)].contains(&0) {
            return 0;
        }
        newlines += buf.iter().filter(|b| **b == b'\n').count();
        last = buf.last().copied();
        let len = buf.len();
        read += len;
        reader.consume(len);
    }
    newlines + usize::from(last.is_some_and(|b| b != b'\n'))
}

#[tauri::command]
/// Index changes against HEAD.
pub async fn git_diff_staged(worktree_path: String) -> Result<Vec<GitFileDiff>, GitError> {
    let expanded = expand(&worktree_path);
    let raw = run(git_cmd(&expanded).args(["diff", "--cached", "--no-color", "--unified=3"]))?;
    Ok(parse_diff(&raw))
}

/// `git show <object>` bytes, `None` when the object does not exist (a new file, an unstaged one).
fn git_show_bytes(expanded: &str, object: &str) -> Result<Option<Vec<u8>>, GitError> {
    let output = git_cmd(expanded).args(["show", object]).output()?;
    if !output.status.success() {
        if !is_repo_root(expanded)? {
            return Err(GitError::from_process(&output));
        }
        return Ok(None);
    }
    Ok(Some(output.stdout))
}

fn git_show_object(expanded: &str, object: &str) -> Result<Option<String>, GitError> {
    Ok(git_show_bytes(expanded, object)?.map(|bytes| String::from_utf8_lossy(&bytes).to_string()))
}

#[tauri::command]
/// File contents at HEAD, `None` when it does not exist there (a new file).
pub async fn git_file_at_head(
    worktree_path: String,
    file_path: String,
) -> Result<Option<String>, GitError> {
    git_show_object(&expand(&worktree_path), &format!("HEAD:{}", file_path))
}

#[tauri::command]
/// Staged contents of the file, `None` when it is not in the index.
pub async fn git_file_in_index(
    worktree_path: String,
    file_path: String,
) -> Result<Option<String>, GitError> {
    git_show_object(&expand(&worktree_path), &format!(":{}", file_path))
}

/// Where the new side of a diff lives, for the lines a diff view reveals around its hunks.
#[derive(Deserialize, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum DiffSide {
    Worktree,
    Index,
    Rev { rev: String },
}

/// The `git show` object naming `file_path` on that side, `None` for the worktree.
fn diff_side_object(side: &DiffSide, file_path: &str) -> Result<Option<String>, GitError> {
    match side {
        DiffSide::Worktree => Ok(None),
        DiffSide::Index => Ok(Some(format!(":{file_path}"))),
        DiffSide::Rev { rev } => {
            reject_option_like(rev)?;
            Ok(Some(format!("{rev}:{file_path}")))
        }
    }
}

/// The file on the new side of a diff. A symlink on the worktree side is not followed: git
/// diffs the link text, and its target's lines would show up as context.
fn read_diff_side_bytes(
    expanded: &str,
    side: &DiffSide,
    file_path: &str,
) -> Result<Option<Vec<u8>>, GitError> {
    let Some(object) = diff_side_object(side, file_path)? else {
        let path = Path::new(expanded).join(file_path);
        if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
            return Ok(None);
        }
        return Ok(fs::read(path).ok());
    };
    git_show_bytes(expanded, &object)
}

#[tauri::command]
/// File contents on the new side of a diff, `None` when it does not exist there.
pub async fn git_file_on_side(
    worktree_path: String,
    side: DiffSide,
    file_path: String,
) -> Result<Option<String>, GitError> {
    Ok(read_diff_side_bytes(&expand(&worktree_path), &side, &file_path)?
        .map(|bytes| String::from_utf8_lossy(&bytes).to_string()))
}

/// Lines of `content` the way a diff numbers them: a final newline ends the last line
/// instead of starting another.
fn count_lines(content: &[u8]) -> usize {
    let newlines = content.iter().filter(|&&b| b == b'\n').count();
    if content.is_empty() || content.ends_with(b"\n") {
        newlines
    } else {
        newlines + 1
    }
}

#[tauri::command]
/// Number of lines of the file on the new side of a diff, so a diff view knows whether
/// anything is hidden below its last hunk without fetching the content.
pub async fn git_file_line_count(
    worktree_path: String,
    side: DiffSide,
    file_path: String,
) -> Result<Option<usize>, GitError> {
    Ok(read_diff_side_bytes(&expand(&worktree_path), &side, &file_path)?
        .map(|content| count_lines(&content)))
}

/// Files past this are not blamed: the walk costs more than the status bar line is worth.
const MAX_BLAME_BYTES: u64 = 1024 * 1024;

/// One line's blame, already reduced to what the status bar shows.
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct BlameLine {
    pub line: u32,
    pub hash: String,
    pub author: String,
    pub timestamp: i64,
    pub summary: String,
}

#[tauri::command]
/// Blame for the whole file, one entry per line. The `--line-porcelain` output
/// is parsed here rather than sent across: it repeats the full commit header
/// for every line and reaches megabytes on a large file, while the four fields
/// below are all the editor displays.
///
/// Blaming a large file is charged against the history behind every one of its
/// lines, so it grows with the depth of the repository, not just the file. Past
/// the size guard the status bar simply shows no blame rather than stalling the
/// tab that is opening.
pub async fn git_blame_file(worktree_path: String, file_path: String) -> Result<Vec<BlameLine>, GitError> {
    let expanded = expand(&worktree_path);
    let full = std::path::Path::new(&expanded).join(&file_path);
    if let Ok(meta) = std::fs::metadata(&full) {
        if meta.len() > MAX_BLAME_BYTES {
            return Ok(Vec::new());
        }
    }
    let raw = run(git_cmd(&expanded).args(["blame", "--line-porcelain", "--", &file_path]))?;
    Ok(parse_blame_porcelain(&raw))
}

/// Reads `--line-porcelain` blocks; a field git omitted stays empty and the
/// frontend substitutes its placeholder.
fn parse_blame_porcelain(raw: &str) -> Vec<BlameLine> {
    let mut out = Vec::new();
    let mut lines = raw.lines().peekable();

    while let Some(header) = lines.next() {
        let mut parts = header.split(' ');
        let Some(hash) = parts.next() else { continue };
        if hash.len() != 40 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let Some(line_no) = parts.nth(1).and_then(|n| n.parse::<u32>().ok()) else { continue };

        let mut author = String::new();
        let mut timestamp = 0i64;
        let mut summary = String::new();
        while let Some(field) = lines.peek() {
            if field.starts_with('\t') {
                lines.next();
                break;
            }
            let field = lines.next().unwrap_or_default();
            if let Some(v) = field.strip_prefix("author ") {
                author = v.to_string();
            } else if let Some(v) = field.strip_prefix("author-time ") {
                timestamp = v.parse().unwrap_or(0);
            } else if let Some(v) = field.strip_prefix("summary ") {
                summary = v.to_string();
            }
        }

        out.push(BlameLine {
            line: line_no,
            hash: hash[..7].to_string(),
            author,
            timestamp,
            summary,
        });
    }
    out
}

// ---------------------------------------------------------------------------
// Staging
// ---------------------------------------------------------------------------

#[tauri::command]
/// Stages one path.
pub async fn git_stage_file(worktree_path: String, file_path: String) -> Result<(), GitError> {
    let expanded = expand(&worktree_path);
    let out = output_retrying_index_lock(git_cmd(&expanded).args(["add", "--", &file_path]))?;
    if !out.status.success() {
        return Err(GitError::from_process(&out));
    }
    Ok(())
}

#[tauri::command]
/// Unstages one path, falling back to `rm --cached` in a repo without commits.
pub async fn git_unstage_file(worktree_path: String, file_path: String) -> Result<(), GitError> {
    let expanded = expand(&worktree_path);
    let out = output_retrying_index_lock(git_cmd(&expanded).args(["restore", "--staged", "--", &file_path]))?;
    if !out.status.success() {
        // Fallback for repos with no commits yet
        let out2 = output_retrying_index_lock(git_cmd(&expanded).args(["rm", "--cached", "--", &file_path]))?;
        if !out2.status.success() {
            return Err(GitError::from_process(&out2));
        }
    }
    Ok(())
}

#[tauri::command]
/// Stages every change, deletions included.
pub async fn git_stage_all(worktree_path: String) -> Result<(), GitError> {
    let expanded = expand(&worktree_path);
    let out = output_retrying_index_lock(git_cmd(&expanded).args(["add", "-A"]))?;
    if !out.status.success() {
        return Err(GitError::from_process(&out));
    }
    Ok(())
}

#[tauri::command]
/// Unstages everything, falling back to `rm --cached` in a repo without commits.
pub async fn git_unstage_all(worktree_path: String) -> Result<(), GitError> {
    let expanded = expand(&worktree_path);
    let out = output_retrying_index_lock(git_cmd(&expanded).args(["restore", "--staged", "."]))?;
    if !out.status.success() {
        // Fallback for repos with no commits yet
        let out2 = output_retrying_index_lock(git_cmd(&expanded).args(["rm", "--cached", "-r", "."]))?;
        if !out2.status.success() {
            return Err(GitError::from_process(&out2));
        }
    }
    Ok(())
}

/// What failed in a write over several paths, each with git's own answer.
type PathFailures = Vec<(String, GitError)>;

fn run_on_paths_once(expanded: &str, args: &[&str], paths: &[String]) -> Result<(), GitError> {
    let mut cmd = git_cmd(expanded);
    cmd.arg("--literal-pathspecs").args(args).arg("--").args(paths);
    let out = output_retrying_index_lock(&mut cmd)?;
    if !out.status.success() {
        return Err(GitError::from_process(&out));
    }
    Ok(())
}

/// Runs `git <args> -- <paths>` once per chunk of paths. A chunk git refuses
/// is replayed path by path, so one bad path - a file gone since the status
/// was read - does not hold the others back. A held lock is not replayed: every
/// path would wait on it in turn.
fn run_on_paths(expanded: &str, args: &[&str], paths: &[String], failures: &mut PathFailures) {
    for chunk in paths.chunks(PATHSPEC_CHUNK) {
        let Err(error) = run_on_paths_once(expanded, args, chunk) else { continue };
        if error.code == "lock_exists" || chunk.len() == 1 {
            failures.extend(chunk.iter().map(|p| (p.clone(), error.clone())));
            continue;
        }
        for path in chunk {
            if let Err(error) = run_on_paths_once(expanded, args, std::slice::from_ref(path)) {
                failures.push((path.clone(), error));
            }
        }
    }
}

/// One error for every path that failed, naming each, under the code of the first.
fn failures_to_result(failures: PathFailures) -> Result<(), GitError> {
    let Some((_, first)) = failures.first() else { return Ok(()) };
    if failures.len() == 1 {
        return Err(first.clone());
    }
    let raw = failures.iter().map(|(path, e)| format!("{path}: {}", e.raw)).collect::<Vec<_>>().join("\n");
    Err(GitError::new(&first.code, raw))
}

#[tauri::command]
/// Stages a selection in one call. The paths that can be staged are, even when
/// some cannot; those come back in the error.
pub async fn git_stage_files(worktree_path: String, file_paths: Vec<String>) -> Result<(), GitError> {
    let expanded = expand(&worktree_path);
    let mut failures = PathFailures::new();
    run_on_paths(&expanded, &["add"], &file_paths, &mut failures);
    failures_to_result(failures)
}

fn has_head(expanded: &str) -> bool {
    git_cmd(expanded)
        .args(["rev-parse", "--verify", "--quiet", "HEAD"])
        .output()
        .is_ok_and(|o| o.status.success())
}

#[tauri::command]
/// Unstages a selection in one call, with `rm --cached` in a repo without commits.
pub async fn git_unstage_files(worktree_path: String, file_paths: Vec<String>) -> Result<(), GitError> {
    let expanded = expand(&worktree_path);
    let args: &[&str] = if has_head(&expanded) { &["restore", "--staged"] } else { &["rm", "--cached", "--quiet"] };
    let mut failures = PathFailures::new();
    run_on_paths(&expanded, args, &file_paths, &mut failures);
    failures_to_result(failures)
}

/// The given paths git tracks, read in chunks like any pathspec.
fn tracked_among(expanded: &str, paths: &[String]) -> Result<HashSet<String>, GitError> {
    let mut tracked = HashSet::new();
    for chunk in paths.chunks(PATHSPEC_CHUNK) {
        let mut cmd = git_cmd(expanded);
        cmd.args(["--literal-pathspecs", "ls-files", "-z", "--"]).args(chunk);
        let raw = run(&mut cmd)?;
        tracked.extend(raw.split('\0').filter(|p| !p.is_empty()).map(str::to_string));
    }
    Ok(tracked)
}

#[tauri::command]
/// Throws away the worktree changes of a selection in one call: tracked files
/// go back to the index, untracked ones are deleted. What could not be is
/// reported together, after the rest went through.
pub async fn git_discard_files(worktree_path: String, file_paths: Vec<String>) -> Result<(), GitError> {
    let expanded = expand(&worktree_path);
    let tracked = tracked_among(&expanded, &file_paths)?;
    let (known, new): (Vec<String>, Vec<String>) = file_paths.into_iter().partition(|p| tracked.contains(p));
    let mut failures = PathFailures::new();
    run_on_paths(&expanded, &["restore", "--worktree"], &known, &mut failures);
    for path in new {
        let full = Path::new(&expanded).join(&path);
        let removed = if full.is_dir() {
            fs::remove_dir_all(&full)
        } else if full.exists() {
            fs::remove_file(&full)
        } else {
            Ok(())
        };
        if let Err(e) = removed {
            failures.push((path, e.into()));
        }
    }
    failures_to_result(failures)
}

// ---------------------------------------------------------------------------
// Commit
// ---------------------------------------------------------------------------

#[tauri::command]
/// Configured author identity; missing values come back empty rather than failing.
pub async fn git_get_identity(worktree_path: String) -> Result<GitIdentity, GitError> {
    let expanded = expand(&worktree_path);
    let name = git_cmd(&expanded)
        .args(["config", "user.name"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    let email = git_cmd(&expanded)
        .args(["config", "user.email"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    Ok(GitIdentity { name, email })
}

/// Writes the identity into the repository configuration, where every tool
/// committing there reads it; a folder that is not a repository is left alone.
pub fn write_identity(repo: &str, name: &str, email: &str) -> Result<(), String> {
    let expanded = expand(repo);
    if !is_repo_root(&expanded).map_err(|e| e.raw)? {
        return Ok(());
    }
    for (key, value) in [("user.name", name), ("user.email", email)] {
        run(git_cmd(&expanded).args(["config", key, value])).map_err(|e| e.raw)?;
    }
    Ok(())
}

/// Removes the identity from the repository configuration, but only that one:
/// an identity set by hand stays.
pub fn clear_identity(repo: &str, name: &str, email: &str) -> Result<(), String> {
    let expanded = expand(repo);
    if !is_repo_root(&expanded).map_err(|e| e.raw)? {
        return Ok(());
    }
    let local = |key: &str| {
        git_cmd(&expanded)
            .args(["config", "--local", key])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default()
    };
    if local("user.name") != name || local("user.email") != email {
        return Ok(());
    }
    for key in ["user.name", "user.email"] {
        run(git_cmd(&expanded).args(["config", "--unset", key])).map_err(|e| e.raw)?;
    }
    Ok(())
}

#[tauri::command]
/// Commits the index, optionally overriding the author.
pub async fn git_commit(
    worktree_path: String,
    message: String,
    no_verify: bool,
    sign_off: bool,
    allow_empty: bool,
    author_name: String,
    author_email: String,
) -> Result<String, GitError> {
    let expanded = expand(&worktree_path);
    let mut cmd = git_cmd(&expanded);
    cmd.arg("commit").arg("-m").arg(&message);
    if no_verify   { cmd.arg("--no-verify"); }
    if sign_off    { cmd.arg("--signoff"); }
    if allow_empty { cmd.arg("--allow-empty"); }
    if !author_name.is_empty() && !author_email.is_empty() {
        cmd.arg(format!("--author={} <{}>", author_name, author_email));
    }
    let out = output_retrying_index_lock(&mut cmd)?;
    if !out.status.success() {
        return Err(GitError::from_process(&out));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

#[tauri::command]
/// Rewrites HEAD with the new message and the current index.
pub async fn git_amend_commit(
    worktree_path: String,
    message: String,
    no_verify: bool,
    sign_off: bool,
    author_name: String,
    author_email: String,
) -> Result<String, GitError> {
    let expanded = expand(&worktree_path);
    let mut cmd = git_cmd(&expanded);
    cmd.arg("commit").arg("--amend").arg("-m").arg(&message);
    if no_verify { cmd.arg("--no-verify"); }
    if sign_off  { cmd.arg("--signoff"); }
    if !author_name.is_empty() && !author_email.is_empty() {
        cmd.arg(format!("--author={} <{}>", author_name, author_email));
    }
    let out = output_retrying_index_lock(&mut cmd)?;
    if !out.status.success() {
        return Err(GitError::from_process(&out));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

#[tauri::command]
/// Full HEAD commit message; empty when the repo has no commit yet.
pub async fn git_head_message(worktree_path: String) -> Result<String, GitError> {
    let expanded = expand(&worktree_path);
    let output = git_cmd(&expanded)
        .args(["log", "-1", "--format=%B"])
        .output()?;
    if !output.status.success() {
        return Ok(String::new());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim_end().to_string())
}

// ---------------------------------------------------------------------------
// Branches
// ---------------------------------------------------------------------------

#[tauri::command]
/// Checked-out branch name, empty on a detached HEAD.
pub async fn git_current_branch(worktree_path: String) -> Result<String, GitError> {
    let expanded = expand(&worktree_path);
    let raw = run(git_cmd(&expanded).args(["branch", "--show-current"]))?;
    Ok(raw.trim().to_string())
}

#[tauri::command]
/// Switches branch.
pub async fn git_checkout_branch(worktree_path: String, branch_name: String) -> Result<(), GitError> {
    reject_option_like(&branch_name)?;
    let expanded = expand(&worktree_path);
    let out = git_cmd(&expanded).args(["checkout", &branch_name]).output()?;
    if !out.status.success() {
        return Err(GitError::from_process(&out));
    }
    Ok(())
}

#[tauri::command]
/// Creates a branch from `from_branch` and checks it out.
pub async fn git_create_branch(worktree_path: String, branch_name: String, from_branch: String) -> Result<(), GitError> {
    reject_option_like(&branch_name)?;
    reject_option_like(&from_branch)?;
    let expanded = expand(&worktree_path);
    let out = git_cmd(&expanded).args(["checkout", "-b", &branch_name, &from_branch]).output()?;
    if !out.status.success() {
        return Err(GitError::from_process(&out));
    }
    Ok(())
}

#[tauri::command]
/// Deletes a local branch. Without `force` git refuses a branch whose commits
/// are not merged anywhere; with it (`-D`) those commits are left unreferenced.
pub async fn git_delete_branch(worktree_path: String, branch_name: String, force: bool) -> Result<(), GitError> {
    reject_option_like(&branch_name)?;
    let expanded = expand(&worktree_path);
    let flag = if force { "-D" } else { "-d" };
    let out = git_cmd(&expanded).args(["branch", flag, "--", &branch_name]).output()?;
    if !out.status.success() {
        return Err(GitError::from_process(&out));
    }
    Ok(())
}

#[tauri::command]
/// Deletes a branch on `remote`, leaving any local branch of that name alone.
pub async fn git_delete_remote_branch(worktree_path: String, remote: String, branch_name: String) -> Result<(), GitError> {
    reject_option_like(&branch_name)?;
    reject_option_like(&remote)?;
    let expanded = expand(&worktree_path);
    let out = git_cmd(&expanded)
        .args(["push", &remote, "--delete", &format!("refs/heads/{branch_name}")])
        .output()?;
    if !out.status.success() {
        return Err(GitError::from_process(&out));
    }
    Ok(())
}

/// Fast-forwards a local branch to its upstream without checking it out; refuses to rewrite it.
#[tauri::command]
pub async fn git_fast_forward_branch(worktree_path: String, branch_name: String) -> Result<(), GitError> {
    reject_option_like(&branch_name)?;
    let expanded = expand(&worktree_path);
    let config = |key: &str| -> Option<String> {
        let out = git_cmd(&expanded)
            .args(["config", "--get", &format!("branch.{branch_name}.{key}")])
            .output()
            .ok()?;
        let value = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (out.status.success() && !value.is_empty()).then_some(value)
    };
    let (Some(remote), Some(merge)) = (config("remote"), config("merge")) else {
        return Err(GitError::new("branch_no_tracking", format!("{branch_name} tracks no remote branch"))
            .with_context(branch_name));
    };
    let out = git_cmd(&expanded)
        .args(["fetch", "--", &remote, &format!("{merge}:refs/heads/{branch_name}")])
        .output()?;
    if out.status.success() {
        return Ok(());
    }
    let err = GitError::from_process(&out);
    if err.raw.contains("non-fast-forward") {
        return Err(GitError::new("branch_diverged", err.raw).with_context(branch_name));
    }
    Err(err)
}

#[tauri::command]
/// Renames a local branch. Its upstream, if any, keeps the old name until pushed anew.
pub async fn git_rename_branch(worktree_path: String, old_name: String, new_name: String) -> Result<(), GitError> {
    reject_option_like(&old_name)?;
    reject_option_like(&new_name)?;
    let expanded = expand(&worktree_path);
    let out = git_cmd(&expanded).args(["branch", "-m", "--", &old_name, &new_name]).output()?;
    if !out.status.success() {
        return Err(GitError::from_process(&out));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Remote
// ---------------------------------------------------------------------------

#[tauri::command]
/// Pushes, blocking on the network. Force uses `--force-with-lease`; stdout and
/// stderr are merged because git reports progress on stderr.
pub async fn git_push(worktree_path: String, set_upstream: bool, branch: String, force: bool, mode: Option<String>) -> Result<String, GitError> {
    reject_option_like(&branch)?;
    let expanded = expand(&worktree_path);
    let mut args = vec!["push"];

    // `force` stays for the plain button; `mode` is what the dropdown picks.
    match mode.as_deref() {
        Some("force") => args.push("--force"),
        Some("force-with-lease") => args.push("--force-with-lease"),
        _ if force => args.push("--force-with-lease"),
        _ => {}
    }
    if set_upstream {
        args.extend(["--set-upstream", "origin", branch.as_str()]);
    }
    let out = git_cmd(&expanded).args(&args).output()?;
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if !out.status.success() {
        return Err(GitError::from_output(combined).with_context(branch));
    }
    Ok(combined)
}

#[tauri::command]
/// Pulls with rebase; conflicts come back as a non-ok result rather than an error.
pub async fn git_pull(worktree_path: String, mode: Option<String>) -> Result<GitOpResult, GitError> {
    let expanded = expand(&worktree_path);
    let strategy = match mode.as_deref() {
        Some("merge") => "--no-rebase",
        Some("ff-only") => "--ff-only",
        _ => "--rebase",
    };
    let out = git_cmd(&expanded)
        .env("GIT_EDITOR", "true")
        .args(["pull", strategy])
        .output()?;
    finish_op(&expanded, out)
}

#[tauri::command]
/// Fetches and prunes deleted remote branches.
pub async fn git_fetch(worktree_path: String) -> Result<(), GitError> {
    let expanded = expand(&worktree_path);
    let out = git_cmd(&expanded).args(["fetch", "--prune"]).output()?;
    if !out.status.success() {
        return Err(GitError::from_process(&out));
    }
    Ok(())
}

/// Recovery for the `lock_exists` error: removes `.git/index.lock` left behind
/// by a git process that died. Refuses while another git process is alive so a
/// running operation is never corrupted.
#[tauri::command]
pub async fn git_remove_index_lock(worktree_path: String) -> Result<(), GitError> {
    let expanded = expand(&worktree_path);
    let lock = git_path(&expanded, "index.lock")
        .ok_or_else(|| GitError::new("not_a_repository", "Cannot locate the git directory"))?;
    if !lock.exists() {
        return Ok(());
    }
    if operation_kind(&expanded) != "none" {
        return Err(GitError::new(
            "operation_in_progress",
            "A merge or rebase is in progress: the lock is not stale",
        ));
    }
    fs::remove_file(&lock)?;
    Ok(())
}

#[tauri::command]
/// Ahead/behind counts against the upstream branch.
pub async fn git_remote_status(worktree_path: String) -> Result<RemoteStatus, GitError> {
    let expanded = expand(&worktree_path);

    // Get upstream tracking branch
    let upstream_out = git_cmd(&expanded)
        .args(["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"])
        .output()?;

    if !upstream_out.status.success() {
        return Ok(RemoteStatus { ahead: 0, behind: 0, remote: String::new(), has_upstream: false });
    }

    let remote = String::from_utf8_lossy(&upstream_out.stdout).trim().to_string();

    let counts = run(git_cmd(&expanded).args(["rev-list", "--left-right", "--count", "HEAD...@{u}"]))?;
    let parts: Vec<&str> = counts.split_whitespace().collect();
    let ahead = parts.first().and_then(|s| s.parse().ok()).unwrap_or(0);
    let behind = parts.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);

    Ok(RemoteStatus { ahead, behind, remote, has_upstream: true })
}

#[tauri::command]
/// URL of `origin`, empty when there is no remote.
pub async fn git_remote_url(worktree_path: String) -> Result<String, GitError> {
    let expanded = expand(&worktree_path);
    let out = git_cmd(&expanded).args(["remote", "get-url", "origin"]).output()?;
    if !out.status.success() {
        return Ok(String::new());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// A configured remote and where it fetches from and pushes to.
#[derive(Serialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GitRemote {
    pub name: String,
    pub fetch_url: String,
    pub push_url: String,
}

#[tauri::command]
/// Every configured remote, in the order git lists them.
pub async fn git_remote_list(worktree_path: String) -> Result<Vec<GitRemote>, GitError> {
    let expanded = expand(&worktree_path);
    let raw = run(git_cmd(&expanded).args(["remote", "-v"]))?;
    Ok(parse_remotes(&raw))
}

/// Folds the `name\turl (fetch|push)` lines of `git remote -v`, two per remote.
fn parse_remotes(raw: &str) -> Vec<GitRemote> {
    let mut remotes: Vec<GitRemote> = Vec::new();
    for line in raw.lines() {
        let Some((name, rest)) = line.split_once('\t') else { continue };
        let (url, kind) = match rest.rsplit_once(' ') {
            Some((url, kind)) => (url, kind),
            None => (rest, "(fetch)"),
        };
        let idx = match remotes.iter().position(|r| r.name == name) {
            Some(i) => i,
            None => {
                remotes.push(GitRemote { name: name.to_string(), fetch_url: String::new(), push_url: String::new() });
                remotes.len() - 1
            }
        };
        if kind == "(push)" {
            remotes[idx].push_url = url.to_string();
        } else {
            remotes[idx].fetch_url = url.to_string();
        }
    }
    remotes
}

/// Runs a `git remote` subcommand, turning a failure into a classified error.
fn remote_op(worktree_path: &str, args: &[&str]) -> Result<(), GitError> {
    let expanded = expand(worktree_path);
    let out = git_cmd(&expanded).arg("remote").args(args).output()?;
    if !out.status.success() {
        return Err(GitError::from_process(&out));
    }
    Ok(())
}

#[tauri::command]
/// Adds a remote without fetching it.
pub async fn git_remote_add(worktree_path: String, name: String, url: String) -> Result<(), GitError> {
    reject_option_like(&name)?;
    reject_option_like(&url)?;
    remote_op(&worktree_path, &["add", "--", &name, &url])
}

#[tauri::command]
/// Renames a remote; git moves its remote-tracking branches and upstreams with it.
pub async fn git_remote_rename(worktree_path: String, old_name: String, new_name: String) -> Result<(), GitError> {
    reject_option_like(&old_name)?;
    reject_option_like(&new_name)?;
    remote_op(&worktree_path, &["rename", "--", &old_name, &new_name])
}

#[tauri::command]
/// Points a remote at another URL, for fetching and pushing alike.
pub async fn git_remote_set_url(worktree_path: String, name: String, url: String) -> Result<(), GitError> {
    reject_option_like(&name)?;
    reject_option_like(&url)?;
    remote_op(&worktree_path, &["set-url", "--", &name, &url])
}

#[tauri::command]
/// Removes a remote and its remote-tracking branches. Nothing on the server changes.
pub async fn git_remote_remove(worktree_path: String, name: String) -> Result<(), GitError> {
    reject_option_like(&name)?;
    remote_op(&worktree_path, &["remove", "--", &name])
}

/// Divergence from a base branch; `base_ref` is empty when the base was not found.
#[derive(Serialize)]
pub struct BranchDivergence {
    pub ahead: usize,
    pub behind: usize,
    #[serde(rename = "baseRef")]
    pub base_ref: String,
}

#[tauri::command]
/// Ahead/behind against `base`, preferring `origin/<base>` over the local branch.
pub async fn git_branch_divergence(worktree_path: String, base: String) -> Result<BranchDivergence, GitError> {
    reject_option_like(&base)?;
    let expanded = expand(&worktree_path);

    let candidates = [format!("refs/remotes/origin/{base}"), format!("refs/heads/{base}")];
    let base_ref = candidates.iter().find(|candidate| {
        git_cmd(&expanded)
            .args(["rev-parse", "--verify", "--quiet", candidate])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    });

    let Some(base_ref) = base_ref else {
        return Ok(BranchDivergence { ahead: 0, behind: 0, base_ref: String::new() });
    };

    let range = format!("HEAD...{base_ref}");
    let counts = run(git_cmd(&expanded).args(["rev-list", "--left-right", "--count", &range]))?;
    let parts: Vec<&str> = counts.split_whitespace().collect();
    let ahead = parts.first().and_then(|s| s.parse().ok()).unwrap_or(0);
    let behind = parts.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);

    let display = base_ref
        .strip_prefix("refs/remotes/")
        .or_else(|| base_ref.strip_prefix("refs/heads/"))
        .unwrap_or(base_ref)
        .to_string();

    Ok(BranchDivergence { ahead, behind, base_ref: display })
}

// ---------------------------------------------------------------------------
// Rebase / Merge / Conflicts
// ---------------------------------------------------------------------------

/// Outcome of a merge, rebase or pull. `ok: false` with `has_conflicts` is an
/// expected stop, not a failure.
#[derive(Serialize)]
pub struct GitOpResult {
    pub ok: bool,
    #[serde(rename = "hasConflicts")]
    pub has_conflicts: bool,
    #[serde(rename = "conflictedFiles")]
    pub conflicted_files: Vec<String>,
    pub output: String,
}

/// The merge or rebase currently in progress, if any.
#[derive(Serialize)]
pub struct GitOperationState {
    pub kind: String, // "rebase" | "merge" | "none"
    #[serde(rename = "conflictedFiles")]
    pub conflicted_files: Vec<String>,
    // Subset of conflictedFiles that are delete/add conflicts (no inline markers).
    #[serde(rename = "structuralFiles")]
    pub structural_files: Vec<String>,
    pub head: String,
    pub current: usize,
    pub total: usize,
}

/// Resolves a name inside the git directory, which is not `.git/` in a worktree.
fn git_path(worktree: &str, name: &str) -> Option<std::path::PathBuf> {
    let out = git_cmd(worktree).args(["rev-parse", "--git-path", name]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if raw.is_empty() {
        return None;
    }
    let path = Path::new(&raw);
    Some(if path.is_absolute() { path.to_path_buf() } else { Path::new(worktree).join(path) })
}

/// Whether a rebase or a merge is in progress, detected from the git directory.
fn operation_kind(worktree: &str) -> String {
    let exists = |name: &str| git_path(worktree, name).map(|p| p.exists()).unwrap_or(false);
    if exists("rebase-merge") || exists("rebase-apply") {
        return "rebase".to_string();
    }
    if exists("MERGE_HEAD") {
        return "merge".to_string();
    }
    if exists("CHERRY_PICK_HEAD") {
        return "cherry-pick".to_string();
    }
    "none".to_string()
}

/// Trimmed contents of a file in the git directory, `None` if absent.
fn read_git_file(worktree: &str, name: &str) -> Option<String> {
    let path = git_path(worktree, name)?;
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

/// Branch being rebased plus the step counters shown while it runs.
fn rebase_progress(worktree: &str) -> (String, usize, usize) {
    let head = read_git_file(worktree, "rebase-merge/head-name")
        .map(|h| h.trim_start_matches("refs/heads/").to_string())
        .unwrap_or_default();
    let current = read_git_file(worktree, "rebase-merge/msgnum")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let total = read_git_file(worktree, "rebase-merge/end")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    (head, current, total)
}

/// Paths left unmerged.
fn conflicted_files(worktree: &str) -> Vec<String> {
    let out = git_cmd(worktree).args(["diff", "--name-only", "--diff-filter=U"]).output();
    match out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout)
            .lines()
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect(),
        _ => Vec::new(),
    }
}

// (path, is_structural). Content conflicts (UU/AA) carry inline markers; every
// other unmerged state (delete/add) is structural and resolved by keep/remove.
fn conflict_entries(worktree: &str) -> Vec<(String, bool)> {
    let out = match git_cmd(worktree).args(["status", "--porcelain"]).output() {
        Ok(o) if o.status.success() => o,
        _ => return Vec::new(),
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut entries = Vec::new();
    for line in text.lines() {
        if line.len() < 4 {
            continue;
        }
        let x = line.chars().next().unwrap_or(' ');
        let y = line.chars().nth(1).unwrap_or(' ');
        let unmerged =
            x == 'U' || y == 'U' || (x == 'A' && y == 'A') || (x == 'D' && y == 'D');
        if !unmerged {
            continue;
        }
        let path = line[3..].trim_end().to_string();
        let is_content = (x == 'U' && y == 'U') || (x == 'A' && y == 'A');
        entries.push((path, !is_content));
    }
    entries
}

/// Classifies a merge/rebase/pull result: success, an expected conflict stop, or a real error.
fn finish_op(worktree: &str, out: std::process::Output) -> Result<GitOpResult, GitError> {
    let output = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if out.status.success() {
        return Ok(GitOpResult { ok: true, has_conflicts: false, conflicted_files: Vec::new(), output });
    }
    let conflicts = conflicted_files(worktree);
    if !conflicts.is_empty() {
        return Ok(GitOpResult { ok: false, has_conflicts: true, conflicted_files: conflicts, output });
    }
    Err(GitError::from_output(output))
}

#[tauri::command]
/// State of the in-progress operation, with its conflicts split into content and structural ones.
pub async fn git_operation_state(worktree_path: String) -> Result<GitOperationState, GitError> {
    let expanded = expand(&worktree_path);
    let kind = operation_kind(&expanded);
    if kind == "none" {
        return Ok(GitOperationState {
            kind,
            conflicted_files: Vec::new(),
            structural_files: Vec::new(),
            head: String::new(),
            current: 0,
            total: 0,
        });
    }
    let entries = conflict_entries(&expanded);
    let conflicted_files: Vec<String> = entries.iter().map(|(p, _)| p.clone()).collect();
    let structural_files: Vec<String> = entries
        .iter()
        .filter(|(_, structural)| *structural)
        .map(|(p, _)| p.clone())
        .collect();
    let (head, current, total) = if kind == "rebase" {
        rebase_progress(&expanded)
    } else {
        (String::new(), 0, 0)
    };
    Ok(GitOperationState {
        kind,
        conflicted_files,
        structural_files,
        head,
        current,
        total,
    })
}

#[tauri::command]
/// Removes the file from the worktree and the index, used to resolve a delete conflict.
pub async fn git_rm(worktree_path: String, file_path: String) -> Result<(), GitError> {
    reject_option_like(&file_path)?;
    let expanded = expand(&worktree_path);
    let out = git_cmd(&expanded)
        .args(["rm", "-f", "--", &file_path])
        .output()?;
    if !out.status.success() {
        return Err(GitError::from_process(&out));
    }
    Ok(())
}

#[tauri::command]
/// Merges a branch without opening an editor.
pub async fn git_merge(worktree_path: String, branch: String) -> Result<GitOpResult, GitError> {
    reject_option_like(&branch)?;
    let expanded = expand(&worktree_path);
    let out = git_cmd(&expanded)
        .args(["merge", "--no-edit", "--", &branch])
        .output()?;
    finish_op(&expanded, out)
}

#[tauri::command]
/// Resumes the merge once conflicts are resolved and staged.
pub async fn git_merge_continue(worktree_path: String) -> Result<GitOpResult, GitError> {
    let expanded = expand(&worktree_path);
    let out = git_cmd(&expanded)
        .env("GIT_EDITOR", "true")
        .args(["merge", "--continue"])
        .output()?;
    finish_op(&expanded, out)
}

#[tauri::command]
/// Aborts the merge and restores the pre-merge state.
pub async fn git_merge_abort(worktree_path: String) -> Result<(), GitError> {
    let expanded = expand(&worktree_path);
    let out = git_cmd(&expanded).args(["merge", "--abort"]).output()?;
    if !out.status.success() {
        return Err(GitError::from_process(&out));
    }
    Ok(())
}

#[tauri::command]
/// Applies commits onto the current branch, oldest first.
///
/// Git stops at the first conflict and keeps the rest of the list in its own
/// sequencer, so `git_cherry_pick_continue` walks through the remainder - the
/// same shape as a rebase, which is why the conflict UI is shared.
pub async fn git_cherry_pick(
    worktree_path: String,
    commits: Vec<String>,
) -> Result<GitOpResult, GitError> {
    if commits.is_empty() {
        return Err(GitError::from_output("no commit to cherry-pick".to_string()));
    }
    for commit in &commits {
        reject_option_like(commit)?;
    }
    let expanded = expand(&worktree_path);
    let mut cmd = git_cmd(&expanded);
    cmd.env("GIT_EDITOR", "true").args(["cherry-pick", "--"]);
    cmd.args(&commits);
    finish_op(&expanded, cmd.output()?)
}

#[tauri::command]
/// Resumes the cherry-pick once conflicts are resolved and staged.
pub async fn git_cherry_pick_continue(worktree_path: String) -> Result<GitOpResult, GitError> {
    let expanded = expand(&worktree_path);
    let out = git_cmd(&expanded)
        .env("GIT_EDITOR", "true")
        .args(["cherry-pick", "--continue"])
        .output()?;
    finish_op(&expanded, out)
}

#[tauri::command]
/// Drops the commit being applied and moves on to the next one.
pub async fn git_cherry_pick_skip(worktree_path: String) -> Result<GitOpResult, GitError> {
    let expanded = expand(&worktree_path);
    let out = git_cmd(&expanded).args(["cherry-pick", "--skip"]).output()?;
    finish_op(&expanded, out)
}

#[tauri::command]
/// Aborts the cherry-pick and restores the pre-pick state.
pub async fn git_cherry_pick_abort(worktree_path: String) -> Result<(), GitError> {
    let expanded = expand(&worktree_path);
    let out = git_cmd(&expanded).args(["cherry-pick", "--abort"]).output()?;
    if !out.status.success() {
        return Err(GitError::from_process(&out));
    }
    Ok(())
}

#[tauri::command]
/// Rebases the current branch onto `onto`.
pub async fn git_rebase(worktree_path: String, onto: String) -> Result<GitOpResult, GitError> {
    reject_option_like(&onto)?;
    let expanded = expand(&worktree_path);
    let out = git_cmd(&expanded)
        .env("GIT_EDITOR", "true")
        .args(["rebase", "--", &onto])
        .output()?;
    finish_op(&expanded, out)
}

#[tauri::command]
/// Resumes the rebase once the current step is resolved and staged.
pub async fn git_rebase_continue(worktree_path: String) -> Result<GitOpResult, GitError> {
    let expanded = expand(&worktree_path);
    let out = git_cmd(&expanded)
        .env("GIT_EDITOR", "true")
        .args(["rebase", "--continue"])
        .output()?;
    finish_op(&expanded, out)
}

#[tauri::command]
/// Drops the conflicting commit and moves to the next step.
pub async fn git_rebase_skip(worktree_path: String) -> Result<GitOpResult, GitError> {
    let expanded = expand(&worktree_path);
    let out = git_cmd(&expanded)
        .env("GIT_EDITOR", "true")
        .args(["rebase", "--skip"])
        .output()?;
    finish_op(&expanded, out)
}

#[tauri::command]
/// Aborts the rebase and restores the original branch.
pub async fn git_rebase_abort(worktree_path: String) -> Result<(), GitError> {
    let expanded = expand(&worktree_path);
    let out = git_cmd(&expanded).args(["rebase", "--abort"]).output()?;
    if !out.status.success() {
        return Err(GitError::from_process(&out));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Graph
// ---------------------------------------------------------------------------

/// A commit for the graph view, with its parents and the refs pointing at it.
#[derive(Serialize)]
pub struct GitGraphCommit {
    pub hash: String,
    #[serde(rename = "shortHash")]
    pub short_hash: String,
    pub message: String,
    pub author: String,
    #[serde(rename = "authorEmail")]
    pub author_email: String,
    pub date: String,
    pub committer: String,
    #[serde(rename = "committerDate")]
    pub committer_date: String,
    pub parents: Vec<String>,
    pub refs: Vec<String>,
}

#[tauri::command]
/// One page of commits across all refs, topologically ordered, for the graph view.
pub async fn git_graph(worktree_path: String, limit: usize, offset: usize) -> Result<Vec<GitGraphCommit>, GitError> {
    let expanded = expand(&worktree_path);
    let raw = run(git_cmd(&expanded).args([
        // `--all` covers heads and remotes but not tags: without `--tags` a
        // commit only a tag points at is missing from the graph entirely.
        //
        // `refs/stash` is left out: `--all` would bring in the latest stash
        // alone, as an ordinary commit next to its index commit.
        // `git_graph_stashes` lists every stash for the view to place instead.
        "log", "--exclude=refs/stash", "--all", "--tags", "--topo-order",
        &format!("--skip={}", offset),
        &format!("-{}", limit),
        "--format=%H\x1f%h\x1f%P\x1f%an\x1f%aI\x1f%D\x1f%ae\x1f%cn\x1f%cI\x1f%s",
    ]))?;
    Ok(parse_graph(&raw))
}

#[tauri::command]
/// Every stash as a graph commit hanging off the commit it was taken on. Only
/// the first parent is kept: the others are the index and untracked snapshots
/// git stores the stash as, not history anyone made.
pub async fn git_graph_stashes(worktree_path: String) -> Result<Vec<GitGraphCommit>, GitError> {
    let expanded = expand(&worktree_path);
    let raw = run(git_cmd(&expanded).args([
        "stash", "list",
        "--format=%H\x1f%h\x1f%P\x1f%an\x1f%aI\x1f%gd\x1f%ae\x1f%cn\x1f%cI\x1f%gs",
    ]))?;
    Ok(parse_stash_graph(&raw))
}

fn parse_stash_graph(raw: &str) -> Vec<GitGraphCommit> {
    parse_graph(raw).into_iter().map(|mut c| {
        c.parents.truncate(1);
        c
    }).collect()
}

/// Parses the `git log` lines `git_graph` asks for, the subject last since it is free text.
fn parse_graph(raw: &str) -> Vec<GitGraphCommit> {
    raw.lines().filter(|l| !l.is_empty()).map(|line| {
        let p: Vec<&str> = line.splitn(10, '\x1f').collect();
        let parents = p.get(2).unwrap_or(&"")
            .split_whitespace().filter(|s| !s.is_empty()).map(String::from).collect();
        let refs = p.get(5).unwrap_or(&"")
            .split(',').map(|s| s.trim()).filter(|s| !s.is_empty()).map(String::from).collect();
        GitGraphCommit {
            hash:        p.first()  .unwrap_or(&"").to_string(),
            short_hash:  p.get(1)   .unwrap_or(&"").to_string(),
            parents,
            author:      p.get(3)   .unwrap_or(&"").to_string(),
            date:        p.get(4)   .unwrap_or(&"").to_string(),
            refs,
            author_email:   p.get(6).unwrap_or(&"").to_string(),
            committer:      p.get(7).unwrap_or(&"").to_string(),
            committer_date: p.get(8).unwrap_or(&"").to_string(),
            message:     p.get(9).map(|s| s.trim_end()).unwrap_or("").to_string(),
        }
    }).collect()
}

// ---------------------------------------------------------------------------
// Commit diff
// ---------------------------------------------------------------------------

#[tauri::command]
/// Diff introduced by a commit.
pub async fn git_diff_commit(worktree_path: String, commit_hash: String) -> Result<Vec<GitFileDiff>, GitError> {
    reject_option_like(&commit_hash)?;
    let expanded = expand(&worktree_path);
    let raw = run(git_cmd(&expanded).args([
        "show", "--format=", "--no-color", "--unified=3", &commit_hash,
    ]))?;
    Ok(parse_diff(&raw))
}

#[tauri::command]
/// Commit message body, subject excluded.
pub async fn git_commit_body(worktree_path: String, commit_hash: String) -> Result<String, GitError> {
    reject_option_like(&commit_hash)?;
    let expanded = expand(&worktree_path);
    let raw = run(git_cmd(&expanded).args([
        "show", "-s", "--format=%b", &commit_hash,
    ]))?;
    Ok(raw.trim_end().to_string())
}

// ---------------------------------------------------------------------------
// Diff between two refs
// ---------------------------------------------------------------------------

/// A file changed between two refs, as listed by the review step.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitChangedFile {
    pub file_path: String,
    /// `A`, `M` or `D`.
    pub status: String,
    pub additions: usize,
    pub deletions: usize,
}

/// Both sides of one file between two refs; `None` when the file is absent on that side.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitFileBetween {
    pub old_content: Option<String>,
    pub new_content: Option<String>,
}

/// The revision git can actually resolve for `rev`, preferring `origin/<rev>`.
///
/// A merge request names its target as a bare branch ("feat/v2.11.0"), but a
/// worktree that never checked that branch out only has it under
/// `refs/remotes/origin/`. Passing the bare name to `git diff` then fails with
/// "ambiguous argument", and fetching does not help - the ref was already
/// there, under its remote name. A SHA and an existing local branch resolve on
/// their own and are handed back untouched.
pub fn resolve_revision(worktree: &str, rev: &str) -> String {
    let resolves = |candidate: &str| {
        git_cmd(worktree)
            .args(["rev-parse", "--verify", "--quiet", &format!("{candidate}^{{commit}}")])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    };
    if resolves(rev) {
        return rev.to_string();
    }
    let remote = format!("origin/{rev}");
    if resolves(&remote) {
        return remote;
    }
    rev.to_string()
}

fn three_dot_range(base: &str, head: &str) -> String {
    format!("{base}...{head}")
}

#[tauri::command]
/// Files changed by `base...head` with their line counts, in git's order.
pub async fn git_diff_files_between(
    worktree_path: String,
    base: String,
    head: String,
) -> Result<Vec<GitChangedFile>, GitError> {
    reject_option_like(&base)?;
    reject_option_like(&head)?;
    let expanded = expand(&worktree_path);
    let range = three_dot_range(
        &resolve_revision(&expanded, &base),
        &resolve_revision(&expanded, &head),
    );
    let statuses = run(git_cmd(&expanded).args([
        "diff", "--name-status", "--no-renames", "--no-color", &range,
    ]))?;
    let numstats = run(git_cmd(&expanded).args([
        "diff", "--numstat", "--no-renames", "--no-color", &range,
    ]))?;
    let mut counts: std::collections::HashMap<String, (usize, usize)> = std::collections::HashMap::new();
    for line in numstats.lines() {
        let mut parts = line.splitn(3, '\t');
        let added = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
        let deleted = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
        if let Some(path) = parts.next() {
            counts.insert(path.to_string(), (added, deleted));
        }
    }
    Ok(statuses
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(2, '\t');
            let status = parts.next()?.chars().next()?.to_string();
            let path = parts.next()?.to_string();
            let (additions, deletions) = counts.get(&path).copied().unwrap_or((0, 0));
            Some(GitChangedFile { file_path: path, status, additions, deletions })
        })
        .collect())
}

fn show_at(worktree: &str, rev: &str, file_path: &str) -> Result<Option<String>, GitError> {
    let output = git_cmd(worktree)
        .args(["show", &format!("{rev}:{file_path}")])
        .output()?;
    if !output.status.success() {
        return Ok(None);
    }
    Ok(Some(String::from_utf8_lossy(&output.stdout).to_string()))
}

#[tauri::command]
/// One file on both sides of `base...head`: the merge base of the two refs and `head`.
pub async fn git_diff_file_between(
    worktree_path: String,
    base: String,
    head: String,
    file_path: String,
) -> Result<GitFileBetween, GitError> {
    reject_option_like(&base)?;
    reject_option_like(&head)?;
    let expanded = expand(&worktree_path);
    let base = resolve_revision(&expanded, &base);
    let head = resolve_revision(&expanded, &head);
    let merge_base = run(git_cmd(&expanded).args(["merge-base", &base, &head]))?;
    let merge_base = merge_base.trim();
    Ok(GitFileBetween {
        old_content: show_at(&expanded, merge_base, &file_path)?,
        new_content: show_at(&expanded, &head, &file_path)?,
    })
}

#[tauri::command]
/// Whether the commit is present in the worktree's object store.
pub async fn git_commit_exists(worktree_path: String, commit_hash: String) -> Result<bool, GitError> {
    reject_option_like(&commit_hash)?;
    let expanded = expand(&worktree_path);
    let resolved = resolve_revision(&expanded, &commit_hash);
    let output = git_cmd(&expanded)
        .args(["cat-file", "-e", &format!("{resolved}^{{commit}}")])
        .output()?;
    Ok(output.status.success())
}

// ---------------------------------------------------------------------------
// Stash
// ---------------------------------------------------------------------------

/// A stash entry; `index` is its position in the stack, which shifts on drop.
#[derive(Serialize)]
pub struct GitStash {
    pub index: usize,
    pub name: String,
    pub message: String,
    pub branch: String,
    pub date: String,
    #[serde(rename = "fileCount")]
    pub file_count: usize,
}

/// Splits a stash reflog subject into branch and message, handling both the
/// generated "WIP on" form and the "On" form of a named stash.
fn parse_stash_subject(subject: &str) -> (String, String) {
    if let Some(rest) = subject.strip_prefix("WIP on ")
        && let Some(colon_pos) = rest.find(": ") {
            let branch = rest[..colon_pos].to_string();
            let after_colon = &rest[colon_pos + 2..];
            // WIP stashes look like "<hash> <message>": drop the leading short
            // hash. When only a hash is present there is no message to show.
            let msg = after_colon
                .split_once(' ')
                .map(|(_hash, rest)| rest.to_string())
                .unwrap_or_default();
            return (branch, msg);
        }
    if let Some(rest) = subject.strip_prefix("On ")
        && let Some(colon_pos) = rest.find(": ") {
            let branch = rest[..colon_pos].to_string();
            let msg = rest[colon_pos + 2..].to_string();
            return (branch, msg);
        }
    (String::new(), subject.to_string())
}

#[tauri::command]
/// The stash stack, newest first. The file count of each entry costs one extra git call.
pub async fn git_stash_list(worktree_path: String) -> Result<Vec<GitStash>, GitError> {
    let expanded = expand(&worktree_path);
    // %gs (reflog subject) is what native `git stash list` shows and, unlike %s
    // (commit subject), reflects a rename done via `git stash store -m`.
    let raw = run(git_cmd(&expanded).args([
        "stash", "list", "--format=%gd\x1f%gs\x1f%aI",
    ]))?;
    let stashes = raw.lines()
        .filter(|l| !l.is_empty())
        .enumerate()
        .map(|(i, line)| {
            let parts: Vec<&str> = line.splitn(3, '\x1f').collect();
            let name = parts.first().unwrap_or(&"").to_string();
            let subject = parts.get(1).unwrap_or(&"").to_string();
            let date = parts.get(2).unwrap_or(&"").trim().to_string();
            let (branch, message) = parse_stash_subject(&subject);
            let file_count = run(git_cmd(&expanded).args([
                "stash", "show", "--name-only", &format!("stash@{{{i}}}"),
            ]))
            .map(|out| out.lines().filter(|l| !l.trim().is_empty()).count())
            .unwrap_or(0);
            GitStash { index: i, name, message, branch, date, file_count }
        })
        .collect();
    Ok(stashes)
}

#[tauri::command]
/// Stashes the given paths, or everything when `paths` is empty.
pub async fn git_stash_push(
    worktree_path: String,
    message: String,
    include_untracked: bool,
    keep_index: bool,
    paths: Vec<String>,
) -> Result<(), GitError> {
    let expanded = expand(&worktree_path);
    let mut cmd = git_cmd(&expanded);
    cmd.arg("stash").arg("push");
    if include_untracked { cmd.arg("--include-untracked"); }
    if keep_index { cmd.arg("--keep-index"); }
    if !message.is_empty() { cmd.args(["-m", &message]); }
    if !paths.is_empty() {
        cmd.arg("--");
        for path in &paths { cmd.arg(path); }
    }
    let out = cmd.output()?;
    if !out.status.success() {
        return Err(GitError::from_process(&out));
    }
    Ok(())
}

#[tauri::command]
/// Applies a stash and drops it.
pub async fn git_stash_pop(worktree_path: String, index: usize) -> Result<(), GitError> {
    let expanded = expand(&worktree_path);
    let stash_ref = format!("stash@{{{}}}", index);
    let out = git_cmd(&expanded).args(["stash", "pop", &stash_ref]).output()?;
    if !out.status.success() {
        return Err(GitError::from_process(&out));
    }
    Ok(())
}

#[tauri::command]
/// Applies a stash, keeping it in the stack.
pub async fn git_stash_apply(worktree_path: String, index: usize) -> Result<(), GitError> {
    let expanded = expand(&worktree_path);
    let stash_ref = format!("stash@{{{}}}", index);
    let out = git_cmd(&expanded).args(["stash", "apply", &stash_ref]).output()?;
    if !out.status.success() {
        return Err(GitError::from_process(&out));
    }
    Ok(())
}

#[tauri::command]
/// Drops a stash without applying it.
pub async fn git_stash_drop(worktree_path: String, index: usize) -> Result<(), GitError> {
    let expanded = expand(&worktree_path);
    let stash_ref = format!("stash@{{{}}}", index);
    let out = git_cmd(&expanded).args(["stash", "drop", &stash_ref]).output()?;
    if !out.status.success() {
        return Err(GitError::from_process(&out));
    }
    Ok(())
}

#[tauri::command]
/// Diff a stash would apply.
pub async fn git_stash_show(worktree_path: String, index: usize) -> Result<Vec<GitFileDiff>, GitError> {
    let expanded = expand(&worktree_path);
    let stash_ref = format!("stash@{{{}}}", index);
    let raw = run(git_cmd(&expanded).args([
        "stash", "show", "-p", "--no-color", "--unified=3", &stash_ref,
    ]))?;
    Ok(parse_diff(&raw))
}

#[tauri::command]
/// Drops every stash.
pub async fn git_stash_clear(worktree_path: String) -> Result<(), GitError> {
    let expanded = expand(&worktree_path);
    let out = git_cmd(&expanded).args(["stash", "clear"]).output()?;
    if !out.status.success() {
        return Err(GitError::from_process(&out));
    }
    Ok(())
}

#[tauri::command]
/// Relabels a stash by dropping it and re-storing the same commit; the commit is
/// put back unlabelled if the store step fails, so the stash cannot be lost.
pub async fn git_stash_rename(worktree_path: String, index: usize, message: String) -> Result<(), GitError> {
    let expanded = expand(&worktree_path);
    let stash_ref = format!("stash@{{{}}}", index);

    let sha_out = git_cmd(&expanded).args(["rev-parse", &stash_ref]).output()?;
    if !sha_out.status.success() {
        return Err(GitError::from_process(&sha_out));
    }
    let sha = String::from_utf8_lossy(&sha_out.stdout).trim().to_string();

    let drop_out = git_cmd(&expanded).args(["stash", "drop", &stash_ref]).output()?;
    if !drop_out.status.success() {
        return Err(GitError::from_process(&drop_out));
    }
    let store_out = git_cmd(&expanded).args(["stash", "store", "-m", &message, &sha]).output()?;
    if !store_out.status.success() {
        // Recovery: put the stash commit back so the rename can't lose it.
        let _ = git_cmd(&expanded).args(["stash", "store", &sha]).output();
        return Err(GitError::from_process(&store_out));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Discard
// ---------------------------------------------------------------------------

#[tauri::command]
/// Reverts a tracked file to the index, or deletes it outright when untracked.
pub async fn git_discard_file(worktree_path: String, file_path: String) -> Result<(), GitError> {
    let expanded = expand(&worktree_path);

    let tracked = git_cmd(&expanded)
        .args(["ls-files", "--error-unmatch", "--", &file_path])
        .output()?
        .status
        .success();

    if tracked {
        let out = output_retrying_index_lock(git_cmd(&expanded).args(["restore", "--worktree", "--", &file_path]))?;
        if !out.status.success() {
            return Err(GitError::from_process(&out));
        }
    } else {
        let full = Path::new(&expanded).join(&file_path);
        if full.is_dir() {
            fs::remove_dir_all(&full)?;
        } else if full.exists() {
            fs::remove_file(&full)?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Revert
// ---------------------------------------------------------------------------

#[tauri::command]
/// Creates a commit undoing the given one.
pub async fn git_revert_commit(worktree_path: String, commit_hash: String) -> Result<String, GitError> {
    reject_option_like(&commit_hash)?;
    let expanded = expand(&worktree_path);
    let out = git_cmd(&expanded)
        .args(["revert", "--no-edit", &commit_hash])
        .output()?;
    if !out.status.success() {
        return Err(GitError::from_process(&out));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

// ---------------------------------------------------------------------------
// Reset
// ---------------------------------------------------------------------------

#[tauri::command]
/// Moves HEAD to `commit_hash` with the given mode: `soft` keeps the index and
/// the worktree, `mixed` keeps the worktree only, `hard` discards both.
pub async fn git_reset(
    worktree_path: String,
    commit_hash: String,
    mode: String,
) -> Result<(), GitError> {
    reject_option_like(&commit_hash)?;
    let flag = match mode.as_str() {
        "soft" => "--soft",
        "hard" => "--hard",
        _ => "--mixed",
    };
    let expanded = expand(&worktree_path);
    let out = git_cmd(&expanded)
        .args(["reset", flag, &commit_hash])
        .output()?;
    if !out.status.success() {
        return Err(GitError::from_process(&out));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// History
// ---------------------------------------------------------------------------

#[tauri::command]
/// One page of the current branch's history, oldest last.
///
/// This walks HEAD rather than `--all`: the history view shows the branch the
/// user is on. Paging every ref instead put the whole repository's topological
/// order in the page, so on a repository with many branches the current
/// branch's own commits could fall past the first page entirely - and the view,
/// which keeps only what is reachable from HEAD, then had nothing to show.
/// `--all` belongs to the graph, which has `git_graph` for it.
pub async fn git_log(worktree_path: String, limit: usize, offset: usize) -> Result<Vec<GitCommit>, GitError> {
    let expanded = expand(&worktree_path);

    let raw = run(git_cmd(&expanded).args([
        "log",
        "HEAD",
        &format!("--skip={}", offset),
        &format!("-{}", limit),
        "--format=%H%x1f%h%x1f%an%x1f%aI%x1f%s",
    ]))?;

    let commits = raw
        .lines()
        .filter(|l| !l.is_empty())
        .map(|line| {
            let parts: Vec<&str> = line.splitn(5, '\x1f').collect();
            GitCommit {
                hash: parts.first().unwrap_or(&"").to_string(),
                short_hash: parts.get(1).unwrap_or(&"").to_string(),
                author: parts.get(2).unwrap_or(&"").to_string(),
                date: parts.get(3).unwrap_or(&"").to_string(),
                message: parts.get(4).map(|s| s.trim_end()).unwrap_or("").to_string(),
            }
        })
        .collect();

    Ok(commits)
}

// ---------------------------------------------------------------------------
// Tags
// ---------------------------------------------------------------------------

/// A tag, with the commit it points at. An annotated tag carries its own
/// message and tagger; a lightweight one is just a name on a commit.
#[derive(Serialize)]
pub struct GitTag {
    pub name: String,
    pub hash: String,
    #[serde(rename = "shortHash")]
    pub short_hash: String,
    pub subject: String,
    pub message: String,
    pub date: String,
    pub tagger: String,
    pub annotated: bool,
}

/// Every tag in the worktree, most recent first.
#[tauri::command]
pub async fn git_tag_list(worktree_path: String) -> Result<Vec<GitTag>, GitError> {
    let expanded = expand(&worktree_path);
    // `creatordate` sorts annotated and lightweight tags alike; `*objectname`
    // dereferences an annotated tag to the commit it points at, which the bare
    // `objectname` would report as the tag object itself.
    //
    // An annotated tag's body carries its own newlines, so records are split on
    // a trailing RS rather than on line breaks: one tag is not one line.
    //
    // The date is `iso-strict`, not `iso`: the latter's "2026-08-30 12:06:42
    // +0200" is not ISO 8601 and the webview parses it as an invalid date.
    let out = run(git_cmd(&expanded).args([
        "for-each-ref",
        "--sort=-creatordate",
        "--format=%(refname:short)\x1f%(objecttype)\x1f%(objectname)\x1f%(*objectname)\x1f%(creatordate:iso-strict)\x1f%(taggername)\x1f%(subject)\x1f%(contents:body)\x1e",
        "refs/tags",
    ]))?;

    let tags = out
        .split('\x1e')
        .map(|record| record.trim_start_matches('\n'))
        .filter(|record| !record.trim().is_empty())
        .map(|record| {
            let parts: Vec<&str> = record.splitn(8, '\x1f').collect();
            let annotated = parts.get(1).copied().unwrap_or("") == "tag";
            let tag_object = parts.get(2).copied().unwrap_or("");
            let peeled = parts.get(3).copied().unwrap_or("");
            let hash = if annotated && !peeled.is_empty() {
                peeled
            } else {
                tag_object
            };
            GitTag {
                name: parts.first().copied().unwrap_or("").to_string(),
                hash: hash.to_string(),
                short_hash: hash.chars().take(7).collect(),
                subject: parts.get(6).copied().unwrap_or("").to_string(),
                message: parts.get(7).map(|s| s.trim_end()).unwrap_or("").to_string(),
                date: parts.get(4).copied().unwrap_or("").to_string(),
                tagger: parts.get(5).copied().unwrap_or("").to_string(),
                annotated,
            }
        })
        .collect();

    Ok(tags)
}

/// Creates a tag on `commit_hash`, or on HEAD when it is empty. A non-empty
/// `message` makes it annotated.
#[tauri::command]
pub async fn git_tag_create(
    worktree_path: String,
    name: String,
    message: String,
    commit_hash: String,
) -> Result<(), GitError> {
    let expanded = expand(&worktree_path);
    reject_option_like(&name)?;

    let mut args: Vec<String> = vec!["tag".into()];
    if !message.trim().is_empty() {
        args.push("-a".into());
        args.push("-m".into());
        args.push(message);
    }
    args.push(name);
    if !commit_hash.trim().is_empty() {
        reject_option_like(&commit_hash)?;
        args.push(commit_hash);
    }

    let out = git_cmd(&expanded).args(&args).output()?;
    if !out.status.success() {
        return Err(GitError::from_process(&out));
    }
    Ok(())
}

/// Deletes a tag locally. The remote keeps its own copy until it is deleted too.
#[tauri::command]
pub async fn git_tag_delete(worktree_path: String, name: String) -> Result<(), GitError> {
    let expanded = expand(&worktree_path);
    reject_option_like(&name)?;
    let out = git_cmd(&expanded).args(["tag", "-d", &name]).output()?;
    if !out.status.success() {
        return Err(GitError::from_process(&out));
    }
    Ok(())
}

/// Pushes one tag to `remote`.
#[tauri::command]
pub async fn git_tag_push(
    worktree_path: String,
    remote: String,
    name: String,
) -> Result<(), GitError> {
    let expanded = expand(&worktree_path);
    reject_option_like(&name)?;
    reject_option_like(&remote)?;
    let out = git_cmd(&expanded)
        .args(["push", &remote, &format!("refs/tags/{name}")])
        .output()?;
    if !out.status.success() {
        return Err(GitError::from_process(&out));
    }
    Ok(())
}

/// Deletes a tag on `remote`, leaving the local one alone.
#[tauri::command]
pub async fn git_tag_delete_remote(
    worktree_path: String,
    remote: String,
    name: String,
) -> Result<(), GitError> {
    let expanded = expand(&worktree_path);
    reject_option_like(&name)?;
    reject_option_like(&remote)?;
    let out = git_cmd(&expanded)
        .args(["push", &remote, "--delete", &format!("refs/tags/{name}")])
        .output()?;
    if !out.status.success() {
        return Err(GitError::from_process(&out));
    }
    Ok(())
}

/// Names of the tags `remote` holds, read from the remote itself: git keeps no
/// local record of which tags were pushed, so this is the only way to know.
#[tauri::command]
pub async fn git_tag_remote_list(worktree_path: String, remote: String) -> Result<Vec<String>, GitError> {
    let expanded = expand(&worktree_path);
    reject_option_like(&remote)?;
    let out = run(git_cmd(&expanded)
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["ls-remote", "--tags", "--refs", &remote]))?;
    Ok(parse_remote_tags(&out))
}

/// Tag names out of `ls-remote --tags --refs` lines: `<hash>\trefs/tags/<name>`.
fn parse_remote_tags(raw: &str) -> Vec<String> {
    raw.lines()
        .filter_map(|line| line.split('\t').nth(1))
        .filter_map(|r| r.strip_prefix("refs/tags/"))
        .map(String::from)
        .collect()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_remotes_folds_fetch_and_push_lines() {
        let raw = "origin\tgit@host:a/b.git (fetch)\norigin\tgit@host:a/b.git (push)\nfork\thttps://x/y (fetch)\nfork\thttps://x/z (push)\n";
        assert_eq!(parse_remotes(raw), vec![
            GitRemote { name: "origin".into(), fetch_url: "git@host:a/b.git".into(), push_url: "git@host:a/b.git".into() },
            GitRemote { name: "fork".into(), fetch_url: "https://x/y".into(), push_url: "https://x/z".into() },
        ]);
    }

    #[test]
    fn parse_remotes_of_a_repository_without_any_is_empty() {
        assert!(parse_remotes("").is_empty());
    }

    #[test]
    fn parse_stash_graph_keeps_the_base_commit_as_only_parent() {
        let raw = "s1\x1fs1\x1fbase idx untracked\x1fAda\x1f2026-01-01T00:00:00Z\x1fstash@{0}\x1fa@b\x1fAda\x1f2026-01-01T00:00:00Z\x1fWIP on main: abc two\n";
        let stashes = parse_stash_graph(raw);
        assert_eq!(stashes[0].parents, vec!["base"]);
        assert_eq!(stashes[0].refs, vec!["stash@{0}"]);
        assert_eq!(stashes[0].message, "WIP on main: abc two");
    }

    #[test]
    fn parse_remote_tags_keeps_the_names_only() {
        let raw = "abc\trefs/tags/v1.0\ndef\trefs/tags/release/2\n\n";
        assert_eq!(parse_remote_tags(raw), vec!["v1.0", "release/2"]);
    }

    #[test]
    fn parse_graph_reads_every_field_and_keeps_the_subject_whole() {
        let raw = "abc123\x1fabc\x1fp1 p2\x1fAda\x1f2026-01-02T03:04:05+01:00\x1fHEAD -> main, tag: v1\x1fada@example.com\x1fBob\x1f2026-01-03T00:00:00+00:00\x1ffix: a\x1fb\n";
        let commits = parse_graph(raw);
        assert_eq!(commits.len(), 1);
        let c = &commits[0];
        assert_eq!(c.parents, vec!["p1", "p2"]);
        assert_eq!(c.refs, vec!["HEAD -> main", "tag: v1"]);
        assert_eq!(c.author_email, "ada@example.com");
        assert_eq!(c.committer, "Bob");
        assert_eq!(c.committer_date, "2026-01-03T00:00:00+00:00");
        assert_eq!(c.message, "fix: a\x1fb");
    }
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    #[test]
    fn a_removed_project_takes_its_own_roots_and_no_neighbour() {
        let prefixes = vec!["/repos/cairn".to_string(), "/home/u/.cairn/projects/p1/worktrees/".to_string()];
        assert!(belongs_to("/repos/cairn", &prefixes));
        assert!(belongs_to("/home/u/.cairn/projects/p1/worktrees/i1", &prefixes));
        // A name the removed one is a prefix of belongs to another project.
        assert!(!belongs_to("/repos/cairn-legacy", &prefixes));
        assert!(!belongs_to("/home/u/.cairn/projects/p2/worktrees/i1", &prefixes));
        assert!(!belongs_to("/repos/cairn", &[]));
    }

    // --- Pure parser / guard tests (no git required) -----------------------

    #[test]
    fn reject_option_like_rejects_option_like_values() {
        assert!(reject_option_like("main").is_ok());
        assert!(reject_option_like("feature/thing").is_ok());
        assert!(reject_option_like("release-1.2").is_ok());
        assert!(reject_option_like("-rf").is_err());
        assert!(reject_option_like("--upload-pack=evil").is_err());
    }

    #[test]
    fn diff_side_object_names_the_file_on_each_side() {
        assert_eq!(diff_side_object(&DiffSide::Worktree, "a/b.rs").unwrap(), None);
        assert_eq!(diff_side_object(&DiffSide::Index, "a/b.rs").unwrap(), Some(":a/b.rs".into()));
        let rev = DiffSide::Rev { rev: "stash@{1}".into() };
        assert_eq!(diff_side_object(&rev, "a/b.rs").unwrap(), Some("stash@{1}:a/b.rs".into()));
        assert!(diff_side_object(&DiffSide::Rev { rev: "--output=x".into() }, "a").is_err());
    }

    #[test]
    fn count_lines_matches_how_a_diff_numbers_them() {
        assert_eq!(count_lines(b""), 0);
        assert_eq!(count_lines(b"a"), 1);
        assert_eq!(count_lines(b"a\n"), 1);
        assert_eq!(count_lines(b"a\nb"), 2);
        assert_eq!(count_lines(b"a\r\nb\r\n"), 2);
        assert_eq!(count_lines(b"\n"), 1);
    }

    #[tokio::test]
    async fn a_diff_of_an_accented_path_keeps_its_name() {
        let repo = TempRepo::new();
        repo.commit("café.txt", "one\n", "init");
        repo.write("café.txt", "two\n");
        let files = git_diff_unstaged(repo.wt()).await.unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].file_path, "café.txt");
        let side = DiffSide::Worktree;
        let lines = git_file_line_count(repo.wt(), side, "café.txt".into()).await.unwrap();
        assert_eq!(lines, Some(1));
    }

    #[tokio::test]
    async fn a_diff_of_a_path_with_a_space_keeps_its_name() {
        let repo = TempRepo::new();
        repo.commit("my file.txt", "one\n", "init");
        repo.write("my file.txt", "two\n");
        let files = git_diff_unstaged(repo.wt()).await.unwrap();
        assert_eq!(files[0].file_path, "my file.txt");
        let lines = git_file_line_count(repo.wt(), DiffSide::Worktree, "my file.txt".into()).await.unwrap();
        assert_eq!(lines, Some(1));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_symlink_on_the_worktree_side_reveals_nothing() {
        let repo = TempRepo::new();
        repo.write("big.txt", "1\n2\n3\n");
        std::os::unix::fs::symlink("big.txt", repo.path.join("link")).unwrap();
        let content = git_file_on_side(repo.wt(), DiffSide::Worktree, "link".into()).await.unwrap();
        assert_eq!(content, None);
    }

    #[test]
    fn diff_side_deserializes_from_the_frontend_shape() {
        let side: DiffSide = serde_json::from_str(r#"{"kind":"rev","rev":"abc"}"#).unwrap();
        assert_eq!(side, DiffSide::Rev { rev: "abc".into() });
        let side: DiffSide = serde_json::from_str(r#"{"kind":"worktree"}"#).unwrap();
        assert_eq!(side, DiffSide::Worktree);
    }

    #[test]
    fn parse_blame_porcelain_keeps_one_entry_per_line() {
        let raw = "\
1111111111111111111111111111111111111111 1 1 2
author Ada
author-mail <ada@example.com>
author-time 1700000000
author-tz +0000
summary first commit
filename a.txt
\tfirst line
1111111111111111111111111111111111111111 2 2
\tsecond line
2222222222222222222222222222222222222222 3 3 1
author Grace
author-time 1800000000
summary later change
filename a.txt
\tthird line
";
        let blame = parse_blame_porcelain(raw);
        assert_eq!(blame.len(), 3);

        assert_eq!(blame[0].line, 1);
        assert_eq!(blame[0].hash, "1111111");
        assert_eq!(blame[0].author, "Ada");
        assert_eq!(blame[0].timestamp, 1700000000);
        assert_eq!(blame[0].summary, "first commit");

        // A repeated commit prints only the header, so the fields stay empty and
        // the frontend substitutes its placeholders.
        assert_eq!(blame[1].line, 2);
        assert_eq!(blame[1].hash, "1111111");
        assert_eq!(blame[1].author, "");

        assert_eq!(blame[2].line, 3);
        assert_eq!(blame[2].author, "Grace");
        assert_eq!(blame[2].summary, "later change");
    }

    #[test]
    fn parse_blame_porcelain_does_not_read_author_time_as_author() {
        let raw = "\
1111111111111111111111111111111111111111 1 1 1
author-time 1700000000
author-mail <ada@example.com>
\tline
";
        let blame = parse_blame_porcelain(raw);
        assert_eq!(blame[0].author, "");
        assert_eq!(blame[0].timestamp, 1700000000);
    }

    #[test]
    fn parse_blame_porcelain_skips_lines_that_are_not_headers() {
        assert!(parse_blame_porcelain("not a blame header\n").is_empty());
        assert!(parse_blame_porcelain("").is_empty());
        // 40 characters, but not hex.
        assert!(parse_blame_porcelain("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz 1 1 1\n").is_empty());
    }

    #[test]
    fn parse_diff_extracts_path_and_lines() {
        let raw = "\
diff --git a/src/main.rs b/src/main.rs
index 1111111..2222222 100644
--- a/src/main.rs
+++ b/src/main.rs
@@ -1,3 +1,3 @@
 unchanged
-old line
+new line
";
        let files = parse_diff(raw);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].file_path, "src/main.rs");
        assert_eq!(files[0].hunks.len(), 1);
        let lines = &files[0].hunks[0].lines;
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].kind, "context");
        assert_eq!(lines[0].content, "unchanged");
        assert_eq!(lines[1].kind, "remove");
        assert_eq!(lines[1].content, "old line");
        assert_eq!(lines[2].kind, "add");
        assert_eq!(lines[2].content, "new line");
    }

    #[test]
    fn parse_diff_keeps_both_ends_of_a_rename() {
        let raw = "\
diff --git a/old name.txt b/new name.txt
similarity index 100%
rename from old name.txt
rename to new name.txt
diff --git a/d/f.txt b/d/g.txt
similarity index 83%
rename from d/f.txt
rename to d/g.txt
index 442f4e2..6d974a3 100644
--- a/d/f.txt
+++ b/d/g.txt
@@ -3,3 +3,4 @@ y
 v
+u
";
        let files = parse_diff(raw);
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].file_path, "new name.txt");
        assert_eq!(files[0].old_path.as_deref(), Some("old name.txt"));
        assert!(files[0].hunks.is_empty());
        assert_eq!(files[1].file_path, "d/g.txt");
        assert_eq!(files[1].old_path.as_deref(), Some("d/f.txt"));
        assert_eq!(files[1].hunks.len(), 1);
    }

    #[test]
    fn parse_diff_keeps_body_lines_that_look_like_headers() {
        // Regression: a removed line "-- text" prints as "--- text" and an added
        // line "++ text" prints as "+++ text"; these must NOT be dropped as file
        // metadata once we are inside a hunk.
        let raw = "\
diff --git a/notes.md b/notes.md
index 1111111..2222222 100644
--- a/notes.md
+++ b/notes.md
@@ -1,2 +1,2 @@
-- removed dashes
++ added plus
";
        let files = parse_diff(raw);
        let lines = &files[0].hunks[0].lines;
        assert_eq!(lines.len(), 2, "dashed body lines must be preserved");
        assert_eq!(lines[0].kind, "remove");
        assert_eq!(lines[0].content, "- removed dashes");
        assert_eq!(lines[1].kind, "add");
        assert_eq!(lines[1].content, "+ added plus");
    }

    #[test]
    fn parse_diff_skips_no_newline_marker() {
        let raw = "\
diff --git a/f.txt b/f.txt
index 1111111..2222222 100644
--- a/f.txt
+++ b/f.txt
@@ -1 +1 @@
-a
\\ No newline at end of file
+b
";
        let files = parse_diff(raw);
        let lines = &files[0].hunks[0].lines;
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].content, "a");
        assert_eq!(lines[1].content, "b");
    }

    #[test]
    fn parse_diff_truncates_a_file_that_changed_too_much() {
        let mut raw = String::from(
            "diff --git a/big.txt b/big.txt\n--- a/big.txt\n+++ b/big.txt\n@@ -0,0 +1 @@\n",
        );
        for i in 0..(DIFF_MAX_LINES_PER_FILE + 500) {
            raw.push_str(&format!("+line {i}\n"));
        }
        // A second file must start with a clean budget rather than inherit the
        // first one's.
        raw.push_str("diff --git a/small.txt b/small.txt\n--- a/small.txt\n+++ b/small.txt\n@@ -0,0 +1 @@\n+only line\n");

        let files = parse_diff(&raw);
        assert_eq!(files.len(), 2);
        assert!(files[0].truncated);
        let kept: usize = files[0].hunks.iter().map(|h| h.lines.len()).sum();
        assert_eq!(kept, DIFF_MAX_LINES_PER_FILE);
        assert!(!files[1].truncated);
        assert_eq!(files[1].hunks[0].lines.len(), 1);
    }

    #[test]
    fn parse_diff_leaves_an_ordinary_file_untruncated() {
        let raw = "\
diff --git a/f.txt b/f.txt
--- a/f.txt
+++ b/f.txt
@@ -0,0 +1 @@
+one
";
        let files = parse_diff(raw);
        assert!(!files[0].truncated);
    }

    #[test]
    fn parse_diff_handles_multiple_files() {
        let raw = "\
diff --git a/one.txt b/one.txt
--- a/one.txt
+++ b/one.txt
@@ -0,0 +1 @@
+first
diff --git a/two.txt b/two.txt
--- a/two.txt
+++ b/two.txt
@@ -0,0 +1 @@
+second
";
        let files = parse_diff(raw);
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].file_path, "one.txt");
        assert_eq!(files[1].file_path, "two.txt");
    }

    #[test]
    fn parse_stash_subject_variants() {
        assert_eq!(
            parse_stash_subject("WIP on main: 1a2b3c4 add feature"),
            ("main".into(), "add feature".into()),
        );
        // Only a hash, no message: must not leak the hash as the message.
        assert_eq!(
            parse_stash_subject("WIP on main: 1a2b3c4"),
            ("main".into(), String::new()),
        );
        assert_eq!(
            parse_stash_subject("On feature/x: custom label"),
            ("feature/x".into(), "custom label".into()),
        );
        assert_eq!(
            parse_stash_subject("just a raw subject"),
            (String::new(), "just a raw subject".into()),
        );
    }

    // --- Integration tests against a throwaway git repo --------------------

    struct TempRepo {
        path: PathBuf,
    }

    impl TempRepo {
        fn new() -> Self {
            static COUNTER: AtomicU32 = AtomicU32::new(0);
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir()
                .join(format!("cairn-git-test-{}-{}", std::process::id(), n));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            let repo = TempRepo { path };
            repo.git(&["init", "-q", "--initial-branch=master"]);
            repo.git(&["config", "user.name", "Test"]);
            repo.git(&["config", "user.email", "test@example.com"]);
            repo.git(&["config", "commit.gpgsign", "false"]);
            repo
        }

        fn wt(&self) -> String {
            self.path.to_string_lossy().to_string()
        }

        fn config(&self, key: &str) -> String {
            String::from_utf8_lossy(&self.git(&["config", "--local", key]).stdout).trim().to_string()
        }

        fn git(&self, args: &[&str]) -> std::process::Output {
            Command::new("git")
                .current_dir(&self.path)
                .args(args)
                .output()
                .expect("git should be runnable")
        }

        fn write(&self, rel: &str, content: &str) {
            let p = self.path.join(rel);
            if let Some(parent) = p.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(p, content).unwrap();
        }

        fn commit(&self, rel: &str, content: &str, message: &str) {
            self.write(rel, content);
            self.git(&["add", rel]);
            self.git(&["commit", "-q", "-m", message]);
        }
    }

    impl Drop for TempRepo {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    /// A clone of `origin` on master, with `develop` tracking origin/develop one commit behind.
    fn repo_with_stale_develop() -> (TempRepo, TempRepo) {
        let origin = TempRepo::new();
        origin.commit("a.txt", "one\n", "first");
        origin.git(&["branch", "develop"]);
        let local = TempRepo::new();
        local.git(&["remote", "add", "origin", &origin.wt()]);
        local.git(&["fetch", "-q", "origin"]);
        local.git(&["checkout", "-q", "-b", "master", "origin/master"]);
        local.git(&["branch", "--track", "develop", "origin/develop"]);
        origin.git(&["checkout", "-q", "develop"]);
        origin.commit("b.txt", "two\n", "second");
        (origin, local)
    }

    fn rev(repo: &TempRepo, rev: &str) -> String {
        String::from_utf8_lossy(&repo.git(&["rev-parse", rev]).stdout).trim().to_string()
    }

    #[tokio::test]
    async fn fast_forward_branch_moves_a_branch_that_is_not_checked_out() {
        let (origin, local) = repo_with_stale_develop();
        git_fast_forward_branch(local.wt(), "develop".into()).await.unwrap();
        assert_eq!(rev(&local, "develop"), rev(&origin, "develop"));
        assert_eq!(rev(&local, "HEAD"), rev(&local, "master"));
    }

    #[tokio::test]
    async fn fast_forward_branch_refuses_a_diverged_branch() {
        let (_origin, local) = repo_with_stale_develop();
        local.git(&["checkout", "-q", "develop"]);
        local.commit("c.txt", "local\n", "local only");
        local.git(&["checkout", "-q", "master"]);
        let before = rev(&local, "develop");
        let err = git_fast_forward_branch(local.wt(), "develop".into()).await.unwrap_err();
        assert_eq!(err.code, "branch_diverged");
        assert_eq!(rev(&local, "develop"), before);
    }

    #[tokio::test]
    async fn fast_forward_branch_needs_a_tracking_branch() {
        let (_origin, local) = repo_with_stale_develop();
        local.git(&["branch", "solo"]);
        let err = git_fast_forward_branch(local.wt(), "solo".into()).await.unwrap_err();
        assert_eq!(err.code, "branch_no_tracking");
    }

    #[tokio::test]
    async fn fast_forward_branch_leaves_the_checked_out_branch_to_pull() {
        let (_origin, local) = repo_with_stale_develop();
        local.git(&["checkout", "-q", "develop"]);
        let err = git_fast_forward_branch(local.wt(), "develop".into()).await.unwrap_err();
        assert_eq!(err.code, "branch_in_use");
    }

    #[tokio::test]
    async fn tag_list_reports_lightweight_and_annotated_tags() {
        let repo = TempRepo::new();
        repo.commit("a.txt", "one\n", "first");

        git_tag_create(repo.wt(), "v0.1.0".into(), String::new(), String::new())
            .await
            .unwrap();
        repo.commit("b.txt", "two\n", "second");
        git_tag_create(
            repo.wt(),
            "v0.2.0".into(),
            "the second release".into(),
            String::new(),
        )
        .await
        .unwrap();

        let tags = git_tag_list(repo.wt()).await.unwrap();
        assert_eq!(tags.len(), 2);

        let annotated = tags.iter().find(|t| t.name == "v0.2.0").unwrap();
        assert!(annotated.annotated);
        assert_eq!(annotated.subject, "the second release");

        let lightweight = tags.iter().find(|t| t.name == "v0.1.0").unwrap();
        assert!(!lightweight.annotated);

        // An annotated tag must report the commit it points at, not the tag
        // object, so both tags resolve to a real commit in the log.
        let head = run(git_cmd(&repo.wt()).args(["rev-parse", "HEAD"])).unwrap();
        assert_eq!(annotated.hash, head.trim());
        assert_eq!(annotated.short_hash.len(), 7);

        git_tag_delete(repo.wt(), "v0.1.0".into()).await.unwrap();
        let after = git_tag_list(repo.wt()).await.unwrap();
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].name, "v0.2.0");
    }

    /// An annotated tag's body carries newlines: splitting the output on lines
    /// turned one tag into several bogus entries, which inflated the count and
    /// left the list unusable.
    #[tokio::test]
    async fn tag_list_keeps_one_entry_per_tag_with_a_multiline_message() {
        let repo = TempRepo::new();
        repo.commit("a.txt", "one\n", "first");

        repo.git(&["tag", "-a", "v1.0.0", "-m", "title\n\nbody over\nseveral lines"]);
        repo.git(&["tag", "v1.0.1"]);

        let tags = git_tag_list(repo.wt()).await.unwrap();
        assert_eq!(tags.len(), 2);

        let names: Vec<&str> = tags.iter().map(|t| t.name.as_str()).collect();
        assert!(names.contains(&"v1.0.0"));
        assert!(names.contains(&"v1.0.1"));

        let annotated = tags.iter().find(|t| t.name == "v1.0.0").unwrap();
        assert_eq!(annotated.subject, "title");
        // ISO 8601, the only form the webview parses: "YYYY-MM-DDTHH:MM:SS+HH:MM".
        assert!(
            annotated.date.contains('T'),
            "date must be iso-strict, got {}",
            annotated.date
        );
        assert!(annotated.message.contains("several lines"));
        // Every entry must still resolve to a real commit, not to a body fragment.
        assert!(tags.iter().all(|t| t.hash.len() == 40));
    }

    #[tokio::test]
    async fn tag_create_rejects_an_option_like_name() {
        let repo = TempRepo::new();
        repo.commit("a.txt", "one\n", "first");
        assert!(
            git_tag_create(repo.wt(), "--force".into(), String::new(), String::new())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn git_status_categorizes_entries() {
        let repo = TempRepo::new();
        repo.commit("tracked.txt", "one\n", "init");

        repo.write("tracked.txt", "two\n"); // modified, unstaged
        repo.write("untracked.txt", "new\n"); // untracked
        repo.write("staged.txt", "add\n");
        repo.git(&["add", "staged.txt"]); // staged addition

        let status = git_status(repo.wt()).await.unwrap();
        assert_eq!(status.get("tracked.txt").map(String::as_str), Some("modified"));
        assert_eq!(status.get("untracked.txt").map(String::as_str), Some("untracked"));
        assert_eq!(status.get("staged.txt").map(String::as_str), Some("staged-added"));
    }

    #[tokio::test]
    async fn status_full_matches_the_separate_commands() {
        let repo = TempRepo::new();
        repo.commit("tracked.txt", "one\n", "init");
        repo.write("tracked.txt", "two\n");
        repo.write("untracked.txt", "new\n");
        repo.write("staged.txt", "add\n");
        repo.git(&["add", "staged.txt"]);

        let full = git_status_full(repo.wt()).await.unwrap();
        assert!(full.is_git_repo);
        assert_eq!(full.status, git_status(repo.wt()).await.unwrap());

        let changed = git_changed_paths(repo.wt()).await.unwrap();
        assert_eq!(full.changed_paths.staged, changed.staged);
        assert_eq!(full.changed_paths.unstaged, changed.unstaged);
    }

    #[tokio::test]
    async fn status_full_reports_a_plain_directory_as_no_repository() {
        let dir = std::env::temp_dir().join(format!("cairn-not-a-repo-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();

        let full = git_status_full(dir.to_string_lossy().into_owned()).await.unwrap();
        assert!(!full.is_git_repo);
        assert!(full.status.is_empty());

        fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn changed_paths_keeps_the_index_and_worktree_columns_apart() {
        let repo = TempRepo::new();
        repo.commit("both.txt", "one\n", "init");

        // Staged once, then modified again: the badge counts it on both sides,
        // which the single category of `git_status` cannot express.
        repo.write("both.txt", "two\n");
        repo.git(&["add", "both.txt"]);
        repo.write("both.txt", "three\n");

        repo.write("untracked.txt", "new\n");
        repo.write("staged.txt", "add\n");
        repo.git(&["add", "staged.txt"]);

        let changed = git_changed_paths(repo.wt()).await.unwrap();

        assert!(changed.staged.contains(&"both.txt".to_string()));
        assert!(changed.unstaged.contains(&"both.txt".to_string()));
        assert!(changed.staged.contains(&"staged.txt".to_string()));
        assert!(!changed.unstaged.contains(&"staged.txt".to_string()));
        assert!(changed.unstaged.contains(&"untracked.txt".to_string()));
        assert!(!changed.staged.contains(&"untracked.txt".to_string()));
    }

    #[tokio::test]
    async fn discard_untracked_file_deletes_it() {
        let repo = TempRepo::new();
        repo.commit("a.txt", "a\n", "init");
        repo.write("untracked.txt", "junk\n");
        assert!(repo.path.join("untracked.txt").exists());

        git_discard_file(repo.wt(), "untracked.txt".into()).await.unwrap();

        assert!(
            !repo.path.join("untracked.txt").exists(),
            "discarding an untracked file must remove it"
        );
    }

    #[tokio::test]
    async fn discard_tracked_file_reverts_to_head() {
        let repo = TempRepo::new();
        repo.commit("a.txt", "original\n", "init");
        repo.write("a.txt", "modified\n");

        git_discard_file(repo.wt(), "a.txt".into()).await.unwrap();

        let restored = fs::read_to_string(repo.path.join("a.txt")).unwrap();
        assert_eq!(restored, "original\n");
    }

    #[tokio::test]
    async fn stash_rename_relabels_without_losing_the_stash() {
        let repo = TempRepo::new();
        repo.commit("a.txt", "one\n", "init");
        repo.write("a.txt", "two\n");

        git_stash_push(repo.wt(), "old label".into(), false, false, vec![]).await.unwrap();
        let before = git_stash_list(repo.wt()).await.unwrap();
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].message, "old label");

        git_stash_rename(repo.wt(), 0, "new label".into()).await.unwrap();

        let after = git_stash_list(repo.wt()).await.unwrap();
        assert_eq!(after.len(), 1, "rename must not lose or duplicate the stash");
        assert_eq!(after[0].message, "new label");
    }

    fn staged_names(repo: &TempRepo) -> Vec<String> {
        let out = repo.git(&["diff", "--cached", "--name-only"]);
        String::from_utf8_lossy(&out.stdout).lines().map(str::to_string).collect()
    }

    #[test]
    fn reads_never_take_the_index_lock_on_the_side() {
        let cmd = git_cmd("/tmp");
        let optional_locks = cmd.get_envs().find(|(k, _)| *k == "GIT_OPTIONAL_LOCKS").and_then(|(_, v)| v);
        assert_eq!(optional_locks, Some(std::ffi::OsStr::new("0")));
    }

    #[tokio::test]
    async fn stage_files_stages_what_it_can_and_names_what_it_could_not() {
        let repo = TempRepo::new();
        repo.commit("a.txt", "one\n", "a");
        repo.commit("b.txt", "one\n", "b");
        repo.write("a.txt", "two\n");
        repo.write("b.txt", "two\n");

        let error = git_stage_files(repo.wt(), vec!["a.txt".into(), "gone.txt".into(), "b.txt".into()])
            .await
            .unwrap_err();

        assert!(error.raw.contains("gone.txt"), "{}", error.raw);
        assert_eq!(staged_names(&repo), vec!["a.txt", "b.txt"]);
    }

    #[tokio::test]
    async fn stage_files_takes_a_glob_character_literally() {
        let repo = TempRepo::new();
        repo.commit("*.ts", "one\n", "glob");
        repo.commit("x.ts", "one\n", "x");
        repo.write("*.ts", "two\n");
        repo.write("x.ts", "two\n");

        git_stage_files(repo.wt(), vec!["*.ts".into()]).await.unwrap();

        assert_eq!(staged_names(&repo), vec!["*.ts"]);
    }

    #[tokio::test]
    async fn unstage_files_works_before_the_first_commit() {
        let repo = TempRepo::new();
        repo.write("a.txt", "one\n");
        repo.write("b.txt", "one\n");
        repo.git(&["add", "-A"]);

        git_unstage_files(repo.wt(), vec!["a.txt".into(), "b.txt".into()]).await.unwrap();

        let listed = repo.git(&["ls-files"]);
        assert!(String::from_utf8_lossy(&listed.stdout).is_empty());
    }

    #[tokio::test]
    async fn discard_files_restores_tracked_files_and_deletes_new_ones_in_one_call() {
        let repo = TempRepo::new();
        repo.commit("a.txt", "one\n", "a");
        repo.write("a.txt", "two\n");
        repo.write("new.txt", "fresh\n");

        git_discard_files(repo.wt(), vec!["a.txt".into(), "new.txt".into(), "vanished.txt".into()])
            .await
            .unwrap();

        let root = Path::new(&repo.wt()).to_path_buf();
        assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "one\n");
        assert!(!root.join("new.txt").exists());
    }

    #[tokio::test]
    async fn a_write_waits_for_a_lock_another_process_lets_go_of() {
        let repo = TempRepo::new();
        repo.commit("a.txt", "one\n", "a");
        repo.write("a.txt", "two\n");
        let lock = Path::new(&repo.wt()).join(".git").join("index.lock");
        fs::write(&lock, "").unwrap();
        let releaser = {
            let lock = lock.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(120));
                fs::remove_file(lock).unwrap();
            })
        };

        git_stage_file(repo.wt(), "a.txt".into()).await.unwrap();

        releaser.join().unwrap();
        assert_eq!(staged_names(&repo), vec!["a.txt"]);
    }

    #[tokio::test]
    async fn a_lock_nobody_releases_still_fails_as_a_lock() {
        let repo = TempRepo::new();
        repo.commit("a.txt", "one\n", "a");
        repo.write("a.txt", "two\n");
        fs::write(Path::new(&repo.wt()).join(".git").join("index.lock"), "").unwrap();

        let error = git_stage_files(repo.wt(), vec!["a.txt".into()]).await.unwrap_err();

        assert_eq!(error.code, "lock_exists");
    }

    #[tokio::test]
    async fn file_diffs_reads_only_the_paths_asked_for() {
        let repo = TempRepo::new();
        repo.commit("a.txt", "one\n", "a");
        repo.commit("b.txt", "one\n", "b");
        repo.commit("*.ts", "one\n", "glob");
        repo.commit("x.ts", "one\n", "x");
        repo.write("a.txt", "two\n");
        repo.write("b.txt", "two\n");
        repo.write("*.ts", "two\n");
        repo.write("x.ts", "two\n");

        let diffs = git_file_diffs(repo.wt(), vec!["a.txt".into(), "*.ts".into()], vec![]).await.unwrap();

        let paths: Vec<&str> = diffs.unstaged.iter().map(|f| f.file_path.as_str()).collect();
        assert_eq!(paths, vec!["*.ts", "a.txt"]);
        assert!(diffs.staged.is_empty());
    }

    #[tokio::test]
    async fn file_diffs_pairs_a_staged_rename_with_its_source() {
        let repo = TempRepo::new();
        repo.commit("old.txt", "one\ntwo\nthree\n", "init");
        repo.git(&["mv", "old.txt", "new.txt"]);

        let staged = vec![StagedPath { path: "new.txt".into(), old_path: Some("old.txt".into()) }];
        let diffs = git_file_diffs(repo.wt(), vec![], staged).await.unwrap();

        assert_eq!(diffs.staged.len(), 1);
        assert_eq!(diffs.staged[0].file_path, "new.txt");
        assert_eq!(diffs.staged[0].old_path.as_deref(), Some("old.txt"));
    }

    #[tokio::test]
    async fn staged_totals_sum_the_whole_index() {
        let repo = TempRepo::new();
        repo.commit("a.txt", "one\ntwo\n", "init");
        repo.write("a.txt", "one\nthree\nfour\n");
        repo.write("b.txt", "new\n");
        repo.git(&["add", "-A"]);

        let totals = git_staged_totals(repo.wt()).await.unwrap();

        assert_eq!(totals, DiffTotals { added: 3, removed: 1 });
    }

    fn owned(paths: &[&str]) -> Vec<String> {
        paths.iter().map(|p| p.to_string()).collect()
    }

    #[tokio::test]
    async fn unstaged_totals_cover_the_working_tree_and_the_untracked_files() {
        let repo = TempRepo::new();
        repo.commit("a.txt", "one\ntwo\n", "init");
        repo.write("a.txt", "one\nthree\nfour\n");
        repo.write("b.txt", "new\nlast line without newline");
        repo.write("image.png", "\u{0}binary");

        let totals = git_unstaged_totals(repo.wt(), owned(&["a.txt"]), owned(&["b.txt", "image.png"]))
            .await
            .unwrap();

        assert_eq!(totals, DiffTotals { added: 4, removed: 1 });
    }

    #[tokio::test]
    async fn unstaged_totals_follow_an_edit_that_leaves_the_status_as_it_was() {
        let repo = TempRepo::new();
        repo.commit("a.txt", "one\n", "init");
        repo.write("a.txt", "one\ntwo\n");
        repo.write("b.txt", "x\n");
        let count = || git_unstaged_totals(repo.wt(), owned(&["a.txt"]), owned(&["b.txt"]));
        assert_eq!(count().await.unwrap(), DiffTotals { added: 2, removed: 0 });

        repo.write("a.txt", "one\ntwo\nthree\nfour\n");
        repo.write("b.txt", "x\ny\nz\n");

        assert_eq!(count().await.unwrap(), DiffTotals { added: 6, removed: 0 });
    }

    #[tokio::test]
    async fn unstaged_totals_count_again_once_the_index_moved() {
        let repo = TempRepo::new();
        repo.commit("a.txt", "one\n", "init");
        repo.write("a.txt", "one\ntwo\n");
        let count = || git_unstaged_totals(repo.wt(), owned(&["a.txt"]), Vec::new());
        assert_eq!(count().await.unwrap(), DiffTotals { added: 1, removed: 0 });

        repo.git(&["add", "a.txt"]);

        assert_eq!(count().await.unwrap(), DiffTotals { added: 0, removed: 0 });
    }

    #[test]
    fn a_text_file_counts_its_lines_and_a_binary_file_nothing() {
        let repo = TempRepo::new();
        let long = "x\n".repeat(100_000);
        for (content, lines) in [("a\nb\n", 2), ("a\nb", 2), ("", 0), ("\u{0}x", 0), (long.as_str(), 100_000)] {
            repo.write("t.txt", content);
            assert_eq!(text_line_count(&repo.path.join("t.txt")), lines, "{} bytes", content.len());
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_is_not_followed_to_count_its_target() {
        let repo = TempRepo::new();
        repo.write("target.txt", "a\nb\n");
        std::os::unix::fs::symlink(repo.path.join("target.txt"), repo.path.join("link")).unwrap();
        assert_eq!(text_line_count(&repo.path.join("link")), 0);
    }

    #[test]
    fn numstat_keeps_the_destination_of_a_rename() {
        let raw = "4\t0\t\0old 1\t2\tx\0new.txt\0-\t-\timage.png\0";
        let paths: Vec<String> = parse_numstat(raw).into_iter().map(|(p, _, _)| p).collect();
        assert_eq!(paths, ["new.txt", "image.png"]);
    }

    #[test]
    fn numstat_totals_skip_the_paths_of_a_rename_and_count_binaries_as_nothing() {
        let raw = "2\t1\ta.txt\0-\t-\timage.png\04\t0\t\0old 1\t2\tx\0new.txt\0";
        assert_eq!(parse_numstat_totals(raw), DiffTotals { added: 6, removed: 1 });
    }

    #[test]
    fn changed_paths_keep_the_index_code_and_the_rename_source() {
        let changed = parse_changed_paths("R  old.txt -> new.txt\nMM both.txt\nA  added.txt\n?? new.ts\n");
        assert_eq!(changed.staged, vec!["new.txt", "both.txt", "added.txt"]);
        assert_eq!(changed.unstaged, vec!["both.txt", "new.ts"]);
        assert_eq!(changed.staged_codes.get("new.txt").map(String::as_str), Some("R"));
        assert_eq!(changed.staged_codes.get("both.txt").map(String::as_str), Some("M"));
        assert_eq!(changed.renames.get("new.txt").map(String::as_str), Some("old.txt"));
        assert_eq!(changed.renames.len(), 1);
    }

    #[tokio::test]
    async fn check_ignore_answers_for_more_paths_than_an_argument_list_holds() {
        let repo = TempRepo::new();
        repo.commit(".gitignore", "*.log\n", "init");
        let mut paths: Vec<String> =
            (0..60_000).map(|i| format!("some/fairly/deep/directory/tree/file-{i:05}.txt")).collect();
        paths.push("build output.log".into());
        paths.push("café.log".into());

        let ignored = git_check_ignore(repo.wt(), paths).await.unwrap();

        assert_eq!(ignored, vec!["build output.log".to_string(), "café.log".to_string()]);
    }

    #[tokio::test]
    async fn check_ignore_reports_nothing_when_no_path_matches() {
        let repo = TempRepo::new();
        repo.commit(".gitignore", "*.log\n", "init");
        assert!(git_check_ignore(repo.wt(), vec!["a.txt".into()]).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn diff_unstaged_reports_worktree_changes() {
        let repo = TempRepo::new();
        repo.commit("a.txt", "line one\n", "init");
        repo.write("a.txt", "line one changed\n");

        let files = git_diff_unstaged(repo.wt()).await.unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].file_path, "a.txt");
        let kinds: Vec<&str> = files[0].hunks[0].lines.iter().map(|l| l.kind.as_str()).collect();
        assert!(kinds.contains(&"remove"));
        assert!(kinds.contains(&"add"));
    }

    #[tokio::test]
    async fn run_propagates_git_failure() {
        let repo = TempRepo::new();
        repo.commit("a.txt", "a\n", "init");
        // A syntactically valid but nonexistent revision must surface as Err,
        // not a silent empty-but-ok result.
        assert!(git_diff_commit(repo.wt(), "deadbeefdeadbeef".into()).await.is_err());
    }

    #[tokio::test]
    async fn checkout_rejects_dash_prefixed_ref() {
        let repo = TempRepo::new();
        repo.commit("a.txt", "a\n", "init");
        assert!(git_checkout_branch(repo.wt(), "-rf".into()).await.is_err());
    }

    #[tokio::test]
    async fn a_branch_never_suggests_itself_as_its_own_base() {
        let repo = TempRepo::new();
        repo.commit("a.txt", "one\n", "init");
        repo.git(&["checkout", "-q", "-b", "feature"]);
        repo.commit("b.txt", "two\n", "work");

        let out = suggest_base_branches(repo.wt(), "feature".into()).await.unwrap();
        assert!(
            out.iter().all(|s| s.branch != "feature"),
            "a branch compared with itself can never produce a diff",
        );
    }

    #[tokio::test]
    async fn the_nearest_fork_point_is_offered_first() {
        let repo = TempRepo::new();
        repo.commit("a.txt", "one\n", "init");
        // `old` forks early, `recent` forks late: the later fork is the closer base.
        repo.git(&["checkout", "-q", "-b", "old"]);
        repo.git(&["checkout", "-q", "master"]);
        repo.commit("b.txt", "two\n", "more on master");
        repo.commit("c.txt", "three\n", "still more");
        repo.git(&["checkout", "-q", "-b", "recent"]);
        repo.git(&["checkout", "-q", "-b", "feature"]);
        repo.commit("d.txt", "four\n", "the work");

        let out = suggest_base_branches(repo.wt(), "feature".into()).await.unwrap();
        let first = &out.first().expect("a candidate should be found").branch;
        assert!(first == "recent" || first == "master", "got {first}");
        let old = out.iter().find(|s| s.branch == "old").expect("old should be offered too");
        let recent = out.iter().find(|s| s.branch == "recent").unwrap();
        assert!(recent.distance < old.distance, "the later fork must rank closer");
    }

    #[tokio::test]
    async fn a_merge_commit_outranks_a_nearer_fork_point() {
        let repo = TempRepo::new();
        repo.commit("a.txt", "one\n", "init");
        repo.git(&["checkout", "-q", "-b", "release"]);
        repo.commit("r.txt", "rel\n", "release work");
        repo.git(&["checkout", "-q", "master"]);
        repo.git(&["checkout", "-q", "-b", "feature"]);
        // A sibling that forks nearer than the branch this one actually merges.
        repo.git(&["checkout", "-q", "-b", "sibling"]);
        repo.git(&["checkout", "-q", "feature"]);
        repo.commit("f.txt", "feat\n", "the work");
        repo.git(&["merge", "-q", "--no-ff", "-m", "Merge branch 'release' into feature", "release"]);
        repo.git(&["reflog", "expire", "--expire=now", "--all"]);

        let out = suggest_base_branches(repo.wt(), "feature".into()).await.unwrap();
        let first = out.first().expect("a candidate should be found");
        assert_eq!(first.branch, "release", "the named merge is explicit evidence");
        assert_eq!(first.reason, "merge");
    }

    #[tokio::test]
    async fn a_repository_with_nothing_to_compare_yields_nothing() {
        let repo = TempRepo::new();
        repo.commit("a.txt", "one\n", "init");

        let out = suggest_base_branches(repo.wt(), "master".into()).await.unwrap();
        assert!(out.is_empty(), "the only branch cannot be its own base");
    }

    /// The regression: a merge request names its target as a bare branch, but a
    /// worktree that never checked it out only holds it under
    /// `refs/remotes/origin/`. `git diff feat/x...<sha>` then died with
    /// "ambiguous argument", and fetching could not help - the ref was already
    /// there under its remote name.
    #[tokio::test]
    async fn a_branch_only_on_the_remote_resolves_through_origin() {
        let origin = TempRepo::new();
        origin.commit("a.txt", "one\n", "init");
        origin.git(&["checkout", "-q", "-b", "feat/target"]);
        origin.commit("t.txt", "target\n", "target work");
        origin.git(&["checkout", "-q", "master"]);

        let clone = TempRepo::new();
        clone.git(&["remote", "add", "origin", &origin.wt()]);
        clone.git(&["fetch", "-q", "origin"]);
        clone.git(&["checkout", "-q", "-b", "master", "origin/master"]);

        // The bare name is exactly what a merge request hands over, and exactly
        // what the worktree has no local ref for.
        assert!(
            !clone
                .git(&["rev-parse", "--verify", "--quiet", "feat/target^{commit}"])
                .status
                .success(),
            "the local ref must be absent for the test to mean anything",
        );
        assert_eq!(resolve_revision(&clone.wt(), "feat/target"), "origin/feat/target");

        // A local branch and a SHA already resolve and are handed back as they are.
        assert_eq!(resolve_revision(&clone.wt(), "master"), "master");
        let sha = String::from_utf8(clone.git(&["rev-parse", "HEAD"]).stdout).unwrap();
        let sha = sha.trim();
        assert_eq!(resolve_revision(&clone.wt(), sha), sha);
        // Nothing resolves it: handed back untouched so git reports its own error.
        assert_eq!(resolve_revision(&clone.wt(), "no/such/branch"), "no/such/branch");
    }

    /// `git diff` over the range is what actually broke; the resolver is only
    /// useful if the command that carries it now answers.
    #[tokio::test]
    async fn a_diff_against_a_remote_only_base_reads_its_files() {
        let origin = TempRepo::new();
        origin.commit("a.txt", "one\n", "init");
        origin.git(&["checkout", "-q", "-b", "feat/target"]);
        origin.commit("t.txt", "target\n", "target work");
        origin.git(&["checkout", "-q", "master"]);

        let clone = TempRepo::new();
        clone.git(&["remote", "add", "origin", &origin.wt()]);
        clone.git(&["fetch", "-q", "origin"]);
        clone.git(&["checkout", "-q", "-b", "work", "origin/feat/target"]);
        clone.commit("mine.txt", "mine\n", "my work");

        let files = git_diff_files_between(clone.wt(), "feat/target".into(), "HEAD".into())
            .await
            .expect("a remote-only base must not fail the diff");
        assert!(
            files.iter().any(|f| f.file_path == "mine.txt"),
            "the change on top of the remote-only base must be listed",
        );

        assert!(
            git_commit_exists(clone.wt(), "feat/target".into()).await.unwrap(),
            "a remote-only branch is present, so the fetch banner must not show",
        );
    }

    /// The issue #55 layout: a topic cut from `origin/develop`, merged into a
    /// local integration branch, pushed to a second remote, with a branch
    /// stacked on top of it.
    fn topic_with_integration_and_fork() -> (TempRepo, TempRepo, TempRepo) {
        let origin = TempRepo::new();
        origin.commit("a.txt", "one\n", "init");
        origin.git(&["checkout", "-q", "-b", "develop"]);
        origin.commit("d.txt", "dev\n", "develop work");
        origin.git(&["symbolic-ref", "HEAD", "refs/heads/develop"]);

        let fork = TempRepo::new();
        let clone = TempRepo::new();
        clone.git(&["remote", "add", "origin", &origin.wt()]);
        clone.git(&["remote", "add", "fork", &fork.wt()]);
        clone.git(&["fetch", "-q", "origin"]);
        clone.git(&["remote", "set-head", "origin", "develop"]);
        clone.git(&["checkout", "-q", "-b", "develop", "origin/develop"]);
        clone.git(&["branch", "topic", "origin/develop"]);
        clone.git(&["checkout", "-q", "topic"]);
        clone.commit("t.txt", "topic\n", "topic work");
        clone.git(&["push", "-q", "fork", "topic"]);
        clone.git(&["fetch", "-q", "fork"]);
        clone.git(&["checkout", "-q", "-b", "bbb", "develop"]);
        clone.git(&["merge", "-q", "--no-ff", "-m", "integrate", "topic"]);
        clone.git(&["checkout", "-q", "-b", "stacked", "topic"]);
        clone.commit("s.txt", "stacked\n", "stacked work");
        clone.git(&["checkout", "-q", "topic"]);
        (origin, fork, clone)
    }

    #[tokio::test]
    async fn the_reflog_creation_entry_is_offered_first() {
        let (_origin, _fork, clone) = topic_with_integration_and_fork();

        let out = suggest_base_branches(clone.wt(), "topic".into()).await.unwrap();
        let first = out.first().expect("a candidate should be found");
        assert_eq!(first.branch, "origin/develop");
        assert_eq!(first.reason, "created");
    }

    #[tokio::test]
    async fn a_copy_or_a_descendant_of_the_branch_is_never_offered() {
        let (_origin, _fork, clone) = topic_with_integration_and_fork();

        let out = suggest_base_branches(clone.wt(), "topic".into()).await.unwrap();
        let names: Vec<&str> = out.iter().map(|s| s.branch.as_str()).collect();
        for excluded in ["fork/topic", "bbb", "stacked"] {
            assert!(!names.contains(&excluded), "{excluded} offered in {names:?}");
        }
    }

    #[tokio::test]
    async fn a_branch_checked_out_from_its_remote_copy_still_drops_descendants() {
        let origin = TempRepo::new();
        origin.commit("a.txt", "one\n", "init");
        origin.git(&["checkout", "-q", "-b", "develop"]);
        origin.commit("d.txt", "dev\n", "develop work");
        origin.git(&["checkout", "-q", "-b", "topic"]);
        origin.commit("t.txt", "topic\n", "topic work");
        origin.git(&["checkout", "-q", "develop"]);

        let clone = TempRepo::new();
        clone.git(&["remote", "add", "origin", &origin.wt()]);
        clone.git(&["fetch", "-q", "origin"]);
        clone.git(&["remote", "set-head", "origin", "develop"]);
        clone.git(&["checkout", "-q", "-b", "develop", "origin/develop"]);
        clone.git(&["checkout", "-q", "topic"]);
        clone.git(&["checkout", "-q", "-b", "bbb", "develop"]);
        clone.git(&["merge", "-q", "--no-ff", "-m", "integrate", "topic"]);
        clone.git(&["checkout", "-q", "topic"]);

        let out = suggest_base_branches(clone.wt(), "topic".into()).await.unwrap();
        let names: Vec<&str> = out.iter().map(|s| s.branch.as_str()).collect();
        assert!(!names.contains(&"bbb"), "bbb offered in {names:?}");
        assert_eq!(names.first(), Some(&"origin/develop"), "got {names:?}");
    }

    /// Adopting a remote branch creates its local copy through libgit2, whose
    /// reflog names the commit rather than the remote ref.
    #[tokio::test]
    async fn a_remote_branch_adopted_by_cairn_still_drops_descendants() {
        let origin = TempRepo::new();
        origin.commit("a.txt", "one\n", "init");
        origin.git(&["checkout", "-q", "-b", "develop"]);
        origin.commit("d.txt", "dev\n", "develop work");
        origin.git(&["checkout", "-q", "-b", "topic"]);
        origin.commit("t.txt", "topic\n", "topic work");
        origin.git(&["checkout", "-q", "develop"]);

        let clone = TempRepo::new();
        clone.git(&["remote", "add", "origin", &origin.wt()]);
        clone.git(&["fetch", "-q", "origin"]);
        clone.git(&["remote", "set-head", "origin", "develop"]);
        clone.git(&["checkout", "-q", "-b", "bbb", "origin/develop"]);
        clone.git(&["merge", "-q", "--no-ff", "-m", "integrate", "origin/topic"]);

        let assert_base = |out: Vec<BaseSuggestion>| {
            let names: Vec<String> = out.into_iter().map(|s| s.branch).collect();
            assert!(!names.iter().any(|n| n == "bbb"), "bbb offered in {names:?}");
            assert_eq!(names.first().map(String::as_str), Some("origin/develop"), "got {names:?}");
        };
        assert_base(suggest_base_branches(clone.wt(), "origin/topic".into()).await.unwrap());

        let repo = Repository::open(&clone.path).unwrap();
        let tip = repo.revparse_single("refs/remotes/origin/topic").unwrap().peel_to_commit().unwrap();
        repo.branch("topic", &tip, false).unwrap();
        assert_base(suggest_base_branches(clone.wt(), "topic".into()).await.unwrap());
    }

    #[tokio::test]
    async fn a_remote_branch_with_a_local_copy_reads_the_local_reflog() {
        let (_origin, _fork, clone) = topic_with_integration_and_fork();

        let out = suggest_base_branches(clone.wt(), "fork/topic".into()).await.unwrap();
        let names: Vec<&str> = out.iter().map(|s| s.branch.as_str()).collect();
        for excluded in ["topic", "fork/topic", "bbb", "stacked"] {
            assert!(!names.contains(&excluded), "{excluded} offered in {names:?}");
        }
        let first = out.first().expect("a candidate should be found");
        assert_eq!((first.branch.as_str(), first.reason.as_str()), ("origin/develop", "created"));
    }

    #[tokio::test]
    async fn a_branch_checked_out_from_its_remote_copy_ranks_a_pushed_stacked_branch_last() {
        let origin = TempRepo::new();
        origin.commit("a.txt", "one\n", "init");
        origin.git(&["checkout", "-q", "-b", "develop"]);
        origin.commit("d.txt", "dev\n", "develop work");
        origin.git(&["checkout", "-q", "-b", "topic"]);
        origin.commit("t.txt", "topic\n", "topic work");
        origin.git(&["checkout", "-q", "-b", "stacked"]);
        origin.commit("s.txt", "stacked\n", "stacked work");
        origin.git(&["checkout", "-q", "develop"]);

        let clone = TempRepo::new();
        clone.git(&["remote", "add", "origin", &origin.wt()]);
        clone.git(&["fetch", "-q", "origin"]);
        clone.git(&["remote", "set-head", "origin", "develop"]);
        clone.git(&["checkout", "-q", "topic"]);

        let out = suggest_base_branches(clone.wt(), "topic".into()).await.unwrap();
        let names: Vec<&str> = out.iter().map(|s| s.branch.as_str()).collect();
        assert_eq!(names.first(), Some(&"origin/develop"), "got {names:?}");
        assert_eq!(names.last(), Some(&"origin/stacked"), "got {names:?}");
    }

    /// A branch cut from `develop` on the forge, with no commit yet, checked
    /// out from its remote copy once `develop` moved on, while the remote's
    /// default branch is `master`.
    #[tokio::test]
    async fn a_fresh_branch_checked_out_from_its_remote_copy_keeps_a_base_off_the_default_branch() {
        let origin = TempRepo::new();
        origin.commit("a.txt", "one\n", "init");
        origin.git(&["checkout", "-q", "-b", "develop"]);
        origin.commit("d.txt", "dev\n", "develop work");
        origin.git(&["branch", "topic"]);
        origin.commit("e.txt", "more\n", "more develop work");
        origin.git(&["checkout", "-q", "master"]);

        let clone = TempRepo::new();
        clone.git(&["remote", "add", "origin", &origin.wt()]);
        clone.git(&["fetch", "-q", "origin"]);
        clone.git(&["remote", "set-head", "origin", "master"]);
        clone.git(&["checkout", "-q", "topic"]);

        let out = suggest_base_branches(clone.wt(), "topic".into()).await.unwrap();
        let names: Vec<&str> = out.iter().map(|s| s.branch.as_str()).collect();
        assert!(names.contains(&"origin/develop"), "origin/develop missing from {names:?}");
    }

    #[tokio::test]
    async fn without_a_reflog_the_default_branch_wins_a_tie() {
        let (_origin, _fork, clone) = topic_with_integration_and_fork();
        clone.git(&["reflog", "expire", "--expire=now", "--all"]);

        let out = suggest_base_branches(clone.wt(), "topic".into()).await.unwrap();
        let first = out.first().expect("a candidate should be found");
        assert_eq!(first.reason, "fork");
        assert_eq!(first.branch, "origin/develop");
    }

    #[tokio::test]
    async fn a_branch_created_from_head_takes_the_branch_head_was_on() {
        let repo = TempRepo::new();
        repo.commit("a.txt", "one\n", "init");
        repo.git(&["checkout", "-q", "-b", "develop"]);
        repo.git(&["checkout", "-q", "-b", "feature"]);
        repo.commit("b.txt", "two\n", "work");
        repo.git(&["checkout", "-q", "master"]);
        repo.git(&["checkout", "-q", "feature"]);

        let out = suggest_base_branches(repo.wt(), "feature".into()).await.unwrap();
        let first = out.first().expect("a candidate should be found");
        assert_eq!(first.branch, "develop");
        assert_eq!(first.reason, "created");
    }

    #[tokio::test]
    async fn a_branch_created_from_head_in_another_worktree_takes_its_branch() {
        let repo = TempRepo::new();
        repo.commit("a.txt", "one\n", "init");
        repo.git(&["branch", "develop"]);
        let other = TempRepo::new();
        let wt = format!("{}/wt", other.wt());
        repo.git(&["worktree", "add", "-q", &wt, "develop"]);
        run(git_cmd(&wt).args(["checkout", "-q", "-b", "feature"])).unwrap();

        let out = suggest_base_branches(repo.wt(), "feature".into()).await.unwrap();
        assert_eq!(out.first().map(|s| (s.branch.as_str(), s.reason.as_str())), Some(("develop", "created")));
    }

    #[tokio::test]
    async fn a_later_checkout_of_a_branch_created_from_head_is_not_its_creation() {
        let repo = TempRepo::new();
        repo.commit("a.txt", "one\n", "init");
        repo.git(&["branch", "develop"]);
        let other = TempRepo::new();
        let wt = format!("{}/wt", other.wt());
        let git_at = |dir: &str, time: &str, args: &[&str]| {
            let out = Command::new("git")
                .current_dir(dir)
                .env("GIT_COMMITTER_DATE", format!("{time} +0000"))
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        git_at(&repo.wt(), "1700000000", &["worktree", "add", "-q", &wt, "develop"]);
        git_at(&wt, "1700000000", &["checkout", "-q", "-b", "feature"]);
        git_at(&repo.wt(), "1700000100", &["worktree", "remove", &wt]);
        git_at(&repo.wt(), "1700000100", &["checkout", "-q", "feature"]);

        let out = suggest_base_branches(repo.wt(), "feature".into()).await.unwrap();
        assert!(out.iter().all(|s| s.reason != "created"), "got {:?}", out.iter().map(|s| (&s.branch, &s.reason)).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn a_branch_created_from_a_detached_head_falls_back_to_the_topology() {
        let repo = TempRepo::new();
        repo.commit("a.txt", "one\n", "init");
        repo.git(&["checkout", "-q", "--detach"]);
        repo.git(&["checkout", "-q", "-b", "feature"]);
        repo.commit("b.txt", "two\n", "work");

        let out = suggest_base_branches(repo.wt(), "feature".into()).await.unwrap();
        assert!(out.iter().all(|s| s.reason != "created"));
        assert_eq!(out.first().map(|s| s.branch.as_str()), Some("master"));
    }

    #[tokio::test]
    async fn a_pushed_branch_stacked_on_one_with_commits_is_never_offered() {
        let (_origin, clone) = develop_based_clone();
        clone.git(&["checkout", "-q", "-b", "topic"]);
        clone.commit("t.txt", "t\n", "topic work");
        clone.git(&["checkout", "-q", "-b", "stacked"]);
        clone.commit("s.txt", "s\n", "stacked work");
        clone.git(&["push", "-q", "origin", "stacked"]);
        clone.git(&["fetch", "-q", "origin"]);

        let out = suggest_base_branches(clone.wt(), "topic".into()).await.unwrap();
        let names: Vec<&str> = out.iter().map(|s| s.branch.as_str()).collect();
        assert_eq!(names.first(), Some(&"develop"), "got {names:?}");
        for excluded in ["stacked", "origin/stacked"] {
            assert!(!names.contains(&excluded), "{excluded} offered in {names:?}");
        }
    }

    #[tokio::test]
    async fn a_sibling_busier_than_the_base_does_not_outrank_it() {
        let (_origin, clone) = develop_based_clone();
        clone.git(&["checkout", "-q", "-b", "feat-b"]);
        for i in 0..3 {
            clone.commit(&format!("b{i}.txt"), "b\n", "sibling work");
        }
        clone.git(&["checkout", "-q", "develop"]);
        clone.git(&["checkout", "-q", "-b", "feat-a"]);
        clone.commit("a.txt", "a\n", "work");

        let out = suggest_base_branches(clone.wt(), "feat-a".into()).await.unwrap();
        let first = out.first().expect("a candidate should be found");
        assert_eq!((first.branch.as_str(), first.reason.as_str()), ("develop", "created"));
    }

    /// Work based on `develop` while the remote's default branch is `master`,
    /// as in a git-flow repository.
    fn develop_based_clone() -> (TempRepo, TempRepo) {
        let origin = TempRepo::new();
        origin.commit("a.txt", "one\n", "init");
        origin.git(&["checkout", "-q", "-b", "develop"]);
        origin.commit("d.txt", "dev\n", "develop work");
        origin.git(&["symbolic-ref", "HEAD", "refs/heads/master"]);

        let clone = TempRepo::new();
        clone.git(&["remote", "add", "origin", &origin.wt()]);
        clone.git(&["fetch", "-q", "origin"]);
        clone.git(&["remote", "set-head", "origin", "master"]);
        clone.git(&["checkout", "-q", "-b", "develop", "origin/develop"]);
        (origin, clone)
    }

    fn advance_develop(clone: &TempRepo, commits: usize) {
        clone.git(&["checkout", "-q", "develop"]);
        for i in 0..commits {
            clone.commit(&format!("more{i}.txt"), "more\n", "more develop work");
        }
        clone.git(&["push", "-q", "origin", "develop"]);
        clone.git(&["fetch", "-q", "origin"]);
    }

    #[tokio::test]
    async fn a_fresh_branch_keeps_a_base_that_moved_on_even_off_the_default_branch() {
        let (_origin, clone) = develop_based_clone();
        clone.git(&["checkout", "-q", "-b", "fresh"]);
        advance_develop(&clone, 1);

        let out = suggest_base_branches(clone.wt(), "fresh".into()).await.unwrap();
        let first = out.first().expect("a candidate should be found");
        assert!(
            first.branch == "develop" || first.branch == "origin/develop",
            "got {:?}",
            out.iter().map(|s| s.branch.as_str()).collect::<Vec<_>>(),
        );
    }

    #[tokio::test]
    async fn an_active_base_outranks_a_sibling_cut_from_the_same_point() {
        let (_origin, clone) = develop_based_clone();
        clone.git(&["checkout", "-q", "-b", "feat-b"]);
        clone.commit("b.txt", "b\n", "sibling work");
        clone.git(&["checkout", "-q", "develop"]);
        clone.git(&["checkout", "-q", "-b", "feat-a"]);
        clone.commit("a1.txt", "a1\n", "work");
        clone.commit("a2.txt", "a2\n", "more work");
        advance_develop(&clone, 3);
        clone.git(&["reflog", "expire", "--expire=now", "--all"]);

        let out = suggest_base_branches(clone.wt(), "feat-a".into()).await.unwrap();
        let first = out.first().expect("a candidate should be found");
        assert!(
            first.branch == "develop" || first.branch == "origin/develop",
            "got {:?}",
            out.iter().map(|s| s.branch.as_str()).collect::<Vec<_>>(),
        );
    }

    /// A git-flow repository where the branch was checked out from its remote
    /// copy, so its reflog names no base, and a sibling and an integration
    /// branch were cut from `develop` after it.
    #[tokio::test]
    async fn a_sibling_cut_later_from_the_base_does_not_outrank_it() {
        let origin = TempRepo::new();
        origin.commit("a.txt", "one\n", "init");
        origin.git(&["checkout", "-q", "-b", "develop"]);
        origin.commit("d.txt", "dev\n", "develop work");
        origin.git(&["checkout", "-q", "-b", "topic"]);
        origin.commit("t.txt", "topic\n", "topic work");
        origin.git(&["checkout", "-q", "develop"]);
        origin.commit("e.txt", "more\n", "more develop work");
        origin.git(&["checkout", "-q", "-b", "other"]);
        origin.commit("o.txt", "other\n", "other work");
        origin.git(&["checkout", "-q", "-b", "integration", "develop"]);
        origin.git(&["merge", "-q", "--no-ff", "-m", "integrate", "other"]);
        origin.git(&["checkout", "-q", "master"]);

        let clone = TempRepo::new();
        clone.git(&["remote", "add", "origin", &origin.wt()]);
        clone.git(&["fetch", "-q", "origin"]);
        clone.git(&["remote", "set-head", "origin", "master"]);
        clone.git(&["checkout", "-q", "topic"]);

        let out = suggest_base_branches(clone.wt(), "topic".into()).await.unwrap();
        let names: Vec<&str> = out.iter().map(|s| s.branch.as_str()).collect();
        assert_eq!(names.first(), Some(&"origin/develop"), "got {names:?}");
    }

    #[tokio::test]
    async fn a_ref_that_looks_like_an_option_is_refused() {
        let repo = TempRepo::new();
        repo.commit("a.txt", "one\n", "init");
        assert!(suggest_base_branches(repo.wt(), "--upload-pack=evil".into()).await.is_err());
    }

    #[test]
    fn a_profile_is_written_into_the_repository_config() {
        let repo = TempRepo::new();
        write_identity(&repo.wt(), "Ada", "ada@example.com").unwrap();
        assert_eq!(repo.config("user.name"), "Ada");
        assert_eq!(repo.config("user.email"), "ada@example.com");
    }

    #[test]
    fn the_default_takes_back_what_the_profile_wrote() {
        let repo = TempRepo::new();
        write_identity(&repo.wt(), "Ada", "ada@example.com").unwrap();
        clear_identity(&repo.wt(), "Ada", "ada@example.com").unwrap();
        assert_eq!(repo.config("user.name"), "");
        assert_eq!(repo.config("user.email"), "");
    }

    #[test]
    fn an_identity_set_by_hand_survives_the_default() {
        let repo = TempRepo::new();
        clear_identity(&repo.wt(), "Ada", "ada@example.com").unwrap();
        assert_eq!(repo.config("user.name"), "Test");
        assert_eq!(repo.config("user.email"), "test@example.com");
    }

    #[test]
    fn a_folder_without_a_repository_is_left_alone() {
        let dir = std::env::temp_dir().join(format!("cairn-identity-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.to_string_lossy().to_string();
        assert!(write_identity(&path, "Ada", "ada@example.com").is_ok());
        assert!(clear_identity(&path, "Ada", "ada@example.com").is_ok());
        assert!(!dir.join(".git").exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
