<!--
  Copyright (C) 2026 Benjamin Bonneton and the Cairn Foundry contributors
  SPDX-License-Identifier: AGPL-3.0-or-later
-->
<script lang="ts">
  /**
   * Resolves a sync conflict copy point by point: what both versions share is
   * kept untouched, and only what differs is put to the user.
   */
  import { createEventDispatcher, onMount } from 'svelte';
  import Icon from '#lib/components/Icon.svelte';
  import Skeleton from '#lib/components/Skeleton.svelte';
  import Spinner from '#lib/components/Spinner.svelte';
  import { t } from '#lib/i18n';
  import {
    readNoteConflict,
    type ConflictEntry,
    type NoteConflict,
    type NoteItem,
  } from '#lib/services/notes-service';
  import { resolveConflict } from '#lib/stores/notes';

  export let name: string;

  type Choice = 'mine' | 'theirs' | 'both' | 'none';

  const dispatch = createEventDispatcher<{ close: void }>();
  const close = () => dispatch('close');
  const say = t as (key: string) => (arg: string | number) => string;

  let conflict: NoteConflict | null = null;
  let choices: Choice[] = [];
  let isSaving = false;
  let error = '';

  onMount(async () => {
    try {
      conflict = await readNoteConflict(name);
      choices = conflict.entries.map((e) => (e.kind === 'changed' ? 'both' : e.kind === 'theirs' ? 'theirs' : 'mine'));
    } catch {
      error = t('notes.failed') as string;
    }
  });

  $: entries = conflict?.entries ?? [];
  $: sameCount = entries.filter((e) => e.kind === 'same').length;
  $: diffs = entries.map((entry, index) => ({ entry, index })).filter(({ entry }) => entry.kind !== 'same');

  function setAll(mode: 'both' | 'mine' | 'theirs') {
    choices = entries.map((e) => {
      if (e.kind === 'same') return 'mine';
      if (e.kind === 'changed') return mode;
      if (mode === 'both') return e.kind;
      return e.kind === mode ? mode : 'none';
    });
  }

  function toggleOneSided(index: number, side: 'mine' | 'theirs') {
    choices[index] = choices[index] === 'none' ? side : 'none';
  }

  function keptBlocks(): string[][] {
    return entries.flatMap((e, i) => {
      const c = e.kind === 'same' ? 'mine' : choices[i];
      if (c === 'both') return [e.mineLines, e.theirsLines];
      if (c === 'mine') return [e.mineLines];
      if (c === 'theirs') return [e.theirsLines];
      return [];
    }).filter((lines) => lines.length > 0);
  }

  async function apply() {
    if (!conflict || isSaving) return;
    isSaving = true;
    error = '';
    try {
      await resolveConflict(conflict.conflict, conflict.content, keptBlocks());
      close();
    } catch (e) {
      error = (String(e).includes('stale') ? t('notes.stale') : t('notes.failed')) as string;
    } finally {
      isSaving = false;
    }
  }

  const sideLabel = (e: ConflictEntry) =>
    e.kind === 'mine' ? (t('notes.conflict.onlyCurrent') as string)
    : e.kind === 'theirs' ? say('notes.conflict.onlyCopy')(conflict?.device ?? '')
    : (t('notes.conflict.changed') as string);
</script>

<svelte:window on:keydown={(e) => e.key === 'Escape' && !isSaving && close()} />

