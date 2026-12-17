// Copyright (C) 2026 Benjamin Bonneton and the Cairn Foundry contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

// Git operations of the review and git views, every one backed by a dedicated
// Rust command that classifies its failures into a GitError.

import { invoke } from "@tauri-apps/api/core";
import { dedupeInflight, invalidateSettled, shareSettled } from "./inflight";

/** One line of a diff, already classified by the Rust side. */
export type DiffLine = {
	kind: "add" | "remove" | "context";
	content: string;
};

/** A hunk with its raw `@@` header kept for display. */
export type GitDiffHunk = {
	header: string;
	lines: DiffLine[];
};

/** Every hunk of one file; `filePath` is relative to the worktree root. */
export type GitFileDiff = {
	filePath: string;
	hunks: GitDiffHunk[];
	/**
	 * The file changed more than the diff keeps, and what follows was dropped.
	 * The view says so rather than passing a partial diff off as the whole one.
	 */
	truncated?: boolean;
	/** The path the file had before, when git detected a rename. */
	oldPath?: string;
};

// Wire values emitted by the Rust `git_status` command. Staged entries carry a
// `staged-` prefix describing the index change; unstaged worktree changes are
// `modified` / `deleted` / `untracked`.
export type GitFileStatusValue =
	| "staged-added"
	| "staged-deleted"
	| "staged-renamed"
	| "staged-copied"
	| "staged-modified"
	| "modified"
	| "deleted"
	| "untracked"
	| "conflicted";

/** Worktree status keyed by path relative to its root. */
export type GitFileStatus = Record<string, GitFileStatusValue>;

/** A commit in the history list. The list walks HEAD, so every row is on the current branch. */
export type GitCommit = {
	hash: string;
	shortHash: string;
	author: string;
	date: string;
	message: string;
};

/** Standing against the upstream; the counts are 0 when `hasUpstream` is false. */
export type RemoteStatus = {
	ahead: number;
	behind: number;
	remote: string;
	hasUpstream: boolean;
};

/** Which multi-step operation is halfway through, if any. */
export type GitOperationKind = "rebase" | "merge" | "cherry-pick" | "none";

/**
 * State of an interrupted merge or rebase. `structuralFiles` are the conflicts
 * git cannot present as text (delete against modify, and the like); `current`
 * and `total` count rebase steps and stay at 0 for a merge.
 */
export type GitOperationState = {
	kind: GitOperationKind;
	conflictedFiles: string[];
	structuralFiles: string[];
	head: string;
	current: number;
	total: number;
};

/** Every failure the Rust classifier can name; mirrored there and in the i18n keys. */
export const GIT_ERROR_CODES = [
	"lock_exists",
	"auth_required",
	"auth_failed",
	"protected_branch",
	"hook_rejected",
	"permission_denied",
	"remote_not_found",
	"remote_unreachable",
	"no_remote",
	"network_unreachable",
	"no_upstream",
	"non_fast_forward",
	"dirty_worktree",
	"unresolved_conflict",
	"operation_in_progress",
	"identity_missing",
	"nothing_to_commit",
	"detached_head",
	"branch_exists",
	"branch_in_use",
	"branch_not_merged",
	"branch_diverged",
	"branch_no_tracking",
	"ref_not_found",
	"no_disk_space",
	"invalid_ref",
	"path_missing",
	"path_not_directory",
	"not_a_repository",
	"bare_repository",
	"git_unavailable",
	"unknown",
] as const;

export type GitErrorCode = (typeof GIT_ERROR_CODES)[number];

/** A classified git failure; `raw` keeps the original stderr for display. */
export type GitError = {
	code: GitErrorCode;
	raw: string;
	context?: string;
};

/** Guards a code coming from outside, an older backend included. */
export function isKnownGitErrorCode(code: string): code is GitErrorCode {
	return (GIT_ERROR_CODES as readonly string[]).includes(code);
}

/** Shape check only: the code is not verified against GIT_ERROR_CODES. */
function isGitError(value: unknown): value is GitError {
	return (
		typeof value === "object" &&
		value !== null &&
		typeof (value as GitError).code === "string" &&
		typeof (value as GitError).raw === "string"
	);
}

// Normalizes anything thrown by an `invoke()` call into a `GitError`, so a
// rejection that never reached the classifier still carries its raw text.
export function toGitError(value: unknown): GitError {
	if (isGitError(value)) return value;
	return { code: "unknown", raw: String(value) };
}

