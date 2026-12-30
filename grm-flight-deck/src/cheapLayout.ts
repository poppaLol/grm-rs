// The cheap layout: which 2D layout a snapshot opens in, and what the view says about it.
// The force layout compares every pair of records on the main thread before anything is drawn,
// so from a few hundred records it holds the page for seconds, and nothing can interrupt it.
// At that size the view opens in the "By model" layout instead, which places each record with
// one sum, and says so. Pure (no React, no DOM), so it can be unit-tested in Node.

export type LayoutName = "force" | "models" | "groups" | "hierarchy" | "circle" | "grid";

/** The layout a large snapshot opens in when the force layout would have been the default. */
export const CHEAP_LAYOUT: LayoutName = "models";

/** What the layouts are called in the Layout control. */
export const LAYOUT_LABELS: Record<LayoutName, string> = {
  force: "Force",
  models: "By model",
  groups: "Groups",
  hierarchy: "Hierarchy",
  circle: "Circle",
  grid: "Grid"
};

export function isLayoutName(value: string | undefined): value is LayoutName {
  return value !== undefined && Object.prototype.hasOwnProperty.call(LAYOUT_LABELS, value);
}

/**
 * From this many records the 2D view does not open in the force layout by itself. Set by
 * measurement (see the README, "Cheap Layout"): it is the size at which the force layout holds
 * the main thread for about a second in the two-core test container.
 */
export const CHEAP_LAYOUT_THRESHOLD: number = 300;

/**
 * Seconds the force layout holds the main thread for each million pairs of records, that is
 * for (records / 1000) squared. Fitted to the measurements in the README: 1.1 s at 300 records,
 * 2.8 s at 500, 4.1 s at 600 and 8.9 s at 900 all lie within 6% of it.
 */
export const FORCE_SECONDS_PER_MILLION_PAIRS = 11.6;

/**
 * Above this many records the force layout, run after another layout has been drawn (which is
 * how a large snapshot now always meets it), was measured about seven times slower for each
 * pair: 69 s at 950 records, 78 s at 1,000 and 178 s at 1,500, where opening straight into it
 * took 11.6 s at 1,000. The browser's JavaScript engine runs the same code more slowly there;
 * why is not known (see the README). The estimate follows what was measured.
 */
export const FORCE_SLOW_ABOVE = 900;
export const FORCE_SLOW_SECONDS_PER_MILLION_PAIRS = 79;

/** About how long the force layout holds the page for `records` records, in the test container. */
export function forceLayoutSeconds(records: number): number {
  const thousands = Math.max(0, records) / 1000;
  const rate = records > FORCE_SLOW_ABOVE ? FORCE_SLOW_SECONDS_PER_MILLION_PAIRS : FORCE_SECONDS_PER_MILLION_PAIRS;
  return rate * thousands * thousands;
}

/**
 * A wait in words, no more exact than the estimate behind it: seconds up to ten, then the
 * nearest five seconds, then minutes. Read after "may take".
 */
export function waitWords(seconds: number): string {
  if (seconds < 1.5) return "about a second";
  if (seconds < 9.5) return `about ${Math.round(seconds)} seconds`;
  if (seconds < 52.5) return `about ${Math.round(seconds / 5) * 5} seconds`;
  if (seconds < 75) return "about a minute";
  if (seconds < 105) return "over a minute";
  return `about ${Math.round(seconds / 60)} minutes`;
}

/**
 * A choice of the force layout covers snapshots up to this many times the size of the one it
 * was made on. Past that the wait is more than twice the one that was accepted, so the view
 * opens in the cheap layout and says so again.
 */
export const FORCE_CHOICE_GROWTH = 1.5;

export interface LayoutDecisionInput {
  /** How many records are about to be laid out. */
  records: number;
  /** The layout the view would use: the stored or chosen style, or "force" when there is none. */
  preferred: LayoutName;
  /** Whether "force" is a stored choice, not only the default. It changes the wording, not the layout. */
  forceStored: boolean;
  /**
   * The size of the snapshot on which the force layout was chosen during this connection, or
   * null when it was not. It is never stored.
   */
  forceChosenAt: number | null;
}

export interface LayoutDecision {
  /** The layout to run. */
  layout: LayoutName;
  /**
   * Why: "as-preferred" is the layout the view would use anyway; "cheap" is a large snapshot
   * opened in the cheap layout instead of force; "force-chosen" is force on a large snapshot
   * because it was chosen during this connection.
   */
  reason: "as-preferred" | "cheap" | "force-chosen";
  /** The line shown by the Layout control, or null when there is nothing to say. */
  message: string | null;
  /** What the wait notice says while the layout runs, or null for the usual words. */
  waitMessage: string | null;
}

