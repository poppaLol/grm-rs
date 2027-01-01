export type JsonValue =
  | string
  | number
  | boolean
  | null
  | JsonValue[]
  | { [key: string]: JsonValue };

export type ConnectionMode =
  | "fixture"
  | "anonymous_local"
  | "docker_local_insecure"
  | "secured"
  | "local-anonymous-dev";

export interface ConnectionSettings {
  serviceBaseUrl: string;
  mode: ConnectionMode;
  workspace: string;
  limit: number;
  useFixtureData: boolean;
}

export interface ConnectionProfile {
  id: string;
  name: string;
  settings: ConnectionSettings;
}

export interface FlightDeckNode {
  id: string;
  model: string;
  label: string;
  props: Record<string, JsonValue>;
}

export interface FlightDeckEdge {
  id: string;
  model: string;
  from: string;
  to: string;
  props: Record<string, JsonValue>;
}

export interface FlightDeckSnapshot {
  workspace: string;
  summary?: FlightDeckWorkspaceSummary;
  nodeModels: string[];
  edgeModels: string[];
  schemaNodeModels?: FlightDeckSchemaNodeModel[];
  schemaEdgeModels?: FlightDeckSchemaEdgeModel[];
  schemaEdges?: FlightDeckSchemaEdge[];
  nodes: FlightDeckNode[];
  edges: FlightDeckEdge[];
  modelLimit: number;
  omittedEdges: number;
  source: "service" | "fixture";
  partialReason?: string;
}

export interface FlightDeckWorkspaceSummary {
  workspace: string;
  backend: string;
  fullWorkspace: FlightDeckWorkspaceTotals;
  loadedSnapshot: FlightDeckSnapshotTotals;
  completeness: FlightDeckSnapshotCompleteness;
}

export interface FlightDeckWorkspaceTotals {
  nodeCount: number;
  edgeCount: number;
  nodeModelCount: number;
  edgeModelCount: number;
  nodeCounts: Record<string, number>;
  edgeCounts: Record<string, number>;
}

/**
 * What a workspace holds, without any of its records: the schema and the aggregate counts.
 * The gateway answers with it from the service's schema list and typed summary, and it is all
 * the Summary page reads.
 */
export interface FlightDeckWorkspaceOverview {
  workspace: string;
  backend: string;
  fullWorkspace: FlightDeckWorkspaceTotals;
  nodeModels: string[];
  edgeModels: string[];
  schemaNodeModels: FlightDeckSchemaNodeModel[];
  schemaEdgeModels: FlightDeckSchemaEdgeModel[];
  schemaEdges: FlightDeckSchemaEdge[];
  source: "service" | "fixture";
}

export interface FlightDeckSnapshotTotals {
  nodeCount: number;
  edgeCount: number;
  nodeCounts: Record<string, number>;
  edgeCounts: Record<string, number>;
}

export interface FlightDeckSnapshotCompleteness {
  // Relative to matching rows for a query response, or the full workspace for a snapshot.
  modelLimit: number;
  truncatedNodeModels: string[];
  truncatedEdgeModels: string[];
  omittedEdges: number;
  complete: boolean;
  reason?: string | null;
}


/** One focus: a record, how many links to walk out from it, and whether to walk links arriving at each record. */
export interface FocusRequest {
  model: string;
  id: string;
  depth: number;
  incoming: boolean;
}

/** The gateway's answer to a focus fetch: the record and what is within `depth` links of it. */
export interface FlightDeckFocusResponse {
  workspace: string;
  root: { id: string; model: string };
  /** Links walked, after the gateway's bound. */
  depth: number;
  maxDepth: number;
  recordCap: number;
  incoming: boolean;
  /** True when the record cap stopped the walk, so the result is incomplete. */
  truncated: boolean;
  truncatedAtDepth?: number | null;
  unexpandedRecords: number;
  omittedEdges: number;
  partialReason?: string | null;
  serviceCalls: number;
  /** Record id -> links from the root. */
  depths: Record<string, number>;
  result: FlightDeckSnapshot;
}

/** A record the focus has been on, for the breadcrumb. */
export interface FocusCrumb {
  request: FocusRequest;
  label: string;
}

export interface FocusState {
  request: FocusRequest;
  /** Earlier focuses, oldest first, that drilling down led away from. */
  trail: FocusCrumb[];
  status: "loading" | "ready" | "failed";
  /** The last result fetched; kept on screen while the same focus is fetched again. */
  result: FlightDeckFocusResponse | null;
  error: string;
  /** The selection in the view the focus was opened from, restored when it is cleared. */
  returnSelection: GraphSelection | null;
}

/**
 * A focus on the schema: one model, and the models it links to and from. It is worked out from
 * the loaded schema, so there is nothing to fetch and no result to hold. `request.id` is the
 * model's selection id.
 */
export interface SchemaFocusState {
  request: FocusRequest;
  /** Models the focus has been on, oldest first, that re-rooting led away from. */
  trail: FocusCrumb[];
  /** The selection in the Schema view the focus was opened from, restored when it is cleared. */
  returnSelection: GraphSelection | null;
}

export interface FlightDeckVisualProjection {
  workspace: string;
  provenance: FlightDeckVisualProjectionProvenance;
  nodeModels: FlightDeckNodeProjection[];
  edgeModels: FlightDeckEdgeProjection[];
  schemaLayout: FlightDeckLayoutProjection;
  dataLayout: FlightDeckLayoutProjection;
}

