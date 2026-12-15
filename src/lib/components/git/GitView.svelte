<!--
  Copyright (C) 2026 Benjamin Bonneton and the Cairn Foundry contributors
  SPDX-License-Identifier: AGPL-3.0-or-later
-->
<script lang="ts">
  /**
   * Main git workspace: staged and unstaged changes, commit box, history, graph and stashes.
   * Dispatches `openFile` with a path and, for a working tree or index diff, the line
   * of its first change, plus `fileDiscarded`, `filesChanged`, `createInstanceFromRef`
   * with a ref, and `goGitSettings` to hand navigation back to the settings screen.
   */
  import { onMount, createEventDispatcher, tick } from 'svelte';
  import Icon from '#lib/components/Icon.svelte';
  import { virtualWindow } from '#lib/utils/virtual-window';
  import Skeleton from '#lib/components/Skeleton.svelte';
  import Deferred from '#lib/components/Deferred.svelte';
  import Spinner from '#lib/components/Spinner.svelte';
  import CopyButton from '#lib/components/CopyButton.svelte';
  import GitDiff from '#lib/components/git/GitDiff.svelte';
  import GraphView from '#lib/components/git/GraphView.svelte';
  import CommitMenu, { commitMenuPosition } from '#lib/components/git/CommitMenu.svelte';
  import StashView from '#lib/components/git/StashView.svelte';
  import TagView from '#lib/components/git/TagView.svelte';
  import BranchView, { type BranchRequest } from '#lib/components/git/BranchView.svelte';
  import BranchCheckout from '#lib/components/git/BranchCheckout.svelte';
  import GitBranchBar from '#lib/components/git/GitBranchBar.svelte';
  import MergeRebaseView from '#lib/components/git/MergeRebaseView.svelte';
  import GitignoreView from '#lib/components/git/GitignoreView.svelte';
  import { readFile, readFilePreview, fileMtimes, isBinaryPath } from '#lib/services/file-service';
  import { getDiffCommit, getCommitBody, toGitError } from '#lib/services/git-service';
  import type { GitFileDiff, GitDiffHunk, GitError, GitFileStatus } from '#lib/services/git-service';
  import { describeGitError } from '#lib/utils/git/git-error';
  import type { GitErrorAction } from '#lib/utils/git/git-error';
  import { t } from '#lib/i18n';
  import { relativeTime } from '#lib/utils/format';
  import {
    git,
    refreshStatus,
    setDiffsWanted,
    setVisibleDiffPaths,
    refreshLog,
    loadMoreLog,
    loadAllLog,
    refreshGraph,
    loadMoreGraph,
    loadAllGraph,
    refreshStashes,
    initRepository,
    refreshTags,
    getStashDiff,
    getHeadCommitMessage,
    stageFile,
    stageFiles,
    unstageFile,
    unstageFiles,
    discardFile,
    discardFiles,
    commitChanges,
    amendLastCommit,
    pushBranch,
    pushStash,
    setCommitMessage,
    setCommitBody,
    revertCommit,
    cherryPickCommits,
    resetToCommit,
    rebaseOnto,
    mergeBranch,
    createBranch,
    createTag,
    clearGitError,
    recoverFromGitError,
    commitDraft,
  } from '#lib/stores/git';
  import type { CommitAction, GitGraphCommit, GitStash, ResetMode } from '#lib/services/git-service';
  import { activeInstance, instances, isBaseInstance } from '#lib/stores/instance';
  import { openUrl } from '#lib/services/opener-service';
  import { capabilities } from '#lib/stores/integrations';
  import { getRemoteUrl, reportGitError } from '#lib/stores/git';
  import type { WebLinkTarget } from '#lib/types/integrations';
  import { forgeLabel, forgeLink } from '#lib/utils/integrations/links';
  import { activateInstance, projects, setGitProfile } from '#lib/stores/project';
  import { settings } from '#lib/stores/settings';
  import { activeStep, pendingGitAction, gitLeftTab, type GitLeftTab } from '#lib/stores/ui';
  import { currentProjectViewState, updateProjectViewState } from '#lib/stores/view-state';
  import { hashHunks } from '#lib/utils/git/diff-hash';
  import { getGitCollapseState, saveGitCollapseState } from '#lib/services/git-collapse-state-service';
  import { getCommitState, saveCommitState } from '#lib/services/commit-state-service';
  import { AiAssistError, runOneShotShaped } from '#lib/services/ai-assist-service';
  import { FEATURE_SCHEMAS, resolveAiFeature } from '#lib/utils/home/ai-features';
  import { isAssistCliInstalled, loadCliProviders } from '#lib/stores/cli-providers';
  import { normalizeCommitAnswer, renderCommitPrompt } from '#lib/utils/git/commit-message';
  import { SEARCH_DEBOUNCE_MS } from '#lib/utils/timing';
  import { errorMessage } from '#lib/utils/error-message';
  import { firstChangedLine } from '#lib/utils/git/diff-open-line';

  const dispatch = createEventDispatcher<{ openFile: { path: string; line?: number | null }; goGitSettings: void; fileDiscarded: string; filesChanged: void; createInstanceFromRef: string }>();

  /** The file of a working tree or index diff opens where its first change is. */
  function openAtFirstChange(file: { filePath: string; hunks: GitDiffHunk[] }) {
    dispatch('openFile', { path: file.filePath, line: firstChangedLine(file.hunks) });
  }

  function goToGitSettings() {
    pendingGitAction.set('createProfile');
    dispatch('goGitSettings');
  }

  function goToGitSettingsManage() {
    dispatch('goGitSettings');
  }

  $: state = $git;
  $: instance = $activeInstance;
  let checkoutFlow: BranchCheckout;
  $: projectInstances = instance ? $instances.filter(i => i.projectId === instance.projectId) : [];

  type FileCard = {
    file: string;
    basename: string;
    dirpath: string;
    hunks: GitDiffHunk[];
    hasDiff: boolean;
    filePath: string;
    status: string;
    added: number;
    removed: number;
    /** The diff stops short of the whole change; the card says so. */
    truncated?: boolean;
    /** Changes whenever the diff does, so a fold state follows the content rather than the path. */
    diffHash: string;
    /** The path before a rename git detected. */
    oldPath?: string;
    /** An untracked file whose text is not read yet. */
    isPending?: boolean;
  };

  const STATUS_CLASS: Record<string, string> = {
    modified:          'status-modified',
    untracked:         'status-added',
    deleted:           'status-deleted',
    'staged-modified': 'status-modified',
    'staged-added':    'status-added',
    'staged-deleted':  'status-deleted',
    'staged-renamed':  'status-modified',
    'staged-copied':   'status-added',
  };

  function basename(p: string) { return p.split('/').pop() ?? p; }
  function dirpath(p: string) {
    const parts = p.split('/');
    return parts.length > 1 ? parts.slice(0, -1).join('/') + '/' : '';
  }

  /**
   * Counts added and removed lines across every hunk of a file diff, and infers the
   * working-tree status from them: removals only means deleted. One walk, no
   * intermediate copy - this runs for every file on each poll of the git store.
   */
  function statFromHunks(hunks: GitDiffHunk[]) {
    let added = 0;
    let removed = 0;
    let total = 0;
    for (const hunk of hunks) {
      for (const line of hunk.lines) {
        total++;
        if (line.kind === 'add') added++;
        else if (line.kind === 'remove') removed++;
      }
    }
    return {
      added,
      removed,
      hasDiff: total > 0,
      status: removed > 0 && added === 0 ? 'deleted' : 'modified',
    };
  }

  /** Builds the per-file card the change lists render, with its split path and line stats. */
  function makeCard(
    filePath: string,
    hunks: GitDiffHunk[],
    status: string | null,
    truncated = false,
    oldPath?: string,
  ): FileCard {
    const { added, removed, hasDiff, status: inferred } = statFromHunks(hunks);
    status ??= inferred;
    return {
      file: filePath,
      basename: basename(filePath),
      dirpath: dirpath(filePath),
      hunks,
      hasDiff,
      filePath,
      status,
      added,
      removed,
      truncated,
      diffHash: hashHunks(hunks),
      oldPath,
    };
  }

  /** Synthesises a whole-file addition hunk so an untracked file renders like a diff. */
  function untrackedHunks(content: string): GitDiffHunk[] {
    if (!content) return [];
    const lines = content.replace(/\n$/, '').split('\n');
    return [{
      header: `@@ -0,0 +1,${lines.length} @@`,
      lines: lines.map(l => ({ kind: 'add' as const, content: l })),
    }];
  }

  /** An untracked file past this is listed but not diffed - its content stays on disk. */
  const UNTRACKED_MAX_BYTES = 512 * 1024;

  /** The fold key hash of an untracked card whose text is not read yet. */
  const PENDING_HASH = 'pending';

  /** The untracked paths of the status on screen. `status --porcelain -u` already leaves ignored files out. */
  $: untrackedPaths = state.statusWorktree && state.statusWorktree === instance?.worktreePath
    ? Object.entries(state.status).filter(([, s]) => s === 'untracked').map(([p]) => p)
    : [];

  /**
   * Text of the untracked files read so far, keyed by absolute path; `null` when
   * the file is binary, too large or unreadable. Only the cards on screen are
   * read: reading every untracked file cost two round trips each, which a
   * worktree with tens of thousands of them turned into minutes.
   */
  let untrackedText = new Map<string, { mtime: number; text: string | null }>();
  /** Paths read or in flight for the status in `untrackedCheckedFor`; a new status checks them again. */
  let untrackedChecked = new Set<string>();
  let untrackedCheckedFor: unknown = null;

  $: void loadVisibleUntracked(filteredUnstagedCards.slice(0, unstagedVisible), state.status, instance?.worktreePath ?? null);

  /* Only the cards rendered are diffed; the store reads the ones it lacks and
     re-reads them all on each poll. */
  $: setVisibleDiffPaths(
    filteredUnstagedCards.slice(0, unstagedVisible).filter(c => c.status !== 'untracked').map(c => c.filePath),
    filteredStagedCards.slice(0, stagedVisible).map(c => c.filePath),
  );

  async function loadVisibleUntracked(cards: FileCard[], status: typeof state.status, wt: string | null): Promise<void> {
    if (!wt) return;
    if (status !== untrackedCheckedFor) {
      untrackedCheckedFor = status;
      untrackedChecked = new Set();
    }
    const wanted = cards
      .filter(c => c.status === 'untracked' && !untrackedChecked.has(`${wt}/${c.filePath}`))
      .map(c => `${wt}/${c.filePath}`);
    if (wanted.length === 0) return;
    for (const full of wanted) untrackedChecked.add(full);
    const stale = () => status !== untrackedCheckedFor || instance?.worktreePath !== wt;
    const mtimes = await fileMtimes(wanted).catch(() => ({}) as Record<string, number>);
    if (stale()) return;
    // Sized before being read: an untracked build artifact would otherwise be pulled
    // into the webview whole just to render a diff nobody asked for.
    const entries = await Promise.all(
      wanted.map(async full => {
        const mtime = mtimes[full] ?? -1;
        const known = untrackedText.get(full);
        if (known && known.mtime === mtime) return [full, known] as const;
        if (isBinaryPath(full)) return [full, { mtime, text: null }] as const;
        const preview = await readFilePreview(full).catch(() => null);
        if (!preview || preview.size > UNTRACKED_MAX_BYTES) return [full, { mtime, text: null }] as const;
        const text = (await readFile(full).catch(() => null)) ?? null;
        return [full, { mtime, text }] as const;
      }),
    );
    if (stale()) return;
    const live = new Set(untrackedPaths.map(p => `${wt}/${p}`));
    const changed = entries.some(([full, entry]) => untrackedText.get(full) !== entry)
      || [...untrackedText.keys()].some(full => !live.has(full));
    if (!changed) return;
    const next = new Map([...untrackedText].filter(([full]) => live.has(full)));
    for (const [full, entry] of entries) if (live.has(full)) next.set(full, entry);
    untrackedText = next;
  }

  /* A diff the store hands back unchanged keeps its card: the store only
     replaces the arrays when the diffs moved, so identity is the whole check. */
  const compareCards = (a: FileCard, b: FileCard) =>
    a.basename.localeCompare(b.basename) || a.filePath.localeCompare(b.filePath);

  const cardByHunks = new WeakMap<GitDiffHunk[], FileCard>();
  function cardFor(f: GitFileDiff, status: string | null): FileCard {
    let card = cardByHunks.get(f.hunks);
    if (!card) {
      card = makeCard(f.filePath, f.hunks, status, f.truncated, f.oldPath);
      cardByHunks.set(f.hunks, card);
    }
    return card;
  }
  const untrackedCardByText = new Map<string, FileCard>();

  /** The card class of a staged file, from the index column of the status. */
  const STAGED_STATUS: Record<string, string> = {
    A: 'staged-added',
    D: 'staged-deleted',
    R: 'staged-renamed',
    C: 'staged-copied',
  };

  /** A conflict has no diff of its own to stage or unstage: the merge view owns it. */
  const isListed = (status: GitFileStatus, path: string) =>
    status[path] !== 'untracked' && status[path] !== 'conflicted';

  /* Cards without a diff to show - not read yet, or read with nothing in it -
     are kept per path, so the list does not rebuild them on every update. */
  const unstagedPlaceholders = new Map<string, FileCard>();
  const stagedPlaceholders = new Map<string, FileCard>();
  function placeholderCard(
    cache: Map<string, FileCard>,
    live: Set<string>,
    path: string,
    status: string,
    isPending: boolean,
    oldPath?: string,
  ): FileCard {
    const key = `${isPending ? 'pending' : 'empty'}\0${status}\0${path}\0${oldPath ?? ''}`;
    live.add(key);
    let card = cache.get(key);
    if (!card) {
      card = makeCard(path, [], status, false, oldPath);
      if (isPending) card = { ...card, isPending: true, diffHash: PENDING_HASH };
      cache.set(key, card);
    }
    return card;
  }
  function pruneCards(cache: Map<string, FileCard>, live: Set<string>) {
    for (const key of cache.keys()) if (!live.has(key)) cache.delete(key);
  }

  /* Every card is listed from the status alone and fills in once its diff or
     its text is read, so the sorted list never reshuffles as reads land. */
  $: unstagedCards = (() => {
    const wt = instance?.worktreePath;
    if (!wt || state.statusWorktree !== wt) return [];
    const cards: FileCard[] = [];
    const placeholders = new Set<string>();
    for (const p of state.changedPaths.unstaged) {
      if (!isListed(state.status, p)) continue;
      const diff = state.fileDiffs.unstaged[p];
      const status = state.status[p] === 'deleted' ? 'deleted' : 'modified';
      cards.push(diff ? cardFor(diff, status) : placeholderCard(unstagedPlaceholders, placeholders, p, status, diff === undefined));
    }
    const live = new Set<string>();
    for (const p of untrackedPaths) {
      const entry = untrackedText.get(`${wt}/${p}`);
      if (!entry?.text) {
        cards.push(placeholderCard(unstagedPlaceholders, placeholders, p, 'untracked', !entry));
        continue;
      }
      const key = `${p}\0${entry.text}`;
      live.add(key);
      let card = untrackedCardByText.get(key);
      if (!card) {
        card = makeCard(p, untrackedHunks(entry.text), 'untracked');
        untrackedCardByText.set(key, card);
      }
      cards.push(card);
    }
    pruneCards(untrackedCardByText, live);
    pruneCards(unstagedPlaceholders, placeholders);
    return cards.sort(compareCards);
  })();

  $: filteredUnstagedCards = $currentProjectViewState.gitChangesSearch.trim()
    ? unstagedCards.filter(h => h.filePath.toLowerCase().includes($currentProjectViewState.gitChangesSearch.toLowerCase()))
    : unstagedCards;

  $: stagedCards = (() => {
    const wt = instance?.worktreePath;
    if (!wt || state.statusWorktree !== wt) return [];
    const codes = state.changedPaths.stagedCodes ?? {};
    const renames = state.changedPaths.renames ?? {};
    const placeholders = new Set<string>();
    const cards: FileCard[] = [];
    for (const p of state.changedPaths.staged) {
      if (state.status[p] === 'conflicted') continue;
      const diff = state.fileDiffs.staged[p];
      const status = STAGED_STATUS[codes[p]] ?? 'staged-modified';
      cards.push(diff ? cardFor(diff, status) : placeholderCard(stagedPlaceholders, placeholders, p, status, diff === undefined, renames[p]));
    }
    pruneCards(stagedPlaceholders, placeholders);
    return cards.sort(compareCards);
  })();

  $: filteredStagedCards = $currentProjectViewState.gitStagedSearch.trim()
    ? stagedCards.filter(h => h.filePath.toLowerCase().includes($currentProjectViewState.gitStagedSearch.toLowerCase()))
    : stagedCards;

  $: remoteLabel = (() => {
    if (!state.currentBranch) return '';
    if (!state.remoteStatus?.hasUpstream) return `on ${state.currentBranch}`;
    const { ahead, behind } = state.remoteStatus;
    const parts = [];
    if (ahead) parts.push(`${ahead} ahead`);
    if (behind) parts.push(`${behind} behind`);
    const suffix = parts.length ? ` · ${parts.join(', ')} of origin` : ' · up to date';
    return `on ${state.currentBranch}${suffix}`;
  })();

  type SelectedCommitInfo = {
    hash: string;
    shortHash: string;
    message: string;
    author: string;
    date: string;
  };

  let selectedCommit: SelectedCommitInfo | null = null;
  let selectedCommitDiff: GitFileDiff[] = [];
  let selectedCommitBody = '';
  let isLoadingCommitDiff = false;
  const commitByWorktree: Record<string, SelectedCommitInfo> = {};
  /**
   * The commit being written, per worktree. The git store holds a single
   * message for the whole app, so switching instance would otherwise carry the
   * message - generated or typed - into a worktree it has nothing to do with.
   */
  const draftByWorktree: Record<string, { title: string; body: string }> = {};

  let commitTitleEl: HTMLInputElement;
  let commitBodyEl: HTMLTextAreaElement;
  /* No focus guard: typing writes the store first, so the values already match.
     A guard kept a focused field - WebKit leaves focus there on a button click -
     showing the previous worktree's message after a switch, or after a commit. */
  $: if (commitTitleEl && commitTitleEl.value !== $commitDraft.message) {
    commitTitleEl.value = $commitDraft.message;
  }
  $: if (commitBodyEl && commitBodyEl.value !== $commitDraft.body) {
    commitBodyEl.value = $commitDraft.body;
    resizeCommitBody();
  }

  /** Classifies a file from its hunk headers: only a diff against nothing is an addition, only one that leaves nothing is a deletion. */
  function diffStatus({ hunks, oldPath }: GitFileDiff): string {
    if (oldPath) return 'staged-renamed';
    const ranges = hunks.map(h => /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/.exec(h.header));
    if (ranges.length === 0 || ranges.some(r => !r)) return 'staged-modified';
    if (ranges.every(r => r![1] === '0' && r![2] === '0')) return 'staged-added';
    if (ranges.every(r => r![3] === '0' && r![4] === '0')) return 'staged-deleted';
    return 'staged-modified';
  }

  $: commitDiffCards = selectedCommitDiff.map(f => {
    const { added, removed, hasDiff } = statFromHunks(f.hunks);
    return {
      filePath: f.filePath,
      file: f.filePath,
      basename: basename(f.filePath),
      dirpath: dirpath(f.filePath),
      hunks: f.hunks,
      truncated: !!f.truncated,
      hasDiff,
      status: diffStatus(f),
      oldPath: f.oldPath,
      added,
      removed,
    };
  });

  $: commitSide = selectedCommit ? { kind: 'rev' as const, rev: selectedCommit.hash } : null;

  let commitFilesSearch = '';
  $: filteredCommitDiffCards = commitFilesSearch.trim()
    ? commitDiffCards.filter(c => c.filePath.toLowerCase().includes(commitFilesSearch.toLowerCase()))
    : commitDiffCards;

  $: totalAdded          = commitDiffCards.reduce((s, c) => s + c.added,   0);
  $: totalRemoved        = commitDiffCards.reduce((s, c) => s + c.removed, 0);
  $: totalStagedAdded   = state.stagedTotals?.added ?? 0;
  $: totalStagedRemoved = state.stagedTotals?.removed ?? 0;
  $: totalUnstagedAdded   = state.unstagedTotals?.added ?? 0;
  $: totalUnstagedRemoved = state.unstagedTotals?.removed ?? 0;

  /** Loads the diff and the body of a commit in parallel and fills the detail pane. */
  async function fetchCommitDetail(commit: SelectedCommitInfo) {
    if (!instance?.worktreePath) return;
    const worktreePath = instance.worktreePath;
    selectedCommit = commit;
    selectedCommitDiff = [];
    selectedCommitBody = '';
    commitFilesSearch = '';
    isLoadingCommitDiff = true;
    try {
      const [diff, body] = await Promise.all([
        getDiffCommit(worktreePath, commit.hash),
        getCommitBody(worktreePath, commit.hash).catch(() => ''),
      ]);
      selectedCommitDiff = diff;
      selectedCommitBody = body;
    } catch {
      selectedCommitDiff = [];
      selectedCommitBody = '';
    } finally {
      isLoadingCommitDiff = false;
    }
  }

  function fetchGraphCommitBody(hash: string): Promise<string> {
    const path = instance?.worktreePath;
    return path ? getCommitBody(path, hash) : Promise.resolve('');
  }

  /** Toggles the commit detail, remembering the selection per worktree. */
  async function selectCommit(commit: SelectedCommitInfo) {
    if (!instance?.worktreePath) return;
    if (selectedCommit?.hash === commit.hash) {
      clearSelectedCommit();
      return;
    }
    commitByWorktree[instance.worktreePath] = commit;
    await fetchCommitDetail(commit);
  }

  function clearSelectedCommit() {
    if (instance?.worktreePath) delete commitByWorktree[instance.worktreePath];
    selectedCommit = null;
    selectedCommitDiff = [];
    selectedCommitBody = '';
    isLoadingCommitDiff = false;
    revertError = null;
  }

  /* --- Graph context menu ------------------------------------------------ */

  /** Set while a branch or a tag is being named for a commit picked in the graph. */
  /** Either list feeds this: the actions only ever read the hash and message. */
  type MenuCommit = Pick<GitGraphCommit, 'hash' | 'shortHash' | 'message'>;
  let refPrompt: { kind: 'branch' | 'tag'; commit: MenuCommit } | null = null;
  let refName = '';
  let refPush = false;
  let refError = '';
  let isCreatingRef = false;

  /** Set while a reset onto a graph commit waits for confirmation; every mode goes through it. */
  let pendingReset: { commit: MenuCommit; mode: ResetMode } | null = null;
  let isResetting = false;

  /** Set while a rebase of the current branch onto a picked commit waits for confirmation. */
  let pendingRebase: MenuCommit | null = null;
  let isRebasing = false;

  async function handleCommitAction(
    e: CustomEvent<{ action: CommitAction; commit: GitGraphCommit }>,
  ) {
    await runCommitAction(e.detail.action, e.detail.commit);
  }

  async function runCommitAction(action: CommitAction, commit: MenuCommit) {
    switch (action) {
      case 'copy-hash':
        await navigator.clipboard.writeText(commit.hash);
        return;
      case 'copy-message':
        await navigator.clipboard.writeText(commit.message);
        return;
      case 'branch-from':
      case 'tag-from':
        refPrompt = { kind: action === 'branch-from' ? 'branch' : 'tag', commit };
        refName = '';
        refPush = false;
        refError = '';
        return;
      case 'reset-soft':
        pendingReset = { commit, mode: 'soft' };
        return;
      case 'reset-mixed':
        pendingReset = { commit, mode: 'mixed' };
        return;
      case 'reset-hard':
        pendingReset = { commit, mode: 'hard' };
        return;
      case 'revert':
        await revertCommit(commit.hash);
        dispatch('filesChanged');
        return;
      case 'cherry-pick':
        await doCherryPick(commit.hash);
        dispatch('filesChanged');
        return;
      case 'rebase':
        pendingRebase = commit;
        return;
      case 'merge':
        await runMerge(commit.hash);
        return;
    }
  }

  let isMerging = false;

  /**
   * Merges a branch or a commit picked in the graph into the current branch,
   * straight away: the graph shows the merge as soon as it is made, and a
   * conflict hands over to the merge/rebase resolver like a cherry-pick.
   */
  async function runMerge(ref: string) {
    if (isMerging) return;
    isMerging = true;
    try {
      const result = await mergeBranch(ref);
      if (result?.hasConflicts) gitLeftTab.set('mergerebase');
      dispatch('filesChanged');
    } catch {
      // The failure reaches the error banner through the store.
    } finally {
      isMerging = false;
    }
  }

  /**
   * A conflict stops the rebase half-way, like a cherry-pick: the shared
   * merge/rebase resolver takes over from there.
   */
  async function runRebase(commit: MenuCommit) {
    isRebasing = true;
    try {
      const result = await rebaseOnto(commit.hash);
      if (result?.hasConflicts) gitLeftTab.set('mergerebase');
      dispatch('filesChanged');
    } catch {
      // The failure reaches the error banner through the store.
    } finally {
      isRebasing = false;
      pendingRebase = null;
    }
  }

  async function runReset(commit: MenuCommit, mode: ResetMode) {
    isResetting = true;
    try {
      await resetToCommit(commit.hash, mode);
      dispatch('filesChanged');
    } finally {
      isResetting = false;
      pendingReset = null;
    }
  }

  async function confirmRef() {
    if (!refPrompt || !refName.trim() || isCreatingRef) return;
    isCreatingRef = true;
    refError = '';
    try {
      if (refPrompt.kind === 'branch') {
        await createBranch(refName.trim(), refPrompt.commit.hash);
      } else {
        await createTag(refName.trim(), '', refPrompt.commit.hash, refPush);
      }
      refPrompt = null;
      await refreshGraph();
    } catch (error) {
      refError = errorMessage(error);
    } finally {
      isCreatingRef = false;
    }
  }

  let errorDetailsOpen = false;
  let isRecovering = false;

  async function doRecover(action: GitErrorAction) {
    isRecovering = true;
    try {
      await recoverFromGitError(action);
    } catch {
      // The failure replaces the banner through the store; nothing to add here.
    } finally {
      isRecovering = false;
    }
  }

  let isReverting = false;
  let revertError: GitError | null = null;
  let isCherryPicking = false;

  /**
   * Applies a commit from elsewhere onto the current branch. A conflict is not
   * an error: git stops with the pick half-applied and the shared merge/rebase
   * resolver takes over, so the view only has to send the user there.
   */
  async function doCherryPick(hash: string) {
    isCherryPicking = true;
    revertError = null;
    try {
      const result = await cherryPickCommits([hash]);
      if (result?.hasConflicts) {
        gitLeftTab.set('mergerebase');
      } else {
        clearSelectedCommit();
      }
    } catch (e) {
      revertError = toGitError(e);
    } finally {
      isCherryPicking = false;
    }
  }

  /** Reverts a commit and keeps its own error separate from the global git banner. */
  async function doRevert(hash: string) {
    isReverting = true;
    revertError = null;
    try {
      await revertCommit(hash);
      clearSelectedCommit();
    } catch (e) {
      revertError = toGitError(e);
    } finally {
      isReverting = false;
    }
  }

  let discardTarget: string | null = null;
  let discardTargetIsNew = false;
  let isDiscarding = false;

  function openDiscard(filePath: string, isNew = false) {
    discardTarget = filePath;
    discardTargetIsNew = isNew;
  }

  function closeDiscard() {
    discardTarget = null;
    discardTargetIsNew = false;
  }

  /** Discards the pending file and tells the editor so it can drop its buffer. */
  async function handleDiscard() {
    if (!discardTarget) return;
    isDiscarding = true;
    const path = discardTarget;
    try {
      await discardFile(path);
      discardTarget = null;
      dispatch('fileDiscarded', path);
    } finally {
      isDiscarding = false;
    }
  }

  // --- Multi-select ---
  let selectedFilePaths = new Set<string>();
  let selectAllCb: HTMLInputElement | null = null;

  // Auto-prune: remove from selection files that no longer exist (staged/discarded)
  $: {
    const valid = new Set(unstagedCards.map(c => c.filePath));
    const pruned = [...selectedFilePaths].filter(p => valid.has(p));
    if (pruned.length !== selectedFilePaths.size) selectedFilePaths = new Set(pruned);
  }

  $: selectedCount = selectedFilePaths.size;
  $: visibleSelected = filteredUnstagedCards.filter(c => selectedFilePaths.has(c.filePath)).length;
  $: allVisibleSelected = filteredUnstagedCards.length > 0 && visibleSelected === filteredUnstagedCards.length;
  $: someVisibleSelected = visibleSelected > 0 && !allVisibleSelected;
  $: if (selectAllCb) selectAllCb.indeterminate = someVisibleSelected;

  function toggleFileSelection(filePath: string) {
    const next = new Set(selectedFilePaths);
    if (next.has(filePath)) next.delete(filePath);
    else next.add(filePath);
    selectedFilePaths = next;
  }

  /** Selects or clears only the cards the search filter currently shows. */
  function toggleSelectAll() {
    const next = new Set(selectedFilePaths);
    if (allVisibleSelected) {
      filteredUnstagedCards.forEach(c => next.delete(c.filePath));
    } else {
      filteredUnstagedCards.forEach(c => next.add(c.filePath));
    }
    selectedFilePaths = next;
  }

  async function stageSelected() {
    await stageFiles([...selectedFilePaths]);
  }

  // --- Stash selection modal ---
  let stashSelectionOpen = false;
  let stashSelectionMessage = '';
  let stashSelectionIncludeUntracked = true;
  let stashSelectionKeepIndex = false;
  let isStashingSelection = false;
  let stashSelectionMsgInput: HTMLInputElement;

  async function openStashSelection() {
    stashSelectionMessage = '';
    stashSelectionIncludeUntracked = true;
    stashSelectionKeepIndex = false;
    stashSelectionOpen = true;
    await tick();
    stashSelectionMsgInput?.focus();
  }

  function closeStashSelection() {
    stashSelectionOpen = false;
  }

  /** Stashes only the selected paths rather than the whole worktree. */
  async function handleStashSelection() {
    isStashingSelection = true;
    try {
      await pushStash(stashSelectionMessage, stashSelectionIncludeUntracked, stashSelectionKeepIndex, [...selectedFilePaths]);
      stashSelectionOpen = false;
    } finally {
      isStashingSelection = false;
    }
  }

  // --- Discard multiple ---
  let discardMultipleActive = false;
  let isDiscardingMultiple = false;

  function openDiscardMultiple() {
    discardMultipleActive = true;
  }

  function closeDiscardMultiple() {
    discardMultipleActive = false;
  }

  /** Discards every selected file and notifies the editor once per path. */
  async function handleDiscardMultiple() {
    isDiscardingMultiple = true;
    const paths = [...selectedFilePaths];
    try {
      await discardFiles(paths);
      discardMultipleActive = false;
    } finally {
      // Even on a failure: the paths that could be discarded were, and their
      // open tabs must reload.
      for (const path of paths) dispatch('fileDiscarded', path);
      isDiscardingMultiple = false;
    }
  }

  // --- Staged multi-select ---
  let selectedStagedFilePaths = new Set<string>();
  let selectAllStagedCb: HTMLInputElement | null = null;

  $: {
    const valid = new Set(stagedCards.map(c => c.filePath));
    const pruned = [...selectedStagedFilePaths].filter(p => valid.has(p));
    if (pruned.length !== selectedStagedFilePaths.size) selectedStagedFilePaths = new Set(pruned);
  }

  $: selectedStagedCount = selectedStagedFilePaths.size;
  $: visibleStagedSelected = filteredStagedCards.filter(c => selectedStagedFilePaths.has(c.filePath)).length;
  $: allStagedSelected = filteredStagedCards.length > 0 && visibleStagedSelected === filteredStagedCards.length;
  $: someStagedSelected = visibleStagedSelected > 0 && !allStagedSelected;
  $: if (selectAllStagedCb) selectAllStagedCb.indeterminate = someStagedSelected;

  function toggleStagedFileSelection(filePath: string) {
    const next = new Set(selectedStagedFilePaths);
    if (next.has(filePath)) next.delete(filePath);
    else next.add(filePath);
    selectedStagedFilePaths = next;
  }

  /** Selects or clears only the staged cards the search filter currently shows. */
  function toggleSelectAllStaged() {
    const next = new Set(selectedStagedFilePaths);
    if (allStagedSelected) {
      filteredStagedCards.forEach(c => next.delete(c.filePath));
    } else {
      filteredStagedCards.forEach(c => next.add(c.filePath));
    }
    selectedStagedFilePaths = next;
  }

  /** A staged rename is a deletion plus an addition: unstaging only the new path would leave the deletion behind. */
  function withRenameSource(card: FileCard): string[] {
    return card.oldPath ? [card.filePath, card.oldPath] : [card.filePath];
  }

  async function unstageSelected() {
    await unstageFiles(stagedCards.filter(c => selectedStagedFilePaths.has(c.filePath)).flatMap(withRenameSource));
  }

  let selectedStash: GitStash | null = null;
  let tabHeadHeight = 0;
  let stashDiffFiles: GitFileDiff[] = [];
  let isLoadingStashDiff = false;

  $: stashScope = selectedStash ? `${selectedStash.date}|${selectedStash.message}` : '';
  $: stashSide = selectedStash ? { kind: 'rev' as const, rev: `stash@{${selectedStash.index}}` } : null;

  $: stashDiffCards = stashDiffFiles.map(f => {
    const { added, removed, hasDiff } = statFromHunks(f.hunks);
    return {
      filePath: f.filePath,
      file: f.filePath,
      basename: basename(f.filePath),
      dirpath: dirpath(f.filePath),
      hunks: f.hunks,
      truncated: !!f.truncated,
      hasDiff,
      status: diffStatus(f),
      oldPath: f.oldPath,
      added,
      removed,
    };
  });

  /** Opens a stash in the detail pane, loading its diff from the store. */
  async function handleSelectStash(stash: GitStash | null) {
    selectedStash = stash;
    stashDiffFiles = [];
    if (!stash) return;
    isLoadingStashDiff = true;
    try {
      stashDiffFiles = await getStashDiff(stash.index);
    } catch {
      stashDiffFiles = [];
    } finally {
      isLoadingStashDiff = false;
    }
  }

  /** Switches the left tab, refreshing the data that tab owns and dropping stale selections. */
  /* --- Column split ---------------------------------------------------- */

  const MIN_COL_W = 260;
  let layoutEl: HTMLElement;
  let splitRatio = 0.5;
  let isSplitResizing = false;
  $: if (!isSplitResizing) splitRatio = $settings.gitSplitRatio;

  function clampRatio(ratio: number): number {
    const width = layoutEl?.getBoundingClientRect().width ?? 0;
    const min = width > MIN_COL_W * 2 ? MIN_COL_W / width : 0.5;
    return Math.max(min, Math.min(1 - min, ratio));
  }

  function startSplitResize(e: PointerEvent) {
    isSplitResizing = true;
    (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
    e.preventDefault();
  }

  function onSplitResizeMove(e: PointerEvent) {
    if (!isSplitResizing || !layoutEl) return;
    const rect = layoutEl.getBoundingClientRect();
    splitRatio = clampRatio((e.clientX - rect.left) / rect.width);
  }

  function stopSplitResize() {
    if (!isSplitResizing) return;
    isSplitResizing = false;
    saveSplitRatio(splitRatio);
  }

  function saveSplitRatio(ratio: number) {
    splitRatio = ratio;
    settings.save({ gitSplitRatio: Math.round(ratio * 1000) / 1000 });
  }

  function onSplitKeydown(e: KeyboardEvent) {
    const step = e.shiftKey ? 0.1 : 0.02;
    if (e.key === 'ArrowLeft') saveSplitRatio(clampRatio(splitRatio - step));
    else if (e.key === 'ArrowRight') saveSplitRatio(clampRatio(splitRatio + step));
    else if (e.key === 'Home' || e.key === 'Enter') saveSplitRatio(0.5);
    else return;
    e.preventDefault();
  }

  let isInitializing = false;
  let initError = '';

  async function handleInitRepository() {
    isInitializing = true;
    initError = '';
    try {
      await initRepository();
    } catch (err) {
      initError = describeGitError(toGitError(err)).title;
    } finally {
      isInitializing = false;
    }
  }

  /** A vertical wheel scrolls the tab strip sideways, so a mouse without a horizontal wheel reaches every tab. */
  function scrollTabsSideways(e: WheelEvent) {
    const el = e.currentTarget as HTMLElement;
    if (Math.abs(e.deltaY) <= Math.abs(e.deltaX) || el.scrollWidth <= el.clientWidth) return;
    el.scrollLeft += e.deltaY;
    e.preventDefault();
  }

  /** Stashes live in their own tab, which knows how to show and apply one. */
  async function openStashFromGraph(index: number) {
    gitLeftTab.set('stash');
    clearSelectedCommit();
    await refreshStashes();
    const stash = $git.stashes.find(s => s.index === index);
    if (stash) await handleSelectStash(stash);
  }

  /** A rename or a delete asked for from a graph chip, handed to the branch list to open. */
  let branchRequest: BranchRequest | null = null;

  function openBranchAction(request: BranchRequest) {
    branchRequest = request;
    setLeftTab('branch');
  }

  function setLeftTab(tab: GitLeftTab) {
    gitLeftTab.set(tab);
    if (tab === 'changes') { clearSelectedCommit(); selectedStash = null; }
    if (tab === 'log') { refreshLog(); selectedStash = null; }
    if (tab === 'graph') { refreshGraph(); selectedStash = null; }
    if (tab === 'stash') { clearSelectedCommit(); refreshStashes(); }
    if (tab === 'tag') { clearSelectedCommit(); selectedStash = null; refreshTags(); }
    if (tab === 'branch') { clearSelectedCommit(); selectedStash = null; }
    if (tab === 'gitignore') { clearSelectedCommit(); selectedStash = null; }
  }

  let isLoadingMoreLog = false;
  /** Pages the log in when the scroller comes within 120px of the bottom. */
  /* The log is virtualised the same way the file tree is: rows have a fixed
     height, so only the ones the viewport can show are put in the DOM and two
     spacers stand in for the rest. */
  const LOG_ROW_H = 56;
  const LOG_OVERSCAN = 4;
  let logScrollTop = 0;
  let logViewportH = 0;
  /* Until the ResizeObserver has measured the list, assume a tall viewport
     rather than none: a zero would leave only the overscan on screen. */
  $: logWin = virtualWindow(filteredLog.length, logScrollTop, logViewportH || 2000, LOG_ROW_H, LOG_OVERSCAN);
  $: visibleLog = filteredLog.slice(logWin.first, logWin.last);

  function measureLogViewport(node: HTMLElement) {
    const observer = new ResizeObserver(() => { logViewportH = node.clientHeight; });
    observer.observe(node);
    logViewportH = node.clientHeight;
    return { destroy: () => observer.disconnect() };
  }

  async function handleLogScroll(e: Event) {
    const el = e.currentTarget as HTMLElement;
    logScrollTop = el.scrollTop;
    if (isLoadingMoreLog || !state.logHasMore) return;
    if (el.scrollTop + el.clientHeight >= el.scrollHeight - 120) {
      isLoadingMoreLog = true;
      try {
        await loadMoreLog();
      } finally {
        isLoadingMoreLog = false;
      }
    }
  }

  const CHANGES_PAGE = 25;
  let unstagedVisible = CHANGES_PAGE;
  let stagedVisible = CHANGES_PAGE;
  let prevChangesKey = '';
  $: {
    const key = `${instance?.id ?? ''}:${$currentProjectViewState.gitChangesSearch}`;
    if (key !== prevChangesKey) {
      prevChangesKey = key;
      unstagedVisible = CHANGES_PAGE;
      stagedVisible = CHANGES_PAGE;
    }
  }

  /** Grows the rendered slice of a change list as it is scrolled near the bottom. */
  function handleChangesScroll(e: Event, which: 'unstaged' | 'staged') {
    const el = e.currentTarget as HTMLElement;
    if (el.scrollTop + el.clientHeight < el.scrollHeight - 250) return;
    if (which === 'unstaged') unstagedVisible += CHANGES_PAGE;
    else stagedVisible += CHANGES_PAGE;
  }

  $: aheadCount = state.remoteStatus?.ahead ?? 0;
  $: aheadHashes = new Set(
    state.log.slice(0, aheadCount).map(c => c.hash),
  );

  $: reconcileSelectedStash($git.stashes);
  /** Re-finds the open stash by content after a push or drop shifted every index. */
  function reconcileSelectedStash(list: GitStash[]) {
    const sel = selectedStash;
    if (!sel) return;
    const match = list.find(
      s => s.date === sel.date && s.message === sel.message && s.branch === sel.branch,
    );
    if (!match) {
      selectedStash = null;
      stashDiffFiles = [];
    } else if (match.index !== sel.index) {
      handleSelectStash(match);
    }
  }

  $: filteredLog = (() => {
    const list = state.log;
    const q = $currentProjectViewState.gitLogSearch.trim().toLowerCase();
    if (!q) return list;
    return list.filter(c =>
      c.message.toLowerCase().includes(q) ||
      c.author.toLowerCase().includes(q) ||
      c.hash.toLowerCase().includes(q) ||
      c.shortHash.toLowerCase().includes(q),
    );
  })();

  let lastWorktreePath = '';
  let logSearchLoaded = false;
  let graphSearchActive = false;

  onMount(() => {
    void loadCliProviders();
    if (instance?.worktreePath) {
      lastWorktreePath = instance.worktreePath;
      if ($activeStep === 'git') refreshStatus();
    }
    return () => setDiffsWanted(false);
  });

  // The view stays mounted once opened, so the diffs must follow what is on
  // screen rather than the mount: asking for them while the git step is hidden
  // makes every status read carry the largest payload of the app for nobody.
  // Its own statement: folded into the refresh block below, it would release
  // the diffs on every unrelated dependency that block reads.
  $: setDiffsWanted($activeStep === 'git');

  // Swapping the drafts only: the reads belong to the block below, which knows
  // whether the step is on screen. Firing them here made every project switch
  // pay for a status and a log the user was not looking at.
  $: if (instance?.worktreePath && instance.worktreePath !== lastWorktreePath) {
    const prevWorktree = lastWorktreePath;
    const nextWorktree = instance.worktreePath;
    if (prevWorktree) {
      if (selectedCommit) commitByWorktree[prevWorktree] = selectedCommit;
      else delete commitByWorktree[prevWorktree];
      draftByWorktree[prevWorktree] = { title: $commitDraft.message, body: $commitDraft.body };
    }
    lastWorktreePath = nextWorktree;
    // The git store is global, so without this the message being written for
    // one worktree would follow the user into every other one.
    const draft = draftByWorktree[nextWorktree] ?? { title: '', body: '' };
    setCommitMessage(draft.title);
    setCommitBody(draft.body);
    const restored = commitByWorktree[nextWorktree];
    if (restored) fetchCommitDetail(restored);
    else clearSelectedCommit();
  }

  $: if ($activeStep === 'git' && instance?.worktreePath) {
    // The diffs are declared wanted again here too: the statement above and
    // this one are ordered by Svelte on their dependencies, not on their
    // position, so the refresh could otherwise read while they were still
    // unwanted and come back without them.
    setDiffsWanted(true);
    refreshStatus();
    if (!logSearchLoaded) refreshLog();
    if ($gitLeftTab === 'graph' && !graphSearchActive) refreshGraph();
    // The tag count sits on the tab, so it has to be known before the panel is
    // ever opened. Once per worktree: the list weighs 150 KB on a repository
    // with a tag per release, and every mutation refreshes it on its own.
    if (tagsLoadedFor !== instance.worktreePath) {
      tagsLoadedFor = instance.worktreePath;
      refreshTags();
    }
  }
  let tagsLoadedFor = '';

  $: syncLogSearchMode($currentProjectViewState.gitLogSearch);
  /**
   * Searching needs the whole log, so entering search loads it all and leaving it
   * pages again. Debounced: the full load walks the entire history, and firing it
   * on the first keystroke made every subsequent one wait on a request the user
   * had already typed past.
   */
  let logSearchTimer: ReturnType<typeof setTimeout>;
  function syncLogSearchMode(q: string) {
    const active = q.trim().length > 0;
    if (active === logSearchLoaded) return;
    clearTimeout(logSearchTimer);
    logSearchTimer = setTimeout(() => {
      logSearchLoaded = active;
      if (active) loadAllLog();
      else refreshLog();
    }, SEARCH_DEBOUNCE_MS);
  }

  /** Same trade, and the same debounce, for the graph. */
  let graphSearchTimer: ReturnType<typeof setTimeout>;
  function handleGraphSearchToggle(active: boolean) {
    clearTimeout(graphSearchTimer);
    graphSearchTimer = setTimeout(() => {
      graphSearchActive = active;
      if (active) loadAllGraph();
      else refreshGraph();
    }, SEARCH_DEBOUNCE_MS);
  }

  $: stagedCount = stagedCards.length;
  $: canCommit = (stagedCount > 0 || amendMode || allowEmpty) && $commitDraft.message.trim().length > 0;

  function clearCommitDraft() {
    setCommitMessage('');
    setCommitBody('');
    commitTitleEl.focus();
  }

  /**
   * Grows the body with its content up to the CSS max-height, past which it
   * scrolls. Called on input and whenever the value changes from elsewhere -
   * a generated message, or switching worktree - since neither fires `input`.
   */
  function resizeCommitBody() {
    if (!commitBodyEl) return;
    commitBodyEl.style.height = 'auto';
    commitBodyEl.style.height = `${commitBodyEl.scrollHeight}px`;
  }

  /**
   * What is in flight for one worktree. The view is mounted once and reused by
   * every instance of every project, so a plain `let` here is a singleton: a
   * commit started in one instance would show as running in all of them, and
   * cancelling would abort somebody else's generation. Keying on the worktree
   * lets a run stay attached to the instance that started it - and still be
   * found running on the way back.
   */
  type CommitFlight = {
    isCommitting: boolean;
    isPushing: boolean;
    generating: boolean;
    generateError: string;
    generateAbort: AbortController | null;
    aiStatusMessage: string;
    amendMode: boolean;
  };
  const flightByWorktree: Record<string, CommitFlight> = {};
  const newFlight = (): CommitFlight => ({
    isCommitting: false,
    isPushing: false,
    generating: false,
    generateError: '',
    generateAbort: null,
    aiStatusMessage: '',
    amendMode: false,
  });
  function flightOf(worktree: string, _version = 0): CommitFlight {
    const found = flightByWorktree[worktree] ?? newFlight();
    flightByWorktree[worktree] = found;
    return found;
  }
  /** Applies a change to one worktree's flight and republishes the read copy. */
  function setFlight(worktree: string, patch: Partial<CommitFlight>) {
    Object.assign(flightOf(worktree), patch);
    flightVersion += 1;
  }
  let flightVersion = 0;

  // `flightVersion` is passed only to make this recompute when a run changes.
  $: flight = flightOf(instance?.worktreePath ?? '', flightVersion);
  $: generating = flight.generating;
  $: generateError = flight.generateError;
  $: aiStatusMessage = flight.aiStatusMessage;
  $: isCommitting = flight.isCommitting;
  $: isPushing = flight.isPushing;
  $: amendMode = flight.amendMode;
  /**
   * What a screen reader is told about the generation. The animation is
   * decorative and hidden from the tree, so this is the only thing announcing
   * that the run started - and, just as important, that it finished and the
   * fields now hold something.
   */
  $: resolvedCommitFeature = resolveAiFeature('commitMessage', $settings.aiFeatures, $isAssistCliInstalled);
  $: canGenerate = (stagedCount > 0 || amendMode) && !resolvedCommitFeature.unavailable;

  /**
   * Fills the two commit fields from what is staged. The provider is a CLI, so
   * it reads the diff itself rather than being handed one; the run is read-only
   * and belongs to no conversation, so nothing lands in the history panel.
   */
  async function generateCommitMessage() {
    if (!instance?.worktreePath || generating) return;
    const feature = resolvedCommitFeature;
    if (feature.unavailable) return;

    const worktree = instance.worktreePath;
    const abort = new AbortController();
    setFlight(worktree, {
      generating: true,
      generateError: '',
      generateAbort: abort,
      aiStatusMessage: t('git.aiGenerating') as string,
    });

    try {
      const answer = await runOneShotShaped<{ commitTitle: string; commitDescription: string }>(
        renderCommitPrompt(feature.promptTemplate, appendTicketId ? (instance.ticket?.id ?? '') : '', instance.ticket ?? {}),
        instance.worktreePath,
        feature.providerId,
        FEATURE_SCHEMAS.commitMessage,
        { model: feature.model || undefined, signal: abort.signal },
      );
      const { subject, body } = normalizeCommitAnswer(answer);
      // A failed generation never clobbers what the user already typed.
      if (subject) {
        // The run belongs to the worktree that started it: writing the answer
        // into whatever is on screen now would drop it in the wrong instance.
        if (worktree === instance?.worktreePath) {
          setCommitMessage(subject);
          setCommitBody(body);
        } else {
          draftByWorktree[worktree] = { title: subject, body };
        }
        setFlight(worktree, { aiStatusMessage: t('git.aiGenerated') as string });
      } else {
        setFlight(worktree, { generateError: t('git.aiEmpty') as string });
      }
    } catch (e) {
      if (e instanceof AiAssistError) {
        if (e.kind !== 'cancelled') setFlight(worktree, { generateError: aiErrorMessage(e) });
      } else {
        setFlight(worktree, { generateError: errorMessage(e) });
      }
    } finally {
      // An error is announced by its own alert, a cancel by the button coming
      // back: leaving the busy message up would outlive what it describes.
      const done = t('git.aiGenerated') as string;
      if (flightOf(worktree).aiStatusMessage !== done) {
        setFlight(worktree, { aiStatusMessage: '' });
      }
      setFlight(worktree, { generating: false, generateAbort: null });
    }
  }

  /** Each failure the user can act on gets its own wording, never a bare "error". */
  function aiErrorMessage(e: AiAssistError): string {
    const base = t(
      e.kind === 'unavailable' ? 'git.aiUnavailable'
      : e.kind === 'notAuthenticated' ? 'git.aiNotAuthenticated'
      : 'git.aiFailed',
    ) as string;
    return e.detail ? `${base} - ${e.detail}` : base;
  }

  function cancelGenerate() {
    flight.generateAbort?.abort();
  }

  let showOptions = false;
  let collapsedUnstaged = new Set<string>();
  let expandedStaged = new Set<string>();
  let profileDropdownOpen = false;

  /** Fold states are keyed by path and diff hash: an edited diff no longer matches, so it returns to its default. */
  const foldKey = (card: FileCard) => `${card.filePath}@${card.diffHash}`;
  const withoutPath = (keys: Set<string>, path: string) =>
    new Set([...keys].filter(key => key.slice(0, key.lastIndexOf('@')) !== path));

  /** Drops the keys of diffs that no longer exist, which would otherwise pile up in the saved state. */
  const liveKeys = (keys: Set<string>, cards: FileCard[]) => {
    const live = new Set(cards.map(foldKey));
    return new Set([...keys].filter(key => live.has(key)));
  };

  function toggleUnstagedCollapse(card: FileCard) {
    const key = foldKey(card);
    const wasCollapsed = collapsedUnstaged.has(key);
    collapsedUnstaged = withoutPath(liveKeys(collapsedUnstaged, unstagedCards), card.filePath);
    if (!wasCollapsed) collapsedUnstaged.add(key);
  }
  function toggleStagedCollapse(card: FileCard) {
    const key = foldKey(card);
    const wasExpanded = expandedStaged.has(key);
    expandedStaged = withoutPath(liveKeys(expandedStaged, stagedCards), card.filePath);
    if (!wasExpanded) expandedStaged.add(key);
  }
  /** Collapses every unstaged card that actually has a diff to show. */
  function collapseAllUnstaged() {
    collapsedUnstaged = new Set(unstagedCards.filter(c => c.hasDiff || c.isPending).map(foldKey));
  }

  /* A card still being read is folded under its pending key; the fold follows it
     once its text lands, or "collapse all" would leave every card past the first
     page open as the list scrolls. */
  $: collapsedUnstaged = carryPendingFolds(collapsedUnstaged, unstagedCards);
  function carryPendingFolds(keys: Set<string>, cards: FileCard[]): Set<string> {
    if (keys.size === 0) return keys;
    let next: Set<string> | null = null;
    for (const card of cards) {
      const pendingKey = `${card.filePath}@${PENDING_HASH}`;
      if (card.isPending || !keys.has(pendingKey)) continue;
      next ??= new Set(keys);
      next.delete(pendingKey);
      if (card.hasDiff) next.add(foldKey(card));
    }
    return next ?? keys;
  }
  function collapseAllStaged() {
    expandedStaged = new Set();
  }
  let profileTriggerEl: HTMLElement | null = null;
  let profileDropdownEl: HTMLElement | null = null;
  let noVerify = false;
  let signOff = false;
  let allowEmpty = false;
  let appendTicketId = false;
  let selectedProfileId = '';

  async function pickProfile(id: string) {
    profileDropdownOpen = false;
    if (instance) {
      try {
        await setGitProfile(instance.projectId, id);
      } catch (e) {
        reportGitError(e);
        return;
      }
    }
    selectedProfileId = id;
  }

  let forgeRemoteUrl = '';
  let forgeRemoteWorktree = '';
  $: if ($activeStep === 'git' && instance?.worktreePath && instance.worktreePath !== forgeRemoteWorktree) {
    forgeRemoteWorktree = instance.worktreePath;
    forgeRemoteUrl = '';
    void getRemoteUrl().then((url) => { if (instance?.worktreePath === forgeRemoteWorktree) forgeRemoteUrl = url; });
  }
  $: openOnForgeLabel = forgeLabel($capabilities.forge, forgeRemoteUrl);

  /** The history offers the same actions as the graph, opened the same way. */
  let logMenu: { x: number; y: number; commit: MenuCommit } | null = null;

  function openLogMenu(e: MouseEvent, commit: MenuCommit) {
    e.preventDefault();
    const { x, y } = commitMenuPosition(e);
    logMenu = { x, y, commit };
  }

  let forgeMenu: { x: number; y: number; target: WebLinkTarget } | null = null;

  function openForgeMenu(e: MouseEvent, target: WebLinkTarget) {
    if (!openOnForgeLabel) return;
    e.preventDefault();
    const pad = 8;
    const x = Math.min(e.clientX, window.innerWidth - 240 - pad);
    const y = Math.min(e.clientY, window.innerHeight - 40 - pad);
    forgeMenu = { x, y, target };
  }

  async function openTargetOnForge(target: WebLinkTarget) {
    if (!instance) return;
    const url = await forgeLink(instance.projectId, forgeRemoteUrl, target);
    if (url) await openUrl(url);
  }

  function openOnForge() {
    const menu = forgeMenu;
    forgeMenu = null;
    if (menu) void openTargetOnForge(menu.target);
  }

  function handleWindowPointerdown(e: PointerEvent) {
    if (forgeMenu && !(e.target as Element | null)?.closest('.forge-menu')) forgeMenu = null;
    if (!profileDropdownOpen) return;
    const target = e.target as Node;
    if (!profileTriggerEl?.contains(target) && !profileDropdownEl?.contains(target)) {
      profileDropdownOpen = false;
    }
  }

  $: hasActiveOptions = noVerify || signOff || allowEmpty || amendMode || appendTicketId;

  let commitStateLoaded = false;
  let collapseStateLoaded = false;
  let prevInstanceId = '';

  $: {
    const iid = instance?.id ?? '';
    if (iid && iid !== prevInstanceId) {
      prevInstanceId = iid;
      commitStateLoaded = false;
      collapseStateLoaded = false;
      getCommitState(instance!.projectId, iid).then((s) => {
        if (s) {
          noVerify = s.noVerify;
          signOff = s.signOff;
          allowEmpty = s.allowEmpty;
          selectedProfileId = s.selectedProfileId;
          appendTicketId = s.appendTicketId ?? false;
        } else {
          noVerify = false;
          signOff = false;
          allowEmpty = false;
          selectedProfileId = '';
          appendTicketId = false;
        }
        if (projectProfileId != null) selectedProfileId = projectProfileId;
        savedCommitState = `${iid}|${JSON.stringify({ noVerify, signOff, allowEmpty, selectedProfileId, appendTicketId })}`;
        commitStateLoaded = true;
      });
      getGitCollapseState(instance!.projectId, iid).then((s) => {
        collapsedUnstaged = new Set(s?.collapsedUnstaged ?? []);
        expandedStaged = new Set(s?.expandedStaged ?? []);
        savedCollapseState = `${iid}|${JSON.stringify({ collapsedUnstaged: [...collapsedUnstaged], collapsedStaged: [], expandedStaged: [...expandedStaged] })}`;
        collapseStateLoaded = true;
      });
    }
  }

  // The profile is the project's, so a pick made in its settings lands here too.
  $: projectProfileId = $projects.find((p) => p.id === instance?.projectId)?.gitProfileId;
  $: if (commitStateLoaded && projectProfileId != null) selectedProfileId = projectProfileId;

  // Written only when something moved: the load itself flips the flag, and a
  // switch used to write back both files untouched.
  let savedCommitState = '';
  $: if (commitStateLoaded && instance) {
    const next = { noVerify, signOff, allowEmpty, selectedProfileId, appendTicketId };
    const key = `${instance.id}|${JSON.stringify(next)}`;
    if (key !== savedCommitState) {
      savedCommitState = key;
      saveCommitState(instance.projectId, instance.id, next);
    }
  }

  let savedCollapseState = '';
  $: if (collapseStateLoaded && instance) {
    const next = {
      collapsedUnstaged: [...collapsedUnstaged],
      collapsedStaged: [],
      expandedStaged: [...expandedStaged],
    };
    const key = `${instance.id}|${JSON.stringify(next)}`;
    if (key !== savedCollapseState) {
      savedCollapseState = key;
      saveGitCollapseState(instance.projectId, instance.id, next);
    }
  }

  /** Entering amend mode splits the HEAD message back into the title and body inputs. */
  async function toggleAmend() {
    const next = !amendMode;
    setFlight(instance?.worktreePath ?? '', { amendMode: next });
    if (next) {
      const full = await getHeadCommitMessage();
      if (full) {
        const nl = full.indexOf('\n');
        if (nl === -1) {
          setCommitMessage(full);
          setCommitBody('');
        } else {
          setCommitMessage(full.slice(0, nl));
          setCommitBody(full.slice(nl + 1).replace(/^\n+/, ''));
        }
      }
    }
  }

  /** Collects the commit flags, resolving the selected git profile into an author override. */
  function buildOptions() {
    const opts: Record<string, unknown> = { noVerify, signOff, allowEmpty };
    if (selectedProfileId) {
      const profile = $settings.gitProfiles.find(p => p.id === selectedProfileId);
      if (profile) {
        opts.authorName = profile.name;
        opts.authorEmail = profile.email;
      }
    }
    return opts;
  }

  /** Joins title and body, appending the instance ticket id to the subject when asked. */
  function buildCommitMessage(): string {
    let title = $commitDraft.message;
    const ticketId = instance?.ticket?.id;
    if (appendTicketId && ticketId) {
      title = `${title}, ${ticketId}`;
    }
    const body = $commitDraft.body.trim();
    return body ? `${title}\n\n${body}` : title;
  }


  /** Commits or amends with the assembled message and options. */
  async function doCommit() {
    const worktree = instance?.worktreePath ?? '';
    const opts = buildOptions();
    const message = buildCommitMessage();
    const amending = amendMode;
    setFlight(worktree, { isCommitting: true });
    await tick();
    await new Promise<void>(r => requestAnimationFrame(() => requestAnimationFrame(() => r())));
    try {
      if (amending) {
        await amendLastCommit(message, opts);
        setFlight(worktree, { amendMode: false });
      } else {
        await commitChanges(message, opts);
      }
    } finally {
      setFlight(worktree, { isCommitting: false });
    }
  }


  /** Waits two frames so the spinner is painted before the push blocks. */
  async function doPush() {
    const worktree = instance?.worktreePath ?? '';
    setFlight(worktree, { isPushing: true });
    await tick();
    await new Promise<void>(r => requestAnimationFrame(() => requestAnimationFrame(() => r())));
    try {
      await pushBranch();
    } finally {
      setFlight(worktree, { isPushing: false });
    }
  }

  async function doCommitAndPush() {
    await doCommit();
    await doPush();
  }
</script>

<BranchCheckout bind:this={checkoutFlow}/>

{#if logMenu}
  <CommitMenu
    x={logMenu.x}
    y={logMenu.y}
    hidden={['merge']}
    forgeLabel={openOnForgeLabel ?? ''}
    on:pick={(e) => {
      const commit = logMenu?.commit;
      logMenu = null;
      if (commit) void runCommitAction(e.detail, commit);
    }}
    on:openOnForge={() => {
      const commit = logMenu?.commit;
      logMenu = null;
      if (commit) void openTargetOnForge({ type: 'commit', sha: commit.hash });
    }}
    on:close={() => (logMenu = null)}
  />
{/if}

{#if forgeMenu && openOnForgeLabel}
  <div class="ctx-menu forge-menu" style="left:{forgeMenu.x}px;top:{forgeMenu.y}px" role="menu">
    <button role="menuitem" on:click={openOnForge}>
      <Icon name="external" size={12}/>
      {(t('integrations.openOn') as (s: string) => string)(openOnForgeLabel)}
    </button>
  </div>
{/if}

<svelte:window on:pointerdown={handleWindowPointerdown} on:keydown={(e) => {
  if (e.key === 'Escape') {
    if (forgeMenu) forgeMenu = null;
    else if (discardTarget) closeDiscard();
    else if (discardMultipleActive) closeDiscardMultiple();
    else if (stashSelectionOpen) closeStashSelection();
  }
}}/>

<div class="git-root">
{#if state.error && state.isGitRepo}
  {@const described = describeGitError(state.error)}
  <div class="git-error-banner" role="alert">
    <Icon name="alert" size={13}/>
    <div class="git-error-body">
      <span class="git-error-title">{described.title}</span>
      {#if described.hint}<span class="git-error-hint">{described.hint}</span>{/if}
      <div class="git-error-tools">
        {#if described.action}
          {@const action = described.action}
          <button class="git-error-action" on:click={() => doRecover(action)} disabled={isRecovering}>
            {#if isRecovering}
              <Spinner size={10}/>
            {:else}
              {t(`git.errors.actions.${described.action}`) as string}
            {/if}
          </button>
        {/if}
        <button class="git-error-toggle" on:click={() => (errorDetailsOpen = !errorDetailsOpen)}>
          {(errorDetailsOpen ? t('git.errors.hideDetails') : t('git.errors.showDetails')) as string}
        </button>
      </div>
      {#if errorDetailsOpen}
        <pre class="git-error-raw selectable">{described.raw}</pre>
      {/if}
    </div>
    <button class="git-error-dismiss" on:click={clearGitError} aria-label={t('common.close') as string}>
      <Icon name="x" size={12}/>
    </button>
  </div>
{/if}

<GitBranchBar on:openMergeRebase={() => setLeftTab('mergerebase')} on:filesChanged={() => dispatch('filesChanged')} />

{#if state.isGitRepo}
<div class="git-layout" bind:this={layoutEl}>
  <!-- Left column: changes / log tabs -->
  <div class="git-col git-col-left" style="flex-basis:{splitRatio * 100}%">
    <div class="git-col-head tab-head" bind:offsetHeight={tabHeadHeight} on:wheel={scrollTabsSideways}>
      <button
        class="col-tab"
        class:active={$gitLeftTab === 'changes'}
        on:click={() => setLeftTab('changes')}
      >
        {t('git.changesTab')}
        <span class="col-tab-count">{unstagedCards.length}</span>
      </button>
      <button
        class="col-tab"
        class:active={$gitLeftTab === 'stash'}
        on:click={() => setLeftTab('stash')}
      >
        {t('git.stashTab')}
        {#if state.stashes.length > 0}
          <span class="col-tab-count">{state.stashes.length}</span>
        {/if}
      </button>
      <button
        class="col-tab"
        class:active={$gitLeftTab === 'tag'}
        on:click={() => setLeftTab('tag')}
      >
        {t('git.tags')}
        {#if state.tags.length > 0}
          <span class="col-tab-count">{state.tags.length}</span>
        {/if}
      </button>
      <button
        class="col-tab"
        class:active={$gitLeftTab === 'branch'}
        on:click={() => setLeftTab('branch')}
      >
        {t('git.branches')}
      </button>
      <button
        class="col-tab"
        class:active={$gitLeftTab === 'log'}
        on:click={() => setLeftTab('log')}
      >
        {t('git.logTab')}
        {#if aheadCount > 0}
          <span class="col-tab-badge">{aheadCount}</span>
        {/if}
      </button>
      <button
        class="col-tab"
        class:active={$gitLeftTab === 'graph'}
        on:click={() => setLeftTab('graph')}
      >
        {t('git.graphTab')}
      </button>
      <button
        class="col-tab"
        class:active={$gitLeftTab === 'mergerebase'}
        on:click={() => setLeftTab('mergerebase')}
      >
        {t('git.mergeRebaseTab')}
        {#if (state.operationState?.kind ?? 'none') !== 'none'}
          <span class="col-tab-dot" title={t('git.rebaseInProgress') as string}></span>
        {/if}
      </button>
      <button
        class="col-tab"
        class:active={$gitLeftTab === 'gitignore'}
        on:click={() => setLeftTab('gitignore')}
      >
        {t('git.gitignoreTab')}
      </button>
    </div>

    {#if $gitLeftTab === 'changes'}
      <div class="log-filter-bar">
        {#if filteredUnstagedCards.length > 0 || selectedCount > 0}
          <input
            type="checkbox"
            class="select-all-cb"
            bind:this={selectAllCb}
            checked={allVisibleSelected}
            title={t('git.stageAll') as string}
            on:change={toggleSelectAll}
          />
          {#if selectedCount > 0}
            <span class="selection-count">{selectedCount}</span>
          {/if}
        {/if}
        {#if selectedCount > 0}
          <button class="bulk-btn bulk-btn-primary" on:click={stageSelected}>{t('git.stage')}</button>
          <button class="bulk-btn" on:click={openStashSelection}>{t('git.stashTab')}</button>
          <button class="bulk-btn bulk-btn-danger" on:click={openDiscardMultiple}>{t('git.discard')}</button>
        {/if}
        {#if unstagedCards.length > 0}
          <button class="collapse-toggle-btn" title={t('git.collapseAll') as string} on:click={collapseAllUnstaged}>
            <Icon name="collapse-all" size={13}/>
          </button>
        {/if}
        <div class="log-search">
          <Icon name="search" size={11}/>
          <input
            class="log-search-input"
            value={$currentProjectViewState.gitChangesSearch}
            on:input={(e) => updateProjectViewState({ gitChangesSearch: e.currentTarget.value })}
            placeholder={t('git.changesSearchPlaceholder') as string}
          />
          {#if $currentProjectViewState.gitChangesSearch}
            <button class="log-search-clear" on:click={() => updateProjectViewState({ gitChangesSearch: '' })}>×</button>
          {/if}
        </div>
        <div class="changes-totals">
          {#if unstagedCards.length > 0}
            <span class="count accent">{unstagedCards.length} {t('git.files')}</span>
          {/if}
          {#if state.isUnstagedTotalsPending && state.unstagedTotals === null}
            <span class="diff-stat-pending" title={t('git.unstagedTotalsPending') as string}><Skeleton width="56px" height={10}/></span>
          {:else if totalUnstagedAdded > 0 || totalUnstagedRemoved > 0}
            <span class="diff-stat">
              {#if totalUnstagedAdded > 0}<span class="stat-add">+{totalUnstagedAdded}</span>{/if}
              {#if totalUnstagedRemoved > 0}<span class="stat-remove">-{totalUnstagedRemoved}</span>{/if}
            </span>
          {/if}
        </div>
      </div>
      <div class="hunks-list" on:scroll={(e) => handleChangesScroll(e, 'unstaged')}>
        {#if unstagedCards.length === 0}
          <div class="empty-hint">
            {#if state.isLoading}
              <Deferred when={state.isLoading}><Skeleton lines={3}/></Deferred>
            {:else if stagedCards.length > 0}
              {t('git.cleanAllStaged')}
            {:else}
              {t('git.workingTreeClean')}
            {/if}
          </div>
        {:else if filteredUnstagedCards.length === 0}
          <div class="empty-hint">{t('git.changesNoResults')}</div>
        {:else}
          {#each filteredUnstagedCards.slice(0, unstagedVisible) as h (h.filePath)}
            <div class="hunk-card {STATUS_CLASS[h.status] ?? ''}" class:collapsed={collapsedUnstaged.has(foldKey(h))}>
              <div class="hunk-card-head" role="group" on:contextmenu={(e) => openForgeMenu(e, { type: 'file', path: h.filePath, ref: state.currentBranch })}>
                {#if h.hasDiff}
                  <button class="card-collapse-btn" title={(collapsedUnstaged.has(foldKey(h)) ? t('git.expandFile') : t('git.collapseFile')) as string} on:click={() => toggleUnstagedCollapse(h)}>
                    <Icon name={collapsedUnstaged.has(foldKey(h)) ? 'chev-r' : 'chev-d'} size={12}/>
                  </button>
                {/if}
                <input
                  type="checkbox"
                  class="file-select-cb"
                  checked={selectedFilePaths.has(h.filePath)}
                  on:change={() => toggleFileSelection(h.filePath)}
                />
                <span class="file-info">
                  <span class="file-basename">{h.basename}</span>
                  {#if h.dirpath}<span class="file-dir">{h.dirpath}</span>{/if}
                  {#if h.oldPath}<span class="file-renamed selectable" title={h.oldPath}>{(t('git.renamedFrom') as (p: string) => string)(h.oldPath)}</span>{/if}
                </span>
                {#if h.added > 0 || h.removed > 0}
                  <span class="diff-stat">
                    {#if h.added > 0}<span class="stat-add">+{h.added}</span>{/if}
                    {#if h.removed > 0}<span class="stat-remove">-{h.removed}</span>{/if}
                  </span>
                {/if}
                {#if h.status !== 'deleted'}
                  <button class="open-file-btn" title={h.filePath} on:click={() => openAtFirstChange(h)}>
                    <Icon name="external" size={12}/>
                  </button>
                {/if}
                <button
                  class="discard-btn"
                  title={(h.status === 'untracked' ? t('git.discardNewTitle') : t('git.discardTitle')) as string}
                  on:click={() => openDiscard(h.filePath, h.status === 'untracked')}
                >
                  <Icon name="undo" size={12}/>
                </button>
                <button class="stage-btn" on:click={() => stageFile(h.filePath)}>
                  {t('git.stage')}
                </button>
              </div>
              {#if h.hasDiff}
                {#if !collapsedUnstaged.has(foldKey(h))}
                  <div class="card-diff">
                    <GitDiff hunks={h.hunks} filePath={h.filePath} side={{ kind: 'worktree' }} worktreePath={instance?.worktreePath ?? ''} truncated={h.truncated} on:openFile={() => openAtFirstChange(h)} />
                    {#if h.truncated}
                      <div class="hunk-truncated">{t('git.diffTruncated')}</div>
                    {/if}
                  </div>
                {/if}
              {:else if h.isPending}
                {#if !collapsedUnstaged.has(foldKey(h))}
                  <div class="hunk-pending"><Skeleton lines={2}/></div>
                {/if}
              {:else}
                <div class="hunk-no-preview">{h.oldPath ? t('git.renamedUnchanged') : t('git.noDiffPreview')}</div>
              {/if}
            </div>
          {/each}
          {#if filteredUnstagedCards.length > unstagedVisible}
            <button
              class="load-more-cards"
              on:click={() => (unstagedVisible += CHANGES_PAGE)}
            >
              {(t('git.showMoreFiles') as (n: number) => string)(
                filteredUnstagedCards.length - unstagedVisible,
              )}
            </button>
          {/if}
        {/if}
      </div>
    {:else if $gitLeftTab === 'log'}
      {#if aheadCount > 0}
        <div class="log-push-bar">
          <span class="log-push-label">{aheadCount} {t('git.commitsAhead')}</span>
          <button class="btn primary log-push-btn" disabled={isPushing} on:click={doPush}>
            {#if isPushing}
              <Spinner size={12} trackColor="oklch(1 0 0 / 0.3)" color="white"/>
            {:else}
              <Icon name="send" size={12}/>
            {/if}
            {t('git.push')}
          </button>
        </div>
      {/if}
      <div class="log-filter-bar">
        <div class="log-search">
          <Icon name="search" size={11}/>
          <input
            class="log-search-input"
            value={$currentProjectViewState.gitLogSearch}
            on:input={(e) => updateProjectViewState({ gitLogSearch: e.currentTarget.value })}
            placeholder={t('git.logSearchPlaceholder') as string}
          />
          {#if $currentProjectViewState.gitLogSearch}
            <button class="log-search-clear" on:click={() => updateProjectViewState({ gitLogSearch: '' })}>×</button>
          {/if}
        </div>
        <button class="log-refresh-btn" title={t('git.refresh') as string} on:click={() => refreshLog()}>
          <Icon name="refresh" size={13}/>
        </button>
      </div>
      <div class="log-list" use:measureLogViewport on:scroll={handleLogScroll}>
        {#if state.log.length === 0}
          <div class="empty-hint">{t('git.noHistory')}</div>
        {:else if filteredLog.length === 0}
          <div class="empty-hint">{t('git.logNoResults')}</div>
        {:else}
          <div style="height: {logWin.padTop}px; flex: none;"></div>
          {#each visibleLog as commit (commit.hash)}
            <div
              class="log-entry"
              class:is-ahead={aheadHashes.has(commit.hash)}
              class:is-selected={selectedCommit?.hash === commit.hash}
              role="button"
              tabindex="0"
              on:click={() => selectCommit(commit)}
              on:keydown={(e) => e.key === 'Enter' && selectCommit(commit)}
              on:contextmenu={(e) => openLogMenu(e, commit)}
            >
              <div class="log-entry-main">
                <span class="log-hash selectable">{commit.shortHash}</span>
                <span class="log-message">{commit.message}</span>
              </div>
              <div class="log-entry-meta">
                <span class="log-author">{commit.author}</span>
                <span class="log-date">{relativeTime(commit.date)}</span>
              </div>
            </div>
          {/each}
          <div style="height: {logWin.padBottom}px; flex: none;"></div>
          {#if state.logHasMore && !$currentProjectViewState.gitLogSearch.trim()}
            <div class="log-loading-more">
              <Spinner size={12} trackColor="var(--bg-3)" color="var(--fg-3)"/>
            </div>
          {/if}
        {/if}
      </div>
    {:else if $gitLeftTab === 'graph'}
      <GraphView
        commits={state.graph}
        stashes={state.graphStashes}
        localBranches={state.branches}
        currentBranch={state.currentBranch}
        canCheckout={!!instance && isBaseInstance(instance.id)}
        instances={projectInstances}
        selectedHash={selectedCommit?.hash ?? ''}
        hasMore={state.graphHasMore}
        paging={state.graphPaging}
        fetchBody={fetchGraphCommitBody}
        on:loadMore={loadMoreGraph}
        on:searchToggle={(e) => handleGraphSearchToggle(e.detail)}
        on:switchInstance={(e) => instance && activateInstance(instance.projectId, e.detail.id)}
        on:createInstanceFromRef={(e) => dispatch('createInstanceFromRef', e.detail)}
        on:selectCommit={(e) => selectCommit(e.detail)}
        on:selectStash={(e) => openStashFromGraph(e.detail)}
        on:branchAction={(e) => openBranchAction(e.detail)}
        on:checkout={(e) => checkoutFlow.checkout(e.detail)}
        on:merge={(e) => runMerge(e.detail)}
        on:refresh={() => refreshGraph()}
        on:commitAction={handleCommitAction}
      />
    {:else if $gitLeftTab === 'stash'}
      <StashView
        selectedStashIndex={selectedStash?.index ?? null}
        on:selectStash={(e) => handleSelectStash(e.detail)}
      />
    {:else if $gitLeftTab === 'tag'}
      <TagView />
    {:else if $gitLeftTab === 'branch'}
      <BranchView request={branchRequest} on:requestHandled={() => (branchRequest = null)} />
    {:else if $gitLeftTab === 'mergerebase'}
      <MergeRebaseView
        on:openFile={(e) => dispatch('openFile', { path: e.detail })}
        on:filesChanged={() => dispatch('filesChanged')}
      />
    {:else if $gitLeftTab === 'gitignore'}
      <GitignoreView />
    {/if}
  </div>

  <!-- svelte-ignore a11y_no_noninteractive_tabindex a11y_no_noninteractive_element_interactions -->
  <div
    class="git-split-handle"
    class:is-active={isSplitResizing}
    role="separator"
    aria-orientation="vertical"
    aria-label={t('git.resizeColumns') as string}
    aria-valuemin={0}
    aria-valuemax={100}
    aria-valuenow={Math.round(splitRatio * 100)}
    tabindex="0"
    on:pointerdown={startSplitResize}
    on:pointermove={onSplitResizeMove}
    on:pointerup={stopSplitResize}
    on:pointercancel={stopSplitResize}
    on:dblclick={() => saveSplitRatio(0.5)}
    on:keydown={onSplitKeydown}
  ></div>

  <!-- Right column: commit diff / stash diff when selected, else staged + commit -->
  <div class="git-col">
    {#if $gitLeftTab === 'stash' && selectedStash}
      <div class="git-col-head commit-diff-head">
        <button class="back-btn" title={t('common.close') as string} on:click={() => handleSelectStash(null)}>
          <Icon name="x" size={11}/>
        </button>
        <div class="commit-diff-info">
          <div class="commit-diff-title">
            <span class="log-hash selectable">{selectedStash.name}</span>
            <CopyButton value={selectedStash.name}/>
            <span class="commit-diff-message">{selectedStash.message || selectedStash.name}</span>
          </div>
          {#if selectedStash.branch}
            <span class="log-author">{t('git.stashOn')} {selectedStash.branch}</span>
          {/if}
        </div>
        <div class="commit-diff-right">
          {#if isLoadingStashDiff}
            <Spinner size={10} trackColor="var(--bg-3)" color="var(--fg-3)"/>
          {:else}
            <span class="log-date">{selectedStash.date ? new Date(selectedStash.date).toLocaleDateString() : ''}</span>
            {#if stashDiffCards.length > 0}
              <span class="meta-sep">·</span>
              <span class="diff-file-count">{stashDiffCards.length} {t('git.files')}</span>
            {/if}
          {/if}
        </div>
      </div>
      <div class="hunks-list">
        {#if isLoadingStashDiff}
          <div class="empty-hint">
            <Spinner size={16} trackColor="var(--bg-3)" color="var(--fg-3)"/>
          </div>
        {:else if stashDiffCards.length === 0}
          <div class="empty-hint">{t('git.stashDiffEmpty')}</div>
        {:else}
          {#each stashDiffCards as card (card.filePath)}
            <div class="hunk-card {STATUS_CLASS[card.status] ?? ''}">
              <div class="hunk-card-head">
                <span class="file-info">
                  <span class="file-basename">{card.basename}</span>
                  {#if card.dirpath}<span class="file-dir">{card.dirpath}</span>{/if}
                  {#if card.oldPath}<span class="file-renamed selectable" title={card.oldPath}>{(t('git.renamedFrom') as (p: string) => string)(card.oldPath)}</span>{/if}
                </span>
                {#if card.added > 0 || card.removed > 0}
                  <span class="diff-stat">
                    {#if card.added > 0}<span class="stat-add">+{card.added}</span>{/if}
                    {#if card.removed > 0}<span class="stat-remove">-{card.removed}</span>{/if}
                  </span>
                {/if}
                {#if card.status !== 'staged-deleted'}
                  <button class="open-file-btn" title={card.filePath} on:click={() => dispatch('openFile', { path: card.filePath })}>
                    <Icon name="external" size={12}/>
                  </button>
                {/if}
              </div>
              {#if card.hasDiff}
                <div class="card-diff">
                  <GitDiff hunks={card.hunks} filePath={card.filePath} side={stashSide} memoryScope={stashScope} worktreePath={instance?.worktreePath ?? ''} truncated={card.truncated} on:openFile={(e) => dispatch('openFile', { path: e.detail })} />
                </div>
              {:else}
                <div class="hunk-no-preview">{card.oldPath ? t('git.renamedUnchanged') : t('git.noDiffPreview')}</div>
              {/if}
            </div>
          {/each}
        {/if}
      </div>
    {:else if selectedCommit}
      <div class="git-col-head commit-diff-head">
        <button class="back-btn" title={t('common.close') as string} on:click={clearSelectedCommit}>
          <Icon name="x" size={11}/>
        </button>
        <div class="commit-diff-info">
          <div class="commit-diff-title">
            <span class="log-hash selectable">{selectedCommit.shortHash}</span>
            <CopyButton value={selectedCommit.hash}/>
            <span class="commit-diff-message">{selectedCommit.message}</span>
          </div>
          <span class="log-author">{selectedCommit.author}</span>
        </div>
        <div class="commit-diff-right">
          {#if isLoadingCommitDiff}
            <Spinner size={10} trackColor="var(--bg-3)" color="var(--fg-3)"/>
          {:else}
            <span class="log-date">{relativeTime(selectedCommit.date)}</span>
            <span class="meta-sep">·</span>
            <span class="diff-file-count">{commitDiffCards.length} {t('git.files')}</span>
            {#if totalAdded > 0 || totalRemoved > 0}
              <span class="meta-sep">·</span>
              <span class="diff-stat">
                {#if totalAdded > 0}<span class="stat-add">+{totalAdded}</span>{/if}
                {#if totalRemoved > 0}<span class="stat-remove">-{totalRemoved}</span>{/if}
              </span>
            {/if}
            <span class="revert-sep"></span>
          {/if}
          {#if openOnForgeLabel}
            <button
              class="revert-btn"
              title={(t('integrations.openOn') as (s: string) => string)(openOnForgeLabel)}
              on:click={() => openTargetOnForge({ type: 'commit', sha: selectedCommit!.hash })}
            >
              <Icon name="external" size={11}/>
            </button>
          {/if}
          <button
            class="revert-btn"
            disabled={isCherryPicking || isReverting || isLoadingCommitDiff}
            title={t('git.cherryPickTitle') as string}
            on:click={() => doCherryPick(selectedCommit!.hash)}
          >
            {#if isCherryPicking}
              <Spinner size={10} trackColor="var(--bg-3)" color="var(--fg-2)"/>
            {:else}
              <Icon name="git" size={11}/>
            {/if}
            {t('git.cherryPick')}
          </button>
          <button
            class="revert-btn"
            disabled={isCherryPicking || isReverting || isLoadingCommitDiff}
            title={t('git.revertCommitTitle') as string}
            on:click={() => doRevert(selectedCommit!.hash)}
          >
            {#if isReverting}
              <Spinner size={10} trackColor="var(--bg-3)" color="var(--fg-2)"/>
            {:else}
              <Icon name="undo" size={11}/>
            {/if}
            {t('git.revertCommit')}
          </button>
        </div>
      </div>
      {#if revertError}
        {@const describedRevert = describeGitError(revertError)}
        <div class="revert-error">
          <span>{describedRevert.title}</span>
          {#if describedRevert.hint}<span class="revert-error-hint">{describedRevert.hint}</span>{/if}
          <pre class="revert-error-raw selectable">{describedRevert.raw}</pre>
        </div>
      {/if}
      {#if selectedCommitBody}
        <div class="commit-body-detail">{selectedCommitBody}</div>
      {/if}
      {#if !isLoadingCommitDiff && commitDiffCards.length > 0}
        <div class="commit-files-search-row">
          <div class="log-search">
            <Icon name="search" size={11}/>
            <input
              class="log-search-input"
              bind:value={commitFilesSearch}
              placeholder={t('git.commitFilesSearchPlaceholder') as string}
            />
            {#if commitFilesSearch}
              <button class="log-search-clear" on:click={() => commitFilesSearch = ''}>
                <Icon name="x" size={10}/>
              </button>
            {/if}
          </div>
        </div>
      {/if}
      <div class="hunks-list">
        {#if isLoadingCommitDiff}
          <div class="empty-hint">
            <Spinner size={16} trackColor="var(--bg-3)" color="var(--fg-3)"/>
          </div>
        {:else if commitDiffCards.length === 0}
          <div class="empty-hint">{t('git.commitDiffEmpty')}</div>
        {:else if filteredCommitDiffCards.length === 0}
          <div class="empty-hint">{t('git.commitFilesNoResults')}</div>
        {:else}
          {#each filteredCommitDiffCards as card (card.filePath)}
            <div class="hunk-card {STATUS_CLASS[card.status] ?? ''}">
              <div class="hunk-card-head" role="group" on:contextmenu={(e) => selectedCommit && openForgeMenu(e, { type: 'file', path: card.filePath, ref: selectedCommit.hash })}>
                <span class="file-info">
                  <span class="file-basename">{card.basename}</span>
                  {#if card.dirpath}<span class="file-dir">{card.dirpath}</span>{/if}
                  {#if card.oldPath}<span class="file-renamed selectable" title={card.oldPath}>{(t('git.renamedFrom') as (p: string) => string)(card.oldPath)}</span>{/if}
                </span>
                {#if card.added > 0 || card.removed > 0}
                  <span class="diff-stat">
                    {#if card.added > 0}<span class="stat-add">+{card.added}</span>{/if}
                    {#if card.removed > 0}<span class="stat-remove">-{card.removed}</span>{/if}
                  </span>
                {/if}
                {#if card.status !== 'staged-deleted'}
                  <button class="open-file-btn" title={card.filePath} on:click={() => dispatch('openFile', { path: card.filePath })}>
                    <Icon name="external" size={12}/>
                  </button>
                {/if}
              </div>
              {#if card.hasDiff}
                <div class="card-diff">
                  <GitDiff hunks={card.hunks} filePath={card.filePath} side={commitSide} worktreePath={instance?.worktreePath ?? ''} truncated={card.truncated} on:openFile={(e) => dispatch('openFile', { path: e.detail })} />
                </div>
              {:else}
                <div class="hunk-no-preview">{card.oldPath ? t('git.renamedUnchanged') : t('git.noDiffPreview')}</div>
              {/if}
            </div>
          {/each}
        {/if}
      </div>
    {:else}
      <div class="git-col-head" style="height: {tabHeadHeight}px; padding-top: 0; padding-bottom: 0; box-sizing: border-box;">
        <Icon name="circle-dot" size={12} style="color: var(--accent)"/>
        <span>{t('git.stagedForCommit')}</span>
        <span class="count accent">{stagedCards.length} {t('git.files')}</span>
        {#if state.isStagedTotalsPending && state.stagedTotals === null}
          <span class="diff-stat-pending" title={t('git.stagedTotalsPending') as string}><Skeleton width="56px" height={10}/></span>
        {:else if totalStagedAdded > 0 || totalStagedRemoved > 0}
          <span class="diff-stat">
            {#if totalStagedAdded > 0}<span class="stat-add">+{totalStagedAdded}</span>{/if}
            {#if totalStagedRemoved > 0}<span class="stat-remove">-{totalStagedRemoved}</span>{/if}
          </span>
        {/if}
      </div>
      {#if stagedCards.length > 0}
        <div class="log-filter-bar">
          <input
            type="checkbox"
            class="select-all-cb"
            bind:this={selectAllStagedCb}
            checked={allStagedSelected}
            on:change={toggleSelectAllStaged}
          />
          {#if selectedStagedCount > 0}
            <span class="selection-count">{selectedStagedCount}</span>
            <button class="bulk-btn" on:click={unstageSelected}>{t('git.unstage')}</button>
          {/if}
          <button class="collapse-toggle-btn" title={t('git.collapseAll') as string} on:click={collapseAllStaged}>
            <Icon name="collapse-all" size={13}/>
          </button>
          <div class="log-search">
            <Icon name="search" size={11}/>
            <input
              class="log-search-input"
              value={$currentProjectViewState.gitStagedSearch}
              on:input={(e) => updateProjectViewState({ gitStagedSearch: e.currentTarget.value })}
              placeholder={t('git.changesSearchPlaceholder') as string}
            />
            {#if $currentProjectViewState.gitStagedSearch}
              <button class="log-search-clear" on:click={() => updateProjectViewState({ gitStagedSearch: '' })}>×</button>
            {/if}
          </div>
        </div>
      {/if}
      <div class="hunks-list" on:scroll={(e) => handleChangesScroll(e, 'staged')}>
        {#if stagedCards.length === 0}
          <div class="empty-hint">
            {t('git.noStagedChanges')}
          </div>
        {:else if filteredStagedCards.length === 0}
          <div class="empty-hint">{t('git.changesNoResults')}</div>
        {:else}
          {#each filteredStagedCards.slice(0, stagedVisible) as h (h.filePath)}
            <div class="hunk-card {STATUS_CLASS[h.status] ?? ''}" class:collapsed={!expandedStaged.has(foldKey(h))}>
              <div class="hunk-card-head" role="group" on:contextmenu={(e) => openForgeMenu(e, { type: 'file', path: h.filePath, ref: state.currentBranch })}>
                {#if h.hasDiff}
                  <button class="card-collapse-btn" title={(expandedStaged.has(foldKey(h)) ? t('git.collapseFile') : t('git.expandFile')) as string} on:click={() => toggleStagedCollapse(h)}>
                    <Icon name={expandedStaged.has(foldKey(h)) ? 'chev-d' : 'chev-r'} size={12}/>
                  </button>
                {/if}
                <input
                  type="checkbox"
                  class="file-select-cb"
                  checked={selectedStagedFilePaths.has(h.filePath)}
                  on:change={() => toggleStagedFileSelection(h.filePath)}
                />
                <span class="file-info">
                  <span class="file-basename">{h.basename}</span>
                  {#if h.dirpath}<span class="file-dir">{h.dirpath}</span>{/if}
                  {#if h.oldPath}<span class="file-renamed selectable" title={h.oldPath}>{(t('git.renamedFrom') as (p: string) => string)(h.oldPath)}</span>{/if}
                </span>
                {#if h.added > 0 || h.removed > 0}
                  <span class="diff-stat">
                    {#if h.added > 0}<span class="stat-add">+{h.added}</span>{/if}
                    {#if h.removed > 0}<span class="stat-remove">-{h.removed}</span>{/if}
                  </span>
                {/if}
                {#if h.status !== 'staged-deleted'}
                  <button class="open-file-btn" title={h.filePath} on:click={() => openAtFirstChange(h)}>
                    <Icon name="external" size={12}/>
                  </button>
                {/if}
                <button class="unstage-btn" on:click={() => unstageFiles(withRenameSource(h))}>
                  {t('git.unstage')}
                </button>
              </div>
              {#if h.hasDiff}
                {#if expandedStaged.has(foldKey(h))}
                  <div class="card-diff">
                    <GitDiff hunks={h.hunks} filePath={h.filePath} side={{ kind: 'index' }} worktreePath={instance?.worktreePath ?? ''} truncated={h.truncated} on:openFile={() => openAtFirstChange(h)} />
                    {#if h.truncated}
                      <div class="hunk-truncated">{t('git.diffTruncated')}</div>
                    {/if}
                  </div>
                {/if}
              {:else if !h.isPending}
                <div class="hunk-no-preview">{h.oldPath ? t('git.renamedUnchanged') : t('git.noDiffPreview')}</div>
              {/if}
            </div>
          {/each}
          {#if filteredStagedCards.length > stagedVisible}
            <button
              class="load-more-cards"
              on:click={() => (stagedVisible += CHANGES_PAGE)}
            >
              {(t('git.showMoreFiles') as (n: number) => string)(
                filteredStagedCards.length - stagedVisible,
              )}
            </button>
          {/if}
        {/if}
      </div>

    <div class="commit-composer">
      <div class="commit-composer-head">
        <span class="commit-label">{t('git.commitMessage')}</span>
        <div class="spacer"></div>
        {#if $settings.gitProfiles.length === 0}
          <button class="profile-trigger profile-trigger-empty" on:click={goToGitSettings}>
            <Icon name="user" size={10}/>
            <span>{t('git.profileSelectorCreate')}</span>
          </button>
        {:else}
          <button
            class="profile-trigger"
            class:open={profileDropdownOpen}
            bind:this={profileTriggerEl}
            on:click={() => profileDropdownOpen = !profileDropdownOpen}
          >
            <Icon name="user" size={10}/>
            <span class="profile-trigger-label">
              {selectedProfileId
                ? ($settings.gitProfiles.find(p => p.id === selectedProfileId)?.label ?? '')
                : t('git.profileDefault')}
            </span>
            <Icon name="chev-d" size={9}/>
          </button>
          {#if profileDropdownOpen}
            <div class="profile-dropdown" bind:this={profileDropdownEl}>
              <button
                class="profile-opt"
                class:is-selected={!selectedProfileId}
                on:click={() => pickProfile('')}
              >
                <Icon name="user" size={11}/>
                <span class="profile-opt-name">{t('git.profileDefault')}</span>
                {#if !selectedProfileId}<Icon name="check" size={10}/>{/if}
              </button>
              {#each $settings.gitProfiles as p}
                <button
                  class="profile-opt"
                  class:is-selected={selectedProfileId === p.id}
                  on:click={() => pickProfile(p.id)}
                >
                  <span class="profile-avatar-sm">{p.label[0].toUpperCase()}</span>
                  <span class="profile-opt-name">{p.label}</span>
                  {#if selectedProfileId === p.id}<Icon name="check" size={10}/>{/if}
                </button>
              {/each}
              <div class="profile-dropdown-foot">
                <button class="profile-manage-btn" on:click={() => { profileDropdownOpen = false; goToGitSettingsManage(); }}>
                  <Icon name="settings" size={9}/> {t('git.manageProfiles')}
                </button>
              </div>
            </div>
          {/if}
        {/if}
        <button
          class="clear-draft-btn"
          title={t('git.clearCommitMessage') as string}
          aria-label={t('git.clearCommitMessage') as string}
          disabled={generating || isCommitting || isPushing || (!$commitDraft.message && !$commitDraft.body)}
          on:click={clearCommitDraft}
        >
          <Icon name="trash" size={11}/>
        </button>
        <button
          class="options-btn"
          class:active={showOptions}
          title={t('git.commitOptions') as string}
          on:click={() => showOptions = !showOptions}
        >
          <Icon name="settings" size={11}/>
          {#if hasActiveOptions}<span class="options-badge"></span>{/if}
        </button>
        {#if generating}
          <button
            class="ai-suggest ai-btn is-busy"
            title={t('git.aiCancel') as string}
            aria-label={t('git.aiCancel') as string}
            on:click={cancelGenerate}
          >
            <Icon name="sparkles" size={11}/> {t('git.aiCancel')}
          </button>
        {:else}
          <button
            class="ai-suggest ai-btn"
            disabled={!canGenerate}
            title={resolvedCommitFeature.unavailable
              ? (t('home.features.noProvider') as string)
              : (t('git.generateWithAi') as string)}
            on:click={generateCommitMessage}
          >
            <Icon name="sparkles" size={11}/> {t('git.generateWithAi')}
          </button>
        {/if}
      </div>
      <!--
        One live region for the pair: a reader is told once that generation
        started and once that it landed, instead of twice for two fields, and
        the fields themselves stay ordinary labelled controls.
      -->
      <span class="sr-only" role="status" aria-live="polite">{aiStatusMessage}</span>
      <div class="ai-field" class:is-generating={generating}>
        <input
          class="commit-title"
          type="text"
          bind:this={commitTitleEl}
          aria-label={t('git.commitMessage') as string}
          placeholder={generating ? '' : (t('git.commitPlaceholder') as string)}
          disabled={generating}
          aria-busy={generating}
          on:input={(e) => setCommitMessage((e.target as HTMLInputElement).value)}
        />
        {#if generating}
          <span class="ai-sweep" aria-hidden="true"></span>
          {#if !$commitDraft.message}
            <span class="ai-ghost" aria-hidden="true"><i style="width: 62%"></i></span>
          {/if}
        {/if}
      </div>
      <div class="ai-field ai-field-body" class:is-generating={generating}>
        <textarea
          class="commit-msg"
          bind:this={commitBodyEl}
          aria-label={t('git.commitBodyLabel') as string}
          placeholder={generating ? '' : (t('git.commitBodyPlaceholder') as string)}
          disabled={generating}
          aria-busy={generating}
          on:input={(e) => { setCommitBody((e.target as HTMLTextAreaElement).value); resizeCommitBody(); }}
        ></textarea>
        {#if generating}
          <span class="ai-sweep" aria-hidden="true"></span>
          {#if !$commitDraft.body}
            <span class="ai-ghost" aria-hidden="true"><i style="width: 88%"></i><i style="width: 74%"></i><i style="width: 46%"></i></span>
          {/if}
        {/if}
      </div>
      {#if generateError}
        <div class="ai-error" role="alert">
          <Icon name="alert" size={12}/>
          <span class="selectable">{generateError}</span>
          <button class="ai-error-close" on:click={() => setFlight(instance?.worktreePath ?? '', { generateError: '' })} aria-label={t('git.aiDismiss') as string}>
            <Icon name="x" size={11}/>
          </button>
        </div>
      {/if}
      {#if showOptions}
        <div class="commit-options">
          <label class="option-item">
            <span class="option-text">
              <span class="option-label">{t('git.allowEmpty')}</span>
              <span class="option-desc">{t('git.allowEmptyDesc')}</span>
            </span>
            <label class="settings-toggle">
              <input type="checkbox" bind:checked={allowEmpty} />
              <span class="settings-toggle-track"><span class="settings-toggle-thumb"></span></span>
            </label>
          </label>
          <label class="option-item">
            <span class="option-text">
              <span class="option-label">{t('git.amendCommit')}</span>
              <span class="option-desc">{t('git.amendCommitDesc')}</span>
            </span>
            <label class="settings-toggle">
              <input type="checkbox" checked={amendMode} on:change={toggleAmend} />
              <span class="settings-toggle-track"><span class="settings-toggle-thumb"></span></span>
            </label>
          </label>
          <label class="option-item">
            <span class="option-text">
              <span class="option-label">{t('git.appendTicketId')}</span>
              <span class="option-desc">{t('git.appendTicketIdDesc')}</span>
              {#if instance?.ticket?.id}
                <span class="option-ticket-preview">{instance.ticket.id}</span>
              {/if}
            </span>
            <label class="settings-toggle">
              <input type="checkbox" bind:checked={appendTicketId} disabled={!instance?.ticket?.id} />
              <span class="settings-toggle-track"><span class="settings-toggle-thumb"></span></span>
            </label>
          </label>
          <label class="option-item">
            <span class="option-text">
              <span class="option-label">{t('git.noVerify')}</span>
              <span class="option-desc">{t('git.noVerifyDesc')}</span>
            </span>
            <label class="settings-toggle">
              <input type="checkbox" bind:checked={noVerify} />
              <span class="settings-toggle-track"><span class="settings-toggle-thumb"></span></span>
            </label>
          </label>
          <label class="option-item">
            <span class="option-text">
              <span class="option-label">{t('git.signOff')}</span>
              <span class="option-desc">{t('git.signOffDesc')}</span>
            </span>
            <label class="settings-toggle">
              <input type="checkbox" bind:checked={signOff} />
              <span class="settings-toggle-track"><span class="settings-toggle-thumb"></span></span>
            </label>
          </label>
        </div>
      {/if}
      <div class="commit-row">
        <span class="remote-label">{remoteLabel}</span>
        <div class="spacer"></div>
        <button class="btn ghost" disabled={!canCommit || isCommitting || isPushing} on:click={doCommit}>
          {#if isCommitting}
            <Spinner size={13}/>
          {:else}
            <Icon name="check" size={13}/>
          {/if}
          {t('git.commit')}
        </button>
        <button class="btn primary" disabled={!canCommit || isCommitting || isPushing} on:click={doCommitAndPush}>
          {#if isCommitting || isPushing}
            <Spinner size={13} trackColor="oklch(1 0 0 / 0.3)" color="white"/>
          {:else}
            <Icon name="send" size={13}/>
          {/if}
          {t('git.commitAndPush')}
        </button>
      </div>
    </div>
    {/if}
  </div>
</div>
{:else}
  <div class="git-nonrepo">
    <div class="git-nonrepo-icon"><Icon name="git" size={44}/></div>
    <h3 class="git-nonrepo-title">{t('git.notARepoTitle')}</h3>
    <p class="git-nonrepo-text">{t('git.notARepoBody')}</p>
    <button class="btn primary" disabled={isInitializing} on:click={handleInitRepository}>
      {#if isInitializing}
        <Spinner size={13} trackColor="oklch(1 0 0 / 0.3)" color="white"/>
      {:else}
        <Icon name="git" size={13}/>
      {/if}
      {t('git.initRepo')}
    </button>
    {#if initError}<p class="git-nonrepo-error selectable">{initError}</p>{/if}
  </div>
{/if}
</div>

{#if discardTarget}
  <!-- svelte-ignore a11y-no-noninteractive-element-interactions -->
  <div
    class="modal-backdrop"
    role="dialog"
    aria-modal="true"
    tabindex="-1"
    on:click={closeDiscard}
    on:keydown={(e) => e.key === 'Escape' && closeDiscard()}
  >
    <div class="modal confirm-modal" on:click|stopPropagation role="presentation">
      <div class="modal-head">
        <div>
          <div class="step-count">GIT</div>
          <h3>{t('git.discardChanges')}</h3>
        </div>
        <button class="icon-btn close" on:click={closeDiscard}>
          <Icon name="x" size={16}/>
        </button>
      </div>
      <div class="modal-body">
        <p class="confirm-body">
          {(t(discardTargetIsNew ? 'git.discardNewConfirm' : 'git.discardConfirm') as (f: string) => string)(discardTarget)}
        </p>
      </div>
      <div class="modal-foot">
        <div class="spacer"></div>
        <button class="btn ghost" on:click={closeDiscard}>{t('common.cancel')}</button>
        <button class="btn danger" disabled={isDiscarding} on:click={handleDiscard}>
          {#if isDiscarding}<Spinner size={12} trackColor="oklch(1 0 0 / .3)" color="var(--danger)"/>{/if}
          <Icon name="undo" size={13}/>
          {t('git.discard')}
        </button>
      </div>
    </div>
  </div>
{/if}

{#if discardMultipleActive}
  <!-- svelte-ignore a11y-no-noninteractive-element-interactions -->
  <div
    class="modal-backdrop"
    role="dialog"
    aria-modal="true"
    tabindex="-1"
    on:click={closeDiscardMultiple}
    on:keydown={(e) => e.key === 'Escape' && closeDiscardMultiple()}
  >
    <div class="modal confirm-modal" on:click|stopPropagation role="presentation">
      <div class="modal-head">
        <div>
          <div class="step-count">GIT</div>
          <h3>{t('git.discardChanges')}</h3>
        </div>
        <button class="icon-btn close" on:click={closeDiscardMultiple}>
          <Icon name="x" size={16}/>
        </button>
      </div>
      <div class="modal-body">
        <p class="confirm-body">{(t('git.discardMultipleConfirm') as (n: number) => string)(selectedCount)}</p>
      </div>
      <div class="modal-foot">
        <div class="spacer"></div>
        <button class="btn ghost" on:click={closeDiscardMultiple}>{t('common.cancel')}</button>
        <button class="btn danger" disabled={isDiscardingMultiple} on:click={handleDiscardMultiple}>
          {#if isDiscardingMultiple}<Spinner size={12} trackColor="oklch(1 0 0 / .3)" color="var(--danger)"/>{/if}
          <Icon name="undo" size={13}/>
          {t('git.discard')}
        </button>
      </div>
    </div>
  </div>
{/if}

{#if stashSelectionOpen}
  <!-- svelte-ignore a11y-no-noninteractive-element-interactions -->
  <div
    class="modal-backdrop"
    role="dialog"
    aria-modal="true"
    tabindex="-1"
    on:click={closeStashSelection}
    on:keydown={(e) => e.key === 'Escape' && closeStashSelection()}
  >
    <div class="modal stash-sel-modal" on:click|stopPropagation role="presentation">
      <div class="modal-head">
        <div>
          <div class="step-count">GIT</div>
          <h3>{t('git.stashSelectedTitle')}</h3>
        </div>
        <button class="icon-btn close" on:click={closeStashSelection}>
          <Icon name="x" size={16}/>
        </button>
      </div>
      <div class="modal-body">
        <div class="stash-field">
          <label class="stash-field-label" for="stash-sel-msg">{t('git.stashMessageLabel')}</label>
          <input
            id="stash-sel-msg"
            class="stash-modal-input"
            bind:this={stashSelectionMsgInput}
            bind:value={stashSelectionMessage}
            placeholder={t('git.stashMessagePlaceholder') as string}
            on:keydown={(e) => e.key === 'Enter' && !isStashingSelection && handleStashSelection()}
          />
        </div>
        <div class="stash-options">
          <label class="stash-option">
            <div class="stash-option-text">
              <span class="stash-option-label">{t('git.stashIncludeUntracked')}</span>
              <span class="stash-option-desc">{t('git.stashIncludeUntrackedDesc')}</span>
            </div>
            <label class="settings-toggle">
              <input type="checkbox" bind:checked={stashSelectionIncludeUntracked}/>
              <span class="settings-toggle-track"><span class="settings-toggle-thumb"></span></span>
            </label>
          </label>
          <label class="stash-option">
            <div class="stash-option-text">
              <span class="stash-option-label">{t('git.stashKeepIndex')}</span>
              <span class="stash-option-desc">{t('git.stashKeepIndexDesc')}</span>
            </div>
            <label class="settings-toggle">
              <input type="checkbox" bind:checked={stashSelectionKeepIndex}/>
              <span class="settings-toggle-track"><span class="settings-toggle-thumb"></span></span>
            </label>
          </label>
        </div>
      </div>
      <div class="modal-foot">
        <div class="spacer"></div>
        <button class="btn ghost" on:click={closeStashSelection}>{t('common.cancel')}</button>
        <button class="btn primary" disabled={isStashingSelection} on:click={handleStashSelection}>
          {#if isStashingSelection}<Spinner size={12} trackColor="oklch(1 0 0 / .3)" color="white"/>{/if}
          {t('git.stashPush')}
        </button>
      </div>
    </div>
  </div>
{/if}

{#if refPrompt}
  <!-- svelte-ignore a11y-no-noninteractive-element-interactions -->
  <div
    class="modal-backdrop"
    role="dialog"
    aria-modal="true"
    tabindex="-1"
    on:click={() => (refPrompt = null)}
    on:keydown={(e) => e.key === 'Escape' && (refPrompt = null)}
  >
    <div class="modal ref-modal" on:click|stopPropagation role="presentation">
      <div class="modal-head">
        <div>
          <div class="step-count">GIT</div>
          <h3>{t(`git.commitMenu.${refPrompt.kind === 'branch' ? 'branch-from' : 'tag-from'}`)}</h3>
        </div>
        <button class="icon-btn close" on:click={() => (refPrompt = null)} aria-label={t('common.close') as string}>
          <Icon name="x" size={16}/>
        </button>
      </div>
      <div class="modal-body">
        <p class="ref-target">
          <span class="ref-target-hash selectable">{refPrompt.commit.shortHash}</span>
          <span class="ref-target-msg">{refPrompt.commit.message}</span>
        </p>
        <!-- svelte-ignore a11y-autofocus -->
        <input
          class="ref-input"
          autofocus
          bind:value={refName}
          placeholder={t(refPrompt.kind === 'branch' ? 'git.branchNamePlaceholder' : 'git.tagNamePlaceholder') as string}
          on:keydown={(e) => e.key === 'Enter' && confirmRef()}
        />
        {#if refPrompt.kind === 'tag'}
          <label class="option-item ref-push-option">
            <span class="option-text">
              <span class="option-label">{t('git.tagPushOnCreate')}</span>
              <span class="option-desc">{t('git.tagPushOnCreateDesc')}</span>
            </span>
            <label class="settings-toggle">
              <input type="checkbox" bind:checked={refPush} />
              <span class="settings-toggle-track"><span class="settings-toggle-thumb"></span></span>
            </label>
          </label>
        {/if}
        {#if refError}<div class="ref-error">{refError}</div>{/if}
      </div>
      <div class="modal-foot">
        <div class="spacer"></div>
        <button class="btn ghost" on:click={() => (refPrompt = null)}>{t('common.cancel')}</button>
        <button class="btn primary" disabled={isCreatingRef || !refName.trim()} on:click={confirmRef}>
          {#if isCreatingRef}<Spinner size={11}/>{:else}{t('common.create')}{/if}
        </button>
      </div>
    </div>
  </div>
{/if}

{#if pendingReset}
  <!-- svelte-ignore a11y-no-noninteractive-element-interactions -->
  <div
    class="modal-backdrop"
    role="dialog"
    aria-modal="true"
    tabindex="-1"
    on:click={() => !isResetting && (pendingReset = null)}
    on:keydown={(e) => e.key === 'Escape' && !isResetting && (pendingReset = null)}
  >
    <div class="modal ref-modal" on:click|stopPropagation role="presentation">
      <div class="modal-head">
        <div>
          <div class="step-count">GIT</div>
          <h3>{t(`git.resetMode.${pendingReset.mode}`)}</h3>
        </div>
        <button class="icon-btn close" disabled={isResetting} on:click={() => (pendingReset = null)} aria-label={t('common.close') as string}>
          <Icon name="x" size={16}/>
        </button>
      </div>
      <div class="modal-body">
        <p class="ref-target">
          <span class="ref-target-hash selectable">{pendingReset.commit.shortHash}</span>
          <span class="ref-target-msg">{pendingReset.commit.message}</span>
        </p>
        <p class="ref-warning">{t(`git.resetConfirm.${pendingReset.mode}`)}</p>
      </div>
      <div class="modal-foot">
        <div class="spacer"></div>
        <button class="btn ghost" disabled={isResetting} on:click={() => (pendingReset = null)}>{t('common.cancel')}</button>
        <button
          class="btn {pendingReset.mode === 'hard' ? 'danger' : 'primary'}"
          disabled={isResetting}
          on:click={() => pendingReset && runReset(pendingReset.commit, pendingReset.mode)}
        >
          {#if isResetting}<Spinner size={11}/>{:else}{t('git.reset')}{/if}
        </button>
      </div>
    </div>
  </div>
{/if}

{#if pendingRebase}
  <!-- svelte-ignore a11y-no-noninteractive-element-interactions -->
  <div
    class="modal-backdrop"
    role="dialog"
    aria-modal="true"
    tabindex="-1"
    on:click={() => !isRebasing && (pendingRebase = null)}
    on:keydown={(e) => e.key === 'Escape' && !isRebasing && (pendingRebase = null)}
  >
    <div class="modal ref-modal" on:click|stopPropagation role="presentation">
      <div class="modal-head">
        <div>
          <div class="step-count">GIT</div>
          <h3>{(t('git.rebaseOntoCommit.title') as (branch: string) => string)(state.currentBranch)}</h3>
        </div>
        <button class="icon-btn close" disabled={isRebasing} on:click={() => (pendingRebase = null)} aria-label={t('common.close') as string}>
          <Icon name="x" size={16}/>
        </button>
      </div>
      <div class="modal-body">
        <p class="ref-target">
          <span class="ref-target-hash selectable">{pendingRebase.shortHash}</span>
          <span class="ref-target-msg">{pendingRebase.message}</span>
        </p>
        <p class="ref-warning">{t('git.rebaseOntoCommit.confirm')}</p>
      </div>
      <div class="modal-foot">
        <div class="spacer"></div>
        <button class="btn ghost" disabled={isRebasing} on:click={() => (pendingRebase = null)}>{t('common.cancel')}</button>
        <button
          class="btn primary"
          disabled={isRebasing}
          on:click={() => pendingRebase && runRebase(pendingRebase)}
        >
          {#if isRebasing}<Spinner size={11}/>{:else}{t('git.rebaseOntoCommit.action')}{/if}
        </button>
      </div>
    </div>
  </div>
{/if}

<style>
  .ref-modal { width: min(440px, 92vw); }
  .ref-push-option { margin-top: 10px; }
  .ref-target {
    display: flex;
    align-items: baseline;
    gap: 7px;
    margin: 0 0 10px;
    min-width: 0;
  }
  .ref-target-hash {
    font-family: var(--font-mono);
    font-size: 11px;
    color: var(--fg-2);
    flex-shrink: 0;
  }
  .ref-target-msg {
    font-size: 12px;
    color: var(--fg-1);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .ref-input {
    width: 100%;
    background: var(--bg-0);
    border: 1px solid var(--stroke-0);
    border-radius: 4px;
    padding: 5px 8px;
    color: var(--fg-0);
    font-size: 12px;
  }
  .ref-input:focus { outline: none; border-color: var(--accent); }
  .ref-error, .ref-warning {
    margin: 8px 0 0;
    font-size: 11px;
    line-height: 1.5;
  }
  .ref-error { color: var(--danger); }
  .ref-warning { color: var(--fg-2); }

  .git-root {
    flex: 1;
    display: flex;
    flex-direction: column;
    min-width: 0;
    min-height: 0;
    overflow: hidden;
  }

  .git-layout {
    flex: 1;
    display: flex;
    min-height: 0;
    overflow: hidden;
  }

  .git-nonrepo {
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 12px;
    width: 100%;
    height: 100%;
    padding: 24px;
    text-align: center;
  }
  .git-nonrepo-icon {
    color: var(--fg-4);
    opacity: 0.6;
  }
  .git-nonrepo-title {
    margin: 0;
    font-size: 15px;
    font-weight: 600;
    color: var(--fg-1);
  }
  .git-nonrepo-text {
    margin: 0;
    max-width: 380px;
    font-size: 13px;
    line-height: 1.5;
    color: var(--fg-3);
  }
  .git-nonrepo-error {
    margin: 0;
    max-width: 380px;
    font-size: 12px;
    color: var(--danger);
  }

  .git-col {
    flex: 1;
    display: flex;
    flex-direction: column;
    overflow: hidden;
    border-right: 1px solid var(--stroke-0);
  }
  .git-col-left {
    flex: 0 0 50%;
    border-right: none;
  }
  .git-col:last-child { border-right: none; }

  .git-split-handle {
    flex-shrink: 0;
    width: 3px;
    margin: 0 -1px;
    z-index: 1;
    cursor: col-resize;
    background: var(--stroke-0);
    transition: background 0.15s;
    outline: none;
  }
  .git-split-handle:hover,
  .git-split-handle:focus-visible,
  .git-split-handle.is-active { background: var(--accent); }

  /* Column header */
  .git-col-head {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 10px 14px;
    border-bottom: 1px solid var(--stroke-0);
    font-size: 12px;
    line-height: 1;
    color: var(--fg-2);
    flex-shrink: 0;
  }

  .collapse-toggle-btn {
    display: grid;
    place-items: center;
    width: 24px;
    height: 24px;
    padding: 0;
    background: none;
    border: none;
    border-radius: var(--r-sm);
    color: var(--fg-3);
    cursor: pointer;
    transition: background .12s, color .12s;
  }
  .collapse-toggle-btn:hover { background: var(--bg-4); color: var(--fg-0); }

  .card-collapse-btn {
    display: grid;
    place-items: center;
    width: 18px;
    height: 18px;
    padding: 0;
    flex-shrink: 0;
    background: none;
    border: none;
    border-radius: var(--r-xs);
    color: var(--fg-3);
    cursor: pointer;
    transition: color .12s;
  }
  .card-collapse-btn:hover { color: var(--fg-0); }

  .tab-head {
    padding: 0;
    gap: 0;
    overflow-x: auto;
    overflow-y: hidden;
    scrollbar-width: thin;
  }
  .tab-head::-webkit-scrollbar { height: 4px; }
  .tab-head::-webkit-scrollbar-thumb { background: var(--stroke-1); border-radius: 2px; }

  .col-tab {
    display: flex;
    align-items: center;
    gap: 5px;
    padding: 10px 14px;
    margin: 0;
    background: none;
    border: none;
    color: var(--fg-3);
    font-size: 12px;
    line-height: 1;
    font-family: var(--font-ui);
    cursor: pointer;
    transition: color .1s;
    white-space: nowrap;
  }
  .col-tab:hover { color: var(--fg-1); }
  .col-tab.active {
    color: var(--fg-0);
    box-shadow: inset 0 -2px 0 0 var(--accent);
  }

  .col-tab-count {
    font-size: 10px;
    color: var(--fg-4);
    background: var(--bg-3);
    border-radius: 8px;
    padding: 1px 5px;
    line-height: 1.4;
  }
  .col-tab.active .col-tab-count { color: var(--fg-2); }

  .col-tab-badge {
    font-size: 10px;
    color: white;
    background: var(--accent);
    border-radius: 8px;
    padding: 1px 5px;
    line-height: 1.4;
    font-weight: 600;
  }

  .col-tab-dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--danger);
  }

  .count {
    margin-left: auto;
    font-size: 11px;
    color: var(--fg-4);
  }
  .count.accent { color: var(--accent); }

  /* Log panel */
  .log-push-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 8px 14px;
    background: var(--accent-weak);
    border-bottom: 1px solid var(--accent-line);
    flex-shrink: 0;
  }

  .log-push-label {
    font-size: 12px;
    color: var(--accent);
    font-weight: 500;
  }

  .log-push-btn {
    padding: 4px 10px;
    font-size: 11px;
  }

  .log-filter-bar {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 6px 10px;
    border-bottom: 1px solid var(--stroke-0);
    flex-shrink: 0;
  }

  .commit-files-search-row {
    display: flex;
    padding: 6px 10px;
    border-bottom: 1px solid var(--stroke-0);
  }

  .log-search {
    flex: 1;
    display: flex;
    align-items: center;
    gap: 5px;
    background: var(--bg-0);
    border: 1px solid var(--stroke-0);
    border-radius: 4px;
    padding: 3px 7px;
    min-width: 0;
    color: var(--fg-4);
  }
  .log-search:focus-within {
    border-color: var(--accent);
    color: var(--fg-2);
  }

  .log-search-input {
    flex: 1;
    background: none;
    border: none;
    outline: none;
    font-size: 11px;
    color: var(--fg-0);
    font-family: var(--font-ui);
    min-width: 0;
  }
  .log-search-input::placeholder { color: var(--fg-4); }

  .log-search-clear {
    background: none;
    border: none;
    padding: 0 2px;
    font-size: 13px;
    line-height: 1;
    color: var(--fg-4);
    cursor: pointer;
  }
  .log-search-clear:hover { color: var(--fg-1); }

  .log-refresh-btn {
    flex-shrink: 0;
    display: grid;
    place-items: center;
    width: 26px;
    height: 26px;
    border: 1px solid var(--stroke-0);
    border-radius: 4px;
    background: var(--bg-0);
    color: var(--fg-3);
    cursor: pointer;
    transition: color .12s, border-color .12s, background .12s;
  }
  .log-refresh-btn:hover { color: var(--fg-0); border-color: var(--stroke-1); background: var(--bg-1); }

  .log-list {
    --log-row-h: 56px;
    flex: 1;
    overflow-y: auto;
    display: flex;
    flex-direction: column;
  }

  .log-loading-more {
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 12px;
  }

  /* Fixed height on purpose: the list is virtualised, and the window maths can
     only place rows it knows the size of. The subject already ellipses on one
     line, so nothing wraps and nothing is cut off by pinning it. */
  .log-entry {
    box-sizing: border-box;
    height: var(--log-row-h);
    display: flex;
    flex-direction: column;
    justify-content: center;
    gap: 3px;
    padding: 0 14px;
    border-bottom: 1px solid var(--stroke-0);
    border-left: 3px solid transparent;
    transition: background .1s;
    cursor: pointer;
    contain: content;
  }
  .log-entry:hover { background: var(--bg-2); }
  .log-entry.is-ahead { border-left-color: var(--accent); }
  .log-entry.is-ahead .log-message { color: var(--fg-0); font-weight: 500; }
  .log-entry.is-selected { background: color-mix(in srgb, var(--accent) 12%, transparent); border-left-color: var(--accent); }
  .log-entry.is-selected .log-message { color: var(--fg-0); }

  .log-entry-main {
    display: flex;
    align-items: baseline;
    gap: 8px;
    min-width: 0;
  }

  .log-hash {
    font-size: 10px;
    font-family: var(--font-mono);
    color: var(--fg-4);
    flex-shrink: 0;
  }

  .log-message {
    font-size: 12px;
    color: var(--fg-0);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .log-entry.is-ahead .log-message { color: var(--fg-0); font-weight: 500; }

  .log-entry-meta {
    display: flex;
    align-items: center;
    gap: 8px;
    padding-left: 0;
  }

  .log-author {
    font-size: 11px;
    color: var(--fg-3);
  }

  .log-date {
    font-size: 11px;
    color: var(--fg-4);
    margin-left: auto;
  }

  /* Hunk list */
  .hunks-list {
    flex: 1;
    overflow-y: auto;
    padding: 8px;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .load-more-cards {
    width: 100%;
    padding: 8px;
    border: 1px dashed var(--stroke-0);
    border-radius: 6px;
    background: transparent;
    color: var(--fg-3);
    font-size: 12px;
    cursor: pointer;
  }
  .load-more-cards:hover {
    background: var(--bg-2);
    color: var(--fg-1);
  }

  .empty-hint {
    padding: 32px 20px;
    font-size: 12px;
    color: var(--fg-4);
    text-align: center;
  }

  /* Hunk card */
  .hunk-card {
    border: 1px solid var(--stroke-0);
    border-left-width: 3px;
    border-left-color: var(--stroke-1);
    border-radius: var(--r-sm);
    overflow: hidden;
    background: var(--bg-1);
    min-width: 0;
    flex-shrink: 0;
  }
  .hunk-card.status-modified  { border-left-color: var(--warning); }
  .hunk-card.status-added     { border-left-color: var(--success); }
  .hunk-card.status-deleted   { border-left-color: var(--danger);  }

  .hunk-card-head {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 7px 10px;
    font-size: 12px;
  }

  /* File info */
  .file-info {
    display: flex;
    flex-direction: column;
    gap: 1px;
    flex: 1;
    min-width: 0;
  }

  .file-basename {
    font-size: 12px;
    color: var(--fg-0);
    font-weight: 500;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .file-dir {
    font-size: 10px;
    color: var(--fg-4);
    font-family: var(--font-mono);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .file-renamed {
    font-size: 10px;
    color: var(--fg-3);
    font-family: var(--font-mono);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  /* Diff stat badge */
  .diff-stat {
    display: flex;
    align-items: center;
    gap: 4px;
    font-size: 11px;
    font-family: var(--font-mono);
    flex-shrink: 0;
  }

  .stat-add {
    color: var(--success);
    font-weight: 500;
  }

  .stat-remove {
    color: var(--danger);
    font-weight: 500;
  }

  /* Open file button */
  .open-file-btn {
    display: flex;
    align-items: center;
    justify-content: center;
    background: none;
    border: 1px solid var(--stroke-1);
    border-radius: 3px;
    padding: 3px 5px;
    cursor: pointer;
    color: var(--fg-2);
    flex-shrink: 0;
  }
  .open-file-btn:hover {
    background: var(--bg-4);
    color: var(--fg-0);
    border-color: var(--stroke-2);
  }

  /* Stage / unstage buttons */
  .stage-btn, .unstage-btn {
    border-radius: 3px;
    font-size: 11px;
    padding: 3px 8px;
    cursor: pointer;
    white-space: nowrap;
    flex-shrink: 0;
  }

  .stage-btn {
    background: var(--accent);
    color: white;
    border: 1px solid transparent;
  }
  .stage-btn:hover {
    background: var(--accent-hover);
  }

  .unstage-btn {
    background: none;
    border: 1px solid var(--stroke-1);
    color: var(--fg-2);
  }
  .unstage-btn:hover {
    background: var(--bg-4);
    color: var(--fg-0);
    border-color: var(--stroke-2);
  }

  /* Diff body */
  .card-diff {
    contain: content;
    position: relative;
    background: var(--bg-0);
    border-top: 1px solid var(--stroke-0);
    min-width: 0;
  }

  .diff-stat-pending {
    display: flex;
    align-items: center;
    flex-shrink: 0;
  }

  /* Same gap between the count and the totals as in the staged header */
  .changes-totals {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-shrink: 0;
  }
  .changes-totals .count { margin-left: 0; }

  .hunk-pending {
    padding: 10px 12px;
    background: var(--bg-0);
    border-top: 1px solid var(--stroke-0);
  }

  .hunk-no-preview {
    padding: 10px 12px;
    font-size: 11.5px;
    color: var(--fg-4);
    font-family: var(--font-mono);
    font-style: italic;
    background: var(--bg-0);
    border-top: 1px solid var(--stroke-0);
  }

  .hunk-truncated {
    padding: 8px 12px;
    font-size: 11.5px;
    color: var(--fg-4);
    font-family: var(--font-mono);
    font-style: italic;
    background: var(--bg-0);
    border-top: 1px solid var(--stroke-0);
  }

  /* Commit composer */
  .commit-composer {
    flex-shrink: 0;
    border-top: 1px solid var(--stroke-0);
    padding: 12px 14px;
    background: var(--bg-1);
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .commit-composer-head {
    position: relative;
    display: flex;
    align-items: center;
    gap: 8px;
  }

  .commit-label {
    font-size: 11px;
    color: var(--fg-3);
    font-family: var(--font-mono);
    letter-spacing: 0.04em;
    text-transform: uppercase;
  }

  .spacer { flex: 1; }

  .options-btn, .clear-draft-btn {
    position: relative;
    display: flex;
    align-items: center;
    justify-content: center;
    background: none;
    border: 1px solid var(--stroke-0);
    border-radius: 4px;
    padding: 3px 6px;
    color: var(--fg-3);
    font-size: 11px;
    cursor: pointer;
    transition: background .1s, border-color .1s, color .1s;
  }
  .clear-draft-btn:disabled { opacity: 0.4; cursor: default; }
  .options-btn:hover, .options-btn.active, .clear-draft-btn:hover:not(:disabled) {
    background: var(--bg-4);
    border-color: var(--stroke-1);
    color: var(--fg-0);
  }
  .options-badge {
    position: absolute;
    top: -3px;
    right: -3px;
    width: 6px;
    height: 6px;
    background: var(--accent);
    border-radius: 50%;
  }

  .commit-options {
    display: flex;
    flex-direction: column;
    gap: 0;
    background: var(--bg-0);
    border: 1px solid var(--stroke-0);
    border-radius: var(--r-sm);
    overflow: hidden;
  }

  .option-item {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 8px 12px;
    cursor: pointer;
    transition: background .1s;
  }
  .option-item:not(:last-child) {
    border-bottom: 1px solid var(--stroke-0);
  }
  .option-item:hover { background: var(--bg-2); }

  .option-text {
    display: flex;
    flex-direction: column;
    gap: 1px;
    flex: 1;
    min-width: 0;
  }
  .option-label {
    font-size: 12px;
    color: var(--fg-1);
    font-weight: 500;
  }
  .option-desc {
    font-size: 11px;
    color: var(--fg-4);
  }

  .option-ticket-preview {
    font-size: 10px;
    color: var(--accent);
    font-family: var(--font-mono);
    margin-top: 2px;
  }

  /* Profile picker */
  .profile-trigger {
    -webkit-appearance: none;
    appearance: none;
    display: flex;
    align-items: center;
    gap: 4px;
    background: none;
    border: 1px solid var(--stroke-0);
    border-radius: 4px;
    padding: 3px 8px;
    color: var(--fg-3);
    font-size: 11px;
    cursor: pointer;
    transition: background .1s, border-color .1s, color .1s;
  }

  .profile-trigger:hover,
  .profile-trigger.open {
    background: var(--bg-4);
    border-color: var(--stroke-1);
    color: var(--fg-0);
  }

  .profile-trigger-label {
    max-width: 100px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .profile-trigger-empty {
    border-style: dashed;
  }
  .profile-trigger-empty:hover {
    border-color: var(--accent-line);
    color: var(--accent);
    background: var(--accent-weak);
  }

  .profile-avatar-sm {
    display: flex;
    align-items: center;
    justify-content: center;
    width: 16px;
    height: 16px;
    border-radius: 50%;
    background: var(--bg-4);
    color: var(--fg-1);
    font-size: 10px;
    font-weight: 600;
    flex-shrink: 0;
    line-height: 1;
  }

  /* Dropdown panel */
  .profile-dropdown {
    position: absolute;
    top: calc(100% + 5px);
    right: 0;
    min-width: 180px;
    background: var(--bg-1);
    border: 1px solid var(--stroke-1);
    border-radius: var(--r-md);
    box-shadow: 0 6px 20px rgba(0, 0, 0, .4);
    overflow: hidden;
    z-index: 200;
  }

  .profile-opt {
    display: flex;
    align-items: center;
    gap: 8px;
    width: 100%;
    padding: 7px 10px;
    background: none;
    border: none;
    border-bottom: 1px solid var(--stroke-0);
    color: var(--fg-1);
    font-size: 12px;
    font-family: var(--font-ui);
    cursor: pointer;
    text-align: left;
    transition: background .1s;
  }
  .profile-opt:last-of-type { border-bottom: none; }
  .profile-opt:hover { background: var(--bg-3); }
  .profile-opt.is-selected { color: var(--accent); }

  .profile-opt-name {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .profile-dropdown-foot {
    border-top: 1px solid var(--stroke-0);
    padding: 4px;
  }

  .profile-manage-btn {
    display: flex;
    align-items: center;
    gap: 5px;
    width: 100%;
    padding: 5px 8px;
    background: none;
    border: none;
    border-radius: var(--r-xs);
    color: var(--fg-3);
    font-size: 11px;
    font-family: var(--font-ui);
    cursor: pointer;
    transition: background .1s, color .1s;
  }
  .profile-manage-btn:hover {
    background: var(--bg-3);
    color: var(--fg-1);
  }

  .ai-suggest {
    display: flex;
    align-items: center;
    gap: 4px;
    background: none;
    border: 1px solid var(--stroke-0);
    border-radius: 4px;
    color: var(--fg-3);
    font-size: 11px;
    padding: 3px 8px;
    cursor: pointer;
  }
  .ai-suggest.is-busy:hover {
    transform: none;
  }
  .ai-suggest:disabled {
    opacity: 0.5;
    cursor: default;
  }

  .ai-error {
    display: flex;
    align-items: center;
    gap: 6px;
    margin-top: 6px;
    padding: 6px 8px;
    border: 1px solid var(--stroke-0);
    border-radius: 4px;
    color: var(--danger);
    font-size: 11px;
    line-height: 1.4;
  }
  .ai-error span {
    flex: 1;
    min-width: 0;
  }
  .ai-error-close {
    display: flex;
    align-items: center;
    background: none;
    border: none;
    color: inherit;
    cursor: pointer;
    padding: 0;
  }

  .commit-title {
    width: 100%;
    background: var(--bg-0);
    border: 1px solid var(--stroke-0);
    border-radius: 4px;
    color: var(--fg-0);
    font-family: var(--font-mono);
    font-size: 12px;
    line-height: 1.5;
    padding: 8px;
    outline: none;
    box-sizing: border-box;
    display: block;
  }
  .commit-title:focus { border-color: var(--accent); }
  .commit-title::placeholder { color: var(--fg-4); }

  /** Announced, never shown: the animation itself is hidden from the tree. */
  .sr-only {
    position: absolute;
    width: 1px;
    height: 1px;
    padding: 0;
    margin: -1px;
    overflow: hidden;
    clip-path: inset(50%);
    white-space: nowrap;
    border: 0;
  }


  .commit-msg {
    width: 100%;
    background: var(--bg-0);
    border: 1px solid var(--stroke-0);
    border-radius: 4px;
    color: var(--fg-0);
    font-family: var(--font-mono);
    font-size: 12px;
    line-height: 1.5;
    padding: 8px;
    /* Height follows the content, so the user never drags it themselves. */
    resize: none;
    min-height: 52px;
    max-height: 220px;
    overflow-y: auto;
    outline: none;
    box-sizing: border-box;
    display: block;
  }
  .commit-msg:focus { border-color: var(--accent); }
  .commit-msg::placeholder { color: var(--fg-4); }

  .commit-row {
    display: flex;
    align-items: center;
    gap: 8px;
  }

  .remote-label {
    font-size: 11px;
    color: var(--fg-4);
    font-family: var(--font-mono);
  }

  /* Commit diff panel */
  .commit-diff-head {
    gap: 10px;
  }

  .back-btn {
    display: flex;
    align-items: center;
    justify-content: center;
    background: none;
    border: 1px solid var(--stroke-1);
    border-radius: 3px;
    padding: 5px 6px;
    cursor: pointer;
    color: var(--fg-3);
    flex-shrink: 0;
  }
  .back-btn:hover { background: var(--bg-4); color: var(--fg-0); border-color: var(--stroke-2); }

  .commit-diff-info {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .commit-diff-title {
    display: flex;
    align-items: baseline;
    gap: 7px;
    min-width: 0;
  }

  .commit-diff-message {
    font-size: 12px;
    font-weight: 500;
    color: var(--fg-0);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .commit-diff-right {
    display: flex;
    align-items: center;
    gap: 5px;
    flex-shrink: 0;
  }
  .commit-diff-right .log-date { margin-left: 0; }

  .discard-btn {
    display: flex;
    align-items: center;
    justify-content: center;
    background: none;
    border: 1px solid var(--stroke-1);
    border-radius: 3px;
    padding: 3px 5px;
    cursor: pointer;
    color: var(--fg-3);
    flex-shrink: 0;
    transition: background .1s, border-color .1s, color .1s;
  }
  .discard-btn:hover {
    background: var(--danger-weak);
    border-color: transparent;
    color: var(--danger);
  }

  .confirm-modal { width: min(400px, 92vw); }

  .confirm-body {
    font-size: 13px;
    color: var(--fg-1);
    line-height: 1.6;
    margin: 0;
    word-break: break-all;
  }

  .revert-sep {
    width: 1px;
    align-self: stretch;
    margin: 2px 2px;
    background: var(--stroke-1);
    flex-shrink: 0;
  }

  .commit-body-detail {
    padding: 8px 14px;
    font-size: 12px;
    line-height: 1.6;
    color: var(--fg-2);
    white-space: pre-wrap;
    word-break: break-word;
    border-bottom: 1px solid var(--stroke-0);
    flex-shrink: 0;
  }

  .revert-btn {
    display: flex;
    align-items: center;
    gap: 4px;
    background: none;
    border: 1px solid var(--stroke-1);
    border-radius: 3px;
    padding: 3px 8px;
    font-size: 11px;
    font-family: var(--font-ui);
    color: var(--fg-2);
    cursor: pointer;
    white-space: nowrap;
    flex-shrink: 0;
    transition: background .1s, border-color .1s, color .1s;
  }
  .revert-btn:hover:not(:disabled) {
    background: var(--bg-4);
    border-color: var(--stroke-2);
    color: var(--fg-0);
  }
  .revert-btn:disabled { opacity: 0.5; cursor: default; }

  .revert-error {
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding: 8px 14px;
    font-size: 11px;
    color: var(--danger);
    background: color-mix(in srgb, var(--danger) 10%, transparent);
    border-bottom: 1px solid color-mix(in srgb, var(--danger) 20%, transparent);
    flex-shrink: 0;
  }

  .revert-error-hint {
    opacity: 0.85;
  }

  .revert-error-raw {
    margin: 0;
    max-height: 120px;
    overflow: auto;
    font-family: var(--font-mono);
    white-space: pre-wrap;
    word-break: break-word;
    opacity: 0.9;
  }

  .git-error-banner {
    display: flex;
    align-items: flex-start;
    gap: 8px;
    padding: 8px 14px;
    font-size: 11px;
    color: var(--danger);
    background: color-mix(in srgb, var(--danger) 10%, transparent);
    border-bottom: 1px solid color-mix(in srgb, var(--danger) 20%, transparent);
    font-family: var(--font-mono);
    flex-shrink: 0;
  }

  .git-error-body {
    display: flex;
    flex: 1;
    flex-direction: column;
    gap: 4px;
    min-width: 0;
  }

  .git-error-title {
    font-family: var(--font-sans);
    font-weight: 600;
    word-break: break-word;
  }

  .git-error-hint {
    font-family: var(--font-sans);
    opacity: 0.85;
    word-break: break-word;
  }

  .git-error-tools {
    display: flex;
    align-items: center;
    gap: 8px;
  }

  .git-error-action,
  .git-error-toggle {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    padding: 3px 8px;
    font-family: var(--font-sans);
    font-size: 11px;
    color: var(--danger);
    background: transparent;
    border: 1px solid color-mix(in srgb, var(--danger) 35%, transparent);
    border-radius: 4px;
    cursor: pointer;
  }

  .git-error-action:hover:not(:disabled),
  .git-error-toggle:hover {
    background: color-mix(in srgb, var(--danger) 12%, transparent);
  }

  .git-error-action:disabled {
    opacity: 0.5;
    cursor: default;
  }

  .git-error-toggle {
    border-color: transparent;
    opacity: 0.8;
  }

  .git-error-raw {
    margin: 0;
    max-height: 160px;
    overflow: auto;
    white-space: pre-wrap;
    word-break: break-word;
    opacity: 0.9;
  }

  .git-error-dismiss {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    padding: 2px;
    color: var(--danger);
    background: transparent;
    border: none;
    cursor: pointer;
    opacity: 0.7;
    transition: opacity 0.1s;
  }

  .git-error-dismiss:hover {
    opacity: 1;
  }

  .meta-sep {
    font-size: 11px;
    color: var(--fg-2);
  }

  .diff-file-count {
    font-size: 11px;
    color: var(--fg-4);
  }

  /* Multi-select checkboxes */
  .select-all-cb,
  .file-select-cb {
    -webkit-appearance: none;
    appearance: none;
    flex-shrink: 0;
    width: 13px;
    height: 13px;
    border: 1.5px solid var(--stroke-2);
    border-radius: 3px;
    background: var(--bg-2);
    cursor: pointer;
    position: relative;
    transition: background .12s, border-color .12s;
  }
  .select-all-cb:hover,
  .file-select-cb:hover {
    border-color: var(--accent);
  }
  .select-all-cb:checked,
  .file-select-cb:checked,
  .select-all-cb:indeterminate {
    background: var(--accent);
    border-color: var(--accent);
  }
  .select-all-cb:checked::after,
  .file-select-cb:checked::after {
    content: '';
    position: absolute;
    left: 2px;
    top: 0px;
    width: 5px;
    height: 8px;
    border-right: 1.5px solid white;
    border-bottom: 1.5px solid white;
    transform: rotate(45deg) translateY(-1px);
  }
  .select-all-cb:indeterminate::after {
    content: '';
    position: absolute;
    left: 50%;
    top: 50%;
    width: 7px;
    height: 1.5px;
    background: white;
    border-radius: 1px;
    transform: translate(-50%, -50%);
  }

  .selection-count {
    font-size: 10px;
    font-weight: 600;
    color: var(--accent);
    background: var(--accent-weak);
    border-radius: 6px;
    padding: 1px 5px;
    line-height: 1.4;
    flex-shrink: 0;
  }

  .bulk-btn {
    display: flex;
    align-items: center;
    padding: 3px 8px;
    border-radius: 3px;
    font-size: 11px;
    font-family: var(--font-ui);
    cursor: pointer;
    white-space: nowrap;
    flex-shrink: 0;
    background: var(--bg-3);
    border: 1px solid var(--stroke-0);
    color: var(--fg-2);
    transition: background .1s, border-color .1s, color .1s;
  }
  .bulk-btn:hover {
    background: var(--bg-4);
    border-color: var(--stroke-1);
    color: var(--fg-0);
  }
  .bulk-btn-danger:hover {
    background: var(--danger-weak);
    border-color: transparent;
    color: var(--danger);
  }
  .bulk-btn-primary {
    background: var(--accent);
    border-color: var(--accent);
    color: white;
  }
  .bulk-btn-primary:hover {
    background: var(--accent);
    border-color: var(--accent);
    color: white;
    filter: brightness(1.08);
  }

  /* Stash selection modal */
  .stash-sel-modal { width: min(420px, 92vw); }

  .stash-field {
    display: flex;
    flex-direction: column;
    gap: 6px;
    margin-bottom: 20px;
  }
  .stash-field-label {
    font-size: 12px;
    font-weight: 500;
    color: var(--fg-2);
  }
  .stash-modal-input {
    background: var(--bg-0);
    border: 1px solid var(--stroke-0);
    border-radius: var(--r-sm);
    color: var(--fg-0);
    font-family: var(--font-ui);
    font-size: 13px;
    padding: 8px 10px;
    outline: none;
    transition: border-color .12s;
    width: 100%;
    box-sizing: border-box;
  }
  .stash-modal-input:focus { border-color: var(--accent); }
  .stash-modal-input::placeholder { color: var(--fg-4); }

  .stash-options {
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .stash-option {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 8px 0;
    border-top: 1px solid var(--stroke-0);
    cursor: pointer;
    gap: 12px;
  }
  .stash-option-text {
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .stash-option-label {
    font-size: 12px;
    font-weight: 500;
    color: var(--fg-1);
  }
  .stash-option-desc {
    font-size: 11px;
    color: var(--fg-3);
  }

  .forge-menu {
    position: fixed;
    z-index: 9999;
    min-width: 200px;
    padding: 4px;
    background: var(--bg-2);
    border: 1px solid var(--stroke-1);
    border-radius: 8px;
    box-shadow: 0 8px 32px oklch(0 0 0 / 0.4), 0 2px 8px oklch(0 0 0 / 0.2);
    font-size: 12.5px;
    color: var(--fg-1);
  }
  .forge-menu button {
    display: flex;
    align-items: center;
    gap: 8px;
    width: 100%;
    padding: 5px 10px;
    background: none;
    border: none;
    border-radius: 4px;
    color: inherit;
    font: inherit;
    text-align: left;
    cursor: pointer;
  }
  .forge-menu button:hover { background: var(--bg-4); color: var(--fg-0); }
</style>
