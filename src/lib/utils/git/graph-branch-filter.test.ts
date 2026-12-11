// Copyright (C) 2026 Benjamin Bonneton and the Cairn Foundry contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

import { describe, expect, it } from "vitest";
import { countHidden, filterBranches, setHidden } from "./graph-branch-filter";

describe("filterBranches", () => {
	it("names local and remote branches by their full ref, without origin/HEAD", () => {
		const { local, remote } = filterBranches(
			["main", "feat/x"],
			["origin/HEAD", "origin/main"],
		);
		expect(local).toEqual([
			{ ref: "refs/heads/main", name: "main" },
			{ ref: "refs/heads/feat/x", name: "feat/x" },
		]);
		expect(remote).toEqual([
			{ ref: "refs/remotes/origin/main", name: "origin/main" },
		]);
	});
});

describe("setHidden", () => {
	it("hides refs once, and shows them back", () => {
		const hidden = setHidden(
			["refs/heads/a"],
			["refs/heads/a", "refs/heads/b"],
			true,
		);
		expect(hidden).toEqual(["refs/heads/a", "refs/heads/b"]);
		expect(setHidden(hidden, ["refs/heads/a"], false)).toEqual([
			"refs/heads/b",
		]);
	});
});

describe("countHidden", () => {
	it("does not count a hidden branch that no longer exists", () => {
		const { local } = filterBranches(["main"], []);
		expect(countHidden(["refs/heads/main", "refs/heads/gone"], local)).toBe(1);
	});
});
