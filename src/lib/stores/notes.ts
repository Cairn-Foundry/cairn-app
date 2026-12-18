// Copyright (C) 2026 Benjamin Bonneton and the Cairn Foundry contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

// The notes folder as the UI sees it, reloaded whenever a file in it changes,
// whoever wrote it. A change refused as stale (the file moved on under the
// view) reloads and is not retried: the user acts again on what is now there.

import { derived, writable } from "svelte/store";
import {
	addNotes,
	deleteNoteGroup,
	ensureNoteId,
	listNotes,
	loadNoteLinks,
	moveNote,
	type NoteGroup,
	type NoteItem,
	type NoteLink,
	type NotesListing,
	onNotesChanged,
	removeNote,
	resolveNoteConflict,
	saveNoteLinks,
	setNoteDone,
	setNoteGroupProject,
	setNoteGroupTitle,
	updateNote,
	watchNotes,
} from "#lib/services/notes-service";
import { settings } from "#lib/stores/settings";

export const notes = writable<NotesListing | null>(null);
export const noteLinks = writable<Record<string, NoteLink>>({});
export const noteCaptureOpen = writable(false);
/** The group quick capture appends to, until another one is picked. */
export const lastNoteGroup = writable<string | null>(null);
/** A group the Notes section should show alone when it opens, then forget. */
export const focusedNoteGroup = writable<string | null>(null);

export const openNoteCount = derived(notes, ($n) =>
	($n?.groups ?? []).reduce(
		(sum, g) => sum + g.items.filter((i) => !i.done).length,
		0,
	),
);

export async function reloadNotes(): Promise<void> {
	const [listing, links] = await Promise.all([listNotes(), loadNoteLinks()]);
	notes.set(listing);
	noteLinks.set(links ?? {});
}

let started = false;
let reloadTimer: ReturnType<typeof setTimeout> | null = null;

function scheduleReload() {
	if (reloadTimer) clearTimeout(reloadTimer);
	reloadTimer = setTimeout(() => {
		reloadTimer = null;
		void reloadNotes().catch(() => {});
	}, 150);
}

/** Watches the folder the settings name, following it when it changes. */
export async function initNotes(): Promise<void> {
	if (started) return;
	started = true;
	await onNotesChanged(scheduleReload);
	let dir: string | undefined;
	settings.subscribe(($s) => {
		if ($s.notesDir === dir) return;
		dir = $s.notesDir;
		void watchNotes()
			.then(() => reloadNotes())
			.catch(() => {});
	});
}

async function guarded<T>(action: () => Promise<T>): Promise<T> {
	try {
		return await action();
	} finally {
		await reloadNotes().catch(() => {});
	}
}

/** Adds the points to `file`, or to a new group titled `title`. */
export async function captureNotes(
	file: string | null,
	title: string,
	texts: string[],
): Promise<string> {
	const target = await addNotes(file, title, texts);
	lastNoteGroup.set(target);
	await reloadNotes().catch(() => {});
	return target;
}

export interface NoteRef {
	group: NoteGroup;
	item: NoteItem;
}

export function toggleNoteDone(group: NoteGroup, item: NoteItem) {
	return guarded(() => setNoteDone(group.file, item, !item.done));
}

export function editNote(group: NoteGroup, item: NoteItem, text: string) {
	return guarded(() => updateNote(group.file, item, text));
}

export function setNotesDone(refs: NoteRef[], done: boolean) {
	return guarded(async () => {
		for (const { group, item } of refs) {
			if (item.done !== done) await setNoteDone(group.file, item, done);
		}
	});
}

/**
 * Removing a line moves every line below it, so each file is worked from its
 * bottom up: the lines still to remove keep the number they were read with.
 */
export function deleteNotes(refs: NoteRef[]) {
	const ordered = [...refs].sort(
		(a, b) =>
			a.group.file.localeCompare(b.group.file) || b.item.line - a.item.line,
	);
	return guarded(async () => {
		for (const { group, item } of ordered) await removeNote(group.file, item);
	});
}

export function moveNoteTo(
	ref: NoteRef,
	toGroup: NoteGroup,
	before: NoteItem | null,
) {
	return guarded(() =>
		moveNote(ref.group.file, ref.item, toGroup.file, before),
	);
}

/**
 * Moves the points to the end of a group, in the order given. Every move shifts
 * lines, so each point is looked up again in a fresh listing before it moves.
 */
export function moveNotesTo(refs: NoteRef[], toFile: string) {
	return guarded(async () => {
		for (const { group, item } of refs) {
			if (group.file === toFile) continue;
			const fresh = (await listNotes()).groups
				.find((g) => g.file === group.file)
				?.items.find((i) => i.raw === item.raw);
			if (fresh) await moveNote(group.file, fresh, toFile, null);
		}
	});
}

export function resolveConflict(
	conflict: string,
	expected: string,
	blocks: string[][],
) {
	return guarded(() => resolveNoteConflict(conflict, expected, blocks));
}

export function deleteGroup(group: NoteGroup) {
	return guarded(async () => {
		await deleteNoteGroup(group.file);
		lastNoteGroup.update((last) => (last === group.file ? null : last));
		focusedNoteGroup.update((f) => (f === group.file ? null : f));
	});
}

export function renameGroup(group: NoteGroup, title: string) {
	return guarded(() => setNoteGroupTitle(group.file, title));
}

export function setGroupProject(group: NoteGroup, project: string) {
	return guarded(() => setNoteGroupProject(group.file, project));
}

/**
 * Records what the points became and ticks them. Each gets its id written into
 * its line first if it had none, then the line is ticked from that new state.
 * Answers the ids, so a link learnt later (a conversation not started yet) can
 * be added to them.
 */
export function markNotesHandled(
	refs: NoteRef[],
	link: NoteLink,
): Promise<string[]> {
	return guarded(async () => {
		const ids: string[] = [];
		for (const { group, item } of refs) {
			const id = item.id ?? (await ensureNoteId(group.file, item));
			ids.push(id);
			const raw = item.id ? item.raw : `${item.raw.trimEnd()} ^${id}`;
			if (!item.done) await setNoteDone(group.file, { ...item, raw }, true);
		}
		await saveNoteLinks(ids, link);
		return ids;
	});
}

export async function linkNotes(ids: string[], link: NoteLink): Promise<void> {
	if (ids.length === 0) return;
	await saveNoteLinks(ids, link);
	noteLinks.update((all) => {
		const next = { ...all };
		for (const id of ids) next[id] = link;
		return next;
	});
}
