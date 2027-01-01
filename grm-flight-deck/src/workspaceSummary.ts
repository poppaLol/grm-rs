// The Summary page's content: what a workspace holds, worked out from its schema and its
// aggregate counts and from nothing else. No record is read, nothing is sampled and nothing is
// inferred about what the data means, so the same schema and counts always give the same page,
// whatever order the gateway listed them in. Pure (no React, no DOM), so it is unit-tested in
// Node.
//
// Orderings, everywhere on the page:
// - node models: most records first, then by name;
// - links between models: most links first, then by link model name, then by the model the
//   link leaves, then by the model it arrives at;
// - a model's fields: the id field, then the required fields by name, then the optional ones
//   by name;
// - names inside a sentence: in the order of the list the sentence is about.
// Names are compared by code unit, not by locale, so the order is the same in every browser.

import { DRAWING_BUDGET_2D, DRAWING_BUDGET_3D } from "./drawingBudget";
import type { FlightDeckSchemaField, FlightDeckSnapshot, FlightDeckWorkspaceOverview } from "./types";

export interface SummaryField {
  name: string;
  valueType: string;
  required: boolean;
  /** True for the model's id field. */
  id: boolean;
}

export interface SummaryModel {
  name: string;
  records: number;
  /** This model's part of all records, from 0 to 1. Zero in an empty workspace. */
  share: number;
  empty: boolean;
  /** The id field's name, or "" when the schema does not define this model. */
  idField: string;
  fields: SummaryField[];
  /** How many link models leave this model, and how many arrive at it. */
  linkModelsOut: number;
  linkModelsIn: number;
}

/** One link model: the two models it joins, its direction, and how many links it has. */
export interface SummaryLink {
  linkModel: string;
  from: string;
  to: string;
  links: number;
  /** True when it joins a model to itself. */
  self: boolean;
  fields: SummaryField[];
}

export interface SummaryBudget {
  /** The per-model limit the Data view loads with. */
  limit: number;
  /** How many records the Data view would load at that limit: each model's count, or the limit if smaller. */
  dataRecords: number;
  /** How many models hold more records than the limit, so Data would show only part of them. */
  boundedModels: number;
  budget2d: number;
  budget3d: number;
  over2d: boolean;
  over3d: boolean;
}

export interface WorkspaceSummary {
  workspace: string;
  backend: string;
  totals: { records: number; links: number; models: number; linkModels: number };
  models: SummaryModel[];
  links: SummaryLink[];
  /** The written description, one sentence an entry, in a fixed order. */
  description: string[];
  budget: SummaryBudget;
  /** What the Data view does at this size, in words. */
  budgetNote: string;
}

const NUMBER = new Intl.NumberFormat("en-US");

/** A count as the page writes it: 4526 is "4,526". */
export function formatCount(value: number): string {
  return NUMBER.format(value);
}

/** A share as the page writes it: one decimal place, and "<0.1%" for a part too small to show. */
export function formatShare(share: number): string {
  if (share <= 0) return "0%";
  const tenths = Math.round(share * 1000);
  if (tenths === 0) return "<0.1%";
  return `${Math.floor(tenths / 10)}.${tenths % 10}%`;
}

const byName = (a: string, b: string) => (a < b ? -1 : a > b ? 1 : 0);

const SMALL_NUMBERS = ["No", "One", "Two", "Three", "Four", "Five", "Six", "Seven", "Eight", "Nine", "Ten", "Eleven", "Twelve"];

/** A count that opens a sentence: a word up to twelve, digits after that. */
function leadingCount(value: number): string {
  return SMALL_NUMBERS[value] ?? formatCount(value);
}

const plural = (value: number, one: string, many: string) => (value === 1 ? one : many);
const counted = (value: number, one: string, many: string) => `${formatCount(value)} ${plural(value, one, many)}`;

/** How many names a sentence lists before it says how many more there are. */
export const SENTENCE_NAME_CAP = 6;

