<!--
  Copyright (C) 2026 Benjamin Bonneton and the Cairn Foundry contributors
  SPDX-License-Identifier: AGPL-3.0-or-later
-->
<script lang="ts">
  /**
   * Picks the branches the graph shows. Every branch shows by default and the
   * user takes some out, so a branch created later appears on its own. The
   * checked-out branch cannot be hidden: the graph always follows HEAD.
   */
  import { createEventDispatcher } from 'svelte';
  import Icon from '#lib/components/Icon.svelte';
  import { t } from '#lib/i18n';
  import { clickOutside } from '#lib/utils/click-outside';
  import { countHidden, type FilterBranch, filterBranches, setHidden } from '#lib/utils/git/graph-branch-filter';

  export let localBranches: string[] = [];
  export let remoteBranches: string[] = [];
  export let currentBranch = '';
  export let hidden: string[] = [];

  const dispatch = createEventDispatcher<{ change: string[] }>();

  let isOpen = false;
  let query = '';
  let triggerEl: HTMLButtonElement | null = null;
  let searchEl: HTMLInputElement | null = null;
  let panelPos = { top: 0, right: 0 };

  $: branches = filterBranches(localBranches, remoteBranches);
  $: hiddenCount = countHidden(hidden, [...branches.local, ...branches.remote]);
  $: hiddenSet = new Set(hidden);
  $: needle = query.trim().toLowerCase();
  $: groups = [
    { key: 'local', label: t('git.graphBranches.local') as string, items: matching(branches.local, needle) },
    { key: 'remote', label: t('git.graphBranches.remote') as string, items: matching(branches.remote, needle) },
  ].filter((g) => g.items.length > 0);

  function matching(items: FilterBranch[], q: string): FilterBranch[] {
    return q ? items.filter((b) => b.name.toLowerCase().includes(q)) : items;
  }

  function isCurrent(b: FilterBranch): boolean {
    return b.ref === `refs/heads/${currentBranch}`;
  }

  function toggleOpen() {
    isOpen = !isOpen;
    query = '';
    if (!isOpen) return;
    const rect = triggerEl?.getBoundingClientRect();
    if (rect) panelPos = { top: rect.bottom + 4, right: window.innerWidth - rect.right };
    queueMicrotask(() => searchEl?.focus());
  }

  function toggle(b: FilterBranch) {
    if (isCurrent(b)) return;
    dispatch('change', setHidden(hidden, [b.ref], !hiddenSet.has(b.ref)));
  }

  /** A group shows when one of its branches does: hiding it then takes them all out. */
  function toggleGroup(items: FilterBranch[]) {
    const refs = items.filter((b) => !isCurrent(b)).map((b) => b.ref);
    const anyShown = refs.some((r) => !hiddenSet.has(r));
    dispatch('change', setHidden(hidden, refs, anyShown));
  }

  function groupState(items: FilterBranch[]): 'all' | 'some' | 'none' {
    const shown = items.filter((b) => isCurrent(b) || !hiddenSet.has(b.ref)).length;
    return shown === items.length ? 'all' : shown === 0 ? 'none' : 'some';
  }
</script>

