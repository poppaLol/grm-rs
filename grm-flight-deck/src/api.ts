import { fixtureFocusSnapshot, fixtureSecurityAuditStatus, fixtureSecurityStatus, fixtureSnapshot, fixtureVisualProjection } from "./fixtures";
import { focusFromSnapshot } from "./focusTree";
import { overviewFromSnapshot } from "./workspaceSummary";
import type {
  ConnectionSettings,
  FlightDeckFocusResponse,
  FlightDeckQueryResponse,
  FlightDeckSecurityAuditStatus,
  FlightDeckSecurityStatus,
  FlightDeckSnapshot,
  FlightDeckVisualProjection,
  FlightDeckWorkspaceOverview,
  FocusRequest,
  GraphFilter,
  JsonValue
} from "./types";

export async function fetchVisualProjection(
  settings: ConnectionSettings,
  signal?: AbortSignal
): Promise<FlightDeckVisualProjection> {
  if (settings.useFixtureData) {
    return {
      ...fixtureVisualProjection,
      workspace: settings.workspace.trim() || fixtureVisualProjection.workspace,
      provenance: {
        ...fixtureVisualProjection.provenance,
        modelLimit: settings.limit
      }
    };
  }

  const encodedWorkspace = encodeURIComponent(settings.workspace.trim());
  const baseUrl = settings.serviceBaseUrl.trim().replace(/\/$/, "");
  const response = await fetch(
    `${baseUrl}/api/workspaces/${encodedWorkspace}/visual-projection?limit=${settings.limit}`,
    { signal }
  );

  if (!response.ok) {
    throw new Error(`visual projection request failed: HTTP ${response.status}`);
  }

  return await response.json() as FlightDeckVisualProjection;
}

/**
 * Fetches what the workspace holds without any of its records: the schema and the aggregate
 * counts. This is the whole of what connecting asks about the graph.
 */
export async function fetchWorkspaceOverview(
  settings: ConnectionSettings,
  signal?: AbortSignal
): Promise<FlightDeckWorkspaceOverview> {
  if (settings.useFixtureData) {
    return { ...overviewFromSnapshot(fixtureSnapshot), workspace: settings.workspace.trim() || fixtureSnapshot.workspace, source: "fixture" };
  }

  const encodedWorkspace = encodeURIComponent(settings.workspace.trim());
  const baseUrl = settings.serviceBaseUrl.trim().replace(/\/$/, "");
  const response = await fetch(`${baseUrl}/api/workspaces/${encodedWorkspace}/summary`, { signal });

  if (!response.ok) {
    throw new Error(`workspace summary request failed: HTTP ${response.status}`);
  }

  const overview = await response.json() as FlightDeckWorkspaceOverview;
  return { ...overview, source: "service" };
}

export async function fetchSnapshot(
  settings: ConnectionSettings,
  signal?: AbortSignal
): Promise<FlightDeckSnapshot> {
  if (settings.useFixtureData) {
    const workspace = settings.workspace.trim() || fixtureSnapshot.workspace;
    return {
      ...fixtureSnapshot,
      workspace,
      summary: fixtureSnapshot.summary ? {
        ...fixtureSnapshot.summary,
        workspace,
        completeness: { ...fixtureSnapshot.summary.completeness, modelLimit: settings.limit }
      } : undefined,
      modelLimit: settings.limit
    };
  }

  const encodedWorkspace = encodeURIComponent(settings.workspace.trim());
  const baseUrl = settings.serviceBaseUrl.trim().replace(/\/$/, "");
  const response = await fetch(
    `${baseUrl}/api/workspaces/${encodedWorkspace}/snapshot?limit=${settings.limit}`,
    { signal }
  );

  if (!response.ok) {
    throw new Error(`snapshot request failed: HTTP ${response.status}`);
  }

  const snapshot = await response.json() as FlightDeckSnapshot;
  return { ...snapshot, source: "service" };
}

export async function fetchSecurityStatus(
  settings: ConnectionSettings,
  signal?: AbortSignal
): Promise<FlightDeckSecurityStatus> {
  if (settings.useFixtureData) {
    return fixtureSecurityStatus;
  }

  const baseUrl = settings.serviceBaseUrl.trim().replace(/\/$/, "");
  const response = await fetch(`${baseUrl}/api/security/status`, { signal });

  if (!response.ok) {
    throw new Error(`security status request failed: HTTP ${response.status}`);
  }

  return await response.json() as FlightDeckSecurityStatus;
}

export async function fetchSecurityAuditStatus(
  settings: ConnectionSettings,
  signal?: AbortSignal
): Promise<FlightDeckSecurityAuditStatus> {
  if (settings.useFixtureData) {
    return fixtureSecurityAuditStatus;
  }

  const baseUrl = settings.serviceBaseUrl.trim().replace(/\/$/, "");
  const response = await fetch(`${baseUrl}/api/security/audit/status`, { signal });

  if (!response.ok) {
    throw new Error(`security audit status request failed: HTTP ${response.status}`);
  }

  return await response.json() as FlightDeckSecurityAuditStatus;
}