/** "A", "A and B", "A, B and C"; past the cap, "A, B, C, D, E, F and 5 more". */
function nameList(names: string[]): string {
  if (names.length > SENTENCE_NAME_CAP) {
    return `${names.slice(0, SENTENCE_NAME_CAP).join(", ")} and ${formatCount(names.length - SENTENCE_NAME_CAP)} more`;
  }
  if (names.length <= 1) return names.join("");
  return `${names.slice(0, -1).join(", ")} and ${names[names.length - 1]}`;
}

function summaryFields(idField: string, fields: FlightDeckSchemaField[]): SummaryField[] {
  const seen = new Set<string>();
  const listed: SummaryField[] = [];
  for (const field of fields) {
    if (seen.has(field.name)) continue;
    seen.add(field.name);
    listed.push({ name: field.name, valueType: field.valueType, required: field.required, id: field.name === idField });
  }
  // An id field the schema does not list among the fields is still a field of the model.
  if (idField && !seen.has(idField)) listed.push({ name: idField, valueType: "id", required: true, id: true });
  const rank = (field: SummaryField) => (field.id ? 0 : field.required ? 1 : 2);
  return listed.sort((a, b) => rank(a) - rank(b) || byName(a.name, b.name));
}

/** A model's fields on one line: "ticketId (id), title: string, status?: string". A "?" marks an optional field. */
export function fieldsLine(fields: SummaryField[]): string {
  return fields
    .map((field) => (field.id ? `${field.name} (id)` : `${field.name}${field.required ? "" : "?"}: ${field.valueType}`))
    .join(", ");
}

/**
 * The summary of a workspace, from its overview (the schema and the aggregate counts) and the
 * per-model limit the Data view would load with.
 */
export function workspaceSummary(overview: FlightDeckWorkspaceOverview, limit: number): WorkspaceSummary {
  const full = overview.fullWorkspace;
  const count = (counts: Record<string, number> | undefined, name: string) => {
    const value = counts && Object.prototype.hasOwnProperty.call(counts, name) ? counts[name] : 0;
    return typeof value === "number" && Number.isFinite(value) && value > 0 ? Math.trunc(value) : 0;
  };

  const schemaNodes = new Map(overview.schemaNodeModels.map((model) => [model.name, model]));
  const schemaLinks = [...overview.schemaEdgeModels];
  // Every model named anywhere: by the schema, or by a count the schema has no model for.
  const modelNames = [...new Set([...overview.nodeModels, ...schemaNodes.keys(), ...Object.keys(full.nodeCounts ?? {})])];
  const records = full.nodeCount;

  const models: SummaryModel[] = modelNames.map((name) => {
    const schema = schemaNodes.get(name);
    const held = count(full.nodeCounts, name);
    return {
      name,
      records: held,
      share: records > 0 ? held / records : 0,
      empty: held === 0,
      idField: schema?.idField ?? "",
      fields: schema ? summaryFields(schema.idField, schema.fields) : [],
      linkModelsOut: schemaLinks.filter((link) => link.fromModel === name).length,
      linkModelsIn: schemaLinks.filter((link) => link.toModel === name).length
    };
  }).sort((a, b) => b.records - a.records || byName(a.name, b.name));

  const links: SummaryLink[] = schemaLinks.map((link) => ({
    linkModel: link.name,
    from: link.fromModel,
    to: link.toModel,
    links: count(full.edgeCounts, link.name),
    self: link.fromModel === link.toModel,
    fields: summaryFields(link.idField, link.fields)
  })).sort((a, b) => b.links - a.links || byName(a.linkModel, b.linkModel) || byName(a.from, b.from) || byName(a.to, b.to));

  const totals = { records, links: full.edgeCount, models: full.nodeModelCount, linkModels: full.edgeModelCount };
  const budget = summaryBudget(models, limit);
  return {
    workspace: overview.workspace,
    backend: overview.backend,
    totals,
    models,
    links,
    description: describe(totals, models, links),
    budget,
    budgetNote: budgetNote(budget, totals.records)
  };
}

