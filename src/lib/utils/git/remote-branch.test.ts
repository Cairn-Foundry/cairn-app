// Copyright (C) 2026 Benjamin Bonneton and the Cairn Foundry contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

import { describe, expect, it } from "vitest";
import { splitRemoteBranch } from "./remote-branch";

describe("splitRemoteBranch", () => {
	it("splits on a known remote", () => {
		expect(splitRemoteBranch("origin/feature/x", ["origin"])).toEqual({
			remote: "origin",
			branch: "feature/x",
		});
	});

	it("prefers the longest remote name holding a slash", () => {
		expect(splitRemoteBranch("team/fork/main", ["team", "team/fork"])).toEqual({
			remote: "team/fork",
			branch: "main",
		});
	});

	it("falls back to the first slash when no remote is known", () => {
		expect(splitRemoteBranch("upstream/dev", [])).toEqual({
			remote: "upstream",
			branch: "dev",
		});
	});
});
