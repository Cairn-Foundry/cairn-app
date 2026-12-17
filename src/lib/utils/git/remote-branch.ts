// Copyright (C) 2026 Benjamin Bonneton and the Cairn Foundry contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

/** Splits `origin/feature/x` on the remote it belongs to; remote names may hold a slash too. */
export function splitRemoteBranch(
	ref: string,
	remoteNames: string[],
): { remote: string; branch: string } {
	const known = remoteNames
		.filter((name) => ref.startsWith(`${name}/`))
		.sort((a, b) => b.length - a.length)[0];
	const remote = known ?? ref.slice(0, Math.max(ref.indexOf("/"), 0));
	return { remote, branch: ref.slice(remote.length + 1) };
}
