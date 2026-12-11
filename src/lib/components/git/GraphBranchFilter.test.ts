// Copyright (C) 2026 Benjamin Bonneton and the Cairn Foundry contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

import { render } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import GraphBranchFilter from "./GraphBranchFilter.svelte";

function mount(props: Record<string, unknown> = {}) {
	const change = vi.fn();
	const result = render(GraphBranchFilter, {
		props: {
			localBranches: ["main", "feat/x"],
			remoteBranches: ["origin/HEAD", "origin/main", "origin/old"],
			currentBranch: "main",
			hidden: [],
			...props,
		},
		events: { change: (e: CustomEvent) => change(e.detail) },
	});
	return { ...result, change };
}

const open = () =>
	userEvent.click(document.querySelector(".branch-filter-btn") as HTMLElement);
const item = (name: string) =>
	Array.from(
		document.querySelectorAll<HTMLLabelElement>(".branch-filter-item"),
	).find((l) => l.textContent?.trim() === name);
const box = (name: string) =>
	item(name)?.querySelector("input") as HTMLInputElement;

describe("GraphBranchFilter", () => {
	it("lists every branch shown, without origin/HEAD", async () => {
		mount();
		await open();
		const names = Array.from(
			document.querySelectorAll(".branch-filter-item"),
		).map((l) => l.textContent?.trim());
		expect(names).toEqual(["main", "feat/x", "origin/main", "origin/old"]);
		expect(names.every((n) => box(n as string).checked)).toBe(true);
	});

	it("hides a branch under its full ref name", async () => {
		const { change } = mount();
		await open();
		await userEvent.click(box("origin/old"));
		expect(change).toHaveBeenCalledWith(["refs/remotes/origin/old"]);
	});

	it("shows a hidden branch back", async () => {
		const { change } = mount({ hidden: ["refs/heads/feat/x"] });
		await open();
		expect(box("feat/x").checked).toBe(false);
		await userEvent.click(box("feat/x"));
		expect(change).toHaveBeenCalledWith([]);
	});

	/** The graph always follows HEAD, so its branch cannot be taken out. */
	it("keeps the checked-out branch shown", async () => {
		mount();
		await open();
		expect(box("main").checked).toBe(true);
		expect(box("main").disabled).toBe(true);
	});

	it("hides a whole group at once, except the checked-out branch", async () => {
		const { change } = mount();
		await open();
		const local = document.querySelector(
			".branch-filter-group input",
		) as HTMLInputElement;
		await userEvent.click(local);
		expect(change).toHaveBeenCalledWith(["refs/heads/feat/x"]);
	});

	it("counts the hidden branches that still exist, and shows them all back", async () => {
		const { change } = mount({
			hidden: ["refs/remotes/origin/old", "refs/heads/gone"],
		});
		expect(document.querySelector(".branch-filter-count")?.textContent).toBe(
			"1 hidden",
		);
		await open();
		await userEvent.click(
			document.querySelector(".branch-filter-all") as HTMLElement,
		);
		expect(change).toHaveBeenCalledWith([]);
	});

	it("filters the list by name", async () => {
		mount();
		await open();
		await userEvent.type(
			document.querySelector(".branch-filter-search input") as HTMLElement,
			"old",
		);
		const names = Array.from(
			document.querySelectorAll(".branch-filter-item"),
		).map((l) => l.textContent?.trim());
		expect(names).toEqual(["origin/old"]);
	});
});