/**
 * Outcome of an operation that can stop on conflicts. Conflicts are not an
 * error: they come back as `ok` with `hasConflicts`, only a real failure throws.
 */
export type GitOpResult = {
	ok: boolean;
	hasConflicts: boolean;
	conflictedFiles: string[];
	output: string;
};

/** False rather than throwing when the path is not a repository. */
export async function isGitRepo(worktreePath: string): Promise<boolean> {
	return invoke("is_git_repo", { worktreePath });
}

/** Drops the backend's cached "this path is a worktree root" answers for a removed project. */
export async function forgetRepoRoots(
	projectId: string,
	projectPath: string,
): Promise<void> {
	return invoke("git_forget_repo_roots", { projectId, projectPath });
}

/** The paths behind the change badges, with no diff content attached. */
export interface GitChangedPaths {
	staged: string[];
	unstaged: string[];
	/** The index column of each staged path: `A`, `M`, `D`, `R`, `C`... */
	stagedCodes?: Record<string, string>;
	/** Staged renames and copies, destination to source. */
	renames?: Record<string, string>;
}

/** Which files changed on either side of the index, without reading the diffs. */
export async function getChangedPaths(
	worktreePath: string,
): Promise<GitChangedPaths> {
	return invoke("git_changed_paths", { worktreePath });
}

/** Status, changed paths and the repository check, from a single git process. */
export interface GitStatusFull {
	isGitRepo: boolean;
	status: GitFileStatus;
	changedPaths: GitChangedPaths;
}

/** The poll's whole read in one round trip; null when nothing changed since `knownVersion`. */
export interface GitSnapshot {
	version: string;
	/** The commit HEAD points at, empty in a repository without commits. */
	head: string;
	status: GitStatusFull;
	currentBranch: string;
	remoteStatus: RemoteStatus;
	operationState: GitOperationState;
}

/**
 * How long a snapshot read stays claimable by a second caller. It spans the
 * hover that prefetches a project to the click that opens it, and no more.
 */
const PREFETCH_TTL_MS = 2_000;

export async function getSnapshot(
	worktreePath: string,
	knownVersion: string,
): Promise<GitSnapshot | null> {
	const key = `snapshot:${worktreePath}:${knownVersion}`;
	const run = () =>
		invoke<GitSnapshot | null>("git_snapshot", { worktreePath, knownVersion });
	// Only the first read of a worktree is shared after it settles. A caller that
	// knows a version is refreshing something it has already seen - the poll, and
	// every read that follows a write - and must see the repository as it is now.
	if (knownVersion !== "") {
		// A versioned read is the fresh truth, so the shared entry for this
		// worktree stops standing in for it - otherwise leaving a project and
		// coming straight back could serve what it looked like before a write.
		invalidateSettled(`snapshot:${worktreePath}:`);
		return dedupeInflight(key, run);
	}
	return shareSettled(key, PREFETCH_TTL_MS, run);
}

/** What the status poll reads: everything above in one call. */
export async function getStatusFull(
	worktreePath: string,
): Promise<GitStatusFull> {
	return dedupeInflight(`status-full:${worktreePath}`, () =>
		invoke("git_status_full", { worktreePath }),
	);
}

/** Keeps only the paths git actually ignores. */
export async function checkIgnore(
	worktreePath: string,
	paths: string[],
): Promise<string[]> {
	return invoke("git_check_ignore", { worktreePath, paths });
}

/** Contents of the repository-local ignore file, empty when it does not exist yet. */
export async function readExclude(worktreePath: string): Promise<string> {
	return invoke("git_read_exclude", { worktreePath });
}

/** Replaces the repository-local ignore file. */
export async function initRepository(worktreePath: string): Promise<void> {
	return invoke("git_init", { worktreePath });
}

export async function writeExclude(
	worktreePath: string,
	content: string,
): Promise<void> {
	return invoke("git_write_exclude", { worktreePath, content });
}

/** Worktree against index: everything not staged yet. */
export async function getDiffUnstaged(
	worktreePath: string,
): Promise<GitFileDiff[]> {
	return invoke("git_diff_unstaged", { worktreePath });
}

/** A staged path to diff, with the source of a rename so git pairs the two. */
export interface StagedPath {
	path: string;
	oldPath?: string;
}

