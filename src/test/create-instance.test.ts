// Copyright (C) 2026 Benjamin Bonneton and the Cairn Foundry contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

import { render } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { tick } from "svelte";
import { writable } from "svelte/store";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { Instance } from "#lib/types/instance";
import type { Ticket } from "#lib/types/integrations";

const spawnInstance = vi.fn<(...a: unknown[]) => unknown>();
const adoptWorktree = vi.fn<(...a: unknown[]) => unknown>();
const instancesStore = writable<Instance[]>([]);
vi.mock("#lib/stores/instance", async (importOriginal) => ({
	...(await importOriginal<Record<string, unknown>>()),
	instances: { subscribe: instancesStore.subscribe },
	spawnInstance: (...a: unknown[]) => spawnInstance(...a),
	adoptWorktree: (...a: unknown[]) => adoptWorktree(...a),
}));

const listBranchesDetailed = vi.fn<(...a: unknown[]) => unknown>();
const activateInstance = vi.fn();
vi.mock("#lib/stores/project", async (importOriginal) => ({
	...(await importOriginal<Record<string, unknown>>()),
	activateInstance: (...a: unknown[]) => activateInstance(...a),
}));

const listUnclaimedWorktrees = vi.fn<(...a: unknown[]) => unknown>();
const suggestBaseBranches = vi.fn<(...a: unknown[]) => unknown>();
vi.mock("#lib/services/instance-service", async (importOriginal) => ({
	...(await importOriginal<Record<string, unknown>>()),
	listBranchesDetailed: (...a: unknown[]) => listBranchesDetailed(...a),
	listUnclaimedWorktrees: (...a: unknown[]) => listUnclaimedWorktrees(...a),
	suggestBaseBranches: (...a: unknown[]) => suggestBaseBranches(...a),
}));

const gitFetch = vi.fn<(...a: unknown[]) => unknown>();
vi.mock("#lib/services/git-service", async (importOriginal) => ({
	...(await importOriginal<Record<string, unknown>>()),
	fetch: (...a: unknown[]) => gitFetch(...a),
}));

const capabilitiesOf = vi.fn<(...a: unknown[]) => unknown>();
const loadProjectIntegrations = vi.fn<(...a: unknown[]) => unknown>();
const projectBindings = writable<Record<string, unknown>>({
	tracker: null,
	autoTransition: {},
});
vi.mock("#lib/stores/integrations", async (importOriginal) => ({
	...(await importOriginal<Record<string, unknown>>()),
	capabilitiesOf: (...a: unknown[]) => capabilitiesOf(...a),
	loadProjectIntegrations: (...a: unknown[]) => loadProjectIntegrations(...a),
	projectBindings: { subscribe: projectBindings.subscribe },
}));

const ticketSearch = writable({
	query: { scope: "assigned", text: "", page: 1 },
	results: [] as Ticket[],
	hasMore: false,
	isSearching: false,
	error: null as { message: string } | null,
});
const searchTickets = vi.fn<(...a: unknown[]) => unknown>();
const resolveTicketInput = vi.fn<(...a: unknown[]) => unknown>();
const setTicket = vi.fn<(...a: unknown[]) => unknown>();
const transitionTicketToStatus = vi.fn<(...a: unknown[]) => unknown>();
const resetTicketSearch = vi.fn<(...a: unknown[]) => unknown>();
vi.mock("#lib/stores/tracker", async (importOriginal) => ({
	...(await importOriginal<Record<string, unknown>>()),
	ticketSearch: { subscribe: ticketSearch.subscribe },
	searchTickets: (...a: unknown[]) => searchTickets(...a),
	resolveTicketInput: (...a: unknown[]) => resolveTicketInput(...a),
	setTicket: (...a: unknown[]) => setTicket(...a),
	transitionTicketToStatus: (...a: unknown[]) => transitionTicketToStatus(...a),
	resetTicketSearch: (...a: unknown[]) => resetTicketSearch(...a),
}));

const settingsState = writable<Record<string, unknown>>({});
vi.mock("#lib/stores/settings", async (importOriginal) => ({
	...(await importOriginal<Record<string, unknown>>()),
	settings: { subscribe: settingsState.subscribe },
}));

const runOneShotShaped = vi.fn<(...a: unknown[]) => unknown>();
vi.mock("#lib/services/ai-assist-service", async (importOriginal) => ({
	...(await importOriginal<Record<string, unknown>>()),
	runOneShotShaped: (...a: unknown[]) => runOneShotShaped(...a),
}));

const assistInstalled = writable(true);
vi.mock("#lib/stores/cli-providers", async (importOriginal) => ({
	...(await importOriginal<Record<string, unknown>>()),
	isAssistCliInstalled: {
		subscribe: (run: (v: (id: string) => boolean) => void) =>
			assistInstalled.subscribe((yes) => run(() => yes)),
	},
	loadCliProviders: vi.fn(),
}));

const { projects, activeProjectId } = await import("#lib/stores/project");
const { project, instance } = await import("./fixtures");
const { default: CreateInstance } = await import(
	"#lib/components/CreateInstance.svelte"
);

function ticket(overrides: Partial<Ticket> = {}): Ticket {
	return {
		id: "1",
		key: "CAIRN-42",
		title: "Fix the parser",
		description: "",
		status: "To do",
		statusCategory: "todo",
		kind: "bug",
		labels: [],
		assignees: [],
		url: "https://tracker/CAIRN-42",
		updatedAt: "2026-01-01T00:00:00Z",
		...overrides,
	} as Ticket;
}

