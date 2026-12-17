<!--
  Copyright (C) 2026 Benjamin Bonneton and the Cairn Foundry contributors
  SPDX-License-Identifier: AGPL-3.0-or-later
-->
<script lang="ts">
  /**
   * Deletes a branch, locally and on each remote holding it as separate choices.
   * Opened from the branch list and from a graph chip, so the view asking stays on
   * screen. A branch an instance works on, or the checked-out one, keeps its local copy.
   * Dispatches `close`.
   */
  import { createEventDispatcher, onMount } from 'svelte';
  import Icon from '#lib/components/Icon.svelte';
  import Spinner from '#lib/components/Spinner.svelte';
  import { t } from '#lib/i18n';
  import { git, deleteBranch, deleteRemoteBranch, refreshRemotes } from '#lib/stores/git';
  import { activeInstance, instances } from '#lib/stores/instance';
  import { toGitError } from '#lib/services/git-service';
  import { errorMessage } from '#lib/utils/error-message';
  import { splitRemoteBranch } from '#lib/utils/git/remote-branch';

  /** A local branch name, or a remote ref like `origin/x` for a remote-only branch. */
  export let name: string;

  const dispatch = createEventDispatcher<{ close: void }>();

  $: remoteNames = $git.remotes.map(r => r.name);
  $: owner = $activeInstance
    ? $instances.find(i => i.projectId === $activeInstance?.projectId && i.branch === branch)
    : undefined;
  $: lockReason = owner
    ? (t('git.branchList.usedByInstance') as (id: string) => string)(owner.ticket.id)
    : branch === $git.currentBranch
      ? t('git.branchList.isCurrent') as string
      : null;

  const isRemoteRef = !$git.branches.includes(name) && $git.remoteBranches.includes(name);
  const remoteRef = isRemoteRef ? splitRemoteBranch(name, $git.remotes.map(r => r.name)) : null;
  const branch = remoteRef?.branch ?? name;
  let hasLocal = $git.branches.includes(branch);
  let deleteLocal = hasLocal;
  let deleteForce = false;
  let deleteOnRemotes: string[] = remoteRef ? [remoteRef.remote] : [];
  let error = '';
  let isNotMerged = false;
  let isDeleting = false;

  $: remotesHolding = $git.remoteBranches
    .map(ref => splitRemoteBranch(ref, remoteNames))
    .filter(r => r.branch === branch)
    .map(r => r.remote);
  $: blocked = deleteLocal && !!lockReason;
  $: canDelete = !blocked && (deleteLocal || deleteOnRemotes.length > 0);
  $: shownError = error || (hasLocal && lockReason) || '';

  onMount(() => {
    if ($git.remotes.length === 0) void refreshRemotes();
  });

  function close() {
    if (!isDeleting) dispatch('close');
  }

  function toggleRemote(remote: string, on: boolean) {
    deleteOnRemotes = on
      ? [...deleteOnRemotes, remote]
      : deleteOnRemotes.filter(r => r !== remote);
  }

  async function confirm() {
    if (!canDelete || isDeleting) return;
    isDeleting = true;
    error = '';
    isNotMerged = false;
    try {
      if (deleteLocal) {
        await deleteBranch(branch, { force: deleteForce });
        deleteLocal = false;
        hasLocal = false;
      }
      for (const remote of [...deleteOnRemotes]) {
        await deleteRemoteBranch(branch, remote);
        deleteOnRemotes = deleteOnRemotes.filter(r => r !== remote);
      }
      dispatch('close');
    } catch (e) {
      isNotMerged = toGitError(e).code === 'branch_not_merged';
      error = isNotMerged ? t('git.branchList.notMerged') as string : errorMessage(e);
    } finally {
      isDeleting = false;
    }
  }
</script>

<svelte:window on:keydown={(e) => e.key === 'Escape' && close()}/>

