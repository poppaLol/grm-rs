// Status groups: the one rule for reading a record's free-text status. It decides which group
// a record is in, that group's label, colour and place in the order, and how records are
// ordered inside a group. The 2D status lanes, the 3D status floors, the first and last
// ordered bands and the focus view all call this module, so a record is in the same group
// whichever of them draws it. Nothing here names a model: any record with a status-like field
// can be grouped. Pure and deterministic, so it can be unit-tested in Node.
//
// A status is free text whose LEADING words carry the meaning ("completed 2026-12-27 - PRs
// merged", "in progress - design", "idea, largely overtaken"). The text is lower-cased, and
// hyphens, underscores and capitals inside a word are read as spaces ("in-progress",
// "in_progress" and "InProgress" are all "in progress"). The longest entry of the table below
// that the text starts with decides the group, so "ready for review" is in progress although
// "ready" alone is planned. Entries are prefixes: "implement" takes "implementing" and also
// "implemented locally - unpushed branch", which is why "implemented" is not read as done.
//
// | Group        | Meaning                           | Leading words                              |
// | ------------ | --------------------------------- | ------------------------------------------ |
// | done         | finished; nothing more is expected | STATUS_WORDS.done                          |
// | in progress  | in hand, stuck or not             | STATUS_WORDS.active                        |
// | planned      | intended, not yet begun           | STATUS_WORDS.planned                       |
// | other status | a status no entry matches         | anything else                              |
// | no status    | the record carries no status      | missing, blank, or not text                |
// | parked       | set aside, replaced or dropped    | STATUS_WORDS.parked                        |
//
// The groups are listed in their order: what is finished, what is in hand, what is to come,
// what could not be classified, and last what is not going to happen as things stand.

import type { JsonValue } from "./types";

export type StatusGroupKey = "done" | "active" | "planned" | "other" | "none" | "parked";

export interface StatusGroup {
  key: StatusGroupKey;
  label: string;
  color: string;
}

/** Every group, in order: first to last in a list, left to right or top to bottom in 2D, top floor to bottom floor in 3D. */
export const STATUS_GROUPS: readonly StatusGroup[] = [
  { key: "done", label: "done", color: "#2dbe8f" },
  { key: "active", label: "in progress", color: "#d19a4a" },
  { key: "planned", label: "planned", color: "#6db6e8" },
  { key: "other", label: "other status", color: "#5c6b73" },
  { key: "none", label: "no status", color: "#5c6b73" },
  { key: "parked", label: "parked", color: "#7d8b91" }
];

/**
 * The face of a record card that carries no status, where a view paints cards by status. Darker
 * than any group colour: such a card is left unpainted, not given a colour that could be read
 * as a status.
 */
export const NO_STATUS_FACE_COLOR = "#2c3940";

/** The field read for a record's status when no other field has been chosen for its model. */
export const DEFAULT_STATUS_FIELD = "status";

/**
 * The word table. A status belongs to the group holding the longest entry it starts with.
 * Entries are prefixes, so "complete" also takes "completed" and "cancel" takes "cancelled".
 */
export const STATUS_WORDS: Record<"done" | "active" | "planned" | "parked", readonly string[]> = {
  done: [
    "complete", "done", "merged", "closed", "resolved", "shipped", "delivered", "finished", "released",
    "fixed", "landed", "answered", "accepted", "proven", "mitigated"
  ],
  active: [
    "active", "in progress", "inprogress", "in review", "under review", "review", "ready for review",
    "ready for merge", "ready to merge", "awaiting review", "implement", "partial", "partly", "started",
    "starting", "ongoing", "underway", "under way", "wip", "doing", "confirmed", "blocked"
  ],
  planned: [
    "planned", "proposed", "open", "next", "ready", "approved", "pending", "recommended", "strategic",
    "todo", "to do", "backlog", "draft", "queued", "scheduled", "not started", "upcoming"
  ],
  parked: [
    "parked", "deferred", "postponed", "paused", "shelved", "on hold", "someday", "idea", "superseded",
    "overtaken", "obsolete", "duplicate", "rejected", "declined", "abandoned", "dropped", "withdrawn",
    "cancel", "wont", "will not"
  ]
};

