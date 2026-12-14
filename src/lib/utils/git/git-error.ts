// Copyright (C) 2026 Benjamin Bonneton and the Cairn Foundry contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

import { type TranslationKey, t } from "#lib/i18n";
import {
	type GitError,
	type GitErrorCode,
	isGitError,
	isKnownGitErrorCode,
} from "#lib/services/git-service";
import { errorMessage } from "#lib/utils/error-message";

/** A one-click recovery the banner can offer for a given error code. */
export type GitErrorAction = "setUpstream" | "pullThenPush" | "removeLock";

/** A git error as the banner renders it. */
export type DescribedGitError = {
	title: string;
	hint: string;
	raw: string;
	action: GitErrorAction | null;
};

const ACTIONS: Partial<Record<GitErrorCode, GitErrorAction>> = {
	no_upstream: "setUpstream",
	non_fast_forward: "pullThenPush",
	lock_exists: "removeLock",
};

/**
 * Turns a classified git error into what the UI renders: a translated title, an
 * actionable hint, the raw git output, and the recovery action available for
 * that code, if any. A code with no translation falls back to `unknown` so a
 * newly added Rust code can never render an empty banner.
 */
export function describeGitError(error: GitError): DescribedGitError {
	const code = isKnownGitErrorCode(error.code) ? error.code : "unknown";
	return {
		title: t(`git.errors.codes.${code}.title` as TranslationKey) as string,
		hint: t(`git.errors.codes.${code}.hint` as TranslationKey) as string,
		raw: error.raw,
		action: ACTIONS[code] ?? null,
	};
}

/**
 * One line for a dialog that failed on a git write: the translated title of a
 * classified error, git's own output when it fell back to `unknown`.
 */
export function gitErrorText(error: unknown): string {
	if (!isGitError(error)) return errorMessage(error);
	const described = describeGitError(error);
	if (isKnownGitErrorCode(error.code) && error.code !== "unknown") {
		return described.title;
	}
	return described.raw.trim() || described.title;
}

/**
 * Path of the worktree holding the branch, from the git message behind a
 * `branch_in_use` failure. git quotes it, and both wordings ("is already used
 * by worktree at", "is already checked out at") end with the same path.
 */
export function worktreeInUsePath(raw: string): string | null {
	const match = raw.match(
		/(?:is already used by worktree at|is already checked out at)\s+'([^']+)'/,
	);
	return match ? match[1] : null;
}
