// Copyright (C) 2026 Benjamin Bonneton and the Cairn Foundry contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

import { describe, expect, it } from "vitest";
import type { GitGraphCommit } from "#lib/services/git-service";
import { trunkLanes } from "./graph-trunks";

function commit(hash: string, refs: string[] = []): GitGraphCommit {
	return {
		hash,
		shortHash: hash,
		message: hash,
		author: "",
		authorEmail: "",
		date: "",
		committer: "",
		committerDate: "",
		parents: [],
		refs,
	};
}

describe("trunkLanes", () => {
	it("gives the checked-out branch the first lane, and nothing to main or develop", () => {
		const lanes = trunkLanes([
			commit("m", ["main", "origin/develop"]),
			commit("f", ["HEAD -> feature"]),
		]);
		expect([...lanes]).toEqual([["f", 0]]);
	});

	it("gives a detached HEAD the first lane", () => {
		expect([...trunkLanes([commit("h", ["HEAD"])])]).toEqual([["h", 0]]);
	});

	it("reserves nothing when the checked-out commit is not loaded", () => {
		expect(trunkLanes([commit("m", ["main"])]).size).toBe(0);
	});
});
