// Copyright (C) 2026 Benjamin Bonneton and the Cairn Foundry contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

/** The rail column's width until the user drags it. */
export const DEFAULT_RAIL_W = 180;
/** Narrower than this, a dragged column would hide the lanes it is there to show. */
export const MIN_RAIL_W = 48;

/**
 * Width of the rail column. `chosen` is the width the user dragged it to, 0
 * for the default; either way it never exceeds the rails themselves, nor
 * `room`, what the panel can give without squeezing the messages out.
 */
export function fitRail(full: number, chosen: number, room: number): number {
	const wanted = chosen > 0 ? chosen : DEFAULT_RAIL_W;
	const cap = Math.max(MIN_RAIL_W, room);
	return Math.round(
		Math.max(Math.min(MIN_RAIL_W, full), Math.min(wanted, full, cap)),
	);
}

/** Keeps the horizontal scroll of the rails within what is hidden. */
export function clampRailOffset(
	offset: number,
	full: number,
	rail: number,
): number {
	return Math.max(0, Math.min(offset, full - rail));
}
