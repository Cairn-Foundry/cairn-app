<!--
  Copyright (C) 2026 Benjamin Bonneton and the Cairn Foundry contributors
  SPDX-License-Identifier: AGPL-3.0-or-later
-->
<script lang="ts">
  /** Quick capture over whatever screen is open, from the `captureNote` shortcut. */
  import { createEventDispatcher } from 'svelte';
  import Icon from '#lib/components/Icon.svelte';
  import NoteCaptureForm from '#lib/components/notes/NoteCaptureForm.svelte';
  import { t } from '#lib/i18n';
  import { lastNoteGroup } from '#lib/stores/notes';

  const dispatch = createEventDispatcher<{ close: void; openGroup: string }>();
  const close = () => dispatch('close');
</script>

<svelte:window on:keydown={(e) => e.key === 'Escape' && close()} />

<!-- svelte-ignore a11y-no-noninteractive-element-interactions -->
<div
  class="modal-backdrop"
  role="dialog"
  aria-modal="true"
  aria-labelledby="note-capture-title"
  tabindex="-1"
  on:click={close}
  on:keydown={() => {}}
>
  <div class="modal nc-modal" on:click|stopPropagation role="presentation">
    <div class="modal-head nc-head">
      <h2 id="note-capture-title">{t('notes.captureTitle')}</h2>
      <button class="icon-btn close" on:click={close} aria-label={t('common.close') as string}>
        <Icon name="x" size={16}/>
      </button>
    </div>
    <div class="modal-body nc-body">
      <NoteCaptureForm autofocus/>
      <div class="foot">
        <p class="hint">{t('notes.captureHint')}</p>
        {#if $lastNoteGroup}
          {@const group = $lastNoteGroup}
          <button class="btn ghost" on:click={() => dispatch('openGroup', group)}>
            {t('notes.openGroup')} <Icon name="chev-r" size={13}/>
          </button>
        {/if}
      </div>
    </div>
  </div>
</div>

<style>
  .nc-modal { width: min(620px, 92vw); }
  .nc-head { padding-block: 16px; }
  .nc-head h2 { margin: 0; font-family: var(--font-ui); font-size: 15px; font-weight: 600; color: var(--fg-0); }
  .nc-body { padding: 18px 24px 20px; }
  .foot { display: flex; align-items: center; justify-content: space-between; gap: 12px; margin-top: 12px; }
  .hint { margin: 0; font-size: 11.5px; color: var(--fg-3); }
  .foot .btn { flex: none; padding: 3px 8px; font-size: 12px; }
</style>
