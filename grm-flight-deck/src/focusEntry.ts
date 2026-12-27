// Entering the focus view: what a selection can be focused on, and the bounds a new focus
// starts with. Pure (no React, no DOM), so it can be unit-tested in Node. Nothing here names a
// model: the targets come from the selection and the loaded records and links.

import { FOCUS_DEFAULT_DEPTH, FOCUS_MAX_DEPTH } from "./focusTree";
import { schemaNodeId } from "./schemaFocus";
import type { FlightDeckSnapshot, SelectedGraphItem } from "./types";

// The bounds last used, so the next focus opens the same way.

export const FOCUS_BOUNDS_STORAGE_KEY = "grm-flight-deck.focus-bounds.v1";

/** How far a focus walks, and whether it also shows the records whose links arrive. */
export interface FocusBounds {
  depth: number;
  incoming: boolean;
}

export const DEFAULT_FOCUS_BOUNDS: FocusBounds = { depth: FOCUS_DEFAULT_DEPTH, incoming: true };

interface BoundsStorage {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

/** Keeps stored or requested bounds inside what the focus view offers. */
export function sanitizeFocusBounds(value: unknown): FocusBounds {
  const stored = (typeof value === "object" && value !== null ? value : {}) as Partial<Record<keyof FocusBounds, unknown>>;
  const depth = typeof stored.depth === "number" && Number.isFinite(stored.depth)
    ? Math.min(FOCUS_MAX_DEPTH, Math.max(1, Math.trunc(stored.depth)))
    : DEFAULT_FOCUS_BOUNDS.depth;
  return { depth, incoming: typeof stored.incoming === "boolean" ? stored.incoming : DEFAULT_FOCUS_BOUNDS.incoming };
}

export function readFocusBounds(storage: BoundsStorage | null | undefined): FocusBounds {
  try {
    return sanitizeFocusBounds(JSON.parse(storage?.getItem(FOCUS_BOUNDS_STORAGE_KEY) ?? "null"));
  } catch {
    return DEFAULT_FOCUS_BOUNDS;
  }
}

export function writeFocusBounds(storage: BoundsStorage | null | undefined, bounds: FocusBounds) {
  try {
    storage?.setItem(FOCUS_BOUNDS_STORAGE_KEY, JSON.stringify(sanitizeFocusBounds(bounds)));
  } catch {
    // Storage can be unavailable (private mode); the choice then lasts for this page only.
  }
}

/** "out + in" or "out", as the focus view's own direction switch words it. */
export function directionLabel(incoming: boolean): string {
  return incoming ? "Out + in" : "Out";
}

// What a selection can be focused on.

export interface FocusTarget {
  /** self: the selected record itself; from and to: the two ends of a selected link. */
  role: "self" | "from" | "to";
  model: string;
  id: string;
  label: string;
}

/**
 * What a selection offers to focus on. A record offers itself. A link has no tree of its own,
 * so it offers the record at each end, the one it leaves first; a link from a record to itself
 * offers that record once. An end that is not among the loaded records is left out.
 *
 * In the Schema view the same holds of models: a model offers itself, and a relationship
 * model's legal direction offers the model at each end.
 */
export function focusTargets(selected: SelectedGraphItem | null, graph: Pick<FlightDeckSnapshot, "nodes" | "edges"> | null): FocusTarget[] {
  if (!selected) return [];
  if (selected.kind === "node") {
    return [{ role: "self", model: selected.model, id: selected.id, label: selected.label }];
  }
  if (selected.id.startsWith("schema-edge:")) {
    const ends = [["from", selected.props.fromModel] as const, ["to", selected.props.toModel] as const]
      .filter((end): end is readonly ["from" | "to", string] => typeof end[1] === "string" && end[1] !== "");
    return (ends.length === 2 && ends[0][1] === ends[1][1] ? ends.slice(0, 1) : ends)
      .map(([role, model]) => ({ role, model, id: schemaNodeId(model), label: model }));
  }
  const edge = graph?.edges.find((entry) => entry.id === selected.id);
  if (!edge || !graph) return [];
  const ends = edge.from === edge.to ? [["from", edge.from] as const] : [["from", edge.from] as const, ["to", edge.to] as const];
  return ends.flatMap(([role, id]) => {
    const record = graph.nodes.find((node) => node.id === id);
    return record ? [{ role, model: record.model, id: record.id, label: record.label }] : [];
  });
}
