<!--
  Copyright (C) 2026 Benjamin Bonneton and the Cairn Foundry contributors
  SPDX-License-Identifier: AGPL-3.0-or-later
-->
<script lang="ts">
  /**
   * Checks the active worktree out on a branch, from wherever that is asked:
   * the branch switcher or a chip of the graph. A branch held by another
   * worktree is an instance to open and uncommitted changes are a choice to
   * make, so both get a modal instead of the error banner.
   */
  import BranchInUseModal from '#lib/components/git/BranchInUseModal.svelte';
  import DirtyWorktreeModal from '#lib/components/git/DirtyWorktreeModal.svelte';
  import { t } from '#lib/i18n';
  import { checkoutBranch, clearGitError, pushStash } from '#lib/stores/git';
  import { instances } from '#lib/stores/instance';
  import { activateInstance } from '#lib/stores/project';
  import { toGitError } from '#lib/services/git-service';
  import type { Instance } from '#lib/types/instance';
  import { worktreeInUsePath } from '#lib/utils/git/git-error';

  let inUse: { branch: string; worktreePath: string; instance: Instance | null } | null = null;
  let dirty: string | null = null;
  let isStashing = false;

  /** Checks `branch` out; a failure the modals do not cover stays in the store's banner. */
  export async function checkout(branch: string): Promise<void> {
    try {
      await checkoutBranch(branch);
    } catch (e) {
      showModalOrKeepBanner(branch, e);
    }
  }

  /** Stashes what blocks the checkout, then retries it. */
  async function stashAndSwitch() {
    const target = dirty;
    if (!target) return;
    isStashing = true;
    try {
      await pushStash((t('git.dirtyWorktree.heading') as string), true, false);
      await checkoutBranch(target);
      dirty = null;
    } catch (e) {
      dirty = null;
      showModalOrKeepBanner(target, e);
    } finally {
      isStashing = false;
    }
  }

  function showModalOrKeepBanner(branch: string, error: unknown) {
    const err = toGitError(error);
    const path = worktreeInUsePath(err.raw);
    if (path) {
      clearGitError();
      inUse = { branch, worktreePath: path, instance: instanceAt(path) };
      return;
    }
    if (err.code === 'dirty_worktree') {
      clearGitError();
      dirty = branch;
    }
  }

  /** The instance owning a worktree, matched on its path as git printed it. */
  function instanceAt(path: string): Instance | null {
    const wanted = normalizePath(path);
    return $instances.find((i) => normalizePath(i.worktreePath) === wanted) ?? null;
  }

  function normalizePath(path: string): string {
    return path.replace(/\\/g, '/').replace(/\/+$/, '');
  }

  async function openInUseInstance(instance: Instance) {
    inUse = null;
    await activateInstance(instance.projectId, instance.id);
  }
</script>

{#if inUse}
  <BranchInUseModal
    branch={inUse.branch}
    worktreePath={inUse.worktreePath}
    instance={inUse.instance}
    on:close={() => (inUse = null)}
    on:open={(e) => openInUseInstance(e.detail)}
  />
{/if}

{#if dirty}
  <DirtyWorktreeModal
    branch={dirty}
    {isStashing}
    on:close={() => (dirty = null)}
    on:stash={stashAndSwitch}
  />
{/if}
