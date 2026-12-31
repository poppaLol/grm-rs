// A generated workspace of any size, and a stand-in for the gateway that serves it, for the
// drawing-budget tests and measurements. Everything is deterministic: the same arguments always
// give the same records and links.

import type { Page } from "@playwright/test";
import { fixtureSecurityAuditStatus, fixtureSecurityStatus, fixtureVisualProjection } from "../src/fixtures";
import { focusFromSnapshot } from "../src/focusTree";
import type { FlightDeckEdge, FlightDeckNode, FlightDeckSnapshot, FlightDeckVisualProjection } from "../src/types";
import { overviewFromSnapshot } from "../src/workspaceSummary";

/** The models of the generated workspace, largest first, with the share of the records each holds. */
export const LARGE_MODELS = [
  { name: "Ticket", share: 0.3 },
  { name: "Commit", share: 0.22 },
  { name: "Review", share: 0.16 },
  { name: "Build", share: 0.12 },
  { name: "Person", share: 0.08 },
  { name: "Service", share: 0.06 },
  { name: "Release", share: 0.04 },
  { name: "Team", share: 0.02 }
] as const;

const STATUSES = ["planned", "active", "blocked", "completed"];

/** How many records each model holds in a workspace of `records` records. The counts add up to `records`. */
export function largeModelCounts(records: number): Record<string, number> {
  const counts = LARGE_MODELS.map((model) => Math.floor(records * model.share));
  counts[0] += records - counts.reduce((total, count) => total + count, 0);
  return Object.fromEntries(LARGE_MODELS.map((model, index) => [model.name, counts[index]]));
}

/**
 * A whole workspace of `records` records and about `linksPerRecord` links for each. The default
 * is what a real project-memory workspace has (7,642 links on 4,437 records).
 */
export function largeWorkspace(records: number, linksPerRecord = 1.72, workspace = "large-workspace"): FlightDeckSnapshot {
  const counts = largeModelCounts(records);
  const names: string[] = LARGE_MODELS.map((model) => model.name);
  const nodes: FlightDeckNode[] = [];
  const idsByModel: string[][] = [];
  let nextId = 1000;
  for (const name of names) {
    const ids: string[] = [];
    for (let index = 0; index < counts[name]; index += 1) {
      const id = String(nextId);
      nextId += 1;
      ids.push(id);
      nodes.push({
        id,
        model: name,
        label: `${name} ${index + 1}`,
        props: { [`${name[0].toLowerCase()}${name.slice(1)}Id`]: Number(id), title: `${name} ${index + 1}`, status: STATUSES[index % STATUSES.length] }
      });
    }
    idsByModel.push(ids);
  }

  // A small linear congruential generator, so the links are the same on every run.
  let seed = 20261230;
  const random = () => {
    seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
    return seed / 0x100000000;
  };
  // Two kinds of link leave each model: to the next model along, and to the one three along.
  const kinds = names.flatMap((from, index) => [
    { model: `${from.toUpperCase()}_LINKS_${names[(index + 1) % names.length].toUpperCase()}`, from: index, to: (index + 1) % names.length },
    { model: `${from.toUpperCase()}_REFERS_TO_${names[(index + 3) % names.length].toUpperCase()}`, from: index, to: (index + 3) % names.length }
  ]);
  const edges: FlightDeckEdge[] = [];
  const wanted = Math.round(records * linksPerRecord);
  for (let index = 0; edges.length < wanted && records > 1; index += 1) {
    const from = nodes[index % nodes.length];
    const fromModel = names.indexOf(from.model);
    // Every record gets its link to the next model first; the rest are spread over both kinds.
    const kind = kinds[fromModel * 2 + (index < nodes.length ? 0 : random() < 0.5 ? 0 : 1)];
    const targets = idsByModel[kind.to];
    if (targets.length === 0) continue;
    edges.push({ id: `l${index}`, model: kind.model, from: from.id, to: targets[Math.floor(random() * targets.length)], props: {} });
  }

  const edgeCounts: Record<string, number> = {};
  for (const edge of edges) edgeCounts[edge.model] = (edgeCounts[edge.model] ?? 0) + 1;
  return {
    workspace,
    nodeModels: names,
    edgeModels: kinds.map((kind) => kind.model),
    schemaNodeModels: names.map((name) => ({
      name,
      idField: `${name[0].toLowerCase()}${name.slice(1)}Id`,
      fields: [{ name: "title", valueType: "string", required: true }, { name: "status", valueType: "string", required: false }]
    })),
    schemaEdgeModels: kinds.map((kind) => ({ name: kind.model, fromModel: names[kind.from], toModel: names[kind.to], idField: "id", fields: [] })),
    schemaEdges: kinds.map((kind) => ({ model: kind.model, fromModel: names[kind.from], toModel: names[kind.to] })),
    nodes,
    edges,
    modelLimit: records,
    omittedEdges: 0,
    source: "service",
    summary: {
      workspace,
      backend: "inmemory",
      fullWorkspace: { nodeCount: nodes.length, edgeCount: edges.length, nodeModelCount: names.length, edgeModelCount: kinds.length, nodeCounts: counts, edgeCounts },
      loadedSnapshot: { nodeCount: nodes.length, edgeCount: edges.length, nodeCounts: counts, edgeCounts },
      completeness: { modelLimit: records, truncatedNodeModels: [], truncatedEdgeModels: [], omittedEdges: 0, complete: true, reason: null }
    }
  };
}