function summaryBudget(models: SummaryModel[], limit: number): SummaryBudget {
  const bound = Math.max(1, Math.trunc(limit));
  const dataRecords = models.reduce((total, model) => total + Math.min(model.records, bound), 0);
  return {
    limit: bound,
    dataRecords,
    boundedModels: models.filter((model) => model.records > bound).length,
    budget2d: DRAWING_BUDGET_2D,
    budget3d: DRAWING_BUDGET_3D,
    over2d: dataRecords > DRAWING_BUDGET_2D,
    over3d: dataRecords > DRAWING_BUDGET_3D
  };
}

// The sentences, always in this order; one that has nothing to say is left out.
//  1. what the workspace holds;
//  2. the largest model;
//  3. the models with no records;
//  4. the link model with the most links;
//  5. the link models with no links;
//  6. the models no link model touches.
function describe(totals: WorkspaceSummary["totals"], models: SummaryModel[], links: SummaryLink[]): string[] {
  const sentences: string[] = [
    `This workspace holds ${counted(totals.records, "record", "records")} in ${counted(totals.models, "model", "models")} `
      + `and ${counted(totals.links, "link", "links")} in ${counted(totals.linkModels, "link model", "link models")}.`
  ];

  const most = models[0]?.records ?? 0;
  if (most > 0) {
    const largest = models.filter((model) => model.records === most);
    sentences.push(largest.length === 1
      ? `The largest model is ${largest[0].name} with ${counted(most, "record", "records")}, ${formatShare(largest[0].share)} of all records.`
      : `The largest models are ${nameList(largest.map((model) => model.name))} with ${counted(most, "record", "records")} each.`);
  }

  const empty = models.filter((model) => model.empty).map((model) => model.name);
  if (models.length > 0 && empty.length === models.length) {
    sentences.push(models.length === 1 ? "Its one model is empty." : `All ${formatCount(models.length)} models are empty.`);
  } else if (empty.length > 0) {
    sentences.push(`${leadingCount(empty.length)} ${plural(empty.length, "model is", "models are")} empty: ${nameList(empty)}.`);
  } else if (models.length > 0) {
    sentences.push("No model is empty.");
  }

  const mostLinks = links[0]?.links ?? 0;
  if (mostLinks > 0) {
    const busiest = links.filter((link) => link.links === mostLinks);
    sentences.push(busiest.length === 1
      ? `The most used link model is ${busiest[0].linkModel}, from ${busiest[0].from} to ${busiest[0].to}, with ${counted(mostLinks, "link", "links")}.`
      : `The most used link models are ${nameList(busiest.map((link) => link.linkModel))} with ${counted(mostLinks, "link", "links")} each.`);
  }

  const unused = links.filter((link) => link.links === 0).map((link) => link.linkModel);
  if (links.length > 0 && unused.length === links.length) {
    sentences.push(links.length === 1 ? "Its one link model has no links." : `None of the ${formatCount(links.length)} link models has any links.`);
  } else if (unused.length > 0) {
    sentences.push(`${leadingCount(unused.length)} ${plural(unused.length, "link model has", "link models have")} no links: ${nameList(unused)}.`);
  }

  const unlinked = models.filter((model) => model.linkModelsOut === 0 && model.linkModelsIn === 0).map((model) => model.name);
  if (links.length > 0 && unlinked.length > 0) {
    sentences.push(`${leadingCount(unlinked.length)} ${plural(unlinked.length, "model has", "models have")} no link model to or from ${plural(unlinked.length, "it", "them")}: ${nameList(unlinked)}.`);
  }
  return sentences;
}

function budgetNote(budget: SummaryBudget, records: number): string {
  const loads = budget.dataRecords === records
    ? `Data loads all ${counted(records, "record", "records")}`
    : `Data loads up to ${formatCount(budget.limit)} records of each model, ${counted(budget.dataRecords, "record", "records")} of the ${formatCount(records)} here`;
  const budgets = `${formatCount(budget.budget2d)} records in 2D and ${formatCount(budget.budget3d)} in 3D`;
  if (budget.over2d) {
    return `${loads}. That is over the drawing budget of ${budgets}, so Data will show what it loaded and ask before it draws anything. Focusing on one record draws that record and what is linked to it, and loads nothing else.`;
  }
  if (budget.over3d) {
    return `${loads}. That is within the 2D drawing budget of ${formatCount(budget.budget2d)} records and over the 3D budget of ${formatCount(budget.budget3d)}, so the 3D view will ask before it draws them.`;
  }
  return `${loads}, within the drawing budget of ${budgets}.`;
}

