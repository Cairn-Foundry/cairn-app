<!--
  Copyright (C) 2026 Benjamin Bonneton and the Cairn Foundry contributors
  SPDX-License-Identifier: AGPL-3.0-or-later
-->
<script lang="ts">
  /**
   * The notes folder, group by group, newest first. Points are picked, then
   * ticked, deleted, or sent to the Agent step of a project and instance: as
   * the prompt of a new session, or as more context for a conversation already
   * there. A point sent is ticked in its file and remembers where it went.
   *
   * Dispatches `toAgent` with where to go, the prompt, and the ids of the points
   * sent; `openConversation` when the conversation a point went to is clicked.
   */
  import { createEventDispatcher, tick } from 'svelte';
  import ConfirmModal from '#lib/components/ConfirmModal.svelte';
  import Icon from '#lib/components/Icon.svelte';
  import SearchInput from '#lib/components/SearchInput.svelte';
  import Select from '#lib/components/Select.svelte';
  import NoteCaptureForm from '#lib/components/notes/NoteCaptureForm.svelte';
  import NoteConflictModal from '#lib/components/notes/NoteConflictModal.svelte';
  import { t } from '#lib/i18n';
  import type { NoteGroup, NoteItem } from '#lib/services/notes-service';
  import {
    type ConversationMeta,
    conversationScopeKey,
    instanceConversations,
    projectConversations,
    restoreConversations,
  } from '#lib/stores/conversation';
  import {
    BASE_INSTANCE_ID,
    isArchivedInstance,
    loadInstances,
    loadedInstances,
  } from '#lib/stores/instance';
  import {
    deleteGroup,
    deleteNotes,
    editNote,
    focusedNoteGroup,
    markNotesHandled,
    moveNotesTo,
    moveNoteTo,
    renameGroup,
    type NoteRef,
    noteLinks,
    notes,
    setGroupProject,
    setNotesDone,
    toggleNoteDone,
  } from '#lib/stores/notes';
  import { lastOpenedProjectId, projects } from '#lib/stores/project';
  import { aiEnabled, settings } from '#lib/stores/settings';
  import { buildNotePrompt, type NotePromptMode } from '#lib/utils/notes/note-prompt';
  import { createDragGhost, moveGhost, removeDragGhost } from '#lib/utils/files/files-drag-ghost';

  const dispatch = createEventDispatcher<{
    toAgent: {
      projectId: string;
      instanceId: string;
      conversationId: string | null;
      ticket: string;
      ids: string[];
      text: string;
    };
    openConversation: { projectId: string; instanceId: string; conversationId: string };
  }>();

  const say = t as (key: string) => (arg: string | number) => string;
  let resolvingConflict = '';

  let showDone = false;
  let query = '';
  let groupFilter = '';
  let selected = new Set<string>();
  let projectId = '';
  let instanceId = BASE_INSTANCE_ID;
  let conversationId = '';
  let ticket = '';
  let error = '';
  let pendingDelete: NoteRef[] | null = null;
  let pendingGroupDelete: NoteGroup | null = null;
  let editingKey = '';
  let editText = '';
  let editInput: HTMLTextAreaElement;

  const keyOf = (g: NoteGroup, i: NoteItem) => `${g.file}:${i.line}:${i.raw}`;
  const norm = (s: string) => s.toLowerCase().replace(/[^a-z0-9]/g, '');

  $: if ($focusedNoteGroup) {
    groupFilter = $focusedNoteGroup;
    query = '';
    focusedNoteGroup.set(null);
  }

  $: listing = $notes;
  $: groups = listing?.groups ?? [];
  $: if (groupFilter && !groups.some((g) => g.file === groupFilter)) groupFilter = '';
  $: refs = groups.flatMap((group) => group.items.map((item) => ({ group, item })));
  $: picked = refs.filter((r) => selected.has(keyOf(r.group, r.item)));
  $: {
    const live = new Set(refs.map((r) => keyOf(r.group, r.item)));
    const kept = [...selected].filter((k) => live.has(k));
    if (kept.length !== selected.size) selected = new Set(kept);
  }

  $: needle = query.trim().toLowerCase();
  function matches(group: NoteGroup, item: NoteItem): boolean {
    if (!showDone && item.done) return false;
    if (!needle) return true;
    return [item.text, item.detail, item.tags.join(' '), group.title]
      .some((s) => s.toLowerCase().includes(needle));
  }
  $: shownGroups = groups
    .filter((g) => !groupFilter || g.file === groupFilter)
    .map((group) => ({ group, items: group.items.filter((i) => matches(group, i)) }))
    .filter(({ group, items }) => items.length > 0 || (!needle && (showDone || group.items.length === 0)));
  $: groupOptions = [
    { value: '', label: t('notes.allGroups') as string },
    ...groups.map((g) => ({ value: g.file, label: g.date ? `${g.title} · ${g.date}` : g.title })),
  ];

  function setSelected(keys: string[], on: boolean) {
    const next = new Set(selected);
    for (const k of keys) {
      if (on) next.add(k);
      else next.delete(k);
    }
    selected = next;
  }

  function toggleGroupSelection(group: NoteGroup, items: NoteItem[]) {
    const keys = items.map((i) => keyOf(group, i));
    setSelected(keys, !keys.every((k) => selected.has(k)));
  }

  function projectByName(name: string) {
    const n = norm(name);
    return n ? $projects.find((p) => norm(p.name) === n) : undefined;
  }

  /** A tag naming a project picks it, then the group's project, then the last one used. */
  function guessProject(items: NoteRef[]): string {
    const tags = items.flatMap((r) => r.item.tags);
    const tagged = tags.map(projectByName).find(Boolean);
    if (tagged) return tagged.id;
    const ofGroup = items.map((r) => projectByName(r.group.project)).find(Boolean);
    if (ofGroup) return ofGroup.id;
    if (projectId && $projects.some((p) => p.id === projectId)) return projectId;
    return $lastOpenedProjectId ?? $projects[0]?.id ?? '';
  }

  let guessedFor = '';
  $: {
    const signature = picked.map((r) => keyOf(r.group, r.item)).join('|');
    if (signature && signature !== guessedFor) {
      guessedFor = signature;
      const guessed = guessProject(picked);
      if (guessed !== projectId) selectProject(guessed);
    }
  }

  function selectProject(id: string) {
    projectId = id;
    conversationId = '';
    const project = $projects.find((p) => p.id === id);
    instanceId = project?.activeInstanceId ?? BASE_INSTANCE_ID;
    if (id) void loadInstances(id).catch(() => {});
  }

  $: projectOptions = $projects.map((p) => ({ value: p.id, label: p.name }));
  $: groupProjectOptions = [
    { value: '', label: t('notes.noProject') as string },
    ...$projects.map((p) => ({ value: p.name, label: p.name })),
  ];
  $: instanceOptions = [
    { value: BASE_INSTANCE_ID, label: t('notes.baseFolder') as string },
    ...($loadedInstances[projectId] ?? [])
      .filter((i) => !isArchivedInstance(i))
      .map((i) => ({ value: i.id, label: i.ticket.title || i.branch })),
  ];

  const scopeConversations = (
    byInstance: Record<string, ConversationMeta[]>,
    byProject: Record<string, ConversationMeta[]>,
    pid: string,
    iid: string,
  ) => [...(byInstance[conversationScopeKey(pid, iid)] ?? []), ...(byProject[pid] ?? [])];

  $: if (projectId && instanceId) void restoreConversations(projectId, instanceId).catch(() => {});
  $: conversations = projectId
    ? scopeConversations($instanceConversations, $projectConversations, projectId, instanceId)
        .filter((c) => !c.archived)
        .sort((a, b) => (b.lastOpenedAt ?? 0) - (a.lastOpenedAt ?? 0))
    : [];
  $: conversationOptions = conversations.map((c) => ({
    value: c.id,
    label: c.title || (t('agent.history.untitled') as string),
  }));
  $: if (conversationId && !conversations.some((c) => c.id === conversationId)) conversationId = '';
  $: if (!conversationId && conversations.length > 0) conversationId = conversations[0].id;

  // The scopes the shown links point into, so their conversations can be named.
  $: for (const link of Object.values($noteLinks)) {
    if (link.projectId && link.conversationId) {
      void restoreConversations(link.projectId, link.instanceId || BASE_INSTANCE_ID).catch(() => {});
    }
  }

  interface LinkView {
    color: string;
    label: string;
    conversation: string;
    target: { projectId: string; instanceId: string; conversationId: string } | null;
  }

  function linkView(
    item: NoteItem,
    links: typeof $noteLinks,
    byInstance: Record<string, ConversationMeta[]>,
    byProject: Record<string, ConversationMeta[]>,
  ): LinkView | null {
    const link = item.id ? links[item.id] : null;
    if (!link?.projectId) return null;
    const project = $projects.find((p) => p.id === link.projectId);
    if (!project) return null;
    const iid = link.instanceId || BASE_INSTANCE_ID;
    const conversation = link.conversationId
      ? scopeConversations(byInstance, byProject, link.projectId, iid).find((c) => c.id === link.conversationId)
      : undefined;
    const title = conversation ? conversation.title || (t('agent.history.untitled') as string) : '';
    return {
      color: project.color,
      label: project.name,
      conversation: title,
      target: conversation ? { projectId: link.projectId, instanceId: iid, conversationId: conversation.id } : null,
    };
  }

  async function run(action: () => Promise<unknown>) {
    error = '';
    try {
      await action();
    } catch (e) {
      error = String(e).includes('stale') ? (t('notes.stale') as string) : (t('notes.failed') as string);
    }
  }

  async function send(mode: NotePromptMode) {
    if (!projectId || picked.length === 0) return;
    const sent = picked;
    const text = buildNotePrompt(sent, mode, ticket);
    const target = { projectId, instanceId, conversationId: mode === 'append' ? conversationId : null };
    const sentTicket = ticket.trim();
    let ids: string[] = [];
    await run(async () => {
      ids = await markNotesHandled(sent, {
        projectId,
        instanceId,
        conversationId: target.conversationId ?? '',
        ticket: sentTicket,
      });
    });
    selected = new Set();
    ticket = '';
    dispatch('toAgent', { ...target, ticket: sentTicket, ids, text });
  }

  function askDelete(refsToDelete: NoteRef[], e: MouseEvent) {
    if (e.shiftKey) void run(() => deleteNotes(refsToDelete));
    else pendingDelete = refsToDelete;
  }

  function confirmDelete() {
    const doomed = pendingDelete;
    pendingDelete = null;
    if (doomed) void run(() => deleteNotes(doomed));
  }

  function askGroupDelete(group: NoteGroup, e: MouseEvent) {
    if (e.shiftKey) void run(() => deleteGroup(group));
    else pendingGroupDelete = group;
  }

  function confirmGroupDelete() {
    const doomed = pendingGroupDelete;
    pendingGroupDelete = null;
    if (doomed) void run(() => deleteGroup(doomed));
  }

  async function startEdit(group: NoteGroup, item: NoteItem) {
    editingKey = keyOf(group, item);
    editText = item.source;
    await tick();
    fitEdit();
    editInput?.focus();
    editInput?.setSelectionRange(editText.length, editText.length);
  }

  function fitEdit() {
    if (!editInput) return;
    editInput.style.height = 'auto';
    editInput.style.height = `${editInput.scrollHeight + editInput.offsetHeight - editInput.clientHeight}px`;
  }

  function saveEdit(group: NoteGroup, item: NoteItem) {
    if (editingKey !== keyOf(group, item)) return;
    editingKey = '';
    const text = editText.trim();
    if (!text || text === item.source.trim()) return;
    void run(() => editNote(group, item, text));
  }

  function onEditKey(e: KeyboardEvent, group: NoteGroup, item: NoteItem) {
    if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      editingKey = '';
    } else if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) {
      e.preventDefault();
      saveEdit(group, item);
    }
  }

  async function pickFolder() {
    const { open } = await import('@tauri-apps/plugin-dialog');
    const dir = await open({ directory: true, title: t('notes.folderPick') as string, defaultPath: listing?.dir });
    if (typeof dir === 'string' && dir) await settings.save({ notesDir: dir });
  }

  let renamingFile = '';
  let renameDraft = '';

  function startRename(group: NoteGroup) {
    renamingFile = group.file;
    renameDraft = group.title;
  }

  function commitRename(group: NoteGroup) {
    if (renamingFile !== group.file) return;
    renamingFile = '';
    const title = renameDraft.trim();
    if (title && title !== group.title) void run(() => renameGroup(group, title));
  }

  function onRenameKey(e: KeyboardEvent, group: NoteGroup) {
    if (e.key === 'Enter') { e.preventDefault(); commitRename(group); }
    else if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); renamingFile = ''; }
  }

  function focusSelect(node: HTMLInputElement) {
    node.focus();
    node.select();
  }

  const doneCount = (g: NoteGroup) => g.items.filter((i) => i.done).length;

  const DRAG_THRESHOLD = 6;
  let drag: { ref: NoteRef; x: number; y: number; active: boolean } | null = null;
  /** Where the dragged point would land: before `beforeKey`, or at the end of `file`. */
  let dropTarget: { file: string; beforeKey: string | null } | null = null;

  function onGripDown(e: PointerEvent, group: NoteGroup, item: NoteItem) {
    if (e.button !== 0) return;
    e.preventDefault();
    (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
    drag = { ref: { group, item }, x: e.clientX, y: e.clientY, active: false };
  }

  function dropTargetAt(x: number, y: number): typeof dropTarget {
    const el = document.elementFromPoint(x, y);
    const row = el?.closest<HTMLElement>('li.item[data-file]');
    if (row) {
      const rect = row.getBoundingClientRect();
      const target = y < rect.top + rect.height / 2
        ? row
        : row.nextElementSibling?.closest<HTMLElement>('li.item[data-file]') ?? null;
      return { file: row.dataset.file ?? '', beforeKey: target?.dataset.key ?? null };
    }
    const section = el?.closest<HTMLElement>('section.group[data-file]');
    return section ? { file: section.dataset.file ?? '', beforeKey: null } : null;
  }

  function onGripMove(e: PointerEvent) {
    if (!drag) return;
    if (!drag.active) {
      if (Math.hypot(e.clientX - drag.x, e.clientY - drag.y) < DRAG_THRESHOLD) return;
      drag = { ...drag, active: true };
      document.body.classList.add('dragging');
      createDragGhost(drag.ref.item.text);
    }
    moveGhost(e.clientX, e.clientY);
    dropTarget = dropTargetAt(e.clientX, e.clientY);
  }

  function onGripUp() {
    const done = drag;
    const target = dropTarget;
    drag = null;
    dropTarget = null;
    document.body.classList.remove('dragging');
    removeDragGhost();
    if (!done?.active || !target) return;
    const toGroup = groups.find((g) => g.file === target.file);
    if (!toGroup) return;
    const before = target.beforeKey
      ? toGroup.items.find((i) => keyOf(toGroup, i) === target.beforeKey) ?? null
      : null;
    if (before && keyOf(toGroup, before) === keyOf(done.ref.group, done.ref.item)) return;
    void run(() => moveNoteTo(done.ref, toGroup, before));
  }

  $: draggingKey = drag?.active ? keyOf(drag.ref.group, drag.ref.item) : '';
  $: moveOptions = [
    { value: '', label: t('notes.moveTo') as string },
    ...groups.map((g) => ({ value: g.file, label: g.date ? `${g.title} · ${g.date}` : g.title })),
  ];
</script>

<div class="home-hero">
  <h1>{t('notes.title')}</h1>
  <div class="sub">{t('notes.subtitle')}</div>
</div>

<div class="notes">
  <div class="folder">
    <Icon name="folder" size={14}/>
    <span class="folder-label">{t('notes.folder')}</span>
    <span class="folder-path selectable" title={t('notes.folderHint') as string}>{listing?.dir ?? ''}</span>
    <button class="btn ghost" on:click={pickFolder}>{t('notes.folderChange')}</button>
    {#if $settings.notesDir}
      <button class="btn ghost" on:click={() => settings.save({ notesDir: '' })}>{t('notes.folderReset')}</button>
    {/if}
  </div>

  {#if listing && listing.conflicts.length > 0}
    <div class="banner" role="alert">
      <Icon name="alert" size={14}/>
      <div>
        <div>{say('notes.conflicts')(listing.conflicts.length)}</div>
        {#each listing.conflicts as name (name)}
          <div class="conflict-row">
            <code class="selectable">{name}</code>
            <button class="btn ghost small" on:click={() => (resolvingConflict = name)}>{t('notes.conflict.resolve')}</button>
          </div>
        {/each}
      </div>
    </div>
  {/if}

  <div class="card">
    <NoteCaptureForm/>
  </div>

  {#if error}<div class="banner" role="alert"><Icon name="alert" size={14}/> {error}</div>{/if}

  {#if groups.length === 0}
    <div class="empty">
      <div class="empty-title">{t('notes.empty')}</div>
      <div class="empty-desc">{t('notes.emptyDesc')}</div>
    </div>
  {:else}
    <div class="toolbar">
      <div class="search"><SearchInput bind:value={query} placeholder={t('notes.search') as string}/></div>
      <div class="group-filter">
        <Select value={groupFilter} options={groupOptions} ariaLabel={t('notes.groupLabel') as string} on:change={(e) => (groupFilter = e.detail)}/>
      </div>
      <label class="show-done">
        <input type="checkbox" bind:checked={showDone}/> {t('notes.showDone')}
      </label>
    </div>

    {#if shownGroups.length === 0}
      <div class="empty"><div class="empty-desc">{t('notes.noMatch')}</div></div>
    {/if}

    {#each shownGroups as { group, items } (group.file)}
      {@const allPicked = items.length > 0 && items.every((i) => selected.has(keyOf(group, i)))}
      <section class="group" data-file={group.file}>
        <header class="group-head">
          {#if renamingFile === group.file}
            <input
              class="group-title-input selectable"
              aria-label={t('notes.renameGroup') as string}
              bind:value={renameDraft}
              use:focusSelect
              on:keydown={(e) => onRenameKey(e, group)}
              on:blur={() => commitRename(group)}
            />
          {:else}
            <span
              class="group-title"
              role="button"
              tabindex="-1"
              on:dblclick={() => startRename(group)}
            >{group.title}</span>
            <button
              class="icon-btn"
              title={t('notes.renameGroup') as string}
              aria-label={t('notes.renameGroup') as string}
              on:click={() => startRename(group)}
            >
              <Icon name="edit" size={12}/>
            </button>
          {/if}
          {#if group.date}<span class="group-date">{group.date}</span>{/if}
          {#if !showDone && doneCount(group) > 0}
            <span class="group-done">{say('notes.hiddenDone')(doneCount(group))}</span>
          {/if}
          <span class="spacer"></span>
          <div class="group-project" title={t('notes.groupProject') as string}>
            <Select
              value={projectByName(group.project)?.name ?? group.project}
              options={group.project && !projectByName(group.project)
                ? [...groupProjectOptions, { value: group.project, label: group.project }]
                : groupProjectOptions}
              ariaLabel={t('notes.groupProject') as string}
              on:change={(e) => run(() => setGroupProject(group, e.detail))}
            />
          </div>
          {#if items.length > 0}
            <button class="btn ghost small" on:click={() => toggleGroupSelection(group, items)}>
              {allPicked ? t('notes.deselectAll') : t('notes.selectAll')}
            </button>
          {/if}
          <button
            class="icon-btn remove"
            title={t('notes.deleteGroup') as string}
            aria-label={t('notes.deleteGroup') as string}
            on:click={(e) => askGroupDelete(group, e)}
          >
            <Icon name="trash" size={13}/>
          </button>
        </header>
        <ul class="items" class:drop-end={dropTarget?.file === group.file && dropTarget.beforeKey === null}>
          {#each items as item (keyOf(group, item))}
            {@const key = keyOf(group, item)}
            {@const link = linkView(item, $noteLinks, $instanceConversations, $projectConversations)}
            <li
              class="item"
              class:done={item.done}
              class:picked={selected.has(key)}
              class:dragged={draggingKey === key}
              class:drop-before={!!draggingKey && dropTarget?.beforeKey === key}
              data-file={group.file}
              data-key={key}
            >
              <span
                class="grip"
                role="button"
                tabindex="-1"
                title={t('notes.drag') as string}
                aria-label={t('notes.drag') as string}
                on:pointerdown={(e) => onGripDown(e, group, item)}
                on:pointermove={onGripMove}
                on:pointerup={onGripUp}
                on:pointercancel={onGripUp}
              >
                <Icon name="grip" size={13}/>
              </span>
              <input
                type="checkbox"
                checked={selected.has(key)}
                aria-label={t('notes.select') as string}
                title={t('notes.select') as string}
                on:change={() => setSelected([key], !selected.has(key))}
              />
              <button
                class="done-toggle"
                class:on={item.done}
                title={(item.done ? t('notes.markOpen') : t('notes.markDone')) as string}
                aria-label={(item.done ? t('notes.markOpen') : t('notes.markDone')) as string}
                on:click={() => run(() => toggleNoteDone(group, item))}
              >
                <Icon name="check" size={11} sw={2}/>
              </button>
              {#if editingKey === key}
                <span class="body">
                  <textarea
                    bind:this={editInput}
                    bind:value={editText}
                    class="edit-field"
                    rows="1"
                    aria-label={t('notes.edit') as string}
                    on:input={fitEdit}
                    on:keydown={(e) => onEditKey(e, group, item)}
                    on:blur={() => saveEdit(group, item)}
                  ></textarea>
                  <span class="edit-hint">{t('notes.editHint')}</span>
                </span>
              {:else}
                <span class="body" role="button" tabindex="-1" on:dblclick={() => startEdit(group, item)}>
                  <span class="text selectable">{item.text}</span>
                  {#if item.detail}<span class="detail selectable">{item.detail}</span>{/if}
                </span>
                {#each item.tags as tag (tag)}<span class="tag">#{tag}</span>{/each}
              {/if}
              {#if link}
                {#if link.target}
                  {@const target = link.target}
                  <button
                    class="link"
                    title={say('notes.linkedConversation')(`${link.label} · ${link.conversation}`)}
                    on:click={() => dispatch('openConversation', target)}
                  >
                    <span class="swatch" style="background: {link.color}"></span>{link.label} · {link.conversation}
                  </button>
                {:else}
                  <span class="link" title={say('notes.linkedTo')(link.label)}>
                    <span class="swatch" style="background: {link.color}"></span>{link.label}
                  </span>
                {/if}
              {/if}
              {#if editingKey === key}
                <!-- mousedown is held back so the field keeps its focus: its blur would save. -->
                <button
                  class="icon-btn"
                  title={t('notes.editCancel') as string}
                  aria-label={t('notes.editCancel') as string}
                  on:mousedown|preventDefault
                  on:click={() => (editingKey = '')}
                >
                  <Icon name="x" size={13}/>
                </button>
              {:else}
                <button
                  class="icon-btn"
                  title={t('notes.edit') as string}
                  aria-label={t('notes.edit') as string}
                  on:click={() => startEdit(group, item)}
                >
                  <Icon name="edit" size={13}/>
                </button>
              {/if}
              <button
                class="icon-btn remove"
                title={t('notes.remove') as string}
                aria-label={t('notes.remove') as string}
                on:click={(e) => askDelete([{ group, item }], e)}
              >
                <Icon name="trash" size={13}/>
              </button>
            </li>
          {/each}
        </ul>
      </section>
    {/each}
  {/if}
</div>

{#if picked.length > 0}
  <div class="send-bar">
    <div class="send-head">
      <span class="send-count">{say('notes.selected')(picked.length)}</span>
      <button class="btn ghost small" on:click={() => run(() => setNotesDone(picked, true))}>
        <Icon name="check" size={13}/> {t('notes.markSelectedDone')}
      </button>
      <button class="btn ghost small danger" on:click={(e) => askDelete(picked, e)}>
        <Icon name="trash" size={13}/> {t('notes.deleteSelected')}
      </button>
      <div class="move-to">
        <Select
          value=""
          options={moveOptions}
          ariaLabel={t('notes.moveTo') as string}
          on:change={(e) => { const to = e.detail; if (to) void run(() => moveNotesTo(picked, to)); }}
        />
      </div>
      <span class="spacer"></span>
      <button class="btn ghost small" on:click={() => (selected = new Set())}>{t('notes.clearSelection')}</button>
    </div>
    {#if $aiEnabled}
      <div class="send-fields">
        <div class="send-field">
          <span>{t('notes.project')}</span>
          <Select value={projectId} options={projectOptions} ariaLabel={t('notes.project') as string} on:change={(e) => selectProject(e.detail)}/>
        </div>
        <div class="send-field">
          <span>{t('notes.instance')}</span>
          <Select value={instanceId} options={instanceOptions} ariaLabel={t('notes.instance') as string} on:change={(e) => { instanceId = e.detail; conversationId = ''; }}/>
        </div>
        <div class="send-field">
          <span>{t('notes.ticket')}</span>
          <input class="field" bind:value={ticket} placeholder="PROJ-123" aria-label={t('notes.ticket') as string}/>
        </div>
      </div>
      <div class="send-actions">
        <button class="btn primary" disabled={!projectId} on:click={() => send('new')}>
          <Icon name="agent" size={13}/> {t('notes.newSession')}
        </button>
        <div class="append">
          {#if conversationOptions.length > 0}
            <Select value={conversationId} options={conversationOptions} ariaLabel={t('notes.conversation') as string} on:change={(e) => (conversationId = e.detail)}/>
          {:else}
            <span class="no-conv">{t('notes.noConversation')}</span>
          {/if}
          <button class="btn" disabled={!projectId || !conversationId} on:click={() => send('append')}>
            <Icon name="send" size={13}/> {t('notes.appendToSession')}
          </button>
        </div>
      </div>
    {/if}
  </div>
{/if}

{#if pendingDelete}
  <ConfirmModal
    title={say('notes.deleteTitle')(pendingDelete.length)}
    confirmLabel={t('notes.deleteConfirm') as string}
    on:close={() => (pendingDelete = null)}
    on:confirm={confirmDelete}
  >
    <ul class="cm-list">
      {#each pendingDelete.slice(0, 6) as ref (keyOf(ref.group, ref.item))}
        <li><Icon name="circle" size={10}/> {ref.item.text}</li>
      {/each}
      {#if pendingDelete.length > 6}<li>…</li>{/if}
    </ul>
    <p class="cm-note"><Icon name="info" size={13}/> {t('notes.deleteHint')}</p>
  </ConfirmModal>
{/if}

{#if pendingGroupDelete}
  <ConfirmModal
    title={say('notes.deleteGroupTitle')(pendingGroupDelete.title)}
    confirmLabel={t('notes.deleteConfirm') as string}
    on:close={() => (pendingGroupDelete = null)}
    on:confirm={confirmGroupDelete}
  >
    <svelte:fragment slot="subject">
      <span class="cm-text">
        <span class="cm-name">{pendingGroupDelete.title}</span>
        <span class="cm-sub selectable">{pendingGroupDelete.file}</span>
      </span>
    </svelte:fragment>
    <p class="cm-note"><Icon name="info" size={13}/> {say('notes.deleteGroupHint')(pendingGroupDelete.items.length)}</p>
  </ConfirmModal>
{/if}

{#if resolvingConflict}
  <NoteConflictModal name={resolvingConflict} on:close={() => (resolvingConflict = '')}/>
{/if}

<style>
  .notes { display: flex; flex-direction: column; gap: 16px; max-width: 900px; padding-bottom: 200px; }
  .folder {
    display: flex;
    align-items: center;
    gap: 8px;
    font-size: 12px;
    color: var(--fg-2);
  }
  .folder-label { flex: none; }
  .folder-path {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-family: var(--font-mono);
    font-size: 11.5px;
    color: var(--fg-1);
  }
  .folder .btn, .btn.small { flex: none; padding: 3px 8px; font-size: 12px; }
  .conflict-row { display: flex; align-items: center; gap: 10px; margin-top: 4px; }
  .banner {
    display: flex;
    gap: 8px;
    align-items: flex-start;
    padding: 10px 12px;
    font-size: 12.5px;
    color: var(--warning);
    background: var(--warning-weak);
    border-radius: var(--r-sm);
  }
  .banner code { display: block; margin-top: 4px; font-size: 11.5px; color: var(--fg-1); }
  .card {
    padding: 14px;
    background: var(--bg-1);
    border: 1px solid var(--stroke-0);
    border-radius: var(--r-md, 8px);
  }
  .empty { padding: 24px 0; text-align: center; }
  .empty-title { font-size: 14px; color: var(--fg-1); margin-bottom: 6px; }
  .empty-desc { font-size: 12.5px; color: var(--fg-3); max-width: 460px; margin: 0 auto; line-height: 1.5; }
  .toolbar { display: flex; align-items: center; gap: 10px; }
  .search { flex: 1; min-width: 0; }
  .group-filter { flex: none; width: 240px; }
  .group-filter :global(.select) { width: 100%; }
  .show-done { flex: none; display: flex; align-items: center; gap: 6px; font-size: 12px; color: var(--fg-2); cursor: pointer; }
  .group-head { display: flex; align-items: center; gap: 10px; margin-bottom: 4px; min-height: 28px; }
  .group-title { font-size: 14px; font-weight: 600; color: var(--fg-0); }
  .group-title-input {
    font: inherit;
    font-size: 14px;
    font-weight: 600;
    color: var(--fg-0);
    background: var(--bg-1);
    border: 1px solid var(--accent);
    border-radius: 5px;
    padding: 2px 6px;
    outline: none;
    min-width: 220px;
  }
  .group-date { font-size: 11.5px; font-family: var(--font-mono); color: var(--fg-3); }
  .group-done { font-size: 11.5px; color: var(--fg-3); }
  .spacer { flex: 1; }
  .group-project { flex: none; width: 170px; }
  .group-project :global(.select) { width: 100%; }
  .items { list-style: none; margin: 0; padding: 0; display: flex; flex-direction: column; gap: 1px; }
  .item {
    display: flex;
    align-items: flex-start;
    gap: 10px;
    padding: 7px 10px;
    border-radius: var(--r-sm);
    font-size: 13px;
    color: var(--fg-0);
  }
  .item:hover { background: var(--bg-2); }
  .item { position: relative; }
  .item.dragged { opacity: 0.4; }
  .item.drop-before::before, .items.drop-end::after {
    content: '';
    position: absolute;
    left: 6px;
    right: 6px;
    top: -1px;
    height: 2px;
    border-radius: 1px;
    background: var(--accent);
  }
  .items { position: relative; min-height: 8px; }
  .items.drop-end::after { top: auto; bottom: -2px; }
  .grip {
    flex: none;
    display: grid;
    place-items: center;
    margin-top: 1px;
    color: var(--fg-4);
    cursor: grab;
    touch-action: none;
  }
  .grip:hover { color: var(--fg-1); }
  .move-to { flex: none; width: 150px; }
  .move-to :global(.select) { width: 100%; }
  .item.picked { background: var(--accent-weak); }
  .item input[type="checkbox"] { margin-top: 3px; flex: none; }
  .done-toggle {
    flex: none;
    display: grid;
    place-items: center;
    width: 16px;
    height: 16px;
    margin-top: 1px;
    border-radius: 50%;
    border: 1.5px solid var(--fg-3);
    color: transparent;
    background: none;
    cursor: pointer;
  }
  .done-toggle:hover { border-color: var(--success); color: var(--success); }
  .done-toggle.on { background: var(--success); border-color: var(--success); color: var(--bg-0); }
  .body { flex: 1; min-width: 0; display: flex; flex-direction: column; gap: 2px; }
  .item.done .text { color: var(--fg-3); text-decoration: line-through; }
  .detail { font-size: 12px; color: var(--fg-3); white-space: pre-wrap; }
  .edit-field {
    width: 100%;
    min-height: 28px;
    max-height: 220px;
    padding: 4px 8px;
    font-size: 13px;
    line-height: 1.4;
    color: var(--fg-0);
    background: var(--bg-0);
    border: 1px solid var(--accent);
    border-radius: var(--r-sm);
    outline: none;
    resize: none;
    overflow-y: auto;
  }
  .edit-hint { font-size: 11px; color: var(--fg-3); }
  .tag, .link {
    flex: none;
    display: inline-flex;
    align-items: center;
    gap: 5px;
    max-width: 260px;
    padding: 0 6px;
    font-size: 11px;
    line-height: 18px;
    color: var(--fg-2);
    background: var(--bg-2);
    border: none;
    border-radius: 9px;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  button.link { cursor: pointer; }
  button.link:hover { color: var(--fg-0); background: var(--bg-4); }
  .swatch { flex: none; width: 7px; height: 7px; border-radius: 2px; }
  .icon-btn { flex: none; color: var(--fg-3); }
  .icon-btn:hover { color: var(--fg-0); }
  .remove:hover { color: var(--danger); }

  .send-bar {
    position: fixed;
    right: 24px;
    bottom: 20px;
    width: min(780px, calc(100vw - 300px));
    display: flex;
    flex-direction: column;
    gap: 10px;
    padding: 14px 16px;
    background: var(--bg-1);
    border: 1px solid var(--stroke-1);
    border-radius: var(--r-md, 8px);
    box-shadow: 0 12px 32px rgb(0 0 0 / 0.25);
    z-index: 20;
  }
  .send-head { display: flex; align-items: center; flex-wrap: wrap; gap: 8px; }
  .send-count { font-size: 13px; font-weight: 600; color: var(--fg-0); margin-right: 6px; white-space: nowrap; }
  .send-fields { display: grid; grid-template-columns: 1fr 1fr 160px; gap: 10px; }
  .send-field { display: flex; flex-direction: column; gap: 4px; font-size: 11.5px; color: var(--fg-2); min-width: 0; }
  .send-field :global(.select) { width: 100%; }
  .field {
    height: 30px;
    padding: 0 8px;
    font-size: 12.5px;
    color: var(--fg-0);
    background: var(--bg-0);
    border: 1px solid var(--stroke-1);
    border-radius: var(--r-sm);
    outline: none;
  }
  .field:focus { border-color: var(--accent); }
  .send-actions { display: flex; align-items: center; gap: 10px; }
  .append { flex: 1; display: flex; align-items: center; gap: 8px; justify-content: flex-end; min-width: 0; }
  .append :global(.select) { min-width: 0; max-width: 280px; }
  .no-conv { font-size: 12px; color: var(--fg-3); }
</style>
