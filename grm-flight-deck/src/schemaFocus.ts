// Schema focus: one model as the root, and the models it links to and from as a branching
// tree. It reads the loaded schema only (node models, edge models and their legal directions),
// never records, and reuses the focus view's walk, tree and layout by presenting the schema as
// a small graph: a node per model, a link per legal direction. Pure, so it is unit-tested in Node.

import { focusFromSnapshot, type FocusBranch, type FocusLabels } from "./focusTree";
import type { FlightDeckFocusResponse, FlightDeckNode, FlightDeckSchemaEdge, FlightDeckSchemaNodeModel, FlightDeckSnapshot, FocusRequest } from "./types";

/** How the app names a model when it is selected as one, as the Schema view's cards do. */
export const SCHEMA_NODE_PREFIX = "schema-node:";

export function schemaNodeId(model: string): string {
  return `${SCHEMA_NODE_PREFIX}${model}`;
}

/** The model a schema selection id names, or null for the id of a record. */
export function modelOfSchemaNode(id: string): string | null {
  return id.startsWith(SCHEMA_NODE_PREFIX) ? id.slice(SCHEMA_NODE_PREFIX.length) : null;
}

function nodeModelsOf(snapshot: FlightDeckSnapshot): FlightDeckSchemaNodeModel[] {
  return snapshot.schemaNodeModels ?? snapshot.nodeModels.map((name) => ({ name, idField: "id", fields: [] }));
}

/** Legal directions, in the order the Schema view numbers them. */
function directionsOf(snapshot: FlightDeckSnapshot): FlightDeckSchemaEdge[] {
  return snapshot.schemaEdges
    ?? snapshot.schemaEdgeModels?.map((edge) => ({ model: edge.name, fromModel: edge.fromModel, toModel: edge.toModel }))
    ?? [];
}

/**
 * The loaded schema as a graph the focus walk can follow: a node per node model and a link per
 * legal direction of each edge model. Ids match the Schema view's, so a model selected in a
 * schema focus is the same selection as its card. A direction that names a model the schema
 * does not define is left out, and counted.
 */
export function schemaGraph(snapshot: FlightDeckSnapshot): FlightDeckSnapshot {
  const models = nodeModelsOf(snapshot);
  const known = new Set(models.map((model) => model.name));
  const directions = directionsOf(snapshot);
  const edges = directions
    .map((edge, index) => ({ id: `schema-edge:${edge.model}:${index}`, model: edge.model, from: schemaNodeId(edge.fromModel), to: schemaNodeId(edge.toModel), props: {}, legal: known.has(edge.fromModel) && known.has(edge.toModel) }))
    .filter((edge) => edge.legal)
    .map(({ legal: _legal, ...edge }) => edge);
  return {
    workspace: snapshot.workspace,
    nodeModels: models.map((model) => model.name),
    edgeModels: [...new Set(directions.map((edge) => edge.model))],
    schemaEdges: directions,
    nodes: models.map((model): FlightDeckNode => ({
      id: schemaNodeId(model.name),
      model: model.name,
      label: model.name,
      props: { idField: model.idField, fields: model.fields.map((field) => `${field.name}${field.required ? "" : "?"}: ${field.valueType}`) }
    })),
    edges,
    modelLimit: models.length,
    omittedEdges: directions.length - edges.length,
    source: snapshot.source
  };
}

/**
 * Walks the schema outwards from one model, with the record focus's bounds and rules: links
 * leaving each model, and those arriving when asked, to `request.depth` links; a model reached
 * over an arriving link is shown and not walked from. Null when the schema has no such model.
 * Only `request.model` names the root; `request.id` is not read.
 */
export function schemaFocusResponse(snapshot: FlightDeckSnapshot, request: FocusRequest): FlightDeckFocusResponse | null {
  const graph = schemaGraph(snapshot);
  // Every model can be reached, so the walk is never cut short by a cap.
  return focusFromSnapshot(graph, { ...request, id: schemaNodeId(request.model) }, graph.nodes.length + 1);
}

/** What a schema focus writes on its boxes: a model and its fields, and how many models a branch holds. */
export const SCHEMA_FOCUS_LABELS: FocusLabels = {
  record(node: FlightDeckNode) {
    const fields = Array.isArray(node.props.fields) ? node.props.fields.length : 0;
    return { tag: node.label, title: fields === 0 ? "model" : `model · ${fields} ${fields === 1 ? "field" : "fields"}` };
  },
  branch(branch: FocusBranch) {
    return { title: `${branch.children.length} ${branch.children.length === 1 ? "model" : "models"}` };
  }
};
