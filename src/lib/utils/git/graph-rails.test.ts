// Copyright (C) 2026 Benjamin Bonneton and the Cairn Foundry contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

import { describe, expect, it } from "vitest";
import {
	clampRailOffset,
	DEFAULT_RAIL_W,
	fitRail,
	MIN_RAIL_W,
} from "./graph-rails";

describe("fitRail", () => {
	it("starts at the default width, or the rails' own when narrower", () => {
		expect(fitRail(600, 0, 1000)).toBe(DEFAULT_RAIL_W);
		expect(fitRail(90, 0, 1000)).toBe(90);
	});

	it("follows the width the user chose, up to the rails themselves", () => {
		expect(fitRail(600, 400, 1000)).toBe(400);
		expect(fitRail(300, 400, 1000)).toBe(300);
	});

	it("leaves the messages their room", () => {
		expect(fitRail(600, 500, 350)).toBe(350);
	});

	it("never goes below the minimum a lane needs", () => {
		expect(fitRail(600, 10, 1000)).toBe(MIN_RAIL_W);
		expect(fitRail(600, 400, 0)).toBe(MIN_RAIL_W);
	});
});

describe("clampRailOffset", () => {
	it("scrolls no further than what is hidden", () => {
		expect(clampRailOffset(-20, 600, 200)).toBe(0);
		expect(clampRailOffset(150, 600, 200)).toBe(150);
		expect(clampRailOffset(900, 600, 200)).toBe(400);
		expect(clampRailOffset(50, 100, 200)).toBe(0);
	});
});
