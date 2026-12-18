<!--
  Copyright (C) 2026 Benjamin Bonneton and the Cairn Foundry contributors
  SPDX-License-Identifier: AGPL-3.0-or-later
-->
<script lang="ts">
  /**
   * Adds points to a group of notes, one per Enter, without leaving the field:
   * taking feedback during a demo cannot wait for a form. Shift+Enter breaks the
   * line for a longer idea; the lines after the first are the point's detail. A
   * new group is only written with its first point.
   */
  import { onMount } from 'svelte';
  import Icon from '#lib/components/Icon.svelte';
  import Select from '#lib/components/Select.svelte';
  import { t } from '#lib/i18n';
  import { captureNotes, lastNoteGroup, notes } from '#lib/stores/notes';

  export let autofocus = false;

  const NEW = '__new__';
  const MAX_POINT_HEIGHT = 180;

  let group = NEW;
  let title = '';
  let text = '';
  let added = 0;
  let isSaving = false;
  let error = '';
  let pointInput: HTMLTextAreaElement;
  let titleInput: HTMLInputElement;

  $: groups = $notes?.groups ?? [];
  $: options = [
    { value: NEW, label: t('notes.newGroup') as string },
    ...groups.map((g) => ({ value: g.file, label: g.date ? `${g.title} · ${g.date}` : g.title })),
  ];

  $: if ($notes && group !== NEW && !groups.some((g) => g.file === group)) {
    group = NEW;
    title = '';
    added = 0;
  }

  onMount(() => {
    const last = $lastNoteGroup;
    if (last && groups.some((g) => g.file === last)) group = last;
    if (!autofocus) return;
    requestAnimationFrame(() => (group === NEW ? titleInput : pointInput)?.focus());
  });

  async function add() {
    const point = text.trim();
    if (!point || isSaving) return;
    isSaving = true;
    error = '';
    try {
      group = await captureNotes(group === NEW ? null : group, title, [point]);
      text = '';
      added += 1;
      requestAnimationFrame(fit);
    } catch {
      error = t('notes.failed') as string;
    } finally {
      isSaving = false;
      pointInput?.focus();
    }
  }

  /** Grows with the text, from one line up to the cap set in CSS. */
  function fit() {
    if (!pointInput) return;
    pointInput.style.height = 'auto';
    const border = pointInput.offsetHeight - pointInput.clientHeight;
    pointInput.style.height = `${pointInput.scrollHeight + border}px`;
    pointInput.style.overflowY = pointInput.scrollHeight > MAX_POINT_HEIGHT ? 'auto' : 'hidden';
  }

  function onPointKey(e: KeyboardEvent) {
    if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) {
      e.preventDefault();
      void add();
    }
  }

  function onTitleKey(e: KeyboardEvent) {
    if (e.key === 'Enter') {
      e.preventDefault();
      pointInput?.focus();
    }
  }
</script>

<div class="capture">
  <div class="row">
    <div class="group-select">
      <Select
        value={group}
        {options}
        ariaLabel={t('notes.groupLabel') as string}
        on:change={(e) => { group = e.detail; added = 0; if (group !== NEW) lastNoteGroup.set(group); }}
      />
    </div>
    {#if group === NEW}
      <input
        bind:this={titleInput}
        bind:value={title}
        class="field title"
        placeholder={t('notes.groupTitlePlaceholder') as string}
        aria-label={t('notes.groupLabel') as string}
        on:keydown={onTitleKey}
      />
    {/if}
  </div>
  <div class="row">
    <textarea
      bind:this={pointInput}
      bind:value={text}
      class="field point"
      rows="1"
      placeholder={t('notes.pointPlaceholder') as string}
      aria-label={t('notes.pointPlaceholder') as string}
      on:keydown={onPointKey}
      on:input={fit}
    ></textarea>
    <button class="btn primary" on:click={add} disabled={!text.trim() || isSaving}>
      <Icon name="plus" size={13}/> {t('notes.add')}
    </button>
  </div>
  {#if error}
    <div class="status error" role="alert">{error}</div>
  {:else if added > 0}
    <div class="status" aria-live="polite"><Icon name="check" size={12}/> {(t('notes.addedCount') as (n: number) => string)(added)}</div>
  {/if}
</div>

<style>
  .capture { display: flex; flex-direction: column; gap: 8px; }
  .row { display: flex; gap: 8px; align-items: center; }
  .row:has(.point) { align-items: flex-end; }
  .group-select { flex: none; width: 240px; }
  .group-select :global(.select) { width: 100%; }
  .field {
    flex: 1;
    min-width: 0;
    height: 32px;
    padding: 0 10px;
    font-size: 13px;
    color: var(--fg-0);
    background: var(--bg-0);
    border: 1px solid var(--stroke-1);
    border-radius: var(--r-sm);
    outline: none;
  }
  .field:focus { border-color: var(--accent); }
  .point {
    height: 32px;
    max-height: 180px;
    padding: 7px 10px;
    line-height: 1.4;
    resize: none;
    overflow-y: hidden;
  }
  .status {
    display: flex;
    align-items: center;
    gap: 6px;
    font-size: 11.5px;
    color: var(--success);
  }
  .status.error { color: var(--danger); }
</style>