export interface FlightDeckVisualProjectionProvenance {
  source: "generated_default" | "fixture_default" | "unknown";
  generatedFrom: string;
  advisory: boolean;
  modelLimit: number;
}

export interface FlightDeckNodeProjection {
  model: string;
  label: string;
  glyph: string;
  colorToken: string;
  group: string;
  idField: string;
  detailFields: string[];
  shape?: string;
  detailDensity?: string;
  visualRole?: string;
}

export interface FlightDeckEdgeProjection {
  model: string;
  label: string;
  styleToken: string;
  directionEmphasis: "directed" | "self_loop" | string;
  group: string;
  fromModel: string;
  toModel: string;
  detailFields: string[];
  lineWeight?: string;
  lineStyle?: string;
  labelVisibility?: string;
}

export interface FlightDeckLayoutProjection {
  layoutToken: string;
  groupBy: string;
  rankBy: string;
}

export interface FlightDeckSecurityStatus {
  securityProfile: "anonymous_local" | "docker_local_insecure" | "secured" | "fixture" | "unknown";
  identityStatus:
    | "anonymous_local"
    | "docker_local_insecure"
    | "authenticated_principal"
    | "fixture"
    | "unknown";
  principal?: FlightDeckPrincipal | null;
  authenticationMethod?: string | null;
  policyVersion?: string | null;
}

export interface FlightDeckPrincipal {
  issuer: string;
  subject: string;
}

export interface FlightDeckSecurityAuditStatus {
  securityProfile: "anonymous_local" | "docker_local_insecure" | "secured" | "fixture" | "unknown";
  auditMode: "mandatory" | "best_effort" | "unavailable" | "not_applicable" | "unknown";
  sinkHealth: "healthy" | "degraded" | "unavailable" | "unknown";
  mandatoryAuditAvailable: boolean;
  retainedEventCount: number;
  recentEventCount: number;
  retentionMaxEvents: number;
  retentionMaxBytes: number;
  retentionMaxAgeSeconds: number;
  futureDatedRecordCount: number;
  lastRecoveryStatusCode?: string | null;
  recentEvents: FlightDeckSecurityAuditEvent[];
}

export interface FlightDeckSecurityAuditEvent {
  timestamp?: string | null;
  requestId: number;
  serviceSequence: number;
  stage: string;
  decision: string;
  reasonCode?: string | null;
  principal?: FlightDeckPrincipal | null;
  authenticationMethod?: string | null;
  policyVersion?: string | null;
  operationFamily?: string | null;
  workspace?: string | null;
  runtimeOutcome: string;
  durabilityOutcome: string;
  deliveryOutcome: string;
}

export interface FlightDeckSchemaEdge {
  model: string;
  fromModel: string;
  toModel: string;
}

export interface FlightDeckSchemaField {
  name: string;
  valueType: string;
  required: boolean;
}

export interface FlightDeckSchemaNodeModel {
  name: string;
  idField: string;
  fields: FlightDeckSchemaField[];
}

export interface FlightDeckSchemaEdgeModel {
  name: string;
  fromModel: string;
  toModel: string;
  idField: string;
  fields: FlightDeckSchemaField[];
}

export interface GraphFilter {
  text: string;
  model: string;
  propertyKey: string;
  propertyValue: string;
}

export interface FlightDeckEvent {
  id: string;
  kind: "read" | "write" | "node-created" | "edge-traversed";
  label: string;
  status: "fixture" | "pending" | "observed";
  operationSummary?: string;
  securityContext?: string;
  resultState?: string;
  workspace?: string;
}

export type SelectedGraphItem =
  | { kind: "node"; id: string; label: string; model: string; props: Record<string, JsonValue> }
  | { kind: "edge"; id: string; label: string; model: string; props: Record<string, JsonValue> };

export type GraphSelection =
  | { kind: "node"; id: string }
  | { kind: "edge"; id: string };

export interface NormalizedGraphSnapshot {
  workspace: string;
  nodeModels: string[];
  edgeModels: string[];
  schemaEdges?: FlightDeckSchemaEdge[];
  nodesById: Record<string, FlightDeckNode>;
  edgesById: Record<string, FlightDeckEdge>;
  nodeIds: string[];
  edgeIds: string[];
  modelLimit: number;
  omittedEdges: number;
  source: "service" | "fixture";
  partialReason?: string;
}

export type WorkspacePanel = "summary" | "query" | "audit" | "design";
export type GraphView = "data" | "schema";
export type QueryExecutionKind = "query" | "explain" | "profile";
export type QueryEvidenceProvenance = "service" | "local_summary" | "unsupported";

export interface QueryEvidence {
  provenance: QueryEvidenceProvenance;
  label: string;
  planKind?: string;
  steps?: string[];
  indexes?: string[];
  rowCount?: number;
  elapsedMicros?: number;
  unsupportedReason?: string;
}

export interface FlightDeckQueryResponse {
  workspace: string;
  command: string;
  kind: QueryExecutionKind;
  queryShape: "node.find" | "edge.find";
  result: FlightDeckSnapshot;
  evidence: QueryEvidence;
  partialReason?: string;
}

export interface QueryExecutionContext {
  id: string;
  workspace: string;
  source: "service" | "fixture" | "none";
  graphView: GraphView;
  commandText: string;
  queryKind: QueryExecutionKind | "local_summary";
  queryShape: string;
  evidenceProvenance: QueryEvidenceProvenance;
  filter: GraphFilter;
  sourceNodes: number;
  sourceEdges: number;
  visibleNodes: number;
  visibleEdges: number;
  limit: number | null;
  omittedEdges: number;
  partialReason?: string;
}