/** The snapshot the gateway answers with for `?limit=`: the first `limit` records of each model, and the links between them. */
export function boundedSnapshot(full: FlightDeckSnapshot, limit: number): FlightDeckSnapshot {
  const taken: Record<string, number> = {};
  const nodes = full.nodes.filter((node) => {
    taken[node.model] = (taken[node.model] ?? 0) + 1;
    return taken[node.model] <= limit;
  });
  const kept = new Set(nodes.map((node) => node.id));
  const edges = full.edges.filter((edge) => kept.has(edge.from) && kept.has(edge.to));
  const nodeCounts: Record<string, number> = {};
  for (const node of nodes) nodeCounts[node.model] = (nodeCounts[node.model] ?? 0) + 1;
  const edgeCounts: Record<string, number> = {};
  for (const edge of edges) edgeCounts[edge.model] = (edgeCounts[edge.model] ?? 0) + 1;
  const truncated = Object.entries(full.summary?.fullWorkspace.nodeCounts ?? {}).filter(([, count]) => count > limit).map(([model]) => model);
  const omittedEdges = full.edges.length - edges.length;
  return {
    ...full,
    nodes,
    edges,
    modelLimit: limit,
    omittedEdges,
    summary: full.summary && {
      ...full.summary,
      loadedSnapshot: { nodeCount: nodes.length, edgeCount: edges.length, nodeCounts, edgeCounts },
      completeness: {
        modelLimit: limit,
        truncatedNodeModels: truncated,
        truncatedEdgeModels: [],
        omittedEdges,
        complete: truncated.length === 0,
        reason: truncated.length ? `Bounded to ${limit} records per model.` : null
      }
    }
  };
}

/** How many records of each model `boundedSnapshot` keeps at `limit`. */
export function boundedModelCounts(records: number, limit: number): Record<string, number> {
  return Object.fromEntries(Object.entries(largeModelCounts(records)).map(([model, count]) => [model, Math.min(count, limit)]));
}

function projectionFor(full: FlightDeckSnapshot, limit: number): FlightDeckVisualProjection {
  return {
    ...fixtureVisualProjection,
    workspace: full.workspace,
    provenance: { source: "generated_default", generatedFrom: "generated_large_workspace", advisory: true, modelLimit: limit },
    nodeModels: [],
    edgeModels: []
  };
}

/**
 * Answers the app's gateway calls from `full`, as the gateway would: the summary (schema and
 * counts), a snapshot bounded by the `limit` asked for, the visual projection, a focus by
 * traversal, and the security status. The
 * limits asked of the snapshot endpoint are returned, in order, as they arrive.
 */
export async function serveLargeWorkspace(page: Page, full: FlightDeckSnapshot): Promise<number[]> {
  const limits: number[] = [];
  await page.route("**/api/**", async (route) => {
    const url = new URL(route.request().url());
    const limit = Number(url.searchParams.get("limit") ?? full.nodes.length);
    if (url.pathname.endsWith("/snapshot")) {
      limits.push(limit);
      await route.fulfill({ json: boundedSnapshot(full, limit) });
    } else if (url.pathname.endsWith("/summary")) {
      // As the gateway does: the schema and the counts, and no records.
      const { source: _source, ...overview } = overviewFromSnapshot(full);
      await route.fulfill({ json: overview });
    } else if (url.pathname.endsWith("/visual-projection")) {
      await route.fulfill({ json: projectionFor(full, limit) });
    } else if (url.pathname.endsWith("/focus")) {
      const focus = focusFromSnapshot(full, {
        model: url.searchParams.get("model") ?? "",
        id: url.searchParams.get("id") ?? "",
        depth: Number(url.searchParams.get("depth") ?? 1),
        incoming: url.searchParams.get("incoming") === "true"
      });
      if (focus) await route.fulfill({ json: focus });
      else await route.fulfill({ status: 404, contentType: "text/plain", body: "no such record" });
    } else if (url.pathname.endsWith("/audit/status")) {
      await route.fulfill({ json: fixtureSecurityAuditStatus });
    } else {
      await route.fulfill({ json: fixtureSecurityStatus });
    }
  });
  return limits;
}

/** A stored connection profile for the served workspace, as the app itself writes one. */
export function storedServiceProfile(workspace: string, limit: number) {
  return {
    version: 1,
    selectedProfileId: "large-workspace",
    profiles: [{
      id: "large-workspace",
      name: "Large workspace",
      settings: { serviceBaseUrl: "", mode: "local-anonymous-dev", workspace, limit, useFixtureData: false }
    }]
  };
}