{#snippet point(item: NoteItem | null)}
  {#if item}
    <div class="pt" class:done={item.done}>
      <span class="box" aria-hidden="true">{item.done ? '✓' : ''}</span>
      <div class="pt-body selectable">
        <div class="pt-text">{item.text}{#each item.tags as tag (tag)} <span class="tag">#{tag}</span>{/each}</div>
        {#if item.detail}<div class="pt-detail">{item.detail}</div>{/if}
      </div>
    </div>
  {/if}
{/snippet}

<!-- svelte-ignore a11y-no-noninteractive-element-interactions -->
<div
  class="modal-backdrop"
  role="dialog"
  aria-modal="true"
  aria-labelledby="note-conflict-title"
  tabindex="-1"
  on:click={() => !isSaving && close()}
  on:keydown={() => {}}
>
  <div class="modal ncf-modal" on:click|stopPropagation role="presentation">
    <div class="modal-head ncf-head">
      <h2 id="note-conflict-title">{say('notes.conflict.title')(conflict?.title ?? '')}</h2>
      <button class="icon-btn close" on:click={close} aria-label={t('common.close') as string} disabled={isSaving}>
        <Icon name="x" size={16}/>
      </button>
    </div>

    <div class="modal-body ncf-body">
      {#if !conflict}
        {#if error}<p class="err" role="alert">{error}</p>{:else}<Skeleton lines={4}/>{/if}
      {:else}
        <p class="intro">{say('notes.conflict.intro')(conflict.device)}</p>
        {#if sameCount > 0}<p class="same">{say('notes.conflict.same')(sameCount)}</p>{/if}

        {#if diffs.length === 0}
          <p class="same">{t('notes.conflict.noDiff')}</p>
        {:else}
          <div class="bulk">
            <button class="btn ghost small" on:click={() => setAll('both')}>{t('notes.conflict.allBoth')}</button>
            <button class="btn ghost small" on:click={() => setAll('mine')}>{t('notes.conflict.allCurrent')}</button>
            <button class="btn ghost small" on:click={() => setAll('theirs')}>{t('notes.conflict.allCopy')}</button>
          </div>

          <ul class="diffs">
            {#each diffs as { entry, index } (index)}
              <li class="diff" class:dropped={choices[index] === 'none'}>
                <div class="diff-head">
                  <span class="diff-kind">{sideLabel(entry)}</span>
                  {#if entry.kind === 'changed'}
                    <div class="seg" role="radiogroup" aria-label={t('notes.conflict.changed') as string}>
                      {#each [['mine', t('notes.conflict.current')], ['theirs', say('notes.conflict.copy')(conflict.device)], ['both', t('notes.conflict.both')]] as [value, label] (value)}
                        <button
                          class="seg-btn"
                          class:on={choices[index] === value}
                          role="radio"
                          aria-checked={choices[index] === value}
                          on:click={() => (choices[index] = value as Choice)}
                        >{label}</button>
                      {/each}
                    </div>
                  {:else}
                    <label class="keep">
                      <input
                        type="checkbox"
                        checked={choices[index] !== 'none'}
                        on:change={() => toggleOneSided(index, entry.kind === 'mine' ? 'mine' : 'theirs')}
                      />
                      {t('notes.conflict.keep')}
                    </label>
                  {/if}
                </div>
                {#if entry.kind === 'changed'}
                  <div class="sides">
                    <div class="side" class:off={choices[index] === 'theirs'}>
                      <span class="side-label">{t('notes.conflict.current')}</span>
                      {@render point(entry.mine)}
                    </div>
                    <div class="side" class:off={choices[index] === 'mine'}>
                      <span class="side-label">{say('notes.conflict.copy')(conflict.device)}</span>
                      {@render point(entry.theirs)}
                    </div>
                  </div>
                {:else}
                  {@render point(entry.mine ?? entry.theirs)}
                {/if}
              </li>
            {/each}
          </ul>
        {/if}

        {#if error}<p class="err" role="alert">{error}</p>{/if}
      {/if}
    </div>

    <div class="modal-foot ncf-foot">
      <button class="btn ghost" on:click={close} disabled={isSaving}>{t('common.cancel')}</button>
      <button class="btn primary" on:click={apply} disabled={!conflict || isSaving} aria-busy={isSaving}>
        {#if isSaving}<Spinner size={12}/>{/if}
        {diffs.length === 0 ? t('notes.conflict.applyEmpty') : t('notes.conflict.apply')}
      </button>
    </div>
  </div>
</div>

<style>
  .ncf-modal { width: min(760px, 94vw); max-height: 86vh; display: flex; flex-direction: column; }
  .ncf-head { padding-block: 16px; }
  .ncf-head h2 { margin: 0; font-family: var(--font-ui); font-size: 15px; font-weight: 600; color: var(--fg-0); }
  .ncf-body { padding: 16px 24px; overflow: auto; flex: 1; min-height: 0; }
  .ncf-foot { display: flex; justify-content: flex-end; gap: 8px; padding: 12px 24px 16px; }
  .intro { margin: 0 0 8px; font-size: 12.5px; color: var(--fg-2); line-height: 1.5; }
  .same { margin: 0 0 12px; font-size: 12px; color: var(--fg-3); }
  .err { margin: 12px 0 0; font-size: 12px; color: var(--danger); }
  .bulk { display: flex; gap: 6px; margin-bottom: 10px; flex-wrap: wrap; }
  .diffs { list-style: none; margin: 0; padding: 0; display: flex; flex-direction: column; gap: 8px; }
  .diff { border: 1px solid var(--border); border-radius: 8px; padding: 10px 12px; background: var(--bg-1); }
  .diff.dropped { opacity: 0.5; }
  .diff-head { display: flex; align-items: center; justify-content: space-between; gap: 10px; margin-bottom: 8px; }
  .diff-kind { font-size: 11.5px; color: var(--fg-3); text-transform: uppercase; letter-spacing: 0.04em; }
  .keep { display: flex; align-items: center; gap: 6px; font-size: 12px; color: var(--fg-1); cursor: pointer; }
  .seg { display: inline-flex; border: 1px solid var(--border); border-radius: 6px; overflow: clip; }
  .seg-btn { font: inherit; font-size: 12px; padding: 3px 10px; background: transparent; color: var(--fg-2); border: 0; cursor: pointer; }
  .seg-btn + .seg-btn { border-left: 1px solid var(--border); }
  .seg-btn:hover { background: var(--bg-2); color: var(--fg-0); }
  .seg-btn.on { background: var(--accent); color: var(--accent-fg, #fff); }
  .sides { display: grid; grid-template-columns: 1fr 1fr; gap: 10px; }
  .side { border-radius: 6px; padding: 6px 8px; background: var(--bg-0); }
  .side.off { opacity: 0.45; }
  .side-label { display: block; font-size: 11px; color: var(--fg-3); margin-bottom: 4px; }
  .pt { display: flex; gap: 8px; align-items: flex-start; }
  .box {
    flex: none; width: 14px; height: 14px; margin-top: 2px; border: 1px solid var(--fg-3); border-radius: 50%;
    display: grid; place-items: center; font-size: 9px; color: var(--fg-1);
  }
  .pt.done .pt-text { color: var(--fg-3); text-decoration: line-through; }
  .pt-text { font-size: 13px; color: var(--fg-0); line-height: 1.45; }
  .pt-detail { font-size: 12px; color: var(--fg-3); white-space: pre-wrap; margin-top: 2px; }
  .tag { margin-left: 6px; font-size: 11px; color: var(--fg-3); }
</style>