/** The diffs of some paths, on both sides of the index. */
export interface GitFileDiffs {
	unstaged: GitFileDiff[];
	staged: GitFileDiff[];
}

/** Diffs of the given paths only: the cards on screen, never the whole worktree. */
export async function getFileDiffs(
	worktreePath: string,
	unstaged: string[],
	staged: StagedPath[],
): Promise<GitFileDiffs> {
	return invoke("git_file_diffs", { worktreePath, unstaged, staged });
}

/** Lines added and removed across the whole index. */
export interface DiffTotals {
	added: number;
	removed: number;
}

export async function getStagedTotals(
	worktreePath: string,
): Promise<DiffTotals> {
	return invoke("git_staged_totals", { worktreePath });
}

/** The modified paths against the index, plus the untracked ones counted whole. */
export async function getUnstagedTotals(
	worktreePath: string,
	modified: string[],
	untracked: string[],
): Promise<DiffTotals> {
	return invoke("git_unstaged_totals", { worktreePath, modified, untracked });
}

/** Index against HEAD: what the next commit would contain. */
export async function getDiffStaged(
	worktreePath: string,
): Promise<GitFileDiff[]> {
	return invoke("git_diff_staged", { worktreePath });
}

export type GitChangedFile = {
	filePath: string;
	status: "A" | "M" | "D";
	additions: number;
	deletions: number;
};

export type GitFileBetween = {
	oldContent: string | null;
	newContent: string | null;
};

/** Files changed by `base...head`, with their line counts. */
export async function getDiffFilesBetween(
	worktreePath: string,
	base: string,
	head: string,
): Promise<GitChangedFile[]> {
	return invoke("git_diff_files_between", { worktreePath, base, head });
}

/** One file on both sides of `base...head`. */
export async function getDiffFileBetween(
	worktreePath: string,
	base: string,
	head: string,
	filePath: string,
): Promise<GitFileBetween> {
	return invoke("git_diff_file_between", {
		worktreePath,
		base,
		head,
		filePath,
	});
}

/** Whether the commit is present in the worktree. */
export async function commitExists(
	worktreePath: string,
	commitHash: string,
): Promise<boolean> {
	return invoke("git_commit_exists", { worktreePath, commitHash });
}

/** Committed content of a file, null when it is untracked or binary. */
export async function getFileAtHead(
	worktreePath: string,
	filePath: string,
): Promise<string | null> {
	return invoke("git_file_at_head", { worktreePath, filePath });
}

/** Staged content of a file, null when it is untracked or binary. */
export async function getFileInIndex(
	worktreePath: string,
	filePath: string,
): Promise<string | null> {
	return invoke("git_file_in_index", { worktreePath, filePath });
}

/** Where the new side of a diff lives: the worktree, the index, or a commit-ish. */
export type DiffSide =
	| { kind: "worktree" }
	| { kind: "index" }
	| { kind: "rev"; rev: string };

/** Content of a file on the new side of a diff, null when it does not exist there. */
export async function getFileOnSide(
	worktreePath: string,
	side: DiffSide,
	filePath: string,
): Promise<string | null> {
	return invoke("git_file_on_side", { worktreePath, side, filePath });
}

const LINE_COUNT_CONCURRENCY = 4;
let runningLineCounts = 0;
const waitingLineCounts: Array<() => void> = [];

/** Every card of a commit asks at once; capped so they do not each hold a worker on a `git show`. */
async function withLineCountSlot<T>(task: () => Promise<T>): Promise<T> {
	if (runningLineCounts >= LINE_COUNT_CONCURRENCY) {
		await new Promise<void>((resolve) => waitingLineCounts.push(resolve));
	}
	runningLineCounts++;
	try {
		return await task();
	} finally {
		runningLineCounts--;
		waitingLineCounts.shift()?.();
	}
}

/** Number of lines of a file on the new side of a diff, null when it does not exist there. */
export async function getFileLineCount(
	worktreePath: string,
	side: DiffSide,
	filePath: string,
): Promise<number | null> {
	return withLineCountSlot(() =>
		invoke("git_file_line_count", { worktreePath, side, filePath }),
	);
}

/** Stages one path, a deletion included. */
export async function stageFile(
	worktreePath: string,
	filePath: string,
): Promise<void> {
	return invoke("git_stage_file", { worktreePath, filePath });
}

