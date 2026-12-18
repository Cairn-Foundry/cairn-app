// Copyright (C) 2026 Benjamin Bonneton and the Cairn Foundry contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

// Notes are markdown files in a folder another device may write too (a phone,
// through Syncthing). Every change names the line it was shown: the backend
// refuses it with "stale" when the file moved on in between.

import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

export interface NoteItem {
	line: number;
	raw: string;
	id: string | null;
	text: string;
	detail: string;
	/** The text as written, tags included, id left out: what an edit starts from. */
	source: string;
	done: boolean;
	tags: string[];
}

export interface NoteGroup {
	file: string;
	title: string;
	date: string;
	modified: number;
	/** Project name from `project:` in the frontmatter; empty when unset. */
	project: string;
	items: NoteItem[];
}

export interface NotesListing {
	dir: string;
	groups: NoteGroup[];
	conflicts: string[];
}

/** What a note item was turned into. Empty strings mean "not set". */
export interface NoteLink {
	projectId: string;
	instanceId: string;
	conversationId: string;
	ticket: string;
}

export function listNotes(): Promise<NotesListing> {
	return invoke<NotesListing>("notes_list");
}

/** Appends to `file`, or creates a group named `title` when `file` is null. */
export function addNotes(
	file: string | null,
	title: string,
	texts: string[],
): Promise<string> {
	return invoke<string>("notes_add", { file, title, texts });
}

export function setNoteDone(
	file: string,
	item: NoteItem,
	done: boolean,
): Promise<void> {
	return invoke("notes_set_done", {
		file,
		line: item.line,
		raw: item.raw,
		done,
	});
}

export function removeNote(file: string, item: NoteItem): Promise<void> {
	return invoke("notes_remove", { file, line: item.line, raw: item.raw });
}

/** Replaces the text of an item; its box and its id are kept. */
export function updateNote(
	file: string,
	item: NoteItem,
	text: string,
): Promise<void> {
	return invoke("notes_update", {
		file,
		line: item.line,
		raw: item.raw,
		text,
	});
}

/**
 * Moves an item, with its indented lines, before `before` in `toFile`, or after
 * the last item of `toFile` when `before` is null.
 */
export function moveNote(
	file: string,
	item: NoteItem,
	toFile: string,
	before: NoteItem | null,
): Promise<void> {
	return invoke("notes_move", {
		file,
		line: item.line,
		raw: item.raw,
		toFile,
		beforeLine: before?.line ?? null,
		beforeRaw: before?.raw ?? null,
	});
}

export function deleteNoteGroup(file: string): Promise<void> {
	return invoke("notes_delete_group", { file });
}

export function setNoteGroupTitle(file: string, title: string): Promise<void> {
	return invoke("notes_set_group_title", { file, title });
}

export function setNoteGroupProject(
	file: string,
	project: string,
): Promise<void> {
	return invoke("notes_set_group_project", { file, project });
}

export function ensureNoteId(file: string, item: NoteItem): Promise<string> {
	return invoke<string>("notes_ensure_id", {
		file,
		line: item.line,
		raw: item.raw,
	});
}

export function loadNoteLinks(): Promise<Record<string, NoteLink>> {
	return invoke<Record<string, NoteLink>>("notes_links");
}

export function saveNoteLinks(ids: string[], link: NoteLink): Promise<void> {
	return invoke("notes_set_links", { ids, link });
}

/** Starts (or moves) the watch on the notes folder; answers the folder. */
export function watchNotes(): Promise<string> {
	return invoke<string>("notes_watch");
}

export function onNotesChanged(handler: () => void): Promise<UnlistenFn> {
	return listen("notes-changed", () => handler());
}

export interface ConflictEntry {
	kind: "same" | "mine" | "theirs" | "changed";
	mine: NoteItem | null;
	theirs: NoteItem | null;
	mineLines: string[];
	theirsLines: string[];
}

export interface NoteConflict {
	file: string;
	conflict: string;
	device: string;
	title: string;
	content: string;
	entries: ConflictEntry[];
}

export function readNoteConflict(conflict: string): Promise<NoteConflict> {
	return invoke<NoteConflict>("notes_conflict", { conflict });
}

/** Writes `blocks`, the kept points in order, into the group and deletes the copy. */
export function resolveNoteConflict(
	conflict: string,
	expected: string,
	blocks: string[][],
): Promise<void> {
	return invoke("notes_resolve_conflict", { conflict, expected, blocks });
}