/**
 * The whole summary as plain text, section by section, as the page writes it: the one string
 * the determinism test compares.
 */
export function summaryText(summary: WorkspaceSummary): string {
  const lines: string[] = [
    `Workspace ${summary.workspace} (${summary.backend})`,
    "",
    summary.description.join(" "),
    "",
    `Records: ${formatCount(summary.totals.records)}`,
    `Links: ${formatCount(summary.totals.links)}`,
    `Models: ${formatCount(summary.totals.models)}`,
    `Link models: ${formatCount(summary.totals.linkModels)}`,
    "",
    "Opening the data",
    summary.budgetNote,
    "",
    "Models (most records first, then by name)"
  ];
  for (const model of summary.models) {
    lines.push(`${model.name}: ${model.empty ? "empty" : `${counted(model.records, "record", "records")} (${formatShare(model.share)})`}${model.fields.length ? ` - ${fieldsLine(model.fields)}` : ""}`);
  }
  lines.push("", "Links between models (most links first, then by link model)");
  for (const link of summary.links) {
    lines.push(`${link.from} -> ${link.to} by ${link.linkModel}: ${link.links === 0 ? "no links" : counted(link.links, "link", "links")}`);
  }
  return lines.join("\n");
}

/**
 * The overview a snapshot carries with it: its schema and its workspace totals. It is how
 * fixture data, which has no gateway to ask, gets its Summary page. A snapshot without totals
 * is counted as it stands; a service workspace never takes this path.
 */
export function overviewFromSnapshot(snapshot: FlightDeckSnapshot): FlightDeckWorkspaceOverview {
  const schemaEdgeModels = snapshot.schemaEdgeModels
    ?? snapshot.schemaEdges?.map((edge) => ({ name: edge.model, fromModel: edge.fromModel, toModel: edge.toModel, idField: "", fields: [] }))
    ?? [];
  const tally = (items: { model: string }[]) => {
    const counts: Record<string, number> = {};
    for (const item of items) counts[item.model] = (counts[item.model] ?? 0) + 1;
    return counts;
  };
  return {
    workspace: snapshot.workspace,
    backend: snapshot.summary?.backend ?? snapshot.source,
    fullWorkspace: snapshot.summary?.fullWorkspace ?? {
      nodeCount: snapshot.nodes.length,
      edgeCount: snapshot.edges.length,
      nodeModelCount: snapshot.nodeModels.length,
      edgeModelCount: snapshot.edgeModels.length,
      nodeCounts: tally(snapshot.nodes),
      edgeCounts: tally(snapshot.edges)
    },
    nodeModels: snapshot.nodeModels,
    edgeModels: snapshot.edgeModels,
    schemaNodeModels: snapshot.schemaNodeModels ?? snapshot.nodeModels.map((name) => ({ name, idField: "", fields: [] })),
    schemaEdgeModels,
    schemaEdges: snapshot.schemaEdges ?? schemaEdgeModels.map((edge) => ({ model: edge.name, fromModel: edge.fromModel, toModel: edge.toModel })),
    source: snapshot.source
  };
}

/**
 * The overview as a snapshot with no records in it: what the Schema view draws, and selects
 * models in, before any records have been loaded.
 */
export function schemaOnlySnapshot(overview: FlightDeckWorkspaceOverview): FlightDeckSnapshot {
  return {
    workspace: overview.workspace,
    nodeModels: overview.nodeModels,
    edgeModels: overview.edgeModels,
    schemaNodeModels: overview.schemaNodeModels,
    schemaEdgeModels: overview.schemaEdgeModels,
    schemaEdges: overview.schemaEdges,
    nodes: [],
    edges: [],
    modelLimit: 0,
    omittedEdges: 0,
    source: overview.source
  };
}