/** Unstages one path, leaving the worktree copy alone. */
export async function unstageFile(
	worktreePath: string,
	filePath: string,
): Promise<void> {
	return invoke("git_unstage_file", { worktreePath, filePath });
}

/**
 * A selection in one call. The paths that can go through do; the error, if
 * any, names every one that could not.
 */
export async function stageFiles(
	worktreePath: string,
	filePaths: string[],
): Promise<void> {
	return invoke("git_stage_files", { worktreePath, filePaths });
}

export async function unstageFiles(
	worktreePath: string,
	filePaths: string[],
): Promise<void> {
	return invoke("git_unstage_files", { worktreePath, filePaths });
}

/** Stages every change, untracked files included. */
export async function stageAll(worktreePath: string): Promise<void> {
	return invoke("git_stage_all", { worktreePath });
}

/** Empties the index back to HEAD, leaving the worktree alone. */
export async function unstageAll(worktreePath: string): Promise<void> {
	return invoke("git_unstage_all", { worktreePath });
}

/** Configured commit identity; the fields are empty when git has none set. */
export type GitIdentity = {
	name: string;
	email: string;
};

/** Commit flags; an omitted author falls back to the configured identity. */
export type CommitOptions = {
	noVerify?: boolean;
	signOff?: boolean;
	allowEmpty?: boolean;
	authorName?: string;
	authorEmail?: string;
};

/** Resolved user.name and user.email for this worktree. */
export async function getIdentity(worktreePath: string): Promise<GitIdentity> {
	return invoke("git_get_identity", { worktreePath });
}

/**
 * Commits the index and answers with the new hash. The options are flattened
 * into the payload, an unset author being an empty string rather than absent.
 */
export async function commit(
	worktreePath: string,
	message: string,
	options: CommitOptions = {},
): Promise<string> {
	return invoke("git_commit", {
		worktreePath,
		message,
		noVerify: options.noVerify ?? false,
		signOff: options.signOff ?? false,
		allowEmpty: options.allowEmpty ?? false,
		authorName: options.authorName ?? "",
		authorEmail: options.authorEmail ?? "",
	});
}

/** Rewrites HEAD with the staged changes, so the hash always changes. */
export async function amendCommit(
	worktreePath: string,
	message: string,
	options: Pick<
		CommitOptions,
		"noVerify" | "signOff" | "authorName" | "authorEmail"
	> = {},
): Promise<string> {
	return invoke("git_amend_commit", {
		worktreePath,
		message,
		noVerify: options.noVerify ?? false,
		signOff: options.signOff ?? false,
		authorName: options.authorName ?? "",
		authorEmail: options.authorEmail ?? "",
	});
}

/** Checked-out branch name, or the short hash when HEAD is detached. */
export async function getCurrentBranch(worktreePath: string): Promise<string> {
	return invoke("git_current_branch", { worktreePath });
}

/** Switches branch; fails rather than discarding conflicting local changes. */
export async function checkoutBranch(
	worktreePath: string,
	branchName: string,
): Promise<void> {
	return invoke("git_checkout_branch", { worktreePath, branchName });
}

/** Creates a branch off `fromBranch` and checks it out. */
export async function createBranch(
	worktreePath: string,
	branchName: string,
	fromBranch: string,
): Promise<void> {
	return invoke("git_create_branch", { worktreePath, branchName, fromBranch });
}

/**
 * Deletes a local branch; without `force` an unmerged one comes back as
 * `branch_not_merged`.
 */
export async function deleteBranch(
	worktreePath: string,
	branchName: string,
	force: boolean,
): Promise<void> {
	return invoke("git_delete_branch", { worktreePath, branchName, force });
}

/** Deletes a branch on the remote, leaving the local one alone. */
/** Fast-forwards a branch that is not checked out to its upstream. */
export async function fastForwardBranch(
	worktreePath: string,
	branchName: string,
): Promise<void> {
	return invoke("git_fast_forward_branch", { worktreePath, branchName });
}

export async function deleteRemoteBranch(
	worktreePath: string,
	remote: string,
	branchName: string,
): Promise<void> {
	return invoke("git_delete_remote_branch", {
		worktreePath,
		remote,
		branchName,
	});
}

/** Renames a local branch. */
export async function renameBranch(
	worktreePath: string,
	oldName: string,
	newName: string,
): Promise<void> {
	return invoke("git_rename_branch", { worktreePath, oldName, newName });
}