function mount(props: Record<string, unknown> = {}) {
	const onCreate = vi.fn();
	const onClose = vi.fn();
	const onOpen = vi.fn();
	render(CreateInstance, {
		props: { initialBranch: "", ...props },
		events: {
			create: (e: CustomEvent) => onCreate(e.detail),
			close: () => onClose(),
			open: (e: CustomEvent) => onOpen(e.detail),
		},
	});
	return { onCreate, onClose, onOpen };
}

/** Rows carry a badge beside the name, so they are found by the name alone. */
const branchItem = (name: string) =>
	branchItems().find(
		(b) => b.querySelector(".branch-name")?.textContent?.trim() === name,
	) as HTMLButtonElement;

const primary = () =>
	document.querySelector(".modal-foot .btn.primary") as HTMLButtonElement;
const backButton = () =>
	document.querySelector(".modal-foot .btn.ghost") as HTMLButtonElement;
const field = (id: string) =>
	document.getElementById(id) as HTMLInputElement | null;
const stepLabel = () =>
	document.querySelector(".step-count")?.textContent ?? "";
const modeCards = () =>
	Array.from(document.querySelectorAll<HTMLElement>(".mode-card"));
const branchItems = () =>
	Array.from(document.querySelectorAll<HTMLElement>(".branch-item"));
const branchNames = () =>
	branchItems().map((b) =>
		b.querySelector(".branch-name")?.textContent?.trim(),
	);
const ticketItems = () =>
	Array.from(document.querySelectorAll<HTMLElement>(".ticket-item"));
const tabs = () =>
	Array.from(document.querySelectorAll<HTMLElement>(".ticket-tab"));
const fieldError = () =>
	document.querySelector(".field-error")?.textContent ?? "";
const branchSearch = () =>
	document.querySelector(".branch-search") as HTMLInputElement;
const aiNameButton = () =>
	document.querySelector(
		".branch-name-row .ai-btn",
	) as HTMLButtonElement | null;

async function settle() {
	for (let i = 0; i < 8; i++) await tick();
}

async function fill(input: HTMLInputElement, value: string) {
	await userEvent.clear(input);
	await userEvent.type(input, value);
}

/**
 * The wizard opens on the mode step: what it is about to do comes before what
 * the work is called, so a test that wants the ticket walks one step in.
 */
async function toModeStep() {
	await settle();
}

/** Accepts the default mode, then fills the ticket the branch is named after. */
async function toBranchStep() {
	await userEvent.click(primary());
	await settle();
	await fill(field("ticket-id") as HTMLInputElement, "CAIRN-42");
	await fill(field("ticket-title") as HTMLInputElement, "Fix the parser");
	await userEvent.click(primary());
	await settle();
}

/** Mounts and stops on the ticket step, the way accepting the default mode does. */
async function mountOnTicket(props: Record<string, unknown> = {}) {
	const handles = mount(props);
	await settle();
	await userEvent.click(primary());
	await settle();
	return handles;
}

beforeEach(() => {
	vi.stubGlobal("requestAnimationFrame", (fn: FrameRequestCallback) => {
		fn(0);
		return 0;
	});
	spawnInstance.mockReset().mockResolvedValue({ id: "new-i", projectId: "p1" });
	adoptWorktree.mockReset().mockResolvedValue({ id: "new-i", projectId: "p1" });
	listUnclaimedWorktrees.mockReset().mockResolvedValue([
		{
			path: "/home/someone/elsewhere",
			branch: "fix/PORE-3243-mikrotik-casing",
		},
		{ path: "/home/someone/detached", branch: null },
	]);
	activateInstance.mockReset();
	suggestBaseBranches.mockReset().mockResolvedValue([]);
	listBranchesDetailed
		.mockReset()
		.mockResolvedValue({ local: ["main", "develop"], remote: ["origin/main"] });
	gitFetch.mockReset().mockResolvedValue(undefined);
	capabilitiesOf.mockReset().mockReturnValue({ tracker: null });
	loadProjectIntegrations.mockReset().mockResolvedValue(undefined);
	searchTickets.mockReset().mockResolvedValue(undefined);
	resolveTicketInput.mockReset().mockResolvedValue(null);
	setTicket.mockReset();
	transitionTicketToStatus.mockReset().mockResolvedValue(undefined);
	resetTicketSearch.mockReset();
	projectBindings.set({ tracker: null, autoTransition: {} });
	ticketSearch.set({
		query: { scope: "assigned", text: "", page: 1 },
		results: [],
		hasMore: false,
		isSearching: false,
		error: null,
	});
	instancesStore.set([]);
	projects.set([project("p1", { path: "/repo" })]);
	activeProjectId.set("p1");
	settingsState.set({ branchTemplate: "feat/{{slug}}" });
	runOneShotShaped.mockReset();
	assistInstalled.set(true);
});

