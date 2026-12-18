// Copyright (C) 2026 Benjamin Bonneton and the Cairn Foundry contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

import { t } from "#lib/i18n";
import type { NoteGroup, NoteItem } from "#lib/services/notes-service";

export interface PickedNote {
	group: Pick<NoteGroup, "title" | "date">;
	item: Pick<NoteItem, "text" | "detail">;
}

export type NotePromptMode = "new" | "append";

function pointOf({ item }: PickedNote): string {
	const detail = item.detail.trim().replace(/\s*\n\s*/g, "; ");
	return detail ? `${item.text} (${detail})` : item.text;
}

function contextOf(group: PickedNote["group"]): string {
	return group.date ? `"${group.title}" (${group.date})` : `"${group.title}"`;
}

/** The prompt reaches the CLI on one line: a point that does not close its sentence runs into the next. */
function sentence(text: string): string {
	return /[.!?…:;]$/.test(text) ? text : `${text}.`;
}

/**
 * The prompt handed to the Agent step. The terminal receives it on one line,
 * so the points are numbered rather than set on lines of their own.
 */
export function buildNotePrompt(
	picked: PickedNote[],
	mode: NotePromptMode,
	ticket = "",
): string {
	if (picked.length === 0) return "";
	const groups = [
		...new Map(picked.map((p) => [contextOf(p.group), p.group])).keys(),
	];
	const say = t as (key: string) => (arg: string) => string;
	const list = groups.join(", ");
	const lead =
		mode === "new"
			? say("notes.prompt.newLead")(list)
			: say("notes.prompt.appendLead")(list);
	const points =
		picked.length === 1
			? sentence(pointOf(picked[0]))
			: picked.map((p, i) => `${i + 1}. ${sentence(pointOf(p))}`).join(" ");
	const parts = [lead, points];
	if (ticket.trim()) parts.push(say("notes.prompt.ticket")(ticket.trim()));
	parts.push(
		t(
			mode === "new" ? "notes.prompt.newTail" : "notes.prompt.appendTail",
		) as string,
	);
	return parts.join(" ");
}