/** Pushes and answers with git's own output; `force` is a lease-less force. */
/** How hard a push may overwrite the remote; the dropdown next to the button picks it. */
export type PushMode = "normal" | "force-with-lease" | "force";
/** Which strategy reconciles the divergence on pull. */
export type PullMode = "rebase" | "merge" | "ff-only";

export async function push(
	worktreePath: string,
	setUpstream: boolean,
	branch: string,
	force = false,
	mode: PushMode = "normal",
): Promise<string> {
	return invoke("git_push", { worktreePath, setUpstream, branch, force, mode });
}

/** Pulls; conflicts come back in the result rather than as a rejection. */
export async function pull(
	worktreePath: string,
	mode: PullMode = "rebase",
): Promise<GitOpResult> {
	return invoke("git_pull", { worktreePath, mode });
}

/** Updates the remote refs without touching the worktree. */
export async function fetch(worktreePath: string): Promise<void> {
	return invoke("git_fetch", { worktreePath });
}

/**
 * Deletes `.git/index.lock` after a crash, which is what the `lock_exists`
 * error offers to do. Never call it while another git process may be running.
 */
export async function removeIndexLock(worktreePath: string): Promise<void> {
	return invoke("git_remove_index_lock", { worktreePath });
}

/** Reports an interrupted merge or rebase so the UI can offer to resume it. */
export async function getOperationState(
	worktreePath: string,
): Promise<GitOperationState> {
	return invoke("git_operation_state", { worktreePath });
}

/** Merges a branch in; stops on conflicts, leaving the merge to be resolved. */
export async function merge(
	worktreePath: string,
	branch: string,
): Promise<GitOpResult> {
	return invoke("git_merge", { worktreePath, branch });
}

/** Removes a path from the index and from disk, unlike unstageFile. */
export async function rmFile(
	worktreePath: string,
	filePath: string,
): Promise<void> {
	return invoke("git_rm", { worktreePath, filePath });
}

/** Concludes a merge once the conflicts are staged. */
export async function mergeContinue(
	worktreePath: string,
): Promise<GitOpResult> {
	return invoke("git_merge_continue", { worktreePath });
}

/** Throws the merge away and restores the pre-merge state. */
export async function mergeAbort(worktreePath: string): Promise<void> {
	return invoke("git_merge_abort", { worktreePath });
}

/** Replays the branch onto another; stops on the first conflicting commit. */
export async function rebase(
	worktreePath: string,
	onto: string,
): Promise<GitOpResult> {
	return invoke("git_rebase", { worktreePath, onto });
}

/** Resumes the rebase once the conflicts are staged; can stop again further on. */
export async function rebaseContinue(
	worktreePath: string,
): Promise<GitOpResult> {
	return invoke("git_rebase_continue", { worktreePath });
}

/** Drops the commit being replayed and moves on to the next one. */
export async function rebaseSkip(worktreePath: string): Promise<GitOpResult> {
	return invoke("git_rebase_skip", { worktreePath });
}

/** Unwinds the whole rebase back to where it started. */
export async function rebaseAbort(worktreePath: string): Promise<void> {
	return invoke("git_rebase_abort", { worktreePath });
}

/** Applies commits onto the current branch, oldest first; stops on conflicts. */
export async function cherryPick(
	worktreePath: string,
	commits: string[],
): Promise<GitOpResult> {
	return invoke("git_cherry_pick", { worktreePath, commits });
}

/** Resumes the cherry-pick once the conflicts are staged. */
export async function cherryPickContinue(
	worktreePath: string,
): Promise<GitOpResult> {
	return invoke("git_cherry_pick_continue", { worktreePath });
}

/** Drops the commit being applied and moves on to the next one. */
export async function cherryPickSkip(
	worktreePath: string,
): Promise<GitOpResult> {
	return invoke("git_cherry_pick_skip", { worktreePath });
}

/** Unwinds the whole cherry-pick back to where it started. */
export async function cherryPickAbort(worktreePath: string): Promise<void> {
	return invoke("git_cherry_pick_abort", { worktreePath });
}

/** Ahead and behind counts against the upstream, from the last fetch. */
export async function getRemoteStatus(
	worktreePath: string,
): Promise<RemoteStatus> {
	return invoke("git_remote_status", { worktreePath });
}

/** URL of the origin remote, an empty string when there is none. */
export async function getRemoteUrl(worktreePath: string): Promise<string> {
	return invoke("git_remote_url", { worktreePath });
}

