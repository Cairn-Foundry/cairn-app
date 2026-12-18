// Copyright (C) 2026 Benjamin Bonneton and the Cairn Foundry contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

import { describe, expect, it, vi } from "vitest";
import { buildNotePrompt } from "./note-prompt";

const daily = { title: "Daily", date: "2026-12-17" };

describe("buildNotePrompt", () => {
	it("frames one point with the group it was taken in", () => {
		expect(
			buildNotePrompt(
				[{ group: daily, item: { text: "Fix the watcher", detail: "" } }],
				"new",
			),
		).toBe(
			'Notes taken during "Daily" (2026-12-17): Fix the watcher. Work out what each point asks for and propose a plan before changing code.',
		);
	});

	it("numbers several points, folds details and names the ticket", () => {
		const prompt = buildNotePrompt(
			[
				{ group: daily, item: { text: "A", detail: "first\nsecond" } },
				{
					group: { title: "Archi", date: "" },
					item: { text: "B", detail: "" },
				},
			],
			"append",
			"CAIRN-12",
		);
		expect(prompt).toBe(
			'More context, from my notes taken during "Daily" (2026-12-17), "Archi": 1. A (first; second). 2. B. Related ticket: CAIRN-12. Take this into account in what you are doing.',
		);
	});

	it("speaks the language of the app", async () => {
		localStorage.setItem("cairn:locale", "fr");
		vi.resetModules();
		try {
			const { buildNotePrompt: inFrench } = await import("./note-prompt");
			expect(
				inFrench([{ group: daily, item: { text: "A", detail: "" } }], "new"),
			).toBe(
				'Notes prises pendant "Daily" (2026-12-17) : A. Identifie ce que demande chaque point et propose un plan avant de modifier le code.',
			);
		} finally {
			localStorage.removeItem("cairn:locale");
			vi.resetModules();
		}
	});

	it("is empty without points", () => {
		expect(buildNotePrompt([], "new")).toBe("");
	});
});
