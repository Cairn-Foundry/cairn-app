// Copyright (C) 2026 Benjamin Bonneton and the Cairn Foundry contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

/** A branch the graph can show or hide, under the full ref name git excludes it by. */
export interface FilterBranch {
	ref: string;
	name: string;
}

/** Local and remote branches as refs, leaving out the `origin/HEAD` aliases. */
export function filterBranches(
	local: readonly string[],
	remote: readonly string[],
): { local: FilterBranch[]; remote: FilterBranch[] } {
	return {
		local: local.map((name) => ({ ref: `refs/heads/${name}`, name })),
		remote: remote
			.filter((name) => !name.endsWith("/HEAD"))
			.map((name) => ({ ref: `refs/remotes/${name}`, name })),
	};
}

/** Hides `refs` when `hide`, shows them otherwise, keeping the list free of duplicates. */
export function setHidden(
	hidden: readonly string[],
	refs: readonly string[],
	hide: boolean,
): string[] {
	const rest = hidden.filter((r) => !refs.includes(r));
	return hide ? [...rest, ...refs] : rest;
}

/** Hidden refs that still name a branch: a deleted one is not worth counting. */
export function countHidden(
	hidden: readonly string[],
	branches: readonly FilterBranch[],
): number {
	const known = new Set(branches.map((b) => b.ref));
	return hidden.filter((r) => known.has(r)).length;
}
