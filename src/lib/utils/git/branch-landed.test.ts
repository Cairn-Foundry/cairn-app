// Copyright (C) 2026 Benjamin Bonneton and the Cairn Foundry contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

import { describe, expect, it } from "vitest";
import { type LandedInput, landedReason } from "./branch-landed";

function input(over: Partial<LandedInput> = {}): LandedInput {
	return {
		baseRef: "origin/main",
		aheadOfBase: 3,
		mergeRequestState: null,
		markedByHand: false,
		...over,
	};
}

describe("landedReason", () => {
	it("reports a branch still carrying commits of its own as not landed", () => {
		expect(landedReason(input())).toBeNull();
	});

	it("reads a merged merge request, which a squash leaves as the only trace", () => {
		expect(
			landedReason(input({ mergeRequestState: "merged", aheadOfBase: 3 })),
		).toBe("mergeRequest");
	});

	it("ignores a merge request that is open or closed", () => {
		expect(landedReason(input({ mergeRequestState: "open" }))).toBeNull();
		expect(landedReason(input({ mergeRequestState: "closed" }))).toBeNull();
	});

	it("reports a branch the base already contains", () => {
		expect(landedReason(input({ aheadOfBase: 0 }))).toBe("contained");
	});

	it("takes the user's word when git kept no trace of the merge", () => {
		expect(landedReason(input({ markedByHand: true }))).toBe("marked");
	});

	/** Without a base to compare against, nothing can be concluded either way. */
	it("concludes nothing when the base branch was not found", () => {
		expect(landedReason(input({ baseRef: "", aheadOfBase: 0 }))).toBeNull();
		expect(landedReason(input({ baseRef: "", markedByHand: true }))).toBeNull();
		expect(
			landedReason(input({ baseRef: "", mergeRequestState: "merged" })),
		).toBeNull();
	});

	/** The strongest ground first, so the wording matches what Cairn knows. */
	it("prefers the user's word, then the merge request, then the commits", () => {
		expect(
			landedReason(
				input({
					markedByHand: true,
					mergeRequestState: "merged",
					aheadOfBase: 0,
				}),
			),
		).toBe("marked");
		expect(
			landedReason(input({ mergeRequestState: "merged", aheadOfBase: 0 })),
		).toBe("mergeRequest");
	});
});
