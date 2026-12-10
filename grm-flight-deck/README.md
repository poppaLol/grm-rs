# GRM Flight-Deck UI

This is the first React/Vite/TypeScript flight-deck workbench promoted from the
`spike/react-vite-flight-deck` experiment.

It is a browser adapter over bounded service/runtime data. The UI can configure
and attempt a local snapshot connection, show connection status and errors,
show read-only security posture, render a 2D graph, narrow the visible graph
with simple filters, inspect selected nodes or edges, and navigate between a
Query arena and a bounded Audit panel.

## Run

```bash
npm install
npm run dev
```

Open `http://127.0.0.1:8081`.

### Run in Docker

Without a local Node toolchain, build the UI and gateway images and run them
beside a GRM service in Docker Compose:

```bash
docker build --target grm-flight-deck-gateway-runtime -t grm-flight-deck-gateway:local .
docker build -t grm-flight-deck-ui:local grm-flight-deck
```

Run the gateway with `GRM_SERVICE_ENDPOINT` pointing at the service (it binds
`0.0.0.0:3001` in the container) and the UI with
`GRM_FLIGHT_DECK_GATEWAY_UPSTREAM` pointing at the gateway. nginx serves the app
on port 8081 and proxies `/api` to the gateway, so profiles leave `Gateway URL`
blank. Publish only the UI port, on loopback.

The app starts with fixture data enabled so the UI remains reviewable without a
running service. To use real local service data, run a GRM workspace service and
the read-only flight-deck HTTP adapter:

```bash
GRM_SERVICE_ENDPOINT=http://127.0.0.1:50051 \
cargo run -p grm-flight-deck-gateway
```

The bundled fixture is a fictional software-delivery SOML workspace with 40
nodes across five roadmap areas: the workbench, secure API, durable memory,
developer integrations, and releases. Each roadmap has four work slices.
Seven shared security requirements and seven controls connect the areas.
Titles, summaries, readiness, priority, and planned/active/blocked/completed
statuses make filtering and selection useful. These statuses illustrate a
development programme; they do not report real project completion or service
security guarantees.

To explore it, enable Fixture and use Design to configure RoadmapItem ->
WorkSlice as a container source, then choose Container/map. Five regions show
the roadmap work, with links to shared requirements and controls. In Data,
filter WorkSlice by status=blocked and inspect the summaries explaining why
those slices are waiting. Schema shows the same five node models and four
relationship models. Work-slice dependency links and execution order are not
part of this fixture yet.

Seed a small demo workspace through the public gRPC client example:

```bash
cargo run -p grm-service-api --example local_workspace_client -- \
  http://127.0.0.1:50051 flight-deck-demo
```

Then disable `Fixture` in the UI and use workspace `flight-deck-demo`. Leaving
`Gateway URL` blank uses the Vite `/api` proxy to
`http://127.0.0.1:3001`; setting it to `http://127.0.0.1:3001` also works for
local development.

For a non-default local gateway port, configure the dev proxy before starting
Vite:

```bash
GRM_FLIGHT_DECK_DEV_PROXY_TARGET=http://127.0.0.1:3002 npm run dev -- --strictPort
```

For the passwordless secured-local Admin no.1 path, including port-aware mTLS
bootstrap, `.grm/secured-local/gateway.env`, the local connector starter, and
profile switching in the UI, see
[`docs/secured-local-admin-1-flight-deck-onboarding.md`](../docs/secured-local-admin-1-flight-deck-onboarding.md).

The gateway also exposes:

```bash
curl http://127.0.0.1:3001/api/security/status
curl http://127.0.0.1:3001/api/security/audit/status
curl 'http://127.0.0.1:3001/api/workspaces/flight-deck-demo/visual-projection?limit=50'
```

The visual projection endpoint returns generated default labels, color tokens,
groups, layout hints, and detail-field ordering from runtime schema metadata. It
is advisory UI/agent guidance over typed workspace truth, not canonical graph
semantics or a service operation contract.

Those security endpoints are read-only observability. Security status labels
`anonymous_local`, `docker_local_insecure`, or `secured`; in secured mode it
reports the mapped principal issuer/subject, authentication method, and policy
version when the service accepts the gateway credentials. Audit status reports
the service-authored audit mode, sink health, retention bounds, and bounded
recent event summaries through an explicit service permission. It does not
expose policy tables, credential material, local paths, raw graph values, or an
audit query language.

The local HTTP adapter only grants browser CORS access to configured
flight-deck UI origins. By default those are:

```text
http://127.0.0.1:8081
http://localhost:8081
http://127.0.0.1:3001
http://localhost:3001
```

Set `GRM_FLIGHT_DECK_ALLOWED_ORIGINS` to a comma-separated list when serving the
UI from another trusted local origin.