export async function executeQueryCommand(
  settings: ConnectionSettings,
  command: string,
  signal?: AbortSignal
): Promise<FlightDeckQueryResponse> {
  if (settings.useFixtureData) {
    throw new Error("service-backed query execution is unavailable for fixture data");
  }

  const encodedWorkspace = encodeURIComponent(settings.workspace.trim());
  const baseUrl = settings.serviceBaseUrl.trim().replace(/\/$/, "");
  const response = await fetch(`${baseUrl}/api/workspaces/${encodedWorkspace}/query`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ command, limit: settings.limit }),
    signal
  });

  if (!response.ok) {
    const diagnostic = await response.text();
    throw new Error(diagnostic || `query request failed: HTTP ${response.status}`);
  }

  const result = await response.json() as FlightDeckQueryResponse;
  return { ...result, result: { ...result.result, source: "service" } };
}

/**
 * Fetches one record and what is linked to it, by traversal from that record. The gateway
 * bounds the depth and the number of records, and the response says when the cap cut it short.
 */
export async function fetchFocus(
  settings: ConnectionSettings,
  request: FocusRequest,
  signal?: AbortSignal
): Promise<FlightDeckFocusResponse> {
  if (settings.useFixtureData) {
    const focus = focusFromSnapshot(fixtureFocusSnapshot, request);
    if (!focus) {
      throw new Error(`no ${request.model} record with id ${request.id}`);
    }
    const workspace = settings.workspace.trim() || fixtureFocusSnapshot.workspace;
    return { ...focus, workspace, result: { ...focus.result, workspace } };
  }

  const encodedWorkspace = encodeURIComponent(settings.workspace.trim());
  const baseUrl = settings.serviceBaseUrl.trim().replace(/\/$/, "");
  const query = new URLSearchParams({
    model: request.model,
    id: request.id,
    depth: String(request.depth),
    incoming: String(request.incoming)
  });
  const response = await fetch(`${baseUrl}/api/workspaces/${encodedWorkspace}/focus?${query}`, { signal });

  if (!response.ok) {
    const diagnostic = await response.text();
    throw new Error(diagnostic || `focus request failed: HTTP ${response.status}`);
  }

  const focus = await response.json() as FlightDeckFocusResponse;
  return { ...focus, result: { ...focus.result, source: "service" } };
}

export function filterSnapshot(
  snapshot: FlightDeckSnapshot,
  filter: GraphFilter
): FlightDeckSnapshot {
  const text = filter.text.trim().toLowerCase();
  const model = filter.model.trim();
  const propertyKey = filter.propertyKey.trim();
  const propertyValue = filter.propertyValue.trim().toLowerCase();

  if (!text && !model && !propertyKey && !propertyValue) {
    return snapshot;
  }

  const nodeMatches = snapshot.nodes.filter((node) => {
    if (model && node.model !== model) {
      return false;
    }
    return matchesGraphItem(node.id, node.model, node.label, node.props, text, propertyKey, propertyValue);
  });
  const matchedNodeIds = new Set(nodeMatches.map((node) => node.id));

  const edgeMatches = snapshot.edges.filter((edge) => {
    const endpointsMatch = matchedNodeIds.has(edge.from) && matchedNodeIds.has(edge.to);
    const edgeMatchesFilter =
      (!model || edge.model === model) &&
      matchesGraphItem(edge.id, edge.model, edge.model, edge.props, text, propertyKey, propertyValue);

    return endpointsMatch || edgeMatchesFilter;
  });

  const edgeEndpointIds = new Set<string>();
  for (const edge of edgeMatches) {
    edgeEndpointIds.add(edge.from);
    edgeEndpointIds.add(edge.to);
  }

  const nodes = snapshot.nodes.filter(
    (node) => matchedNodeIds.has(node.id) || edgeEndpointIds.has(node.id)
  );

  return {
    ...snapshot,
    nodes,
    edges: edgeMatches,
    partialReason: snapshot.partialReason
  };
}

function matchesGraphItem(
  id: string,
  model: string,
  label: string,
  props: Record<string, JsonValue>,
  text: string,
  propertyKey: string,
  propertyValue: string
): boolean {
  if (text) {
    const haystack = `${id} ${model} ${label} ${JSON.stringify(props)}`.toLowerCase();
    if (!haystack.includes(text)) {
      return false;
    }
  }

  if (propertyKey) {
    const value = props[propertyKey];
    if (value === undefined) {
      return false;
    }
    if (propertyValue && !String(value).toLowerCase().includes(propertyValue)) {
      return false;
    }
  }

  return true;
}
