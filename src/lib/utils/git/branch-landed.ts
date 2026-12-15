// Copyright (C) 2026 Benjamin Bonneton and the Cairn Foundry contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

import type { MergeRequestState } from "#lib/types/integrations";

/**
 * Why nothing on a branch is still waiting to land in its base, when nothing
 * is. Null means there is.
 */
export type LandedReason = "marked" | "mergeRequest" | "contained";

export interface LandedInput {
	/** Empty when the base branch was not found; nothing can be concluded then. */
	baseRef: string;
	/** Commits the branch holds that the base does not. */
	aheadOfBase: number;
	mergeRequestState: MergeRequestState | null;
	/** The user said so, for a merge git left no trace of. */
	markedByHand: boolean;
}

/**
 * Whether the work already sits in the base, and on which grounds.
 *
 * A merge request reporting `merged` is the only trace a squash or a rebase
 * merge leaves: both rewrite the commits, so the branch still looks ahead of
 * the base afterwards. A branch holding no commit of its own is contained in
 * the base whatever happened to it - merged by a merge commit, or never given
 * any work. Either way a rebase would add nothing, so neither is a reason to
 * hold the branch back.
 */
export function landedReason(input: LandedInput): LandedReason | null {
	if (!input.baseRef) return null;
	if (input.markedByHand) return "marked";
	if (input.mergeRequestState === "merged") return "mergeRequest";
	return input.aheadOfBase === 0 ? "contained" : null;
}