For a Ziti-published local UI service, keep the default loopback bind unless the
local Ziti hosting setup requires a different interface. Publish the Vite UI
port, normally `127.0.0.1:8081`, and the flight-deck gateway port, normally
`127.0.0.1:3001`, to the fabric. Configure explicitly, for example:

```bash
GRM_FLIGHT_DECK_GATEWAY_BIND=127.0.0.1:3001 GRM_FLIGHT_DECK_ALLOWED_ORIGINS=http://127.0.0.1:8081,http://localhost:8081 cargo run -p grm-flight-deck-gateway
```

The browser-facing profile should still contain only the gateway URL,
workspace, mode, fixture flag, and snapshot limit. Do not place private keys,
raw certificates, raw credentials, policy tables, or server-local key/cert paths
in browser storage or Ziti-published UI configuration.

## Workbench Shape

The app opens on the Data tab. Data, Schema, Audit, and Design are keyboard-
navigable tabs. Design has a dedicated editor with a live Data graph preview
for node, edge, container, and layout controls; Schema keeps the model catalogue
and projection provenance. Data mode is the graph-instance
arena: it can still apply the bounded local snapshot filter, and its command bar
accepts a narrow read-only GRM syntax subset when fixture mode is off:

```text
node.find <Model> [field=value ...] [via=<out|in|both>:<EdgeModel>:<EndModel> ...] [end.<field>=value ...] [edge.<field>=value ...] [return=root|end] [order=<field>:asc|desc[,<field>:asc|desc ...]] [limit=<n>] [offset=<n>]
edge.find <EdgeModel> [from=<id>] [to=<id>] [field=value ...] [order=<field>:asc|desc[,<field>:asc|desc ...]] [limit=<n>] [offset=<n>]
session.explain node.find <Model> ...
session.explain edge.find <EdgeModel> ...
session.profile node.find <Model> ...
session.profile edge.find <EdgeModel> ...
```

The gateway parses that text into typed `grm-rs` query, explain, and profile
requests before it calls the workspace service. The browser does not send
free-form command text as the service contract. Write-like commands, durability
commands, admin-ish commands, and Cypher-like `MATCH`, `CREATE`, `MERGE`, `SET`,
or `DELETE` text are rejected before service execution. `node.find return=edge`
is intentionally deferred in this gateway slice.

Schema mode is separate from Data mode. It inspects the loaded snapshot schema
catalogue, including node models, edge models, legal edge directions, and model
fields when the gateway snapshot includes them. Schema filtering is a local
catalogue inspection control, not data traversal.

In the Design tab, select a directed relationship as a container source and
choose region, card, lane, or section rendering. Switch to Container/map to see
flat visual regions in the live preview and Data tab around matching
source nodes and their targets in the current bounded snapshot. Schema mode
continues to show model definitions rather than instance containers. Model
grouping alone does not create a region. The map uses a deterministic tile
layout; network layout styles apply again in Edge-network mode.

Collapse hides a region's members only in the rendered projection. External
links remain attached to the collapsed region and retain their original edge
identity; selecting a region opens its source node. Multiple candidate parents
use a stable first owner, while candidate source nodes stay independent region
anchors. Cycles and other shared relationships remain links. This is a flat
advisory view, not inferred domain containment. Rules persist in the existing
profile/workspace browser overlay; graph data and generated defaults are not
modified. Nested regions and spatial pinning are deferred.

Explain/Profile panes remain beside Query. For `session.explain ...` and
`session.profile ...` commands, they show service/runtime evidence returned by
the typed workspace path. For local snapshot filtering and Schema mode
summaries, they are still labelled as local summaries rather than service
planner/profile truth.

Audit is a distinct navigable panel. It shows service-authored audit
observability when the gateway can call the read-only audit status endpoint,
including audit mode, sink health, retention bounds, and bounded recent event
summaries. It also keeps the bounded local event buffer for fixture/service
snapshot observations, local filter observations, and explicit query execution
events. The panel is not a live policy editor, permission table viewer,
external/high-assurance audit forwarding surface, signed receipt, or state
commitment.

Connection details are hidden by default once a profile is selected. The header
shows a compact non-secret summary: profile name, connection kind, workspace,
and the read-only identity/security badge when available. Editable connection
fields, including the non-secret profile kind such as anonymous local, Docker
local insecure, or secured, are only shown through `Change connection`. Before
the read-only security status call succeeds, the header treats that kind as
configured profile metadata rather than observed service security posture.

`New profile` creates a disconnected profile with blank name, gateway, and
workspace fields and Fixture switched off. `Save profile` persists local
settings without connecting. Both actions show a brief spinner and confirmation
toast. `Connect` loads the selected datasource and closes the dialog on success;
failed connections keep the dialog open with an error so they can be retried.
`Remove profile` deletes the selected local profile and its visual preferences,
disconnects the workspace, and closes the dialog without selecting another
profile. It does not delete datasource records.

