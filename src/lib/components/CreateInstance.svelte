<!--
  Copyright (C) 2026 Benjamin Bonneton and the Cairn Foundry contributors
  SPDX-License-Identifier: AGPL-3.0-or-later
-->
<script lang="ts">

  /** The DOM holds at most this many branch rows per group; a repository with
     thousands of them would otherwise build the whole list on every keystroke. */
  const BRANCH_RENDER_MAX = 100;
  /**
   * Multi-step modal creating an instance: what it is about to do first (a new
   * branch, an existing one, or a worktree that already exists), then the panels
   * that mode needs, in the order `SEQUENCES` gives. Dispatches `create` with the
   * new instance id. Blocking work is shown as a centered spinner over a dimmed body.
   */
  import { createEventDispatcher, onDestroy, onMount, tick } from 'svelte';
  import Icon from '#lib/components/Icon.svelte';
  import Skeleton from '#lib/components/Skeleton.svelte';
  import Spinner from '#lib/components/Spinner.svelte';
  import { t } from '#lib/i18n';
  import { activateInstance, activeProject } from '#lib/stores/project';
  import { adoptWorktree, spawnInstance, instances } from '#lib/stores/instance';
  import { type BaseSuggestion, type UnclaimedWorktree, listBranchesDetailed, listUnclaimedWorktrees, suggestBaseBranches } from '#lib/services/instance-service';
  import { fetch as gitFetch } from '#lib/services/git-service';
  import { forgeFindMergeRequest } from '#lib/services/integration-service';
  import BaseBranchSelect from '#lib/components/git/BaseBranchSelect.svelte';
  import { capabilitiesOf, loadProjectIntegrations, projectBindings } from '#lib/stores/integrations';
  import { settings } from '#lib/stores/settings';
  import { channel } from '#lib/stores/channel';
  import {
    DEFAULT_TICKET_QUERY,
    resetTicketSearch,
    resolveTicketInput,
    searchTickets,
    setTicket,
    ticketSearch,
    transitionTicketToStatus,
  } from '#lib/stores/tracker';
  import type { Ticket, TicketQuery } from '#lib/types/integrations';
  import type { Instance, InstanceTicket } from '#lib/types/instance';
  import { matchesSearch } from '#lib/utils/files/files-search';
  import { type BranchHolder, findBranchHolder, normalizeWorktreePath } from '#lib/utils/git/branch-holder';
  import { DEFAULT_BRANCH_TEMPLATE, isTicketKey, renderBranchTemplate, slugSegment, ticketFromBranch, titleSlug } from '#lib/utils/integrations/branch-template';
  import { AiAssistError, runOneShotShaped } from '#lib/services/ai-assist-service';
  import { isAssistCliInstalled, loadCliProviders } from '#lib/stores/cli-providers';
  import { FEATURE_SCHEMAS, resolveAiFeature } from '#lib/utils/home/ai-features';
  import { buildBranchNamePrompt } from '#lib/utils/integrations/prompts';

  export let initialBranch = '';
  /** Worktree to adopt, when the modal was opened on one held by no instance. */
  export let initialWorktree = '';
  /** Preselected ticket when the modal is opened from the tickets overview. */
  export let initialTicket: Ticket | null = null;

  const dispatch = createEventDispatcher<{
    close: void;
    create: { instanceId: string };
    open: { instanceId: string };
  }>();

  /**
   * Which panels a mode walks through, in order. What the wizard asks first is
   * always what it is about to do; after that the order follows what is already
   * known. Creating a branch keeps the ticket before it, because the branch name
   * is generated from the ticket through `branchTemplate`. The two modes that
   * start from a branch that already exists put the ticket last instead and fill
   * it in from that branch, so nothing has to be typed before the thing it
   * describes has even been chosen.
   */
  const SEQUENCES = {
    create:   ['mode', 'ticket', 'branch'],
    existing: ['mode', 'branch', 'ticket'],
    worktree: ['mode', 'worktree', 'ticket'],
  } as const;

  type Panel = (typeof SEQUENCES)[keyof typeof SEQUENCES][number];

  let step = 0;
  let mode: 'create' | 'existing' | 'worktree' = 'create';
  $: sequence = SEQUENCES[mode] as readonly Panel[];
  $: panel = sequence[Math.min(step, sequence.length - 1)];
  $: isLastStep = step >= sequence.length - 1;
  let ticketId = '';
  let ticketTitle = '';
  let branchName = '';
  let baseBranch = 'main';
  let existingBranch = '';
  let availableBranches: string[] = [];
  let remoteBranches: string[] = [];
  let branchSearch = '';
  let isGitRepo = false;
  let hasCheckedRepo = false;
  let creating = false;
  let error = '';
  let prevSlug = '';

  let refreshingBranches = false;

  let hasTracker = false;
  let transitionWarning = '';
  let createdInstanceId = '';
  let ticketMode: 'ticket' | 'manual' = 'manual';
  let selectedTicket: Ticket | null = null;
  let ticketQueryText = '';
  let ticketScope: TicketQuery['scope'] = DEFAULT_TICKET_QUERY.scope;
  let isResolvingTicket = false;
  let searchTimer: ReturnType<typeof setTimeout> | null = null;

  const TICKET_SCOPES: { id: TicketQuery['scope']; label: string }[] = [
    { id: 'assigned', label: t('createInstance.assignedToMe') as string },
    { id: 'created', label: t('createInstance.createdByMe') as string },
    { id: 'all', label: t('createInstance.allTickets') as string },
  ];

  let ticketListTab: 'available' | 'assigned' = 'available';

  // Tickets already tied to an instance of the current project, matched by
  // tracker key. Built from the instances, not the search results: the search
  // is paginated, so it never sees the whole picture.
  $: assignedTickets = dedupeAssignedTickets($instances);
  $: assignedTicketKeys = new Set(assignedTickets.map((tk) => tk.key ?? tk.id));
  $: availableTickets = $ticketSearch.results.filter((tk) => !assignedTicketKeys.has(tk.key));
  $: assignedShown = assignedTickets.filter((tk) =>
    matchesSearch(`${tk.key ?? tk.id} ${tk.title}`, ticketQueryText),
  );

  function dedupeAssignedTickets(list: Instance[]): InstanceTicket[] {
    const seen = new Set<string>();
    const out: InstanceTicket[] = [];
    for (const inst of list) {
      const key = inst.ticket.key ?? inst.ticket.id;
      if (!key || seen.has(key)) continue;
      seen.add(key);
      out.push(inst.ticket);
    }
    return out;
  }

  const LOOKS_LIKE_TICKET_REF = /^(https?:\/\/\S+|#\d+|[a-z][a-z0-9]*-\d+)$/i;

  function runTicketSearch(page = 1) {
    if (!$activeProject) return;
    void searchTickets($activeProject.id, {
      ...DEFAULT_TICKET_QUERY,
      scope: ticketScope,
      text: ticketQueryText.trim(),
      page,
    });
  }

  function scheduleTicketSearch() {
    if (searchTimer) clearTimeout(searchTimer);
    searchTimer = setTimeout(() => runTicketSearch(), 250);
  }

  function selectScope(scope: TicketQuery['scope']) {
    ticketScope = scope;
    runTicketSearch();
  }

  async function resolvePastedTicket() {
    const text = ticketQueryText.trim();
    if (!$activeProject || !LOOKS_LIKE_TICKET_REF.test(text)) return;
    isResolvingTicket = true;
    try {
      const ticket = await resolveTicketInput($activeProject.id, text);
      if (ticket) pickTicket(ticket);
    } catch {
      runTicketSearch();
    } finally {
      isResolvingTicket = false;
    }
  }

  function pickTicket(ticket: Ticket) {
    selectedTicket = ticket;
    ticketId = ticket.key;
    ticketTitle = ticket.title;
    error = '';
  }

  function clearSelectedTicket() {
    selectedTicket = null;
    ticketId = '';
    ticketTitle = '';
    branchName = '';
    prevSlug = '';
  }

  function switchTicketMode(next: 'ticket' | 'manual') {
    if (ticketMode === next) return;
    ticketMode = next;
    if (next === 'manual' && selectedTicket) {
      clearSelectedTicket();
      ticketId = suggestedId;
      ticketTitle = suggestedTitle;
    } else if (next === 'ticket' && $ticketSearch.results.length === 0) runTicketSearch();
  }

  async function readBranches(path: string) {
    const { local, remote } = await listBranchesDetailed(path);
    availableBranches = local;
    remoteBranches = remote;
    isGitRepo = true;
    const all = [...local, ...remote];
    if (!all.includes(baseBranch)) {
      if (local.includes('main')) baseBranch = 'main';
      else if (local.includes('master')) baseBranch = 'master';
      else if (local.length > 0) baseBranch = local[0];
      else if (remote.length > 0) baseBranch = remote[0];
    }
  }

  /** Shows the local branches at once, then refreshes them once the remote fetch has landed. */
  async function loadBranchList() {
    if (!$activeProject) return;
    const path = $activeProject.path;
    refreshingBranches = true;
    try {
      await readBranches(path);
      await gitFetch(path).catch(() => {});
      await readBranches(path);
    } catch {
      availableBranches = [];
      remoteBranches = [];
      isGitRepo = false;
    } finally {
      hasCheckedRepo = true;
      refreshingBranches = false;
    }
  }

  /**
   * Git records no link between a ticket and the branch its work belongs on, so
   * the only honest signal is a branch that already carries the ticket key -
   * the fix branch of a release, the epic branch a subtask hangs off. They are
   * offered above the full list, never selected on the user's behalf.
   */
  $: ticketBaseSuggestions = ticketId.trim()
    ? [...availableBranches, ...remoteBranches]
        .filter((b) => b.toLowerCase().includes(ticketId.trim().toLowerCase()))
        .filter((b) => b !== branchName)
        .slice(0, 6)
    : [];

  /** Preselects the branch the modal was opened on, deriving the ticket from its name. */
  function applyInitialBranch() {
    const match = [initialBranch, ...remoteBranches.filter(r => r.endsWith(`/${initialBranch}`))]
      .find(b => availableBranches.includes(b) || remoteBranches.includes(b));
    if (!match) return;
    mode = 'existing';
    existingBranch = match;
    // The mode is settled by the ref the modal was opened on, so the first
    // panel has nothing left to ask.
    step = 1;
    void suggestTicket(match);
  }

  /** Preselects the worktree the modal was opened on, skipping the mode panel. */
  async function applyInitialWorktree() {
    await loadUnclaimedWorktrees();
    const wanted = normalizeWorktreePath(initialWorktree);
    const match = unclaimed.find((w) => normalizeWorktreePath(w.path) === wanted);
    if (!match) return;
    mode = 'worktree';
    selectedWorktree = match.path;
    step = 1;
    void suggestTicket(match.branch ?? '');
  }

  onMount(async () => {
    const project = $activeProject;
    if (project) {
      try {
        await loadProjectIntegrations(project.id);
      } catch {}
      hasTracker = capabilitiesOf(project.id).tracker !== null;
      if (hasTracker && !initialBranch) {
        ticketMode = 'ticket';
        runTicketSearch();
      }
    }
    if ($settings.aiEnabled) void loadCliProviders();
    await loadBranchList();
    if (initialWorktree) await applyInitialWorktree();
    else if (initialBranch) applyInitialBranch();
    if (initialTicket) {
      ticketMode = 'ticket';
      pickTicket(initialTicket);
    }
  });

  onDestroy(() => {
    if (searchTimer) clearTimeout(searchTimer);
    namingAbort?.abort();
    resetTicketSearch();
  });

  /**
   * The template the project brought, or the global one. A repository whose
   * team names branches its own way should not have to be renamed by hand on
   * every instance.
   */
  $: branchTemplate =
    $activeProject?.branchTemplate?.trim() ||
    $settings.branchTemplate?.trim() ||
    DEFAULT_BRANCH_TEMPLATE;

  /**
   * The branch name suggested for the ticket. The descriptive half comes from
   * the ticket title, never from its key: `{{key}}` already carries the key,
   * and a slug repeating it produced names like `feat/app-214-app-214`.
   * A title with nothing to slug leaves `{{slug}}` empty, and the template
   * collapses around it rather than repeating the key.
   */
  $: if (ticketId) {
    const slug = titleSlug(ticketTitle, ticketId);
    const generated = renderBranchTemplate(branchTemplate, {
      key: ticketId,
      slug,
      kind: selectedTicket?.kind ?? null,
    });
    if (branchName === prevSlug) branchName = generated;
    prevSlug = generated;
  }

  /**
   * The slug asked of a model instead of derived. The deterministic slug stays
   * in the language of the ticket and repeats its wording; a model reads the
   * description too and names the outcome. Only the slug is replaced - the
   * prefix and the key stay the template's business.
   */
  let isNamingBranch = false;
  let namingError = '';
  let namingAbort: AbortController | null = null;
  let namingStatus = '';

  $: branchNameFeature = resolveAiFeature('branchName', $settings.aiFeatures, $isAssistCliInstalled);
  $: canNameWithAi =
    $settings.aiEnabled &&
    !branchNameFeature.unavailable &&
    !isNamingBranch &&
    ticketTitle.trim().length > 0 &&
    !!$activeProject;

  async function nameBranchWithAi() {
    const project = $activeProject;
    if (!canNameWithAi || !project) return;
    // The answer belongs to the ticket that was on screen when it was asked
    // for; going back and picking another one makes it stale.
    const askedFor = ticketId;
    const askedKind = selectedTicket?.kind ?? null;
    isNamingBranch = true;
    namingError = '';
    namingStatus = t('createInstance.aiNaming') as string;
    namingAbort = new AbortController();
    try {
      const answer = await runOneShotShaped<{ slug: string }>(
        buildBranchNamePrompt(
          {
            key: askedFor,
            title: ticketTitle,
            kind: askedKind,
            description: selectedTicket?.description ?? '',
          },
          $settings.aiFeatures,
        ),
        project.path,
        branchNameFeature.providerId,
        FEATURE_SCHEMAS.branchName,
        { model: branchNameFeature.model || undefined, signal: namingAbort.signal, context: branchNameFeature.context },
      );
      if (ticketId !== askedFor) return;
      // Only the characters are cleaned up: the words are the model's answer,
      // and dropping one of them can reverse what the branch says.
      const slug = slugSegment(answer.slug ?? '');
      if (!slug) {
        namingError = t('createInstance.aiNameEmpty') as string;
        return;
      }
      // `prevSlug` keeps the derived name on purpose: the suggestion block only
      // overwrites a name still equal to it, so a name asked of a model is left
      // alone afterwards, exactly like one the user typed.
      branchName = renderBranchTemplate(branchTemplate, {
        key: askedFor,
        slug,
        kind: askedKind,
      });
      namingStatus = t('createInstance.aiNamed') as string;
    } catch (e) {
      if (!(e instanceof AiAssistError && e.kind === 'cancelled')) {
        namingError = t('createInstance.aiNameFailed') as string;
      }
    } finally {
      isNamingBranch = false;
      namingAbort = null;
    }
  }

  /**
   * The base of a branch that already exists. Git records nothing about where a
   * branch was cut from, so this is resolved on a best-effort basis and left
   * editable: a merge request states its target outright, a merge commit names
   * the branch it took, and the fork point is only a hint. Empty is allowed -
   * the Review and Git steps then say so rather than comparing the branch with
   * itself.
   */
  let existingBase = '';
  let baseSuggestions: BaseSuggestion[] = [];
  let baseSource: 'forge' | 'created' | 'merge' | 'fork' | '' = '';
  let resolvingBase = false;
  let resolvedFor = '';

  $: selectedWorktreeBranch = unclaimed.find(w => w.path === selectedWorktree)?.branch ?? '';

  $: baseTarget = mode === 'existing' ? existingBranch : mode === 'worktree' ? selectedWorktreeBranch : '';

  $: if (baseTarget && resolvedFor !== baseTarget) {
    resolvedFor = baseTarget;
    void resolveBase(baseTarget);
  }

  /** Fills the base field from the strongest signal available, without locking it. */
  async function resolveBase(branch: string) {
    if (!$activeProject) return;
    resolvingBase = true;
    existingBase = '';
    baseSource = '';
    baseSuggestions = [];
    const local = remoteBranches.includes(branch)
      ? branch.split('/').slice(1).join('/')
      : branch;
    try {
      // The forge is the only source that knows rather than guesses.
      const mr = await forgeFindMergeRequest($activeProject.id, local).catch(() => null);
      if (resolvedFor !== branch) return;
      if (mr?.targetBranch) {
        existingBase = mr.targetBranch;
        baseSource = 'forge';
        return;
      }
      const suggestions = await suggestBaseBranches($activeProject.path, branch);
      if (resolvedFor !== branch) return;
      baseSuggestions = suggestions;
      if (suggestions.length > 0) {
        existingBase = suggestions[0].branch;
        baseSource = suggestions[0].reason;
      }
    } finally {
      if (resolvedFor === branch) resolvingBase = false;
    }
  }

  $: existingLocalName = remoteBranches.includes(existingBranch)
    ? existingBranch.split('/').slice(1).join('/')
    : existingBranch;

  /**
   * Worktrees of the repository no instance stands for: the ones the adopt mode
   * offers, and the branches the other two modes must not cut a second worktree
   * for, since doing so would clear the existing one out of the way.
   */
  let unclaimed: UnclaimedWorktree[] = [];
  let selectedWorktree = '';
  let loadingWorktrees = false;

  async function loadUnclaimedWorktrees() {
    if (!$activeProject) return;
    loadingWorktrees = true;
    try {
      unclaimed = await listUnclaimedWorktrees($activeProject.id, $activeProject.path);
      if (!unclaimed.some(w => w.path === selectedWorktree)) selectedWorktree = '';
    } catch {
      unclaimed = [];
    } finally {
      loadingWorktrees = false;
    }
  }

  // Read again on every arrival on a panel that depends on it: a worktree can
  // be made from a terminal while this very dialog is open.
  let previousPanel = '';
  $: {
    if ((panel === 'worktree' || panel === 'branch') && previousPanel !== panel) {
      void loadUnclaimedWorktrees();
    }
    previousPanel = panel;
  }

  $: adoptable = unclaimed.filter(w => !!w.branch);

  $: worktreeOf = (branch: string) => unclaimed.find(w => w.branch === branch)?.path ?? '';

  /**
   * What already holds a branch. A held branch cannot become a second worktree,
   * so its row leads to the holder instead of selecting the branch.
   */
  $: holderOf = (branch: string): BranchHolder | null =>
    findBranchHolder(branch, $instances, unclaimed, $activeProject?.path);

  async function goToHolder(holder: BranchHolder) {
    if (holder.kind === 'instance') {
      await activateInstance(holder.instance.projectId, holder.instance.id);
      dispatch('open', { instanceId: holder.instance.id });
      return;
    }
    mode = 'worktree';
    selectedWorktree = holder.path;
    step = 1;
    branchSearch = '';
    void suggestTicket(unclaimed.find((w) => w.path === holder.path)?.branch ?? '');
  }

  $: effectiveBranch = mode === 'create' ? branchName : existingLocalName;

  $: worktreePath = `${$channel.displayDir}/worktrees/${effectiveBranch.replace(/\//g, '-')}`;

  $: totalSteps = sequence.length;

  $: displayStep = step + 1;

  const stepMeta: Record<Panel, { label: string; title: string }> = {
    ticket:   { label: t('createInstance.stepLabels.ticket') as string,   title: t('createInstance.stepTitles.ticket') as string },
    mode:     { label: t('createInstance.stepLabels.mode') as string,     title: t('createInstance.stepTitles.mode') as string },
    branch:   { label: t('createInstance.stepLabels.branch') as string,   title: t('createInstance.stepTitles.branch') as string },
    worktree: { label: t('createInstance.stepLabels.worktree') as string, title: t('createInstance.stepTitles.worktree') as string },
  };

  $: duplicateBranch = mode === 'create'
    && branchName.trim().length > 0
    && $instances.some(i => i.branch === branchName.trim());

  $: createHeldBy = mode === 'create' ? worktreeOf(branchName.trim()) : '';

  $: existingInUse = mode === 'existing'
    && existingLocalName.length > 0
    && $instances.some(i => i.branch === existingLocalName);

  $: existingHeldBy = mode === 'existing' ? worktreeOf(existingLocalName) : '';

  $: selectedWorktreeInUse = !!selectedWorktreeBranch
    && $instances.some(i => i.branch === selectedWorktreeBranch);

  $: canNext =
    panel === 'ticket' ? ticketId.trim().length > 0 && ticketTitle.trim().length > 0 :
    panel === 'mode' ? isGitRepo :
    panel === 'branch' ? (mode === 'create'
      ? isGitRepo && branchName.trim().length > 0 && !duplicateBranch && !createHeldBy && !isNamingBranch
      : isGitRepo && existingBranch.length > 0 && !existingInUse && !existingHeldBy) :
    panel === 'worktree' ? isGitRepo && selectedWorktree.length > 0 && !selectedWorktreeInUse :
    true;

  function next() {
    error = '';
    const leaving = panel;
    step = Math.min(sequence.length - 1, step + 1);
    // The branch is now known, so the ticket step has something to open with.
    if (leaving === 'branch' && mode === 'existing') void suggestTicket(existingLocalName);
    if (leaving === 'worktree') void suggestTicket(selectedWorktreeBranch);
  }

  /**
   * Fills the ticket in from a branch name, leaving anything the user typed
   * alone: a field is only written while it still holds what was suggested for
   * it, so going back and picking another branch updates it, and typing over it
   * settles the matter.
   *
   * With a tracker bound, a key the branch carries is looked up and picked when
   * the tracker knows it; otherwise the panel opens on the manual fields, where
   * the suggestion can be seen, rather than on a search that hides it.
   */
  let suggestedId = '';
  let suggestedTitle = '';
  let suggestedTicketKey = '';

  async function suggestTicket(branch: string) {
    const derived = branch ? ticketFromBranch(branch) : null;
    if (!derived) return;
    if (!ticketId.trim() || ticketId === suggestedId) ticketId = derived.id;
    if (!ticketTitle.trim() || ticketTitle === suggestedTitle) ticketTitle = derived.title;
    suggestedId = derived.id;
    suggestedTitle = derived.title;

    const project = $activeProject;
    if (!hasTracker || !project) return;
    // A ticket picked by the user, or handed in by the caller, stands.
    if (selectedTicket && selectedTicket.key !== suggestedTicketKey) return;
    if (selectedTicket?.key === derived.id) return;
    if (selectedTicket) {
      clearSelectedTicket();
      ticketId = derived.id;
      ticketTitle = derived.title;
    }
    suggestedTicketKey = '';
    ticketMode = 'manual';
    if (!isTicketKey(derived.id)) return;
    isResolvingTicket = true;
    try {
      const found = await resolveTicketInput(project.id, derived.id);
      if (found && ticketId === derived.id) {
        suggestedTicketKey = found.key;
        ticketMode = 'ticket';
        pickTicket(found);
      }
    } catch {
      // Not found or unreachable: the manual fields keep the suggestion.
    } finally {
      isResolvingTicket = false;
    }
  }

  function back() {
    error = '';
    // Leaving the branch step drops the name being written for it.
    namingAbort?.abort();
    step = Math.max(0, step - 1);
  }

  $: dots = sequence.map((_, i) => i);

  /** Spawns the instance and its worktree; yields two frames first so the spinner is painted before the blocking call. */
  async function handleCreate() {
    if (!$activeProject) return;
    creating = true;
    error = '';
    await tick();
    await new Promise<void>(r => requestAnimationFrame(() => requestAnimationFrame(() => r())));
    const ticket: InstanceTicket = selectedTicket
      ? {
          id: ticketId.trim(),
          title: ticketTitle.trim(),
          key: selectedTicket.key,
          url: selectedTicket.url,
          source: capabilitiesOf($activeProject.id).tracker?.kind ?? undefined,
          connectionId: $projectBindings.tracker?.connectionId,
        }
      : { id: ticketId.trim(), title: ticketTitle.trim() };
    try {
      const common = {
        id: crypto.randomUUID(),
        projectId: $activeProject.id,
        projectPath: $activeProject.path,
        ticket,
      };
      // Adopting touches no directory, so it goes through its own call rather
      // than through the worktree-creating one.
      const instance = mode === 'worktree'
        ? await adoptWorktree({ ...common, path: selectedWorktree, baseBranch: existingBase.trim() })
        : await spawnInstance({
            ...common,
            ...(mode === 'create'
              ? { branch: branchName.trim(), baseBranch, linkExisting: false }
              : { branch: existingBranch, baseBranch: existingBase.trim(), linkExisting: true }),
          });
      if (selectedTicket) {
        setTicket(instance.projectId, instance.id, selectedTicket);
        const onCreate = $projectBindings.autoTransition.onCreate;
        if (onCreate) {
          try {
            await transitionTicketToStatus(instance.projectId, instance.id, onCreate);
          } catch {
            transitionWarning = t('createInstance.ticketTransitionFailed') as string;
            createdInstanceId = instance.id;
            creating = false;
            return;
          }
        }
      }
      dispatch('create', { instanceId: instance.id });
    } catch (err) {
      error = String(err);
      creating = false;
    }
  }
</script>

<div class="modal-backdrop" on:click={() => dispatch('close')} role="button" tabindex="-1" on:keydown={() => {}}>
  <div class="modal" on:click|stopPropagation role="presentation">
    <div class="modal-head">
      <div>
        <div class="step-count">{(t('common.stepOf') as (s: number, t: number) => string)(displayStep, totalSteps)} - {stepMeta[panel].label}</div>
        <h3>{stepMeta[panel].title}</h3>
      </div>
      <button class="icon-btn close" on:click={() => dispatch('close')}><Icon name="x" size={16}/></button>
    </div>

    <div class="modal-body" class:loading={creating}>
      {#if creating}
        <div class="creating-overlay">
          <Spinner size={28} stroke={3} trackColor="var(--stroke-1)" color="var(--accent)" />
          <span class="creating-label">{t('createInstance.settingUp')}</span>
        </div>
      {/if}

      {#snippet baseField(exclude: string)}
          <div class="form-row">
            <div class="field-label">
              {t('createInstance.baseBranch')}
              <span class="field-optional">{t('createInstance.baseOptional')}</span>
            </div>
            <BaseBranchSelect
              bind:value={existingBase}
              branches={[...availableBranches, ...remoteBranches]}
              exclude={exclude}
              placeholder={t('createInstance.basePlaceholder') as string}
              loading={resolvingBase}
            />
            {#if baseSource === 'forge'}
              <div class="field-hint"><Icon name="check" size={11}/> {t('createInstance.baseFromForge')}</div>
            {:else if baseSource === 'created'}
              <div class="field-hint"><Icon name="check" size={11}/> {t('createInstance.baseFromCreated')}</div>
            {:else if baseSource === 'merge'}
              <div class="field-hint"><Icon name="info" size={11}/> {t('createInstance.baseFromMerge')}</div>
            {:else if baseSource === 'fork'}
              <div class="field-hint"><Icon name="info" size={11}/> {t('createInstance.baseFromFork')}</div>
            {/if}
            {#if baseSuggestions.length > 1}
              <div class="base-suggestions">
                {#each baseSuggestions.slice(0, 4) as s (s.branch)}
                  <button
                    class="base-chip {existingBase === s.branch ? 'active' : ''}"
                    type="button"
                    on:click={() => { existingBase = s.branch; baseSource = s.reason; }}
                  >{s.branch}</button>
                {/each}
              </div>
            {/if}
            {#if existingBase.trim() === ''}
              <div class="field-hint">{t('createInstance.baseEmptyHint')}</div>
            {/if}
          </div>
      {/snippet}

      {#if panel === 'ticket'}
        {#if hasTracker}
          <div class="ticket-tabs" role="tablist">
            <button role="tab" aria-selected={ticketMode === 'ticket'} class="ticket-tab" class:active={ticketMode === 'ticket'} on:click={() => switchTicketMode('ticket')}>{t('createInstance.fromTicket')}</button>
            <button role="tab" aria-selected={ticketMode === 'manual'} class="ticket-tab" class:active={ticketMode === 'manual'} on:click={() => switchTicketMode('manual')}>{t('createInstance.manual')}</button>
          </div>
        {/if}
        {#if hasTracker && ticketMode === 'ticket'}
          {#if selectedTicket}
            <div class="selected-ticket">
              <div class="field-label">{t('createInstance.selectedTicket')}</div>
              <div class="selected-ticket-row">
                <span class="mono ticket-key">{selectedTicket.key}</span>
                <span class="ticket-title-text">{selectedTicket.title}</span>
                <span class="ticket-status">{selectedTicket.status}</span>
                <button class="btn ghost" type="button" on:click={clearSelectedTicket}>{t('createInstance.clearTicket')}</button>
              </div>
            </div>
          {:else}
            <div class="ticket-scopes">
              {#each TICKET_SCOPES as scope}
                <button class="ticket-scope" class:active={ticketScope === scope.id} type="button" on:click={() => selectScope(scope.id)}>{scope.label}</button>
              {/each}
              <button
                class="assigned-toggle"
                class:active={ticketListTab === 'assigned'}
                type="button"
                aria-pressed={ticketListTab === 'assigned'}
                on:click={() => ticketListTab = ticketListTab === 'assigned' ? 'available' : 'assigned'}
              >{t('createInstance.alreadyAssigned')}{assignedTickets.length > 0 ? ` (${assignedTickets.length})` : ''}</button>
            </div>
            <div class="branch-list-wrap">
              <div class="branch-search-row">
                <Icon name="search" size={13}/>
                <input
                  class="branch-search"
                  type="text"
                  bind:value={ticketQueryText}
                  placeholder={t('createInstance.pasteUrl') as string}
                  autocomplete="off"
                  on:input={scheduleTicketSearch}
                  on:paste={() => setTimeout(resolvePastedTicket, 0)}
                  on:keydown={(e) => e.key === 'Enter' && resolvePastedTicket()}
                />
                {#if isResolvingTicket}
                  <Spinner size={12} trackColor="var(--stroke-1)" color="var(--accent)"/>
                {/if}
              </div>
              <div class="branch-list ticket-list">
                {#if ticketListTab === 'assigned'}
                  {#if assignedShown.length === 0}
                    <div class="branch-empty">{t('createInstance.noAssignedTickets')}</div>
                  {/if}
                  {#each assignedShown as ticket (ticket.key ?? ticket.id)}
                    <div class="ticket-item assigned">
                      <span class="mono ticket-key">{ticket.key ?? ticket.id}</span>
                      <span class="ticket-title-text">{ticket.title}</span>
                    </div>
                  {/each}
                {:else if $ticketSearch.isSearching && $ticketSearch.results.length === 0}
                  <div class="ticket-skeleton"><Skeleton lines={4} height={14} gap={10}/></div>
                {:else if $ticketSearch.error}
                  <div class="branch-empty">{$ticketSearch.error.message}</div>
                {:else}
                  {#if availableTickets.length === 0}
                    <div class="branch-empty">{t('createInstance.noTickets')}</div>
                  {/if}
                  {#each availableTickets as ticket (ticket.id)}
                    <button class="ticket-item" type="button" on:click={() => pickTicket(ticket)}>
                      <span class="mono ticket-key">{ticket.key}</span>
                      <span class="ticket-title-text">{ticket.title}</span>
                      <span class="ticket-status">{ticket.status}</span>
                      {#if ticket.labels.length > 0}
                        <span class="ticket-labels">
                          {#each ticket.labels.slice(0, 3) as label}
                            <span class="ticket-label">{label}</span>
                          {/each}
                        </span>
                      {/if}
                    </button>
                  {/each}
                  {#if $ticketSearch.hasMore}
                    <button class="branch-item" type="button" disabled={$ticketSearch.isSearching} on:click={() => runTicketSearch($ticketSearch.query.page + 1)}>
                      {#if $ticketSearch.isSearching}
                        <Spinner size={12} trackColor="var(--stroke-1)" color="var(--accent)"/>
                      {:else}
                        <Icon name="chev-d" size={12}/>
                      {/if}
                    </button>
                  {/if}
                {/if}
              </div>
            </div>
          {/if}
        {:else}
          <div class="form-row">
            <label for="ticket-id">{t('createInstance.ticketId')}</label>
            <input id="ticket-id" type="text" bind:value={ticketId} placeholder={t('createInstance.ticketIdPlaceholder') as string} />
          </div>
          <div class="form-row">
            <label for="ticket-title">{t('createInstance.title')}</label>
            <input id="ticket-title" type="text" bind:value={ticketTitle} placeholder={t('createInstance.titlePlaceholder') as string} />
          </div>
        {/if}
      {/if}

      {#if panel === 'mode'}
        {#if isGitRepo}
          <div class="mode-grid">
            <button
              class="mode-card {mode === 'create' ? 'active' : ''}"
              on:click={() => mode = 'create'}
            >
              <span class="mode-icon"><Icon name="plus" size={22}/></span>
              <span class="mode-label">{t('createInstance.createBranch')}</span>
              <span class="mode-desc">{t('createInstance.createBranchDesc')}</span>
            </button>
            <button
              class="mode-card {mode === 'existing' ? 'active' : ''}"
              on:click={() => mode = 'existing'}
            >
              <span class="mode-icon"><Icon name="branch" size={22}/></span>
              <span class="mode-label">{t('createInstance.existingBranch')}</span>
              <span class="mode-desc">{t('createInstance.existingBranchDesc')}</span>
            </button>
            <button
              class="mode-card {mode === 'worktree' ? 'active' : ''}"
              on:click={() => mode = 'worktree'}
            >
              <span class="mode-icon"><Icon name="folder" size={22}/></span>
              <span class="mode-label">{t('createInstance.adoptWorktree')}</span>
              <span class="mode-desc">{t('createInstance.adoptWorktreeDesc')}</span>
            </button>
          </div>
        {:else if hasCheckedRepo}
          <div class="info-box">
            <div class="info-icon"><Icon name="info" size={14}/></div>
            <div>{t('createInstance.notGitRepo')}</div>
          </div>
        {/if}
      {/if}

      {#if panel === 'branch' && mode === 'create'}
        <div class="form-row">
          <div class="field-label">{t('createInstance.baseBranch')}</div>
          {#if ticketBaseSuggestions.length > 0}
            <div class="branch-suggestions">
              <span class="field-hint">
                {(t('createInstance.baseForTicket') as (k: string) => string)(ticketId)}
              </span>
              <div class="branch-suggestion-row">
                {#each ticketBaseSuggestions as b (b)}
                  <button
                    class="branch-suggestion {baseBranch === b ? 'active' : ''}"
                    on:click={() => baseBranch = b}
                  >
                    <Icon name="branch" size={12}/>
                    <span class="branch-name">{b}</span>
                  </button>
                {/each}
              </div>
            </div>
          {/if}
          {#if availableBranches.length > 0 || remoteBranches.length > 0}
            {@const localAll = availableBranches.filter(b => matchesSearch(b, branchSearch))}
            {@const remoteAll = remoteBranches.filter(b => matchesSearch(b, branchSearch))}
            {@const localMatches = localAll.slice(0, BRANCH_RENDER_MAX)}
            {@const remoteMatches = remoteAll.slice(0, BRANCH_RENDER_MAX)}
            {@const hiddenBranches = (localAll.length - localMatches.length) + (remoteAll.length - remoteMatches.length)}
            <div class="branch-list-wrap">
              <div class="branch-search-row">
                <Icon name="search" size={13}/>
                <input
                  class="branch-search"
                  type="text"
                  bind:value={branchSearch}
                  placeholder={t('createInstance.filterBranches') as string}
                  autocomplete="off"
                />
                <button
                  class="branch-refresh"
                  type="button"
                  title={t('createInstance.refreshBranches') as string}
                  disabled={refreshingBranches}
                  on:click={loadBranchList}
                >
                  {#if refreshingBranches}
                    <Spinner size={12} trackColor="var(--stroke-1)" color="var(--accent)"/>
                  {:else}
                    <Icon name="refresh" size={13}/>
                  {/if}
                </button>
              </div>
              <div class="branch-list">
                {#if localMatches.length === 0 && remoteMatches.length === 0}
                  <div class="branch-empty">{(t('createInstance.noBranchesMatch') as (q: string) => string)(branchSearch)}</div>
                {/if}
                {#if localMatches.length > 0}
                  <div class="branch-group-label">{t('createInstance.localBranches')}</div>
                  {#each localMatches as b (b)}
                    <button
                      class="branch-item {baseBranch === b ? 'active' : ''}"
                      on:click={() => baseBranch = b}
                    >
                      <Icon name="branch" size={13}/>
                      <span class="branch-name">{b}</span>
                      {#if baseBranch === b}<Icon name="check" size={12}/>{/if}
                    </button>
                  {/each}
                {/if}
                {#if remoteMatches.length > 0}
                  <div class="branch-group-label">{t('createInstance.remoteBranches')}</div>
                  {#each remoteMatches as b (b)}
                    <button
                      class="branch-item {baseBranch === b ? 'active' : ''}"
                      on:click={() => baseBranch = b}
                    >
                      <Icon name="branch" size={13}/>
                      <span class="branch-name">{b}</span>
                      {#if baseBranch === b}<Icon name="check" size={12}/>{/if}
                    </button>
                  {/each}
                {/if}
                {#if hiddenBranches > 0}
                  <div class="branch-empty">
                    {(t('createInstance.branchesHidden') as (n: number) => string)(hiddenBranches)}
                  </div>
                {/if}
              </div>
            </div>
          {:else}
            <input id="base-branch" type="text" bind:value={baseBranch} placeholder={t('createInstance.baseBranchPlaceholder') as string} />
          {/if}
        </div>
        <div class="form-row">
          <label for="branch-name">{t('createInstance.newBranchName')}</label>
          <div class="branch-name-row">
            <div class="ai-field" class:is-generating={isNamingBranch}>
              <input
                id="branch-name"
                type="text"
                bind:value={branchName}
                disabled={isNamingBranch}
                aria-busy={isNamingBranch}
                class:input-error={duplicateBranch}
              />
              {#if isNamingBranch}
                <span class="ai-sweep" aria-hidden="true"></span>
              {/if}
            </div>
            {#if $settings.aiEnabled}
              {#if isNamingBranch}
                <button
                  type="button"
                  class="btn ghost ai-btn is-busy"
                  title={t('git.aiCancel') as string}
                  on:click={() => namingAbort?.abort()}
                >
                  <Icon name="sparkles" size={12}/> {t('git.aiCancel')}
                </button>
              {:else}
                <button
                  type="button"
                  class="btn ghost ai-btn"
                  disabled={!canNameWithAi}
                  title={branchNameFeature.unavailable
                    ? (t('createInstance.aiNameUnavailable') as string)
                    : (t('git.generateWithAi') as string)}
                  on:click={nameBranchWithAi}
                >
                  <Icon name="sparkles" size={12}/> {t('git.generateWithAi')}
                </button>
              {/if}
            {/if}
          </div>
          <span class="sr-only" role="status" aria-live="polite">{namingStatus}</span>
          {#if duplicateBranch}
            <div class="field-error">
              <Icon name="info" size={12}/>
              {(t('createInstance.duplicateBranch') as (name: string) => string)(branchName.trim())}
            </div>
          {:else if createHeldBy}
            <div class="field-error">
              <Icon name="info" size={12}/>
              {(t('createInstance.branchInWorktree') as (name: string, path: string) => string)(branchName.trim(), createHeldBy)}
            </div>
          {/if}
          {#if namingError}
            <div class="field-error" role="alert">
              <Icon name="info" size={12}/> {namingError}
            </div>
          {/if}
        </div>
        <div class="info-box">
          <div class="info-icon"><Icon name="info" size={14}/></div>
          <div>
            <strong style="color: var(--fg-0)">Cairn Foundry</strong> {t('createInstance.worktreeInfoPrefix')}
            <span class="mono" style="color: var(--fg-0)">{worktreePath}</span>.
            {t('createInstance.worktreeInfoSuffix')}
          </div>
        </div>
      {/if}

      {#if panel === 'worktree'}
        <div class="form-row">
          <div class="field-label">{t('createInstance.selectWorktree')}</div>
          <div class="branch-list-wrap">
            <div class="branch-search-row">
              <Icon name="folder" size={13}/>
              <span class="wt-count">{adoptable.length}</span>
              <button
                class="branch-refresh"
                type="button"
                title={t('createInstance.refreshWorktrees') as string}
                disabled={loadingWorktrees}
                on:click={loadUnclaimedWorktrees}
              >
                {#if loadingWorktrees}
                  <Spinner size={12} trackColor="var(--stroke-1)" color="var(--accent)"/>
                {:else}
                  <Icon name="refresh" size={13}/>
                {/if}
              </button>
            </div>
            <div class="branch-list">
              {#if loadingWorktrees && unclaimed.length === 0}
                <Skeleton lines={2} height={28} gap={6}/>
              {:else if unclaimed.length === 0}
                <div class="branch-empty">{t('createInstance.noWorktrees')}</div>
              {/if}
              {#each unclaimed as w (w.path)}
                {@const inUse = !!w.branch && $instances.some(i => i.branch === w.branch)}
                <button
                  class="branch-item wt-item {selectedWorktree === w.path ? 'active' : ''}"
                  disabled={!w.branch || inUse}
                  title={!w.branch
                    ? (t('createInstance.worktreeDetached') as string)
                    : inUse
                      ? (t('createInstance.branchInUse') as (name: string) => string)(w.branch)
                      : w.path}
                  on:click={() => selectedWorktree = w.path}
                >
                  <Icon name="branch" size={13}/>
                  <span class="wt-text">
                    <span class="branch-name">{w.branch ?? t('createInstance.worktreeDetached')}</span>
                    <span class="wt-path">{w.path}</span>
                  </span>
                  {#if selectedWorktree === w.path}<Icon name="check" size={12}/>{/if}
                </button>
              {/each}
            </div>
          </div>
        </div>

        {#if selectedWorktree}
          {@render baseField(selectedWorktreeBranch)}
          <div class="info-box">
            <div class="info-icon"><Icon name="info" size={14}/></div>
            <div>{t('createInstance.adoptInfo')}</div>
          </div>
        {/if}
      {/if}

      {#if panel === 'branch' && mode === 'existing'}
        <div class="form-row">
          <div class="field-label">{t('createInstance.selectExistingBranch')}</div>
          {#if availableBranches.length > 0 || remoteBranches.length > 0}
            {@const localAll = availableBranches.filter(b => matchesSearch(b, branchSearch))}
            {@const remoteAll = remoteBranches.filter(b => matchesSearch(b, branchSearch))}
            {@const localMatches = localAll.slice(0, BRANCH_RENDER_MAX)}
            {@const remoteMatches = remoteAll.slice(0, BRANCH_RENDER_MAX)}
            {@const hiddenBranches = (localAll.length - localMatches.length) + (remoteAll.length - remoteMatches.length)}
            <div class="branch-list-wrap">
              <div class="branch-search-row">
                <Icon name="search" size={13}/>
                <input
                  class="branch-search"
                  type="text"
                  bind:value={branchSearch}
                  placeholder={t('createInstance.filterBranches') as string}
                  autocomplete="off"
                />
                <button
                  class="branch-refresh"
                  type="button"
                  title={t('createInstance.refreshBranches') as string}
                  disabled={refreshingBranches}
                  on:click={loadBranchList}
                >
                  {#if refreshingBranches}
                    <Spinner size={12} trackColor="var(--stroke-1)" color="var(--accent)"/>
                  {:else}
                    <Icon name="refresh" size={13}/>
                  {/if}
                </button>
              </div>
              <div class="branch-list">
                {#if localMatches.length === 0 && remoteMatches.length === 0}
                  <div class="branch-empty">{(t('createInstance.noBranchesMatch') as (q: string) => string)(branchSearch)}</div>
                {/if}
                {#if localMatches.length > 0}
                  <div class="branch-group-label">{t('createInstance.localBranches')}</div>
                  {#each localMatches as b (b)}
                    {@const holder = holderOf(b)}
                    <button
                      class="branch-item {existingBranch === b ? 'active' : ''}"
                      title={holder
                        ? holder.kind === 'instance'
                          ? (t('createInstance.branchInInstance') as (name: string) => string)(b)
                          : (t('createInstance.branchInWorktree') as (name: string, path: string) => string)(b, holder.path)
                        : ''}
                      on:click={() => holder ? goToHolder(holder) : existingBranch = b}
                    >
                      <Icon name="branch" size={13}/>
                      <span class="branch-name">{b}</span>
                      {#if holder}
                        <span class="branch-held">
                          {holder.kind === 'instance' ? holder.instance.ticket.id : t('createInstance.heldLabel')}
                          <Icon name="chev-r" size={11}/>
                        </span>
                      {:else if existingBranch === b}
                        <Icon name="check" size={12}/>
                      {/if}
                    </button>
                  {/each}
                {/if}
                {#if remoteMatches.length > 0}
                  <div class="branch-group-label">{t('createInstance.remoteBranches')}</div>
                  {#each remoteMatches as b (b)}
                    <button
                      class="branch-item {existingBranch === b ? 'active' : ''}"
                      on:click={() => existingBranch = b}
                    >
                      <Icon name="branch" size={13}/>
                      <span class="branch-name">{b}</span>
                      {#if existingBranch === b}<Icon name="check" size={12}/>{/if}
                    </button>
                  {/each}
                {/if}
                {#if hiddenBranches > 0}
                  <div class="branch-empty">
                    {(t('createInstance.branchesHidden') as (n: number) => string)(hiddenBranches)}
                  </div>
                {/if}
              </div>
            </div>
          {:else}
            <div class="info-box">
              <div class="info-icon"><Icon name="info" size={14}/></div>
              <div>{t('createInstance.noExistingBranches')}</div>
            </div>
          {/if}
          {#if existingInUse}
            <div class="field-error">
              <Icon name="info" size={12}/>
              {(t('createInstance.branchInUse') as (name: string) => string)(existingLocalName)}
            </div>
          {:else if existingHeldBy}
            <div class="field-error">
              <Icon name="info" size={12}/>
              {(t('createInstance.branchInWorktree') as (name: string, path: string) => string)(existingLocalName, existingHeldBy)}
            </div>
          {/if}
        </div>

        {#if existingBranch.length > 0}
          {@render baseField(existingLocalName)}
        {/if}
        {#if existingBranch.length > 0}
          <div class="info-box">
            <div class="info-icon"><Icon name="info" size={14}/></div>
            <div>
              <strong style="color: var(--fg-0)">Cairn Foundry</strong> {t('createInstance.worktreeInfoPrefix')}
              <span class="mono" style="color: var(--fg-0)">{worktreePath}</span>.
              {t('createInstance.worktreeInfoSuffix')}
            </div>
          </div>
        {/if}
      {/if}

      {#if transitionWarning}
        <div class="warning-box"><Icon name="info" size={13}/> {transitionWarning}</div>
      {/if}

      {#if error}
        <div class="error-box">{error}</div>
      {/if}

    </div>

    <div class="modal-foot">
      <div class="step-dots">
        {#each dots as d}
          <span class={d === step ? 'active' : (d < step ? 'done' : '')}></span>
        {/each}
      </div>
      <div class="spacer"></div>
      {#if step > 0 && !createdInstanceId}
        <button class="btn ghost" on:click={back} disabled={creating}>{t('common.back')}</button>
      {/if}
      {#if createdInstanceId}
        <button class="btn primary" on:click={() => dispatch('create', { instanceId: createdInstanceId })}>
          {t('common.continue')} <Icon name="chev-r" size={14}/>
        </button>
      {:else if !isLastStep}
        <button
          class="btn primary"
          disabled={!canNext}
          on:click={next}
          style={!canNext ? 'opacity: 0.4; cursor: not-allowed;' : ''}
        >
          {t('common.continue')} <Icon name="chev-r" size={14}/>
        </button>
      {:else}
        <button class="btn primary" on:click={handleCreate} disabled={creating || !canNext}>
          {#if creating}
            <Spinner /> {t('common.creating')}
          {:else}
            <Icon name="plus" size={14}/> {t('createInstance.createInstance')}
          {/if}
        </button>
      {/if}
    </div>
  </div>
</div>

<style>
  .branch-name-row {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .branch-name-row .ai-field { flex: 1; min-width: 0; }
  .branch-name-row :global(input) { width: 100%; box-sizing: border-box; }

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

  .branch-suggestions { display: flex; flex-direction: column; gap: 5px; margin-bottom: 8px; }
  .branch-suggestion-row { display: flex; flex-wrap: wrap; gap: 5px; }
  .branch-suggestion {
    display: inline-flex; align-items: center; gap: 5px;
    padding: 3px 8px; border-radius: 6px;
    border: 1px solid var(--stroke-1); background: var(--bg-2); color: var(--fg-1);
    font-size: 11px; cursor: pointer;
  }
  .branch-suggestion:hover { border-color: var(--accent); }
  .branch-suggestion.active { border-color: var(--accent); color: var(--accent); }

  :global(input.input-error) {
    border-color: var(--danger, oklch(0.62 0.18 15)) !important;
    box-shadow: 0 0 0 3px var(--danger-weak, oklch(0.28 0.06 15));
  }

  .mode-grid {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 10px;
  }

  .mode-card {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: 6px;
    padding: 16px;
    background: var(--bg-0);
    border: 1px solid var(--stroke-0);
    border-radius: var(--r-md);
    cursor: pointer;
    text-align: left;
    transition: border-color 0.15s, background 0.15s;
    color: var(--fg-1);
  }

  .mode-card:hover {
    border-color: var(--fg-3);
    background: var(--bg-2);
  }

  .mode-card.active {
    border-color: var(--accent);
    background: var(--accent-weak);
  }

  .mode-icon {
    color: var(--fg-2);
    margin-bottom: 2px;
  }

  .mode-card.active .mode-icon { color: var(--accent); }

  .mode-label {
    font-size: 13px;
    font-weight: 600;
    color: var(--fg-0);
  }

  .mode-desc {
    font-size: 11px;
    color: var(--fg-3);
    line-height: 1.5;
  }

  .field-error {
    display: flex;
    align-items: center;
    gap: 6px;
    margin-top: 6px;
    font-size: 12px;
    color: var(--danger, oklch(0.75 0.18 15));
  }

  .info-box {
    padding: 12px 14px;
    background: var(--bg-0);
    border-radius: var(--r-md);
    border: 1px solid var(--stroke-0);
    font-size: 12px;
    color: var(--fg-2);
    line-height: 1.55;
    display: flex;
    gap: 10px;
  }

  .info-icon { color: var(--accent); margin-top: 2px; }

  .error-box {
    margin-top: 12px;
    padding: 10px 14px;
    background: var(--bg-0);
    border: 1px solid var(--red, #e55);
    border-radius: var(--r-md);
    font-size: 12px;
    color: var(--red, #e55);
    font-family: var(--font-mono);
  }

  .ticket-tabs {
    display: flex;
    gap: 4px;
    margin-bottom: 12px;
    border-bottom: 1px solid var(--stroke-0);
  }
  .ticket-tab {
    padding: 6px 12px;
    background: none;
    border: none;
    border-bottom: 2px solid transparent;
    margin-bottom: -1px;
    color: var(--fg-3);
    font-size: 12px;
    font-weight: 600;
    cursor: pointer;
  }
  .ticket-tab:hover { color: var(--fg-0); }
  .ticket-tab.active { color: var(--fg-0); border-bottom-color: var(--accent); }

  .ticket-scopes {
    display: flex;
    gap: 4px;
    margin-bottom: 8px;
  }
  .ticket-scope {
    padding: 4px 10px;
    border-radius: 999px;
    border: 1px solid var(--stroke-0);
    background: var(--bg-0);
    color: var(--fg-2);
    font-size: 11px;
    cursor: pointer;
  }
  .ticket-scope:hover { color: var(--fg-0); border-color: var(--fg-3); }
  .ticket-scope.active { border-color: var(--accent); background: var(--accent-weak); color: var(--fg-0); }

  .ticket-list { max-height: 260px; }
  .ticket-skeleton { padding: 8px 10px; }

  .ticket-item {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 7px 10px;
    border-radius: var(--r-sm);
    border: none;
    background: none;
    color: var(--fg-2);
    font-size: 12px;
    cursor: pointer;
    text-align: left;
    min-width: 0;
  }
  .ticket-item:hover { background: var(--bg-3); color: var(--fg-0); }
  .assigned-toggle {
    margin-left: auto;
    border: none;
    background: none;
    color: var(--fg-3);
    font-size: 11px;
    cursor: pointer;
    padding: 3px 6px;
    border-radius: var(--r-sm);
  }
  .assigned-toggle:hover { color: var(--fg-1); }
  .assigned-toggle.active { color: var(--accent); background: var(--bg-3); }
  .ticket-item.assigned { cursor: default; opacity: 0.6; }
  .ticket-key { color: var(--accent); flex-shrink: 0; }
  .ticket-title-text {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--fg-0);
  }
  .ticket-status {
    flex-shrink: 0;
    font-size: 10px;
    font-family: var(--font-mono);
    color: var(--fg-3);
    text-transform: uppercase;
    letter-spacing: 0.04em;
  }
  .ticket-labels { display: flex; gap: 4px; flex-shrink: 0; }
  .ticket-label {
    padding: 1px 6px;
    border-radius: 999px;
    background: var(--bg-3);
    color: var(--fg-2);
    font-size: 10px;
  }

  .selected-ticket { display: flex; flex-direction: column; gap: 6px; }
  .selected-ticket-row {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 8px 10px;
    border: 1px solid var(--accent);
    background: var(--accent-weak);
    border-radius: var(--r-md);
    font-size: 12px;
  }

  .warning-box {
    display: flex;
    align-items: center;
    gap: 8px;
    margin-top: 12px;
    padding: 10px 14px;
    background: var(--bg-0);
    border: 1px solid var(--warn, oklch(0.75 0.15 80));
    border-radius: var(--r-md);
    font-size: 12px;
    color: var(--warn, oklch(0.75 0.15 80));
  }

  .field-label {
    font-size: 11px;
    font-family: var(--font-mono);
    color: var(--fg-3);
    letter-spacing: 0.04em;
  }
  .field-optional {
    margin-left: 6px;
    text-transform: none;
    letter-spacing: 0;
    color: var(--fg-3);
    opacity: 0.75;
  }
  .field-hint {
    display: flex;
    align-items: center;
    gap: 5px;
    margin-top: 5px;
    font-size: 11px;
    color: var(--fg-3);
    line-height: 1.45;
  }

  .base-suggestions { display: flex; flex-wrap: wrap; gap: 5px; margin-top: 6px; }
  .base-chip {
    border: 1px solid var(--stroke-1);
    background: transparent;
    color: var(--fg-2);
    border-radius: 999px;
    padding: 2px 9px;
    font-size: 11px;
    font-family: var(--font-mono);
    cursor: pointer;
  }
  .base-chip:hover { background: var(--bg-3); }
  .base-chip.active { border-color: var(--accent); color: var(--fg-0); }

  /* Branch list */
  .branch-list-wrap {
    border: 1px solid var(--stroke-0);
    border-radius: var(--r-md);
    background: var(--bg-0);
    overflow: hidden;
  }

  .branch-search-row {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 7px 10px;
    border-bottom: 1px solid var(--stroke-0);
    color: var(--fg-3);
  }

  .branch-search {
    flex: 1;
    background: none;
    border: none;
    outline: none;
    font-size: 12px;
    color: var(--fg-0);
    font-family: var(--font-ui);
  }
  .branch-search::placeholder { color: var(--fg-4); }

  .branch-refresh {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex-shrink: 0;
    width: 24px;
    height: 24px;
    background: none;
    border: none;
    border-radius: var(--r-sm);
    color: var(--fg-3);
    cursor: pointer;
    transition: background 0.1s, color 0.1s;
  }
  .branch-refresh:hover { background: var(--bg-3); color: var(--fg-0); }
  .branch-refresh:disabled { cursor: default; opacity: 0.6; }

  .branch-list {
    display: flex;
    flex-direction: column;
    gap: 2px;
    max-height: 148px;
    overflow-y: auto;
    padding: 4px;
  }

  .branch-empty {
    padding: 10px;
    font-size: 12px;
    color: var(--fg-3);
    text-align: center;
  }

  .branch-group-label {
    padding: 6px 10px 2px;
    font-size: 10px;
    font-family: var(--font-mono);
    color: var(--fg-4);
    letter-spacing: 0.04em;
    text-transform: uppercase;
  }

  .branch-item {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 7px 10px;
    border-radius: var(--r-sm);
    border: none;
    background: none;
    color: var(--fg-2);
    font-size: 12px;
    font-family: var(--font-mono);
    cursor: pointer;
    text-align: left;
    transition: background 0.1s, color 0.1s;
  }
  .branch-item:hover { background: var(--bg-3); color: var(--fg-0); }
  .branch-item.active { background: var(--accent-weak); color: var(--fg-0); }
  .branch-item.active :global(svg) { color: var(--accent); }
  .branch-item:disabled { opacity: 0.45; cursor: not-allowed; }
  .branch-item:disabled:hover { background: none; color: var(--fg-2); }
  .branch-name { flex: 1; }

  /* A branch held elsewhere stays reachable: the badge says the row leads to
     the holder rather than picking the branch. */
  .branch-held {
    display: flex;
    align-items: center;
    flex-shrink: 0;
    gap: 3px;
    overflow: hidden;
    max-width: 110px;
    color: var(--fg-4);
    font-family: var(--font-ui);
    font-size: 10.5px;
    white-space: nowrap;
  }
  .branch-held :global(svg) { flex-shrink: 0; }

  /* Adopted worktrees: the path matters as much as the branch, so the row
     carries both, the branch reading as the title. */
  .wt-item { align-items: flex-start; }
  .wt-text {
    flex: 1;
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
  }
  .wt-path {
    font-size: 10.5px;
    color: var(--fg-4);
    overflow-wrap: anywhere;
  }
  .wt-count {
    flex: 1;
    font-size: 11px;
    font-family: var(--font-mono);
    color: var(--fg-4);
  }

  /* Loading overlay */
  :global(.modal-body.loading) { position: relative; }

  .creating-overlay {
    position: absolute;
    inset: 0;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 14px;
    background: var(--bg-1);
    border-radius: var(--r-md);
    z-index: 10;
  }

  .creating-label {
    font-size: 13px;
    color: var(--fg-2);
  }

</style>
