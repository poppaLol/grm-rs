// The drawing budget: how many records a view lays out and draws without being asked first.
// Laying out and drawing a big snapshot holds the browser's main thread, long enough at a few
// thousand records to lock the tab, so over the budget the view shows what was loaded and the
// ways on instead. Pure (no React, no DOM), so it can be unit-tested in Node.

import type { FlightDeckNode } from "./types";

/**
 * The most records the 2D view draws without asking. Chosen by the owner, not by the
 * measurement alone (see the README, "Drawing Budget"). The force layout, which is the
 * default, works out every pair of records on the main thread before anything is drawn; in
 * the two-core test container that takes a second at 300 records and about twelve at this
 * size. The container is far slower than the machines the app is used on, where workspaces of
 * 678 and 895 records are drawn in 2D every day without complaint, so the budget sits above
 * those and still stops a workspace of 4,400. The cost is quadratic (twice the records, four
 * times the wait), so it should not go much higher.
 */
export const DRAWING_BUDGET_2D: number = 1000;

/**
 * The most records the 3D view draws without asking. Its layout runs a little each frame
 * instead of all at once, so it has room for more. This one is not measured: it is the size
 * between a workspace known to draw well and one known to lock the tab (see the README).
 */
export const DRAWING_BUDGET_3D: number = 1500;

export type DrawingDimension = "2d" | "3d";

export function drawingBudget(dimension: DrawingDimension): number {
  return dimension === "3d" ? DRAWING_BUDGET_3D : DRAWING_BUDGET_2D;
}

export interface DrawingDecision {
  /** Whether the view lays out and draws the snapshot. */
  draw: boolean;
  /** Whether the snapshot is over the view's budget, drawn or not. */
  overBudget: boolean;
  /** The budget it was held against. */
  budget: number;
}

/**
 * Whether a view draws a snapshot of `records` records. Under the budget it always does. Over
 * it, only when drawing anyway was asked for. Links are not counted: the time goes on the
 * records, whatever the number of links between them (see the README).
 */
export function drawingDecision(input: { records: number; dimension: DrawingDimension; drawAnyway: boolean }): DrawingDecision {
  const budget = drawingBudget(input.dimension);
  const overBudget = input.records > budget;
  return { draw: !overBudget || input.drawAnyway, overBudget, budget };
}

export interface ModelCount {
  model: string;
  count: number;
}

/** How many of the records each model has, the largest first, then by name. */
export function modelCounts(nodes: Pick<FlightDeckNode, "model">[]): ModelCount[] {
  const counts = new Map<string, number>();
  for (const node of nodes) counts.set(node.model, (counts.get(node.model) ?? 0) + 1);
  return [...counts].map(([model, count]) => ({ model, count }))
    .sort((a, b) => b.count - a.count || a.model.localeCompare(b.model));
}

/**
 * The largest per-model limit, below the one in use, that would have loaded no more than
 * `budget` of these records: each model keeps the smaller of what it has and the limit. At
 * least 1, so there is always something to offer.
 */
export function suggestedLimit(counts: ModelCount[], budget: number, currentLimit: number): number {
  const loaded = (limit: number) => counts.reduce((total, entry) => total + Math.min(entry.count, limit), 0);
  let low = 1;
  let high = Math.max(1, Math.min(Math.trunc(currentLimit) - 1, counts.reduce((most, entry) => Math.max(most, entry.count), 1)));
  while (low < high) {
    const middle = Math.ceil((low + high) / 2);
    if (loaded(middle) <= budget) low = middle;
    else high = middle - 1;
  }
  return low;
}

/** How many loaded records the focus picker suggests at once. */
export const FOCUS_SUGGESTION_CAP = 50;

type Record_ = Pick<FlightDeckNode, "id" | "model" | "label">;

/**
 * The loaded records of `model` the focus picker suggests for what has been typed: those whose
 * id starts with it or whose name contains it, in loaded order, up to `cap`.
 */
export function focusSuggestions<T extends Record_>(nodes: T[], model: string, typed: string, cap = FOCUS_SUGGESTION_CAP): T[] {
  const needle = typed.trim().toLowerCase();
  const found: T[] = [];
  for (const node of nodes) {
    if (node.model !== model) continue;
    if (needle && !node.id.toLowerCase().startsWith(needle) && !node.label.toLowerCase().includes(needle)) continue;
    found.push(node);
    if (found.length >= cap) break;
  }
  return found;
}

/**
 * The record id to focus on for what was typed: a loaded record's id, or the id of the loaded
 * record of `model` with that name, or else the text itself, which may be the id of a record
 * that was not loaded. Null when nothing was typed.
 */
export function focusRecordId(nodes: Record_[], model: string, typed: string): string | null {
  const text = typed.trim();
  if (!text) return null;
  const ofModel = nodes.filter((node) => node.model === model);
  if (ofModel.some((node) => node.id === text)) return text;
  const named = ofModel.find((node) => node.label.toLowerCase() === text.toLowerCase());
  return named ? named.id : text;
}