<div class="branch-filter" use:clickOutside={() => (isOpen = false)}>
  <button
    class="branch-filter-btn"
    class:is-filtered={hiddenCount > 0}
    bind:this={triggerEl}
    aria-expanded={isOpen}
    aria-haspopup="dialog"
    title={t('git.graphBranches.title') as string}
    on:click={toggleOpen}
  >
    <Icon name="filter" size={12}/>
    {#if hiddenCount > 0}
      <span class="branch-filter-count">{(t('git.graphBranches.hiddenCount') as (n: number) => string)(hiddenCount)}</span>
    {/if}
  </button>

  {#if isOpen}
    <div
      class="branch-filter-panel"
      role="dialog"
      aria-label={t('git.graphBranches.title') as string}
      style="top:{panelPos.top}px; right:{panelPos.right}px"
    >
      <div class="branch-filter-head">
        <div class="branch-filter-search">
          <Icon name="search" size={11}/>
          <input
            bind:this={searchEl}
            bind:value={query}
            placeholder={t('git.graphBranches.search') as string}
            aria-label={t('git.graphBranches.search') as string}
            autocomplete="off"
            on:keydown={(e) => e.key === 'Escape' && (isOpen = false)}
          />
        </div>
        <button class="branch-filter-all" disabled={hiddenCount === 0} on:click={() => dispatch('change', [])}>
          {t('git.graphBranches.showAll')}
        </button>
      </div>

      <div class="branch-filter-list">
        {#each groups as group (group.key)}
          {@const state = groupState(group.items)}
          <label class="branch-filter-group">
            <input
              type="checkbox"
              checked={state !== 'none'}
              indeterminate={state === 'some'}
              on:change={() => toggleGroup(group.items)}
            />
            <span>{group.label}</span>
          </label>
          {#each group.items as b (b.ref)}
            <label class="branch-filter-item" title={isCurrent(b) ? t('git.graphBranches.alwaysShown') as string : undefined}>
              <input
                type="checkbox"
                checked={isCurrent(b) || !hiddenSet.has(b.ref)}
                disabled={isCurrent(b)}
                on:change={() => toggle(b)}
              />
              <span class="branch-filter-name">{b.name}</span>
            </label>
          {/each}
        {:else}
          <div class="branch-filter-empty">{t('git.graphBranches.empty')}</div>
        {/each}
      </div>
    </div>
  {/if}
</div>

<svelte:window on:keydown={isOpen ? (e) => e.key === 'Escape' && (isOpen = false) : undefined}/>

<style>
  .branch-filter { flex-shrink: 0; }

  .branch-filter-btn {
    display: flex;
    align-items: center;
    gap: 5px;
    height: 26px;
    min-width: 26px;
    justify-content: center;
    padding: 0 7px;
    border: 1px solid var(--stroke-0);
    border-radius: 4px;
    background: var(--bg-0);
    color: var(--fg-3);
    font-size: 11px;
    font-family: var(--font-ui);
    cursor: pointer;
    transition: color .12s, border-color .12s, background .12s;
  }
  .branch-filter-btn:hover { color: var(--fg-0); border-color: var(--stroke-1); background: var(--bg-1); }
  .branch-filter-btn.is-filtered { color: var(--accent); border-color: color-mix(in oklch, var(--accent) 45%, var(--stroke-0)); }

  .branch-filter-panel {
    position: fixed;
    z-index: 1200;
    width: 300px;
    max-height: min(420px, 70vh);
    display: flex;
    flex-direction: column;
    background: var(--bg-1);
    border: 1px solid var(--stroke-0);
    border-radius: 6px;
    box-shadow: 0 8px 24px oklch(0 0 0 / 0.28);
  }

  .branch-filter-head {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 6px;
    border-bottom: 1px solid var(--stroke-0);
  }

  .branch-filter-search {
    flex: 1;
    display: flex;
    align-items: center;
    gap: 5px;
    min-width: 0;
    padding: 3px 7px;
    background: var(--bg-0);
    border: 1px solid var(--stroke-0);
    border-radius: 4px;
    color: var(--fg-4);
  }
  .branch-filter-search:focus-within { border-color: var(--accent); color: var(--fg-2); }
  .branch-filter-search input {
    flex: 1;
    min-width: 0;
    background: none;
    border: none;
    outline: none;
    font-size: 11px;
    color: var(--fg-0);
    font-family: var(--font-ui);
  }

  .branch-filter-all {
    flex-shrink: 0;
    padding: 3px 7px;
    border: 0;
    border-radius: 4px;
    background: none;
    color: var(--accent);
    font-size: 11px;
    font-family: var(--font-ui);
    cursor: pointer;
  }
  .branch-filter-all:hover:not(:disabled) { background: var(--bg-2); }
  .branch-filter-all:disabled { color: var(--fg-4); cursor: default; }

  .branch-filter-list { overflow-y: auto; padding: 4px; }

  .branch-filter-group,
  .branch-filter-item {
    display: flex;
    align-items: center;
    gap: 7px;
    padding: 4px 6px;
    border-radius: 4px;
    font-size: 11.5px;
    cursor: pointer;
  }
  .branch-filter-group {
    margin-top: 4px;
    color: var(--fg-3);
    font-size: 10.5px;
    text-transform: uppercase;
    letter-spacing: .04em;
  }
  .branch-filter-group:first-child { margin-top: 0; }
  .branch-filter-item { padding-left: 18px; color: var(--fg-1); }
  .branch-filter-group:hover,
  .branch-filter-item:hover { background: var(--bg-2); }
  .branch-filter-item:has(input:disabled) { cursor: default; color: var(--fg-3); }

  .branch-filter-name {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-family: var(--font-mono);
  }

  .branch-filter-empty { padding: 10px; color: var(--fg-4); font-size: 11px; text-align: center; }

  input[type='checkbox'] { accent-color: var(--accent); margin: 0; flex-shrink: 0; }
</style>