<!-- svelte-ignore a11y-no-noninteractive-element-interactions -->
<div class="modal-backdrop" role="dialog" aria-modal="true" tabindex="-1" on:click={close} on:keydown={() => {}}>
  <div class="modal db-modal" on:click|stopPropagation role="presentation">
    <div class="modal-head">
      <div>
        <div class="step-count">GIT</div>
        <h3>{t('git.branchList.delete')}</h3>
      </div>
      <button class="icon-btn close" on:click={close} aria-label={t('common.close') as string}>
        <Icon name="x" size={16}/>
      </button>
    </div>
    <div class="modal-body">
      <p class="db-confirm"><strong class="selectable">{branch}</strong></p>
      {#if hasLocal}
        <label class="db-option">
          <span class="db-option-text">
            <span class="db-option-label">{t('git.branchList.deleteLocal')}</span>
            <span class="db-option-desc">{t('git.branchList.deleteLocalDesc')}</span>
          </span>
          <span class="toggle">
            <input type="checkbox" bind:checked={deleteLocal}/>
            <span class="toggle-track"><span class="toggle-thumb"></span></span>
          </span>
        </label>
        {#if deleteLocal}
          <label class="db-option db-option-nested">
            <span class="db-option-text">
              <span class="db-option-label">{t('git.branchList.force')}</span>
              <span class="db-option-desc">{t('git.branchList.forceDesc')}</span>
            </span>
            <span class="toggle">
              <input type="checkbox" bind:checked={deleteForce}/>
              <span class="toggle-track"><span class="toggle-thumb"></span></span>
            </span>
          </label>
        {/if}
      {/if}
      {#each remotesHolding as remote (remote)}
        <label class="db-option">
          <span class="db-option-text">
            <span class="db-option-label">{(t('git.branchList.deleteOn') as (remote: string) => string)(remote)}</span>
            <span class="db-option-desc">{t('git.branchList.deleteOnDesc')}</span>
          </span>
          <span class="toggle">
            <input
              type="checkbox"
              checked={deleteOnRemotes.includes(remote)}
              on:change={(e) => toggleRemote(remote, e.currentTarget.checked)}
            />
            <span class="toggle-track"><span class="toggle-thumb"></span></span>
          </span>
        </label>
      {/each}
      {#if shownError}<div class="db-error" class:is-hint={isNotMerged}>{shownError}</div>{/if}
    </div>
    <div class="modal-foot">
      <div class="spacer"></div>
      <button class="btn ghost" disabled={isDeleting} on:click={close}>{t('common.cancel')}</button>
      <button class="btn danger" disabled={isDeleting || !canDelete} on:click={confirm}>
        {#if isDeleting}<Spinner size={11}/>{:else}{t('common.delete')}{/if}
      </button>
    </div>
  </div>
</div>

<style>
  .db-modal { width: min(440px, 92vw); }
  .db-confirm {
    margin: 0 0 12px;
    font-size: 12.5px;
    color: var(--fg-2);
    font-family: var(--font-mono);
  }
  .db-option {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 8px 0;
    border-top: 1px solid var(--stroke-0);
    cursor: pointer;
    gap: 12px;
  }
  .db-option-nested { padding-left: 16px; }
  .db-option-text {
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .db-option-label {
    font-size: 12px;
    font-weight: 500;
    color: var(--fg-1);
  }
  .db-option-desc {
    font-size: 11px;
    color: var(--fg-3);
  }

  .toggle { display: inline-flex; align-items: center; cursor: pointer; flex-shrink: 0; }
  .toggle input { display: none; }
  .toggle-track {
    width: 30px; height: 16px;
    border-radius: 8px;
    background: var(--bg-3);
    border: 1px solid var(--stroke-0);
    position: relative;
    transition: background .15s, border-color .15s;
  }
  .toggle input:checked ~ .toggle-track {
    background: var(--accent);
    border-color: var(--accent);
  }
  .toggle-thumb {
    position: absolute;
    top: 1px; left: 1px;
    width: 12px; height: 12px;
    border-radius: 50%;
    background: white;
    transition: transform .15s;
  }
  .toggle input:checked ~ .toggle-track .toggle-thumb {
    transform: translateX(14px);
  }

  .icon-btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 30px; height: 30px;
    background: none;
    border: none;
    border-radius: var(--r-sm);
    color: var(--fg-3);
    cursor: pointer;
    transition: background .1s, color .1s;
  }
  .icon-btn:hover { background: var(--bg-3); color: var(--fg-1); }

  .db-error {
    margin-top: 10px;
    font-size: 11.5px;
    color: var(--danger, #e5534b);
    white-space: pre-wrap;
  }
  .db-error.is-hint { color: var(--warning); }
</style>