/** A configured remote; the push URL differs from the fetch one only when set apart. */
export type GitRemote = {
	name: string;
	fetchUrl: string;
	pushUrl: string;
};

/** Every configured remote. */
export async function listRemotes(worktreePath: string): Promise<GitRemote[]> {
	return invoke("git_remote_list", { worktreePath });
}

/** Adds a remote without fetching it. */
export async function addRemote(
	worktreePath: string,
	name: string,
	url: string,
): Promise<void> {
	return invoke("git_remote_add", { worktreePath, name, url });
}

/** Renames a remote, its remote-tracking branches with it. */
export async function renameRemote(
	worktreePath: string,
	oldName: string,
	newName: string,
): Promise<void> {
	return invoke("git_remote_rename", { worktreePath, oldName, newName });
}

/** Points a remote at another URL. */
export async function setRemoteUrl(
	worktreePath: string,
	name: string,
	url: string,
): Promise<void> {
	return invoke("git_remote_set_url", { worktreePath, name, url });
}

/** Removes a remote locally; the server is left alone. */
export async function removeRemote(
	worktreePath: string,
	name: string,
): Promise<void> {
	return invoke("git_remote_remove", { worktreePath, name });
}

/** Divergence against a base; `baseRef` is the ref actually resolved for it. */
export type BranchDivergence = {
	ahead: number;
	behind: number;
	baseRef: string;
};

/** Counts commits either side of the merge base with `base`. */
export async function getBranchDivergence(
	worktreePath: string,
	base: string,
): Promise<BranchDivergence> {
	return invoke("git_branch_divergence", { worktreePath, base });
}

/** A page of history, newest first. */
export async function getLog(
	worktreePath: string,
	limit = 50,
	offset = 0,
): Promise<GitCommit[]> {
	return invoke("git_log", { worktreePath, limit, offset });
}

/** Subject of HEAD, used to prefill an amend. */
export async function getHeadMessage(worktreePath: string): Promise<string> {
	return invoke("git_head_message", { worktreePath });
}

/**
 * A commit as the graph needs it: `parents` are what the lanes are drawn from,
 * two of them meaning a merge, and `refs` the branch and tag names pointing here.
 */
export type GitGraphCommit = {
	hash: string;
	shortHash: string;
	message: string;
	author: string;
	authorEmail: string;
	date: string;
	committer: string;
	committerDate: string;
	parents: string[];
	refs: string[];
};

/** A page of history across every branch, unlike getLog which follows HEAD. */
export async function getGraph(
	worktreePath: string,
	limit = 200,
	offset = 0,
): Promise<GitGraphCommit[]> {
	return invoke("git_graph", { worktreePath, limit, offset });
}

/** Every stash as a graph commit, its only parent the commit it was taken on. */
export async function getGraphStashes(
	worktreePath: string,
): Promise<GitGraphCommit[]> {
	return invoke("git_graph_stashes", { worktreePath });
}

/** What a commit changed, against its first parent. */
export async function getDiffCommit(
	worktreePath: string,
	commitHash: string,
): Promise<GitFileDiff[]> {
	return invoke("git_diff_commit", { worktreePath, commitHash });
}

/** Message body of a commit, subject line excluded. */
export async function getCommitBody(
	worktreePath: string,
	commitHash: string,
): Promise<string> {
	return invoke("git_commit_body", { worktreePath, commitHash });
}

/**
 * One stash entry. `index` is its position in the stack, so it shifts as soon
 * as any stash is popped or dropped and must be re-read, never cached.
 */
export type GitStash = {
	index: number;
	name: string;
	message: string;
	branch: string;
	date: string;
	fileCount: number;
};

/** The stash stack, most recent first. */
export async function getStashList(worktreePath: string): Promise<GitStash[]> {
	return invoke("git_stash_list", { worktreePath });
}

/** Stashes the changes; an empty `paths` takes the whole worktree. */
export async function stashPush(
	worktreePath: string,
	message: string,
	includeUntracked: boolean,
	keepIndex: boolean,
	paths: string[] = [],
): Promise<void> {
	return invoke("git_stash_push", {
		worktreePath,
		message,
		includeUntracked,
		keepIndex,
		paths,
	});
}

/** Restores a stash and drops it from the stack. */
export async function stashPop(
	worktreePath: string,
	index: number,
): Promise<void> {
	return invoke("git_stash_pop", { worktreePath, index });
}