const WORD_TABLE: [string, StatusGroupKey][] = (Object.entries(STATUS_WORDS) as [StatusGroupKey, readonly string[]][])
  .flatMap(([key, words]) => words.map((word) => [word, key] as [string, StatusGroupKey]))
  // Longest first, so the first entry a status starts with is the longest one.
  .sort((a, b) => b[0].length - a[0].length || a[0].localeCompare(b[0]));

const GROUP_BY_KEY = new Map(STATUS_GROUPS.map((group) => [group.key, group]));
const GROUP_RANK = new Map(STATUS_GROUPS.map((group, i) => [group.key, i]));

/** A status as the word table reads it: lower case, single spaces, no leading punctuation. */
export function normaliseStatus(status: string): string {
  return status
    .replace(/([a-z])([A-Z])/g, "$1 $2")
    .toLowerCase()
    .replace(/['\u2019]/g, "")
    .replace(/[\s_-]+/g, " ")
    .replace(/^[^a-z0-9]+/, "")
    .trim();
}

/** The group a status value belongs to. Anything but text, and blank text, is "none". */
export function statusGroup(status: unknown): StatusGroupKey {
  if (typeof status !== "string" || status.trim() === "") return "none";
  const value = normaliseStatus(status);
  for (const [word, key] of WORD_TABLE) if (value.startsWith(word)) return key;
  return "other";
}

/** The group of a record, read from the named field of its properties. */
export function recordStatusGroup(props: Record<string, unknown>, statusField: string = DEFAULT_STATUS_FIELD): StatusGroupKey {
  return statusField ? statusGroup(props[statusField]) : "none";
}

export function statusGroupInfo(key: StatusGroupKey): StatusGroup {
  return GROUP_BY_KEY.get(key)!;
}

export function statusGroupColor(key: StatusGroupKey): string {
  return statusGroupInfo(key).color;
}

export function statusGroupLabel(key: StatusGroupKey): string {
  return statusGroupInfo(key).label;
}

/** A group's place in the order, from 0. */
export function statusGroupRank(key: StatusGroupKey): number {
  return GROUP_RANK.get(key)!;
}

/**
 * The groups as storeys, bottom to top: the order reversed, so the first group is the top
 * floor and a building read from its roof down reads like a list of lanes.
 */
export function statusFloorSpec(): { keys: string[]; labels: string[]; colors: string[] } {
  const floors = [...STATUS_GROUPS].reverse();
  return { keys: floors.map((group) => group.key), labels: floors.map((group) => group.label), colors: floors.map((group) => group.color) };
}

// Order within a group: by the value of a chosen field.

export type OrderScale = "number" | "time" | "text";

export function isMissingValue(value: JsonValue | undefined): boolean {
  return value === undefined || value === null || (typeof value === "string" && value.trim() === "");
}

const NUMBER_TYPE = /^(int|integer|i\d+|u\d+|f\d+|float|double|number|decimal|long|short)\b/i;
const TIME_TYPE = /(date|time)/i;
const ISO_DATE = /^\d{4}-\d{2}-\d{2}/;

/** How a field's values order: from its schema type when it names one, else from the values. */
export function orderScale(values: (JsonValue | undefined)[], valueType = ""): OrderScale {
  if (NUMBER_TYPE.test(valueType)) return "number";
  if (TIME_TYPE.test(valueType)) return "time";
  const present = values.filter((value) => !isMissingValue(value));
  if (present.length === 0) return "text";
  if (present.every((value) => typeof value === "number" || (typeof value === "string" && value.trim() !== "" && Number.isFinite(Number(value))))) {
    return "number";
  }
  if (present.every((value) => typeof value === "string" && ISO_DATE.test(value.trim()) && Number.isFinite(Date.parse(value.trim())))) {
    return "time";
  }
  return "text";
}

export type SortKey = { kind: "number" | "time"; value: number; text: string } | { kind: "text"; value: string; text: string };

/** A value's place on a scale, or null when it is missing or does not fit the scale. */
export function sortKey(value: JsonValue | undefined, scale: OrderScale): SortKey | null {
  if (isMissingValue(value)) return null;
  const text = typeof value === "string" ? value.trim() : JSON.stringify(value);
  if (scale === "number") {
    const number = typeof value === "number" ? value : Number(text);
    return Number.isFinite(number) ? { kind: "number", value: number, text: String(number) } : null;
  }
  if (scale === "time") {
    const time = Date.parse(text);
    return Number.isFinite(time) ? { kind: "time", value: time, text } : null;
  }
  return { kind: "text", value: text, text };
}

export const TEXT_ORDER = new Intl.Collator("en", { numeric: true, sensitivity: "base" });

/** Numbers ascending, dates by time, text alphabetically; a missing value comes last. */
export function compareSortKeys(a: SortKey | null, b: SortKey | null): number {
  if (a === null || b === null) return a === null ? (b === null ? 0 : 1) : -1;
  if (a.kind === "text" || b.kind === "text") return TEXT_ORDER.compare(String(a.value), String(b.value));
  return a.value - b.value;
}

export interface OrderableRecord {
  id: string;
  label: string;
  props: Record<string, JsonValue>;
}

export interface FieldOrder<T> {
  /** The records by the field's value, then label, then id. */
  ordered: T[];
  scale: OrderScale;
  keyOf: Map<string, SortKey | null>;
}

/** Orders records by one field. This is the order records keep inside a status group. */
export function orderByField<T extends OrderableRecord>(records: T[], field: string, valueType = ""): FieldOrder<T> {
  const scale = orderScale(records.map((record) => record.props[field]), valueType);
  const keyOf = new Map(records.map((record) => [record.id, sortKey(record.props[field], scale)]));
  const ordered = [...records].sort((a, b) => compareSortKeys(keyOf.get(a.id)!, keyOf.get(b.id)!)
    || TEXT_ORDER.compare(a.label, b.label) || a.id.localeCompare(b.id));
  return { ordered, scale, keyOf };
}

export interface StatusGroupMembers extends StatusGroup {
  /** The group's records, in the order they were given. */
  memberIds: string[];
}

export interface StatusGrouping {
  /** The groups that hold a record, in group order. Empty groups are left out. */
  groups: StatusGroupMembers[];
  /** Record id -> group key. */
  groupOf: Map<string, StatusGroupKey>;
  /** False when no record carries a status: there is then nothing to group by. */
  hasStatus: boolean;
}

/**
 * Puts records into their status groups, keeping the order they come in within each group. Pass
 * records already ordered (by `orderByField`, or in ordered-band order) and every group reads in
 * that order. `statusFieldOf` names the field to read for each record; "" reads none.
 */
export function groupByStatus<T extends { id: string; props: Record<string, unknown> }>(
  records: T[],
  statusFieldOf: string | ((record: T) => string) = DEFAULT_STATUS_FIELD
): StatusGrouping {
  const fieldOf = typeof statusFieldOf === "string" ? () => statusFieldOf : statusFieldOf;
  const members = new Map<StatusGroupKey, string[]>();
  const groupOf = new Map<string, StatusGroupKey>();
  for (const record of records) {
    const key = recordStatusGroup(record.props, fieldOf(record));
    groupOf.set(record.id, key);
    members.set(key, [...(members.get(key) ?? []), record.id]);
  }
  const groups = STATUS_GROUPS.filter((group) => members.has(group.key)).map((group) => ({ ...group, memberIds: members.get(group.key)! }));
  return { groups, groupOf, hasStatus: groups.some((group) => group.key !== "none") };
}