The Schema catalogue can be collapsed and restored with the panel icons while
remaining in the Schema tab.

The header connection control shows `Disconnect` while a snapshot is connected,
and returns to `Connect` after disconnection without removing the profile.
Connection state is session-local, not a persistent service health guarantee.
Data force layouts use the canvas aspect ratio; Schema starts in a label-aware
grid. Each view retains its own layout choice while switching between tabs.

Selection details collapse completely, leaving a reopen icon in the graph
toolbar rather than an empty rail. The Design preview uses the same layout
intent as Data, and changes from either layout selector update that intent.
Dragging nodes marks the layout dropdown with an asterisk: automatic layout
stops, and positions survive visual-property edits and resizing. The dropdown
stays available; selecting a different preset or using the restore icon
reapplies automatic layout and clears the asterisk. Manual positions are
canvas-local and are not saved to the datasource or persisted across reloads.

Query response completeness applies to the matching query result, including its
filters, traversal, and offset. The gateway checks one extra matching row to
detect a query limit, then returns only the requested number of rows. A result
can be complete while smaller than the full workspace; workspace totals remain
available separately. Snapshot completeness instead compares the bounded
per-model load with the full workspace. Either response reports relationships
omitted because their endpoints could not be loaded.

Loaded relationship counts include only edges whose endpoints are present in the
loaded graph. Fetch-limit truncation and endpoint omissions are reported
separately. Service-backed RoadmapItem/WorkSlice schemas receive a browser-local
container-map default through HAS_WORK_SLICE; fixture workspaces retain their
existing defaults regardless of name. Explicit local layout choices take
precedence.

Gateway HTTP regression tests use an isolated service and temporary workspace:
`cargo test -p grm-flight-deck-gateway`.

## Browser Regression Tests

Run `npm run test:e2e` from `grm-flight-deck`. Playwright uses local fixtures,
starts Vite if needed, and reuses an existing dev server. No live datasource
records are modified. The system Chromium executable defaults to
`/snap/bin/chromium`; override it with `PLAYWRIGHT_CHROMIUM_EXECUTABLE`.

Coverage includes node shapes, density, roles and palette; edge styles,
direction, weights, stroke patterns and label visibility; container presentation
and collapse; all layout presets on desktop and mobile; layout persistence,
manual arrangement, Fit, panel toggles, and connection/profile actions. Tests
inspect rendered Cytoscape styles and canvas pixels, not just selected controls.
Failures retain screenshots and traces; `npx playwright show-report` opens the
HTML report.

## Current Proof Boundary

- The checked-in React app is real and buildable as a Vite frontend.
- The connection form persists non-secret local settings in `localStorage`.
- Fixture data is clearly labelled and used only for local UI review.
- The security status panel is fed by a service-side read-only status RPC
  through the local gateway.
- The Audit panel can read bounded service-authored audit status and recent
  event summaries through the local gateway, while keeping local UI event
  observations visibly separate.
- Real data is loaded through the read-only local HTTP adapter, which opens a
  GRM service workspace and asks for typed schema, node.find, edge.find,
  explain, and profile requests through the existing gRPC workspace client.
- The graph filter is a client-side delimiter over a bounded snapshot, not a
  public GRM query language. The Data command bar is a read-only text adapter
  over typed GRM requests.
- Explain/Profile are service/runtime evidence only for the supported
  `session.explain ...` and `session.profile ...` command subset. Local filters
  and Schema mode still produce local summaries.
- The Audit panel service evidence is status-first and bounded; it is not a
  general audit search, SIEM, policy viewer, or admin API.

## Security Boundary

The fixture and anonymous local modes are not authenticated or hosted security
profiles. `docker_local_insecure` is a distinct local Docker demo profile, and
`secured` means the service accepted configured credentials for the status
request.

Browser JavaScript cannot directly choose arbitrary client TLS certificate and
private-key files for `fetch`. Future secured profiles should use
browser-managed certificates, a local connector, a reverse proxy/dev helper, or
another explicit backend path that consumes credentials safely. The current
gateway may read TLS paths from process environment variables; it does not send
those paths or certificate material to the browser.

The UI must not accept or display raw credentials, private key paths, raw
certificates, policy table contents, or unbounded request/response bodies.

## Deferred

- Production authentication, authorization, policy authoring, and admin flows.
- Hosted or multi-user workspace claims.
- Real service event streams for execution animation.
- Cypher support; a future slice may add a documented read-only Cypher-like
  adapter over typed GRM requests.
- 3D or spatial navigation layers.