/** Restores a stash but keeps it on the stack. */
export async function stashApply(
	worktreePath: string,
	index: number,
): Promise<void> {
	return invoke("git_stash_apply", { worktreePath, index });
}

/** Discards a stash without restoring it. */
export async function stashDrop(
	worktreePath: string,
	index: number,
): Promise<void> {
	return invoke("git_stash_drop", { worktreePath, index });
}

/** What a stash holds, without applying it. */
export async function getStashShow(
	worktreePath: string,
	index: number,
): Promise<GitFileDiff[]> {
	return invoke("git_stash_show", { worktreePath, index });
}

/** Drops every stash at once; there is no undo. */
export async function stashClear(worktreePath: string): Promise<void> {
	return invoke("git_stash_clear", { worktreePath });
}

/** Rewrites a stash message, which git only does by recreating the entry. */
export async function stashRename(
	worktreePath: string,
	index: number,
	message: string,
): Promise<void> {
	return invoke("git_stash_rename", { worktreePath, index, message });
}

/** Commits the inverse of a commit rather than removing it from history. */
export async function revertCommit(
	worktreePath: string,
	commitHash: string,
): Promise<string> {
	return invoke("git_revert_commit", { worktreePath, commitHash });
}

/**
 * What the graph context menu offers on a commit. `cherry-pick` is listed but
 * not wired yet: leaving it out entirely would hide that it is coming, so the
 * menu shows it disabled instead.
 */
export type CommitAction =
	| "copy-hash"
	| "copy-message"
	| "branch-from"
	| "tag-from"
	| "reset-soft"
	| "reset-mixed"
	| "reset-hard"
	| "revert"
	| "cherry-pick"
	| "rebase";

/** Reset modes, from the one that keeps the most work to the one that keeps none. */
export type ResetMode = "soft" | "mixed" | "hard";

/** Moves HEAD to another commit; `hard` also throws away the worktree. */
export async function resetToCommit(
	worktreePath: string,
	commitHash: string,
	mode: ResetMode,
): Promise<void> {
	return invoke("git_reset", { worktreePath, commitHash, mode });
}

/** Restores a file to HEAD, losing its uncommitted changes for good. */
export async function discardFile(
	worktreePath: string,
	filePath: string,
): Promise<void> {
	return invoke("git_discard_file", { worktreePath, filePath });
}

/** Throws away the worktree changes of a selection in one call, like `stageFiles`. */
export async function discardFiles(
	worktreePath: string,
	filePaths: string[],
): Promise<void> {
	return invoke("git_discard_files", { worktreePath, filePaths });
}

/**
 * A tag. `hash` is always the commit it points at: an annotated tag is
 * dereferenced backend-side, so it never reports its own tag object.
 */
export type GitTag = {
	name: string;
	hash: string;
	shortHash: string;
	subject: string;
	message: string;
	date: string;
	tagger: string;
	annotated: boolean;
};

/** Every tag, most recent first. */
export async function getTagList(worktreePath: string): Promise<GitTag[]> {
	return invoke("git_tag_list", { worktreePath });
}

/** Creates a tag; a non-empty `message` makes it annotated, HEAD when no commit. */
export async function tagCreate(
	worktreePath: string,
	name: string,
	message: string,
	commitHash: string,
): Promise<void> {
	return invoke("git_tag_create", {
		worktreePath,
		name,
		message,
		commitHash,
	});
}

/** Deletes a tag locally; the remote keeps its copy. */
export async function tagDelete(
	worktreePath: string,
	name: string,
): Promise<void> {
	return invoke("git_tag_delete", { worktreePath, name });
}

/** Pushes one tag to the remote. */
export async function tagPush(
	worktreePath: string,
	remote: string,
	name: string,
): Promise<void> {
	return invoke("git_tag_push", { worktreePath, remote, name });
}

/** Deletes a tag on the remote, leaving the local one in place. */
export async function tagDeleteRemote(
	worktreePath: string,
	remote: string,
	name: string,
): Promise<void> {
	return invoke("git_tag_delete_remote", { worktreePath, remote, name });
}

/** Names of the tags the remote holds; asks the remote, so it needs the network. */
export async function tagRemoteList(
	worktreePath: string,
	remote: string,
): Promise<string[]> {
	return invoke("git_tag_remote_list", { worktreePath, remote });
}
