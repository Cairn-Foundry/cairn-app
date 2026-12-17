// Copyright (C) 2026 Benjamin Bonneton and the Cairn Foundry contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

import { render, screen } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { writable } from "svelte/store";
import { beforeEach, describe, expect, it, vi } from "vitest";

const gitState = writable({
	branches: ["main", "feature/x"],
	remoteBranches: ["origin/main", "origin/feature/x", "origin/gone"],
	remotes: [{ name: "origin", fetchUrl: "", pushUrl: "" }],
	currentBranch: "main",
});
const deleteBranch = vi.fn();
const deleteRemoteBranch = vi.fn();

vi.mock("#lib/stores/git", () => ({
	git: { subscribe: gitState.subscribe },
	deleteBranch: (...a: unknown[]) => deleteBranch(...a),
	deleteRemoteBranch: (...a: unknown[]) => deleteRemoteBranch(...a),
	refreshRemotes: vi.fn(),
}));
vi.mock("#lib/stores/instance", () => ({
	activeInstance: writable(null),
	instances: writable([]),
}));

const { default: DeleteBranchModal } = await import(
	"./DeleteBranchModal.svelte"
);

function mount(name: string) {
	const onClose = vi.fn();
	render(DeleteBranchModal, {
		props: { name },
		events: { close: () => onClose() },
	});
	return { onClose };
}

const deleteButton = () =>
	screen.getByRole("button", { name: "Delete" }) as HTMLButtonElement;

beforeEach(() => {
	deleteBranch.mockReset().mockResolvedValue(undefined);
	deleteRemoteBranch.mockReset().mockResolvedValue(undefined);
});

describe("DeleteBranchModal", () => {
	it("deletes a local branch, then closes", async () => {
		const { onClose } = mount("feature/x");
		await userEvent.click(deleteButton());
		expect(deleteBranch).toHaveBeenCalledWith("feature/x", { force: false });
		expect(deleteRemoteBranch).not.toHaveBeenCalled();
		expect(onClose).toHaveBeenCalled();
	});

	it("deletes a remote-only ref on its remote", async () => {
		mount("origin/gone");
		expect(screen.getByText("gone")).toBeTruthy();
		await userEvent.click(deleteButton());
		expect(deleteBranch).not.toHaveBeenCalled();
		expect(deleteRemoteBranch).toHaveBeenCalledWith("gone", "origin");
	});

	it("keeps the checked-out branch's local copy", () => {
		mount("main");
		expect(screen.getByText(/checked out here/)).toBeTruthy();
		expect(deleteButton().disabled).toBe(true);
	});

	it("stays open with the hint when the branch is not merged", async () => {
		deleteBranch.mockRejectedValue({ code: "branch_not_merged", raw: "" });
		const { onClose } = mount("feature/x");
		await userEvent.click(deleteButton());
		expect(onClose).not.toHaveBeenCalled();
		expect(document.querySelector(".db-error.is-hint")).toBeTruthy();
	});
});
