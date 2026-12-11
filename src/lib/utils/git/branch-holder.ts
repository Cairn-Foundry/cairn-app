// Copyright (C) 2026 Benjamin Bonneton and the Cairn Foundry contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

import type { UnclaimedWorktree } from "#lib/services/instance-service";
import type { Instance } from "#lib/types/instance";

/**
 * What already holds a branch, when something does. An instance is somewhere to
 * go; a bare worktree is somewhere to adopt first.
 */
export type BranchHolder =
	| { kind: "instance"; path: string; instance: Instance }
	| { kind: "worktree"; path: string; instance: null };

/** Trailing slashes and Windows separators are noise when comparing two paths. */
export function normalizeWorktreePath(path: string): string {
	return path.replace(/\\/g, "/").replace(/\/+$/, "");
}

/**
 * The instance whose worktree sits at `path`, matched as git printed it. Used
 * on a checkout failure, where the path is all the error carries.
 */
export function instanceAtPath(
	path: string,
	instances: Instance[],
): Instance | null {
	const wanted = normalizeWorktreePath(path);
	return (
		instances.find((i) => normalizeWorktreePath(i.worktreePath) === wanted) ??
		null
	);
}

/**
 * Which worktree holds `branch`, so the UI can send the user there instead of
 * attempting a checkout git is going to refuse. Instances win over the bare
 * worktree list: a worktree Cairn knows about is one it can open. `selfPath` is
 * the worktree asking, which never counts as holding its own branch.
 */
export function findBranchHolder(
	branch: string,
	instances: Instance[],
	unclaimed: UnclaimedWorktree[],
	selfPath?: string,
): BranchHolder | null {
	if (!branch) return null;
	const self = selfPath ? normalizeWorktreePath(selfPath) : null;
	const owner = instances.find(
		(i) =>
			i.branch === branch && normalizeWorktreePath(i.worktreePath) !== self,
	);
	if (owner) {
		return { kind: "instance", path: owner.worktreePath, instance: owner };
	}
	const worktree = unclaimed.find(
		(w) => w.branch === branch && normalizeWorktreePath(w.path) !== self,
	);
	return worktree
		? { kind: "worktree", path: worktree.path, instance: null }
		: null;
}
