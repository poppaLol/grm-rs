// The stored choice of what the 3D boxes hold and what their floors show. The 2D ordered bands
// read and write the same choice for their status lanes, so "Floors: status" in 3D and "Lanes:
// status" in 2D are one setting and switching dimension keeps the grouping.

import type { BoxFloors, BoxGrouping } from "./areaLens";

export interface BoxLens {
  grouping: BoxGrouping;
  floors: BoxFloors;
}

export const BOX_LENS_STORAGE_KEY = "grm-flight-deck.layout-3d-boxes.v1";

export function readBoxLens(): BoxLens {
  try {
    const stored = JSON.parse(window.localStorage.getItem(BOX_LENS_STORAGE_KEY) ?? "{}") as Partial<BoxLens>;
    return {
      grouping: stored.grouping === "workstream" ? "workstream" : "model",
      floors: stored.floors === "status" || stored.floors === "severity" ? stored.floors : "none"
    };
  } catch {
    return { grouping: "model", floors: "none" };
  }
}

export function writeBoxLens(lens: BoxLens) {
  try {
    window.localStorage.setItem(BOX_LENS_STORAGE_KEY, JSON.stringify(lens));
  } catch {
    // Storage can be unavailable (private mode); the choice then lasts for this page only.
  }
}