const NUMBER = new Intl.NumberFormat("en");

/**
 * Which layout a 2D view of `records` records runs, and what it says. Any layout but force is
 * used as it is. Force is used under the threshold, and over it only when it was chosen during
 * this connection on a snapshot not much smaller than this one: a choice read back from storage
 * does not count, because the page cannot warn before a wait it then cannot interrupt.
 */
export function layoutDecision(input: LayoutDecisionInput): LayoutDecision {
  const { records, preferred, forceStored, forceChosenAt } = input;
  if (preferred !== "force" || records < CHEAP_LAYOUT_THRESHOLD) {
    return { layout: preferred, reason: "as-preferred", message: null, waitMessage: null };
  }
  const wait = waitWords(forceLayoutSeconds(records));
  const count = NUMBER.format(records);
  if (forceChosenAt !== null && records <= forceChosenAt * FORCE_CHOICE_GROWTH) {
    return {
      layout: "force",
      reason: "force-chosen",
      message: `Force layout of ${count} records. Each run may take ${wait}.`,
      waitMessage: `Running the force layout on ${count} records. This may take ${wait}.`
    };
  }
  const force = forceStored ? "Force layout, the stored choice," : "Force layout";
  return {
    layout: CHEAP_LAYOUT,
    reason: "cheap",
    message: `Opened in ${LAYOUT_LABELS[CHEAP_LAYOUT]} because there are ${count} records. ${force} may take ${wait}.`,
    waitMessage: null
  };
}

/** The room each record has in a block, and the gap between two blocks. */
export const BLOCK_CELL_WIDTH = 84;
export const BLOCK_CELL_HEIGHT = 60;
export const BLOCK_GAP = 180;

export interface BlockRecord {
  id: string;
  group: string;
}

export interface ModelBlock {
  group: string;
  count: number;
  columns: number;
  rows: number;
  /** The top left corner of the block's first cell. */
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface ModelBlockLayout {
  positions: Record<string, { x: number; y: number }>;
  blocks: ModelBlock[];
}

/**
 * The "By model" layout: the records of each group (a model, unless the projection groups
 * models together) stand in a block of their own, in the order they were loaded, and the blocks
 * are set out in rows, the largest group first and then by name, to about the proportions of
 * the canvas (`aspect` is its width over its height). Each record is placed once; nothing
 * depends on the links.
 */
export function modelBlockLayout(records: BlockRecord[], aspect = 1.5): ModelBlockLayout {
  const members = new Map<string, string[]>();
  for (const record of records) {
    const ids = members.get(record.group);
    if (ids) ids.push(record.id);
    else members.set(record.group, [record.id]);
  }
  const groups = [...members].sort((a, b) => b[1].length - a[1].length || a[0].localeCompare(b[0]));
  const sized = groups.map(([group, ids]) => {
    // About as wide as it is tall on screen, whatever the shape of one cell.
    const columns = Math.max(1, Math.ceil(Math.sqrt(ids.length * BLOCK_CELL_HEIGHT / BLOCK_CELL_WIDTH)));
    const rows = Math.ceil(ids.length / columns);
    return { group, ids, columns, rows, width: columns * BLOCK_CELL_WIDTH, height: rows * BLOCK_CELL_HEIGHT };
  });
  const area = sized.reduce((total, block) => total + (block.width + BLOCK_GAP) * (block.height + BLOCK_GAP), 0);
  const shape = Number.isFinite(aspect) && aspect > 0 ? Math.min(4, Math.max(0.25, aspect)) : 1.5;
  const rowWidth = Math.max(Math.sqrt(area * shape), ...sized.map((block) => block.width));

  const positions: Record<string, { x: number; y: number }> = {};
  const blocks: ModelBlock[] = [];
  let x = 0;
  let y = 0;
  let rowHeight = 0;
  for (const block of sized) {
    if (x > 0 && x + block.width > rowWidth) {
      x = 0;
      y += rowHeight + BLOCK_GAP;
      rowHeight = 0;
    }
    block.ids.forEach((id, index) => {
      positions[id] = {
        x: x + (index % block.columns + 0.5) * BLOCK_CELL_WIDTH,
        y: y + (Math.floor(index / block.columns) + 0.5) * BLOCK_CELL_HEIGHT
      };
    });
    blocks.push({ group: block.group, count: block.ids.length, columns: block.columns, rows: block.rows, x, y, width: block.width, height: block.height });
    x += block.width + BLOCK_GAP;
    rowHeight = Math.max(rowHeight, block.height);
  }
  return { positions, blocks };
}
