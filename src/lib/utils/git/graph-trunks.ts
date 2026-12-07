// Copyright (C) 2026 Benjamin Bonneton and the Cairn Foundry contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

import type { GitGraphCommit } from "#lib/services/git-service";

/**
 * The lane each trunk starts in, keyed by the hash of its tip. The only trunk
 * is the checked-out commit, kept in the first lane: main and develop take the
 * first free lane like any branch, so they leave no empty column above them
 * when they sit far down the history.
 */
export function trunkLanes(
	commits: readonly GitGraphCommit[],
): Map<string, number> {
	const head = commits.find((c) =>
		c.refs.some((r) => r === "HEAD" || r.startsWith("HEAD -> ")),
	);
	return head ? new Map([[head.hash, 0]]) : new Map();
}
