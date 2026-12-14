// Copyright (C) 2026 Benjamin Bonneton and the Cairn Foundry contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

import { describe, expect, it } from "vitest";
import type { Instance } from "#lib/types/instance";
import {
	findBranchHolder,
	instanceAtPath,
	normalizeWorktreePath,
} from "./branch-holder";

function instance(over: Partial<Instance>): Instance {
	return {
		id: "i1",
		projectId: "p1",
		ticket: { id: "T-1", title: "Work" },
		branch: "feat/a",
		worktreePath: "/wt/a",
		status: "idle",
		createdAt: 0,
		baseBranch: "main",
		...over,
	};
}

describe("normalizeWorktreePath", () => {
	it("drops trailing slashes and squares Windows separators", () => {
		expect(normalizeWorktreePath("C:\\wt\\a\\")).toBe("C:/wt/a");
		expect(normalizeWorktreePath("/wt/a///")).toBe("/wt/a");
		expect(normalizeWorktreePath("/wt/a")).toBe("/wt/a");
	});
});

describe("instanceAtPath", () => {
	it("matches an instance on its worktree path", () => {
		const i = instance({});
		expect(instanceAtPath("/wt/a/", [i])).toBe(i);
	});

	it("answers null when no instance sits there", () => {
		expect(instanceAtPath("/wt/b", [instance({})])).toBeNull();
	});
});

describe("findBranchHolder", () => {
	it("reports the instance holding the branch", () => {
		const i = instance({ branch: "feat/a" });
		const holder = findBranchHolder("feat/a", [i], []);
		expect(holder).toEqual({ kind: "instance", path: "/wt/a", instance: i });
	});

	it("falls back to a worktree no instance claims", () => {
		const holder = findBranchHolder(
			"feat/b",
			[],
			[{ path: "/wt/b", branch: "feat/b" }],
		);
		expect(holder).toEqual({ kind: "worktree", path: "/wt/b", instance: null });
	});

	it("prefers the instance when both lists carry the branch", () => {
		const i = instance({ branch: "feat/a" });
		const holder = findBranchHolder(
			"feat/a",
			[i],
			[{ path: "/wt/a", branch: "feat/a" }],
		);
		expect(holder?.kind).toBe("instance");
	});

	it("never reports the asking worktree as holding its own branch", () => {
		const i = instance({ branch: "feat/a", worktreePath: "/wt/a" });
		expect(findBranchHolder("feat/a", [i], [], "/wt/a/")).toBeNull();
		expect(
			findBranchHolder(
				"feat/b",
				[],
				[{ path: "/wt/b", branch: "feat/b" }],
				"/wt/b",
			),
		).toBeNull();
	});

	it("still reports another worktree when a self path is given", () => {
		const i = instance({ branch: "feat/a", worktreePath: "/wt/a" });
		expect(findBranchHolder("feat/a", [i], [], "/repo")?.kind).toBe("instance");
	});

	it("answers null for a branch nobody holds, and for no branch at all", () => {
		expect(findBranchHolder("feat/z", [instance({})], [])).toBeNull();
		expect(findBranchHolder("", [instance({ branch: "" })], [])).toBeNull();
	});

	it("ignores a detached worktree, which carries no branch", () => {
		expect(
			findBranchHolder("feat/a", [], [{ path: "/wt/d", branch: null }]),
		).toBeNull();
	});
});