describe("CreateInstance", () => {
	describe("the ticket step", () => {
		it("needs both an id and a title before going on", async () => {
			await mountOnTicket();
			expect(primary().disabled).toBe(true);
			await fill(field("ticket-id") as HTMLInputElement, "CAIRN-42");
			expect(primary().disabled).toBe(true);
			await fill(field("ticket-title") as HTMLInputElement, "Fix it");
			expect(primary().disabled).toBe(false);
		});

		it("refuses an id of spaces only", async () => {
			await mountOnTicket();
			await fill(field("ticket-id") as HTMLInputElement, "   ");
			await fill(field("ticket-title") as HTMLInputElement, "Fix it");
			expect(primary().disabled).toBe(true);
		});

		/** Without a tracker there is nothing to pick a ticket from. */
		it("offers no ticket picker without a tracker", async () => {
			await mountOnTicket();
			expect(tabs()).toHaveLength(0);
		});

		it("offers the picker when a tracker is bound", async () => {
			capabilitiesOf.mockReturnValue({ tracker: { kind: "jira" } });
			await mountOnTicket();
			expect(tabs()).toHaveLength(2);
			expect(searchTickets).toHaveBeenCalledWith(
				"p1",
				expect.objectContaining({ page: 1 }),
			);
		});
	});

	describe("picking a ticket", () => {
		beforeEach(() => {
			capabilitiesOf.mockReturnValue({ tracker: { kind: "jira" } });
			ticketSearch.update((s) => ({ ...s, results: [ticket()] }));
		});

		it("fills the ticket in from the one that was picked", async () => {
			await mountOnTicket();
			await userEvent.click(ticketItems()[0]);
			await settle();
			expect(
				document.querySelector(".selected-ticket .ticket-key")?.textContent,
			).toBe("CAIRN-42");
			expect(primary().disabled).toBe(false);
		});

		it("clears the ticket on request", async () => {
			await mountOnTicket();
			await userEvent.click(ticketItems()[0]);
			await settle();
			await userEvent.click(
				document.querySelector(".selected-ticket .btn.ghost") as HTMLElement,
			);
			await settle();
			expect(document.querySelector(".selected-ticket")).toBeNull();
			expect(primary().disabled).toBe(true);
		});

		/** A ticket already used by an instance is not offered again. */
		it("hides a ticket another instance already uses", async () => {
			instancesStore.set([
				instance("i1", "p1", {
					ticket: { id: "1", title: "Fix the parser", key: "CAIRN-42" },
				}),
			]);
			await mountOnTicket();
			expect(ticketItems()).toHaveLength(0);
		});

		it("lists the tickets already taken in their own tab", async () => {
			instancesStore.set([
				instance("i1", "p1", {
					ticket: { id: "1", title: "Fix the parser", key: "CAIRN-42" },
				}),
			]);
			await mountOnTicket();
			await userEvent.click(
				document.querySelector(".assigned-toggle") as HTMLElement,
			);
			await settle();
			expect(ticketItems()).toHaveLength(1);
		});

		/** The same ticket on two instances is still one row. */
		it("lists a repeated ticket once", async () => {
			instancesStore.set([
				instance("i1", "p1", {
					ticket: { id: "1", title: "Fix the parser", key: "CAIRN-42" },
				}),
				instance("i2", "p1", {
					ticket: { id: "1", title: "Fix the parser", key: "CAIRN-42" },
				}),
			]);
			await mountOnTicket();
			await userEvent.click(
				document.querySelector(".assigned-toggle") as HTMLElement,
			);
			await settle();
			expect(ticketItems()).toHaveLength(1);
		});

		it("searches the scope that was chosen", async () => {
			await mountOnTicket();
			searchTickets.mockClear();
			await userEvent.click(
				Array.from(document.querySelectorAll<HTMLElement>(".ticket-scope"))[2],
			);
			await settle();
			expect(searchTickets.mock.calls[0][1]).toMatchObject({ scope: "all" });
		});

		/** A pasted reference is resolved rather than searched for. */
		it("resolves a pasted ticket reference", async () => {
			resolveTicketInput.mockResolvedValue(ticket({ key: "CAIRN-9" }));
			await mountOnTicket();
			const input = branchSearch();
			input.focus();
			await userEvent.paste("CAIRN-9");
			input.dispatchEvent(new Event("change", { bubbles: true }));
			await settle();
			expect(resolveTicketInput).toHaveBeenCalledWith("p1", "CAIRN-9");
		});

		it("shows what the tracker refused", async () => {
			ticketSearch.update((s) => ({
				...s,
				results: [],
				error: { message: "token expired" },
			}));
			await mountOnTicket();
			expect(document.body.textContent).toContain("token expired");
		});

		/** Switching back to the manual tab drops the ticket that was picked. */
		it("drops the picked ticket when switching to manual", async () => {
			await mountOnTicket();
			await userEvent.click(ticketItems()[0]);
			await settle();
			await userEvent.click(tabs()[1]);
			await settle();
			expect((field("ticket-id") as HTMLInputElement).value).toBe("");
		});
	});

	describe("the branches", () => {
		it("loads the branches of the repository", async () => {
			mount();
			await settle();
			expect(listBranchesDetailed).toHaveBeenCalledWith("/repo");
		});

		it("fetches before listing them", async () => {
			mount();
			await settle();
			expect(gitFetch).toHaveBeenCalledWith("/repo");
		});

		/** A repository without git offers neither mode. */
		it("refuses to go on when the folder is not a repository", async () => {
			listBranchesDetailed.mockRejectedValue(new Error("not a repo"));
			mount();
			await settle();
			await toModeStep();
			expect(primary().disabled).toBe(true);
		});

		it("picks main as the base branch when it exists", async () => {
			mount();
			await settle();
			await toBranchStep();
			expect(
				branchItems().find((b) => b.classList.contains("active"))?.textContent,
			).toContain("main");
		});

		it("falls back to master when there is no main", async () => {
			listBranchesDetailed.mockResolvedValue({
				local: ["master", "dev"],
				remote: [],
			});
			mount();
			await settle();
			await toBranchStep();
			expect(
				branchItems().find((b) => b.classList.contains("active"))?.textContent,
			).toContain("master");
		});

		it("falls back to the first branch when there is neither", async () => {
			listBranchesDetailed.mockResolvedValue({
				local: ["trunk", "dev"],
				remote: [],
			});
			mount();
			await settle();
			await toBranchStep();
			expect(
				branchItems().find((b) => b.classList.contains("active"))?.textContent,
			).toContain("trunk");
		});

		it("keeps only the branches the search matched", async () => {
			mount();
			await settle();
			await toBranchStep();
			await userEvent.type(branchSearch(), "deve");
			await settle();
			expect(branchNames()).toEqual(["develop"]);
		});

		it("says when no branch matched", async () => {
			mount();
			await settle();
			await toBranchStep();
			await userEvent.type(branchSearch(), "zzz");
			await settle();
			expect(document.querySelector(".branch-empty")).not.toBeNull();
		});

		it("reloads the branches on request, before and after the fetch", async () => {
			mount();
			await settle();
			await toBranchStep();
			listBranchesDetailed.mockClear();
			await userEvent.click(
				document.querySelector(".branch-refresh") as HTMLElement,
			);
			await settle();
			expect(listBranchesDetailed).toHaveBeenCalledTimes(2);
		});
	});

	describe("naming the branch", () => {
		/** The slug says what the work is, the key says which ticket it is. */
		it("derives the branch name from the ticket title, not its key", async () => {
			mount();
			await settle();
			await toBranchStep();
			expect((field("branch-name") as HTMLInputElement).value).toBe(
				"feat/fix-the-parser",
			);
		});

		it("follows the configured branch template for a picked ticket", async () => {
			capabilitiesOf.mockReturnValue({ tracker: { kind: "jira" } });
			ticketSearch.update((s) => ({ ...s, results: [ticket()] }));
			settingsState.set({ branchTemplate: "{{kind}}/{{key}}" });
			await mountOnTicket();
			await userEvent.click(ticketItems()[0]);
			await settle();
			await userEvent.click(primary());
			await settle();
			expect((field("branch-name") as HTMLInputElement).value).toBe(
				"fix/CAIRN-42",
			);
		});

		/** A project names its branches its own way; the global template is a fallback. */
		it("prefers the project's own template over the global one", async () => {
			projects.set([
				project("p1", {
					path: "/repo",
					branchTemplate: "{{kind}}/{{key}}/{{slug}}",
				}),
			]);
			capabilitiesOf.mockReturnValue({ tracker: { kind: "jira" } });
			ticketSearch.update((st) => ({ ...st, results: [ticket()] }));
			await mountOnTicket();
			await userEvent.click(ticketItems()[0]);
			await settle();
			await userEvent.click(primary());
			await settle();
			expect((field("branch-name") as HTMLInputElement).value).toBe(
				"fix/CAIRN-42/fix-the-parser",
			);
		});

		/**
		 * A ticket typed by hand carries no issue type, and a branch with no
		 * prefix at all is what nobody wants.
		 */
		it("prefixes a hand-typed ticket with feat", async () => {
			settingsState.set({ branchTemplate: "{{kind}}/{{key}}/{{slug}}" });
			mount();
			await settle();
			await toBranchStep();
			expect((field("branch-name") as HTMLInputElement).value).toBe(
				"feat/CAIRN-42/fix-the-parser",
			);
		});

		it("replaces only the slug with the one a model wrote", async () => {
			settingsState.set({
				branchTemplate: "{{kind}}/{{key}}/{{slug}}",
				aiEnabled: true,
			});
			capabilitiesOf.mockReturnValue({ tracker: { kind: "jira" } });
			ticketSearch.update((st) => ({ ...st, results: [ticket()] }));
			runOneShotShaped.mockResolvedValue({ slug: "Parse-Nested-Blocks" });
			await mountOnTicket();
			await userEvent.click(ticketItems()[0]);
			await settle();
			await userEvent.click(primary());
			await settle();
			await userEvent.click(aiNameButton() as HTMLElement);
			await settle();
			expect((field("branch-name") as HTMLInputElement).value).toBe(
				"fix/CAIRN-42/parse-nested-blocks",
			);
		});

		/**
		 * Ask for a name, go back, change the ticket: the answer that lands is
		 * written for the ticket that is gone, and applying it showed the new
		 * key next to the old ticket's slug.
		 */
		it("drops an answer that arrives after the ticket changed", async () => {
			settingsState.set({
				branchTemplate: "feat/{{key}}/{{slug}}",
				aiEnabled: true,
			});
			let land: (answer: { slug: string }) => void = () => {};
			runOneShotShaped.mockReturnValue(
				new Promise((resolve) => {
					land = resolve;
				}),
			);
			mount();
			await settle();
			await toBranchStep();
			await userEvent.click(aiNameButton() as HTMLElement);
			await settle();

			await userEvent.click(backButton());
			await settle();
			await fill(field("ticket-id") as HTMLInputElement, "CAIRN-99");
			await fill(field("ticket-title") as HTMLInputElement, "Widen the cache");
			await userEvent.click(primary());
			await settle();

			land({ slug: "parse-nested-blocks" });
			await settle();
			expect((field("branch-name") as HTMLInputElement).value).toBe(
				"feat/CAIRN-99/widen-the-cache",
			);
		});

		it("keeps Create disabled while the model writes the name", async () => {
			settingsState.set({ branchTemplate: "feat/{{slug}}", aiEnabled: true });
			runOneShotShaped.mockReturnValue(new Promise(() => {}));
			mount();
			await settle();
			await toBranchStep();
			expect(primary().disabled).toBe(false);
			await userEvent.click(aiNameButton() as HTMLElement);
			await settle();
			expect(primary().disabled).toBe(true);
		});

		/**
		 * The prompt carries the whole ticket, so the CLI has no reason to load
		 * the MCP servers, the tools and the project's CLAUDE.md first.
		 */
		it("asks for a run with nothing of the project", async () => {
			settingsState.set({
				branchTemplate: "feat/{{slug}}",
				aiEnabled: true,
			});
			runOneShotShaped.mockResolvedValue({ slug: "parse-nested-blocks" });
			mount();
			await settle();
			await toBranchStep();
			await userEvent.click(aiNameButton() as HTMLElement);
			await settle();
			expect(runOneShotShaped.mock.calls[0][4]).toMatchObject({
				context: "prompt",
			});
		});

		it("says so and keeps the derived name when the model fails", async () => {
			settingsState.set({
				branchTemplate: "feat/{{slug}}",
				aiEnabled: true,
			});
			runOneShotShaped.mockRejectedValue(new Error("nope"));
			mount();
			await settle();
			await toBranchStep();
			await userEvent.click(aiNameButton() as HTMLElement);
			await settle();
			expect((field("branch-name") as HTMLInputElement).value).toBe(
				"feat/fix-the-parser",
			);
			expect(document.body.textContent).toContain("could not be generated");
		});

		/** The whole AI surface is behind the master switch. */
		it("offers no AI naming when AI is off", async () => {
			settingsState.set({ branchTemplate: "feat/{{slug}}", aiEnabled: false });
			mount();
			await settle();
			await toBranchStep();
			expect(aiNameButton()).toBeNull();
		});

		/**
		 * A name the user typed is never overwritten, even when the ticket it
		 * was derived from changes afterwards.
		 */
		it("leaves a branch name the user typed alone", async () => {
			mount();
			await settle();
			await toBranchStep();
			await fill(field("branch-name") as HTMLInputElement, "mine");
			await userEvent.click(backButton());
			await settle();
			await fill(field("ticket-id") as HTMLInputElement, "CAIRN-99");
			await userEvent.click(primary());
			await settle();
			expect((field("branch-name") as HTMLInputElement).value).toBe("mine");
		});

		/** A name still matching the template does follow the ticket. */
		it("re-derives a name the user never touched", async () => {
			mount();
			await settle();
			await toBranchStep();
			await userEvent.click(backButton());
			await settle();
			await fill(field("ticket-id") as HTMLInputElement, "CAIRN-99");
			await fill(field("ticket-title") as HTMLInputElement, "Widen the cache");
			await userEvent.click(primary());
			await settle();
			expect((field("branch-name") as HTMLInputElement).value).toBe(
				"feat/widen-the-cache",
			);
		});

		/** Two instances cannot share a branch. */
		it("refuses a branch another instance already has", async () => {
			instancesStore.set([
				instance("i1", "p1", { branch: "feat/fix-the-parser" }),
			]);
			mount();
			await settle();
			await toBranchStep();
			expect(primary().disabled).toBe(true);
			expect(fieldError()).not.toBe("");
		});

		/** A worktree kept on disk still holds its branch, and the work in it. */
		it("refuses a branch a worktree left on disk still holds", async () => {
			mount();
			await settle();
			await toBranchStep();
			await fill(
				field("branch-name") as HTMLInputElement,
				"fix/PORE-3243-mikrotik-casing",
			);
			await settle();
			expect(primary().disabled).toBe(true);
			expect(fieldError()).toContain("/home/someone/elsewhere");
		});

		it("allows a branch nothing else uses", async () => {
			instancesStore.set([instance("i1", "p1", { branch: "other" })]);
			mount();
			await settle();
			await toBranchStep();
			expect(primary().disabled).toBe(false);
		});
	});

	describe("using an existing branch", () => {
		async function toExistingStep() {
			await toModeStep();
			await userEvent.click(modeCards()[1]);
			await settle();
			await userEvent.click(primary());
			await settle();
		}

		it("refuses to go on before a branch is chosen", async () => {
			mount();
			await settle();
			await toExistingStep();
			expect(primary().disabled).toBe(true);
		});

		it("allows it once a branch is chosen", async () => {
			mount();
			await settle();
			await toExistingStep();
			await userEvent.click(branchItems()[0]);
			await settle();
			expect(primary().disabled).toBe(false);
		});

		/** A local branch already taken cannot even be picked. */
		/**
		 * A branch another instance holds cannot become a second worktree, but
		 * the instance that has it is where the user meant to go.
		 */
		it("sends a local branch another instance uses to that instance", async () => {
			const held = instance("i1", "p1", { branch: "develop" });
			instancesStore.set([held]);
			const { onOpen } = mount();
			await settle();
			await toExistingStep();
			const taken = branchItem("develop");
			expect(taken.disabled).toBe(false);
			expect(taken.querySelector(".branch-held")).not.toBeNull();
			await userEvent.click(taken);
			await settle();
			expect(activateInstance).toHaveBeenCalledWith("p1", "i1");
			expect(onOpen).toHaveBeenCalledWith({ instanceId: "i1" });
		});

		/**
		 * A remote branch can be picked, but it is checked out under its local
		 * name - so one already in use must still be refused.
		 */
		it("refuses a remote branch whose local name is in use", async () => {
			listBranchesDetailed.mockResolvedValue({
				local: ["main"],
				remote: ["origin/develop"],
			});
			instancesStore.set([instance("i1", "p1", { branch: "develop" })]);
			mount();
			await settle();
			await toExistingStep();
			const remote = branchItems().find(
				(b) => b.textContent?.trim() === "origin/develop",
			) as HTMLElement;
			await userEvent.click(remote);
			await settle();
			expect(primary().disabled).toBe(true);
		});

		/**
		 * Cutting a second worktree for it would clear the first one away, so the
		 * row moves to the panel that adopts that worktree instead.
		 */
		it("sends a branch a worktree holds to the panel that adopts it", async () => {
			listBranchesDetailed.mockResolvedValue({
				local: ["main", "fix/PORE-3243-mikrotik-casing"],
				remote: [],
			});
			mount();
			await settle();
			await toExistingStep();
			const held = branchItem("fix/PORE-3243-mikrotik-casing");
			expect(held.disabled).toBe(false);
			expect(held.title).toContain("/home/someone/elsewhere");
			await userEvent.click(held);
			await settle();
			expect(
				branchItems().find((b) => b.classList.contains("active"))?.textContent,
			).toContain("/home/someone/elsewhere");
		});

		it("allows a branch nothing else uses", async () => {
			instancesStore.set([instance("i1", "p1", { branch: "develop" })]);
			mount();
			await settle();
			await toExistingStep();
			const free = branchItems().find(
				(b) => b.textContent?.trim() === "main",
			) as HTMLElement;
			await userEvent.click(free);
			await settle();
			expect(primary().disabled).toBe(false);
		});

		/** A remote branch is checked out under its local name. */
		it("links a remote branch under its local name", async () => {
			mount();
			await settle();
			await toExistingStep();
			const remote = branchItems().find((b) =>
				b.textContent?.includes("origin/main"),
			) as HTMLElement;
			await userEvent.click(remote);
			await settle();
			// The branch is known, so the ticket step opens filled in from it.
			await userEvent.click(primary());
			await settle();
			expect((field("ticket-id") as HTMLInputElement).value).toBe("main");
			await userEvent.click(primary());
			await settle();
			expect(spawnInstance.mock.calls[0][0]).toMatchObject({
				branch: "origin/main",
				linkExisting: true,
			});
		});

		/**
		 * The base of a linked branch is never the branch itself: that compares a
		 * branch with itself and every diff of the instance comes out empty.
		 */
		it("never bases a linked branch on itself", async () => {
			mount();
			await settle();
			await toExistingStep();
			const remote = branchItems().find((b) =>
				b.textContent?.includes("origin/main"),
			) as HTMLElement;
			await userEvent.click(remote);
			await settle();
			await userEvent.click(primary());
			await settle();
			await userEvent.click(primary());
			await settle();
			const sent = spawnInstance.mock.calls[0][0] as {
				branch: string;
				baseBranch: string;
			};
			expect(sent.baseBranch).not.toBe(sent.branch);
			expect(sent.baseBranch).not.toBe("main");
		});
	});

	describe("creating", () => {
		it("spawns the instance on the chosen branches", async () => {
			const { onCreate } = mount();
			await settle();
			await toBranchStep();
			await userEvent.click(primary());
			await settle();
			expect(spawnInstance.mock.calls[0][0]).toMatchObject({
				projectId: "p1",
				projectPath: "/repo",
				branch: "feat/fix-the-parser",
				baseBranch: "main",
				linkExisting: false,
				ticket: { id: "CAIRN-42", title: "Fix the parser" },
			});
			expect(onCreate).toHaveBeenCalledWith({ instanceId: "new-i" });
		});

		it("reports a spawn that failed", async () => {
			spawnInstance.mockRejectedValue(new Error("worktree exists"));
			const { onCreate } = mount();
			await settle();
			await toBranchStep();
			await userEvent.click(primary());
			await settle();
			expect(document.body.textContent).toContain("worktree exists");
			expect(onCreate).not.toHaveBeenCalled();
		});

		/** A ticket-backed instance carries the tracker's own identity. */
		it("carries the tracker's ticket onto the instance", async () => {
			capabilitiesOf.mockReturnValue({ tracker: { kind: "jira" } });
			projectBindings.set({
				tracker: { connectionId: "c1" },
				autoTransition: {},
			});
			ticketSearch.update((s) => ({ ...s, results: [ticket()] }));
			await mountOnTicket();
			await userEvent.click(ticketItems()[0]);
			await settle();
			await userEvent.click(primary());
			await settle();
			await userEvent.click(primary());
			await settle();
			expect(spawnInstance.mock.calls[0][0]).toMatchObject({
				ticket: {
					key: "CAIRN-42",
					url: "https://tracker/CAIRN-42",
					source: "jira",
					connectionId: "c1",
				},
			});
			expect(setTicket).toHaveBeenCalledWith(
				"p1",
				"new-i",
				expect.objectContaining({ key: "CAIRN-42" }),
			);
		});

		/** The tracker can be told the ticket has started. */
		it("moves the ticket to the configured status", async () => {
			capabilitiesOf.mockReturnValue({ tracker: { kind: "jira" } });
			projectBindings.set({
				tracker: { connectionId: "c1" },
				autoTransition: { onCreate: "in-progress" },
			});
			ticketSearch.update((s) => ({ ...s, results: [ticket()] }));
			await mountOnTicket();
			await userEvent.click(ticketItems()[0]);
			await settle();
			await userEvent.click(primary());
			await settle();
			await userEvent.click(primary());
			await settle();
			expect(transitionTicketToStatus).toHaveBeenCalledWith(
				"p1",
				"new-i",
				"in-progress",
			);
		});

		/**
		 * The instance exists even when the transition failed, so the modal says
		 * so and still hands it over rather than losing it.
		 */
		it("keeps the instance when the transition failed", async () => {
			capabilitiesOf.mockReturnValue({ tracker: { kind: "jira" } });
			projectBindings.set({
				tracker: { connectionId: "c1" },
				autoTransition: { onCreate: "in-progress" },
			});
			transitionTicketToStatus.mockRejectedValue(new Error("no permission"));
			ticketSearch.update((s) => ({ ...s, results: [ticket()] }));
			const { onCreate } = await mountOnTicket();
			await userEvent.click(ticketItems()[0]);
			await settle();
			await userEvent.click(primary());
			await settle();
			await userEvent.click(primary());
			await settle();
			expect(onCreate).not.toHaveBeenCalled();
			await userEvent.click(primary());
			await settle();
			expect(onCreate).toHaveBeenCalledWith({ instanceId: "new-i" });
		});
	});

	describe("moving between the steps", () => {
		it("names each step", async () => {
			mount();
			await settle();
			const first = stepLabel();
			await userEvent.click(primary());
			await settle();
			expect(stepLabel()).not.toBe(first);
		});

		it("offers no way back from the first step", async () => {
			mount();
			await settle();
			expect(backButton()).toBeNull();
		});

		it("goes back to the step before", async () => {
			mount();
			await settle();
			await userEvent.click(primary());
			await settle();
			expect(field("ticket-id")).not.toBeNull();
			await userEvent.click(backButton());
			await settle();
			expect(modeCards()).toHaveLength(3);
		});

		it("closes on the close button", async () => {
			const { onClose } = mount();
			await settle();
			await userEvent.click(
				document.querySelector(".icon-btn.close") as HTMLElement,
			);
			expect(onClose).toHaveBeenCalled();
		});

		it("closes on a click outside", async () => {
			const { onClose } = mount();
			await settle();
			await userEvent.click(
				document.querySelector(".modal-backdrop") as HTMLElement,
			);
			expect(onClose).toHaveBeenCalled();
		});
	});

	describe("opening on a branch", () => {
		/** Opening from a branch preselects it and reads its ticket reference. */
		it("preselects the branch it was opened on", async () => {
			listBranchesDetailed.mockResolvedValue({
				local: ["feat/cairn-42"],
				remote: [],
			});
			mount({ initialBranch: "feat/cairn-42" });
			await settle();
			// The mode being settled, the wizard opens on the branch itself.
			expect(branchItems().some((b) => b.classList.contains("active"))).toBe(
				true,
			);
			await userEvent.click(primary());
			await settle();
			expect((field("ticket-id") as HTMLInputElement).value).toBe("CAIRN-42");
		});

		it("ignores a branch the repository does not have", async () => {
			mount({ initialBranch: "gone" });
			await settle();
			expect(modeCards()).toHaveLength(3);
			await userEvent.click(primary());
			await settle();
			expect((field("ticket-id") as HTMLInputElement).value).toBe("");
		});

		it("matches a remote branch by its local name", async () => {
			listBranchesDetailed.mockResolvedValue({
				local: [],
				remote: ["origin/feat/cairn-42"],
			});
			mount({ initialBranch: "feat/cairn-42" });
			await settle();
			await userEvent.click(primary());
			await settle();
			expect((field("ticket-id") as HTMLInputElement).value).toBe("CAIRN-42");
		});
	});

	describe("adopting a worktree that already exists", () => {
		const worktreeItems = () =>
			Array.from(document.querySelectorAll<HTMLElement>(".wt-item"));

		async function toWorktreeStep() {
			await toModeStep();
			await userEvent.click(modeCards()[2]);
			await settle();
			await userEvent.click(primary());
			await settle();
		}

		/**
		 * Opened on a worktree - from the branch switcher, which had nothing but
		 * its path - the dialog lands on it with the mode already settled.
		 */
		it("opens straight on the worktree it was given", async () => {
			mount({ initialWorktree: "/home/someone/elsewhere/" });
			// Reading the worktrees is one await past what mounting already does.
			await settle();
			await settle();
			expect(worktreeItems()).toHaveLength(2);
			expect(
				worktreeItems().find((w) => w.classList.contains("active"))
					?.textContent,
			).toContain("/home/someone/elsewhere");
		});

		it("ignores a worktree that is no longer there", async () => {
			mount({ initialWorktree: "/home/someone/gone" });
			await settle();
			await settle();
			expect(worktreeItems()).toHaveLength(0);
			expect(stepLabel()).toContain("Mode");
		});

		it("offers adopting a worktree as its own way in", async () => {
			mount();
			await settle();
			await toModeStep();
			expect(modeCards()).toHaveLength(3);
			expect(modeCards()[2].textContent).toContain("worktree");
		});

		it("lists the worktrees no instance stands for, with their path", async () => {
			mount();
			await settle();
			await toWorktreeStep();
			expect(worktreeItems()).toHaveLength(2);
			expect(worktreeItems()[0].textContent).toContain(
				"fix/PORE-3243-mikrotik-casing",
			);
			expect(worktreeItems()[0].textContent).toContain(
				"/home/someone/elsewhere",
			);
		});

		/** A detached HEAD is a checkout, not a unit of work. */
		it("refuses the one with no branch", async () => {
			mount();
			await settle();
			await toWorktreeStep();
			expect((worktreeItems()[1] as HTMLButtonElement).disabled).toBe(true);
		});

		it("refuses to go on before a worktree is chosen", async () => {
			mount();
			await settle();
			await toWorktreeStep();
			expect(primary().disabled).toBe(true);
			await userEvent.click(worktreeItems()[0]);
			await settle();
			expect(primary().disabled).toBe(false);
		});

		/** Adopting creates no worktree, so it must not go through the call that does. */
		/**
		 * The whole point of the reordering: the worktree comes first, and the
		 * ticket step opens filled in from its branch - nothing is typed before
		 * the thing it describes has been chosen.
		 */
		it("fills the ticket in from the branch of the chosen worktree", async () => {
			mount();
			await settle();
			await toWorktreeStep();
			await userEvent.click(worktreeItems()[0]);
			await settle();
			await userEvent.click(primary());
			await settle();
			expect((field("ticket-id") as HTMLInputElement).value).toBe("PORE-3243");
			expect((field("ticket-title") as HTMLInputElement).value).toBe(
				"Mikrotik casing",
			);
			expect(primary().disabled).toBe(false);
		});

		it("leaves a ticket the user typed over alone", async () => {
			mount();
			await settle();
			await toWorktreeStep();
			await userEvent.click(worktreeItems()[0]);
			await settle();
			await userEvent.click(primary());
			await settle();
			await fill(field("ticket-id") as HTMLInputElement, "MINE-1");
			await userEvent.click(backButton());
			await settle();
			await userEvent.click(primary());
			await settle();
			expect((field("ticket-id") as HTMLInputElement).value).toBe("MINE-1");
		});

		it("adopts the chosen path instead of creating anything", async () => {
			const { onCreate } = mount();
			await settle();
			await toWorktreeStep();
			await userEvent.click(worktreeItems()[0]);
			await settle();
			await userEvent.click(primary());
			await settle();
			await userEvent.click(primary());
			await settle();

			expect(spawnInstance).not.toHaveBeenCalled();
			expect(adoptWorktree).toHaveBeenCalledWith(
				expect.objectContaining({
					projectId: "p1",
					path: "/home/someone/elsewhere",
					ticket: expect.objectContaining({
						id: "PORE-3243",
						title: "Mikrotik casing",
					}),
				}),
			);
			expect(onCreate).toHaveBeenCalledWith({ instanceId: "new-i" });
		});

		it("resolves the base of the adopted branch and records it", async () => {
			suggestBaseBranches.mockResolvedValue([
				{ branch: "develop", reason: "fork" },
			]);
			mount();
			await settle();
			await toWorktreeStep();
			await userEvent.click(worktreeItems()[0]);
			await settle();
			expect(suggestBaseBranches).toHaveBeenCalledWith(
				"/repo",
				"fix/PORE-3243-mikrotik-casing",
			);
			await userEvent.click(primary());
			await settle();
			await userEvent.click(primary());
			await settle();
			expect(adoptWorktree).toHaveBeenCalledWith(
				expect.objectContaining({ baseBranch: "develop" }),
			);
		});

		/** Its branch already has an instance, so adopting could only fail at the end. */
		it("refuses a worktree whose branch another instance holds", async () => {
			instancesStore.set([
				instance("i1", "p1", { branch: "fix/PORE-3243-mikrotik-casing" }),
			]);
			mount();
			await settle();
			await toWorktreeStep();
			expect((worktreeItems()[0] as HTMLButtonElement).disabled).toBe(true);
		});

		/** A worktree made from a terminal while the dialog is open shows up. */
		it("reads the worktrees again on every visit", async () => {
			mount();
			await settle();
			await toWorktreeStep();
			expect(listUnclaimedWorktrees).toHaveBeenCalledTimes(1);
			await userEvent.click(backButton());
			await settle();
			await userEvent.click(primary());
			await settle();
			expect(listUnclaimedWorktrees).toHaveBeenCalledTimes(2);
		});

		describe("with a tracker bound", () => {
			beforeEach(() => {
				capabilitiesOf.mockReturnValue({ tracker: { kind: "jira" } });
			});

			async function toTicketStep() {
				mount();
				await settle();
				await toWorktreeStep();
				await userEvent.click(worktreeItems()[0]);
				await settle();
				await userEvent.click(primary());
				await settle();
			}

			/** The search would hide the suggestion; the manual fields show it. */
			it("shows the ticket read from the branch when the tracker does not know it", async () => {
				await toTicketStep();
				expect(resolveTicketInput).toHaveBeenCalledWith("p1", "PORE-3243");
				expect((field("ticket-id") as HTMLInputElement).value).toBe(
					"PORE-3243",
				);
				expect((field("ticket-title") as HTMLInputElement).value).toBe(
					"Mikrotik casing",
				);
			});

			it("picks the tracker's ticket the branch names", async () => {
				resolveTicketInput.mockResolvedValue(
					ticket({ key: "PORE-3243", title: "Casing for the Mikrotik" }),
				);
				await toTicketStep();
				expect(
					document.querySelector(".selected-ticket")?.textContent,
				).toContain("Casing for the Mikrotik");
				await userEvent.click(primary());
				await settle();
				expect(adoptWorktree).toHaveBeenCalledWith(
					expect.objectContaining({
						ticket: expect.objectContaining({ key: "PORE-3243" }),
					}),
				);
			});

			it("keeps the suggestion when switching back to manual", async () => {
				resolveTicketInput.mockResolvedValue(
					ticket({ key: "PORE-3243", title: "Casing for the Mikrotik" }),
				);
				await toTicketStep();
				await userEvent.click(tabs()[1]);
				await settle();
				expect((field("ticket-id") as HTMLInputElement).value).toBe(
					"PORE-3243",
				);
				expect((field("ticket-title") as HTMLInputElement).value).toBe(
					"Mikrotik casing",
				);
			});
		});

		it("says so when every worktree already has an instance", async () => {
			listUnclaimedWorktrees.mockResolvedValue([]);
			mount();
			await settle();
			await toWorktreeStep();
			expect(worktreeItems()).toHaveLength(0);
			expect(document.querySelector(".branch-empty")?.textContent).toBeTruthy();
		});
	});
});
