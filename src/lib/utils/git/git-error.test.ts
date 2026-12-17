// Copyright (C) 2026 Benjamin Bonneton and the Cairn Foundry contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

import { describe, expect, it } from "vitest";
import { toGitError } from "#lib/services/git-service";
import { describeGitError, gitErrorText, worktreeInUsePath } from "./git-error";

describe("toGitError", () => {
	it("passes a classified error through untouched", () => {
		const error = { code: "auth_failed" as const, raw: "denied" };
		expect(toGitError(error)).toBe(error);
	});

	it("wraps anything else as unknown while keeping its text", () => {
		expect(toGitError("boom")).toEqual({ code: "unknown", raw: "boom" });
	});
});

describe("describeGitError", () => {
	it("translates a known code and keeps the raw output", () => {
		const described = describeGitError({
			code: "no_remote",
			raw: "fatal: No configured push destination.",
		});
		expect(described.title).toBe("No remote configured");
		expect(described.hint).not.toBe("");
		expect(described.raw).toBe("fatal: No configured push destination.");
	});

	it("exposes the recovery action of the codes that have one", () => {
		expect(describeGitError({ code: "no_upstream", raw: "" }).action).toBe(
			"setUpstream",
		);
		expect(describeGitError({ code: "non_fast_forward", raw: "" }).action).toBe(
			"pullThenPush",
		);
		expect(describeGitError({ code: "lock_exists", raw: "" }).action).toBe(
			"removeLock",
		);
		expect(
			describeGitError({ code: "auth_failed", raw: "" }).action,
		).toBeNull();
	});

	it("falls back to the unknown message for an unmapped code", () => {
		const described = describeGitError({
			code: "brand_new_code" as never,
			raw: "fatal: whatever",
		});
		expect(described.title).toBe("Git operation failed");
		expect(described.raw).toBe("fatal: whatever");
	});
});

describe("worktreeInUsePath", () => {
	it("pulls the worktree path out of the git message", () => {
		expect(
			worktreeInUsePath(
				"fatal: 'feat/PORE-3078/x' is already used by worktree at '/home/u/.cairn/worktrees/feat-x'",
			),
		).toBe("/home/u/.cairn/worktrees/feat-x");
	});

	it("reads the wording git2 uses as well", () => {
		expect(
			worktreeInUsePath("fatal: 'main' is already checked out at '/repo/wt'"),
		).toBe("/repo/wt");
	});

	it("returns null when the message is about something else", () => {
		expect(worktreeInUsePath("fatal: branch 'x' already exists")).toBeNull();
	});
});

describe("gitErrorText", () => {
	it("shows the translated title of a classified error", () => {
		expect(
			gitErrorText({
				code: "tag_exists",
				raw: "fatal: tag 'v1' already exists",
			}),
		).toBe("Tag already exists");
	});

	it("shows git's own output when the error is unclassified", () => {
		expect(gitErrorText({ code: "unknown", raw: "fatal: odd\n" })).toBe(
			"fatal: odd",
		);
		expect(gitErrorText({ code: "from_the_future", raw: "fatal: new" })).toBe(
			"fatal: new",
		);
	});

	it("never renders an object as [object Object]", () => {
		expect(gitErrorText("plain")).toBe("plain");
		expect(gitErrorText(new Error("boom"))).toBe("boom");
		expect(gitErrorText({ message: "from tauri" })).toBe("from tauri");
	});
});
