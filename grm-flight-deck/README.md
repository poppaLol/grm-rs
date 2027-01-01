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
curl 'http://127.0.0.1:3001/api/workspaces/flight-deck-demo/focus?model=RoadmapItem&id=13&depth=2&incoming=true'
```

The focus endpoint is described under [Focus View](#focus-view).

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

The app opens on the Summary tab, and so does every connection: see
[Summary](#summary). Summary, Data, Schema, Audit, and Design are keyboard-
navigable tabs. Connecting reads the workspace's schema and its counts and no
records; the records are loaded when the Data tab or the Design tab is first
shown. Design has a dedicated editor with a live Data graph preview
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

Schema mode is separate from Data mode. It inspects the schema catalogue read
on connecting, including node models, edge models, legal edge directions, and
model fields when the gateway includes them, and needs no records. Schema filtering is a local
catalogue inspection control, not data traversal. A model can be focused on
there, to see just it and the models it links to and from: see
[Schema focus](#schema-focus).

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

## Ordered Bands and Status Groups

Under Design, choose the `Ordered bands` layout mode, then in Ordered Bands a
band model and a field to order by. The Data view then shows that model's
records in one band per value of the field, in order: numbers ascending, dates
by time, text alphabetically, records without a value last. In 2D the bands are
lanes of cards, side by side (`Left to right`) or stacked (`Top to bottom`); in
3D each band is a box, in the same order along the ground. Nothing names a
model: any model and any of its fields can be chosen. After a layout, a resize
and Fit the 2D bands are framed the same way as every other 2D layout: an even
margin, with the top of it clear of the toolbar.

A status field (the one chosen, or else a field called `status`) adds grouping
by status in three places, all from one rule:

- **First and last bands.** Done records are pulled into a first `Completed`
  band and parked ones into a last `Parked` band, so a roadmap reads done so
  far, next, later, parked. `Completed and parked` can hide those records or
  switch this off.
- **Status lanes (2D) and status floors (3D).** `Lanes: status` in the 2D
  toolbar and `Floors: status` in the 3D toolbar are one stored choice, off by
  default, so switching dimension keeps it. In 3D every box is cut into
  storeys, one per status group. In 2D the same groups are lanes that cross
  the bands: with bands left to right the lanes run top to bottom under the
  band labels, the first group on top, as the floors look from the front; with
  bands top to bottom the lanes run left to right. Each lane is tinted and
  labelled with its group's colour and name, in a gutter before the first
  band; the bands stay, as outlines. A record sits where its band crosses its
  status lane, so inside a lane the records still run in the order of the
  chosen field. A crossing with more than four records wraps into a second
  line. Groups with no record are left out. A card cannot be dragged out of
  its crossing. When no record of the band model carries a status the lanes
  cannot be switched on and the bands look as they do without them.
- **Focus view.** Records are coloured by the same groups.

### The one rule for a status

`src/statusGroups.ts` is the only place that reads a status. It decides the
group a record is in, the group's label, colour and place in the order, and
how records are ordered by a field. The first and last bands, the 2D lanes,
the 3D floors (in ordered bands and in the model and workstream boxes) and the
focus view all call it, so a record is in the same group in each.

A status is free text whose leading words carry the meaning, for example
`completed 2026-12-27 - PRs merged` or `idea, largely overtaken`. The text is
lower-cased; hyphens, underscores and capitals inside a word are read as
spaces, so `in-progress`, `in_progress` and `InProgress` are all `in
progress`; an apostrophe is dropped. The group is the one holding the longest
entry the text starts with. Entries are prefixes: `complete` also takes
`completed`, and `cancel` takes `cancelled`.

| Group, in order | Colour | Leading words |
| --- | --- | --- |
| done | `#2dbe8f` | complete, done, merged, closed, resolved, shipped, delivered, finished, released, fixed, landed, answered, accepted, proven, mitigated |
| in progress | `#d19a4a` | active, in progress, inprogress, in review, under review, review, ready for review, ready for merge, ready to merge, awaiting review, implement, partial, partly, started, starting, ongoing, underway, under way, wip, doing, confirmed, blocked |
| planned | `#6db6e8` | planned, proposed, open, next, ready, approved, pending, recommended, strategic, todo, to do, backlog, draft, queued, scheduled, not started, upcoming |
| other status | `#5c6b73` | any other text |
| no status | `#5c6b73` | no value, blank, or a value that is not text |
| parked | `#7d8b91` | parked, deferred, postponed, paused, shelved, on hold, someday, idea, superseded, overtaken, obsolete, duplicate, rejected, declined, abandoned, dropped, withdrawn, cancel, wont, will not |

Lists and 2D lanes show the groups in that order; 3D floors show it from the
top floor down, so `done` is the top floor and `parked` the ground floor.

Choices worth knowing:

- `blocked` is in progress: the work is in hand and stuck, not set aside.
- `in review`, `ready for review` and `awaiting review` are in progress; `ready`
  alone is planned.
- `partial`, `partly` and `partially` are in progress.
- `deferred`, `idea`, `superseded`, `cancelled`, `rejected`, `abandoned` and
  `withdrawn` are parked. Parked means set aside, replaced or dropped: not
  expected to move as things stand.
- `implemented` is in progress, not done, because real statuses read
  `implemented locally - unpushed branch`. Write `done` or `merged` for done.
- `approved` is planned (cleared to start); `accepted` is done (a decision
  that has been taken).

To teach it a new word, add it to `STATUS_WORDS` in that file and to the table
above; `tests/statusGroups.test.ts` checks every entry.

## Focus View

The focus view starts from one record and shows what hangs off it as a
branching tree: the record at the left, one branch per relationship model
under it, the linked records under each branch, and so on outwards. The use it
was built for is following one roadmap item: its work slices, and under each
slice its acceptance criteria, estimates, risks, open questions and the
decisions that inform it. Nothing in it names a model; the branches come from
the loaded schema's relationship models and the links themselves.

It is a quick way to cut any view of the records down to one record and the
few things related to it, so it opens the same way from all of them: the Data
tab in every layout (edge network in each layout style, container map, ordered
bands), in 2D and in 3D (free, model boxes, workstream boxes, floors, ordered
bands), and the Design tab's live preview.

- **Selection panel.** Select a record and choose `Focus on this record`. The
  button says which links it will follow, `links out and in` or `links out
  only`, and the button beside it (`Out only` or `Out + in`) focuses with the
  other. The direction and the number of links last used are remembered in the
  browser (`localStorage`, key `grm-flight-deck.focus-bounds.v1`) and open the
  next focus, whichever way it is opened.
- **A link.** A link has no tree of its own, so selecting one offers
  `Focus on source` and `Focus on target`, each naming the record at that end
  and each with the other direction beside it. A link from a record to itself
  offers that record once.
- **Double-click.** Double-click a record in the 2D or 3D graph. A collapsed
  container region stands for its source record, as it does when selected. A
  band's lane or header is not a record and does nothing.
- **By id.** Enter a model and record id beside the query controls.
- **Keyboard.** The selection panel's buttons are ordinary buttons, in tab
  order after the panel's collapse button, and are named after the record
  (`Focus on this record: <label>, links out and in`). `Escape` leaves the
  focus view, except while typing in a field or with the connection dialog
  open; nothing else in the app acts on `Escape`.

The focus view stands in front of the view it was opened from until `Clear
focus`, `All records` in the breadcrumb, or `Escape`. That view is not rebuilt
on return: it stays mounted behind the focus view, hidden, inert and (in 3D)
not drawing, so records moved by hand, the framing, the 3D camera and the
selection are as they were left. A focus opened in the Design preview is shown
in the preview, beside the design controls.

The selection panel's edge can be dragged while a focus is open. The view
behind does nothing about that while it is hidden: no layout, no fit. On
return it is laid out exactly as it was left, in every layout, a grid
included; only if its canvas is another size now is it framed again for that
size (a 2D viewport fit; a 3D scene keeps its camera and simply draws at the
new size). Records moved by hand keep their own framing, as they do on any
resize.

Double-click shares the pointer with other gestures, and takes nothing from
them: the first click still selects the record, as a single click does, a drag
is not a click, and collapsing a container region is a Design setting, not a
gesture. What the first click sets off can move the record before the second
click lands, though. In 2D, selecting a record can open the selection panel,
which narrows the canvas: the graph is framed again, and a grid or hierarchy
is laid out again. In 3D the first click
starts the camera flying to the record, and pressing the pointer again stops a
flight part of the way. So a double-click always means the record the first
click landed on, whatever is under the pointer by the second: the second click
is known by where it lands (within 6 pixels of the first) and when (within
450 ms in 3D, Cytoscape's own double-tap in 2D, or whenever the browser itself
reports a double-click). It selects nothing else, and in 3D it finishes the
flight at once, so the view returned to is at rest on the record that was
focused.

- **Bounds.** `1`, `2`, `3` choose how many links out from the focused record
  to show; the default is 2 and the most is 3. `Out` follows only links leaving
  each record. `Out + in` (the default in the UI) also shows the records whose
  links arrive at it, so a decision that points at a work slice shows under
  that slice. Such a record is a leaf:
  it is shown, and the walk never continues from it. Walking up to a parent
  and back down would bring in all of the parent's other children, so a
  roadmap item shows the product context that owns it but not that context's
  other roadmap items.
- **Layout.** A tree drawn in 3D with every box in a fixed place: distance from
  the focused record runs left to right, and the records of a branch run front
  to back with the first nearest the camera, as the 3D ordered bands do.
  Connectors are straight lines on the ground. Records cannot be dragged.
  The view opens in `Top`, looking straight down for reading; `3D` switches to
  the angled view.
- **Direction.** The connectors carry it, not the branch titles: a branch is
  titled with its relationship model alone. An arrowhead lies flat on the line
  in front of each branch, and another in front of each record under it (one
  per row where records wrap into a row). It points the way the link points:
  away from the focused record, at the linked records, for a link that leaves
  the record the branch hangs off; and back towards that record for a link
  that arrives at it. With `Out` every head points away from the focused
  record. Hovering a branch says the same in words.
- **Order.** Within a branch, records are ordered by the field chosen for
  their model under Design, Ordered Bands, with that feature's handling
  (numbers ascending, dates by time, done records first, parked ones last).
  Without a choice: a numeric `rank` when the records have one, otherwise
  status in the order of the status groups, otherwise name. Each branch says
  which field ordered it. Records with nothing under them wrap four to a row.
- **Status.** A record with a status is coloured by its status group: the
  groups, their colours and the words that decide them are those of
  [the one rule for a status](#the-one-rule-for-a-status), shared with the 2D
  status lanes and the 3D status floors. The status is read from the field
  chosen for the record's model under Design, Ordered Bands, or else from
  `status`. A record without a status is left unpainted, with a neutral slate
  face. Every record carries a stripe in its model's colour, since the model
  palette shares hues with the status colours and could not stand in for them.
- **Repeats.** A record linked from several records in the tree is drawn under
  each of them, faded and marked with a hooked arrow where it has been drawn
  before; what hangs off it is drawn once, where an outgoing link first
  reaches it.
- **Drill down.** Select a record in the tree to read its fields in the
  selection panel, then `Focus on this record` (or double-click it) to make it
  the root. The breadcrumb keeps the trail back.
- **Refresh.** The refresh button fetches the same focus again and keeps the
  camera where it is.

### Schema focus

The Schema tab offers the same focus on a model. It shows that model with the
models it may link to and from, and it is a focus on the schema, not on
records: the breadcrumb reads `Schema focus: <Model>`, the summary line starts
with the same words and counts "models (not records)", and the view's own
name, legend and hints say "model" wherever the record focus says "record".

- **Open it** as a record focus is opened: select a model and choose `Focus on
  this model` (with `Out only` or `Out + in` beside it), double-click a model
  card in the 2D or 3D Schema view, or select a relationship and choose
  `Focus on source` or `Focus on target` for the model at either end. The
  direction and depth last used are shared with the record focus.
- **Keyboard.** The node models in the Schema catalogue are buttons: `Enter`
  on one selects that model, as clicking its card does, which puts its
  definition and `Focus on this model` in the selection panel.
- **What it shows.** The model at the left, a branch for each relationship
  model with its direction, and under each branch the models at the other end.
  `1`, `2`, `3` walk further through the schema, and `Out` / `Out + in` mean
  what they mean for records: a model that points at a walked model is shown
  and not walked from. A model reached twice is drawn again as a repeat, as a
  record is, and the walk never goes back along the path that led to a model,
  so a cycle in the schema ends instead of looping. A model that may link to
  itself is shown once under itself, as a repeat. One relationship model with
  several legal directions has one branch, holding each model it reaches.
- **Boxes.** A model has no status, so every box has the neutral face and a
  stripe in the model's own colour, and says how many fields the model has
  when the snapshot carries them. Branches are ordered by name.
- **Selecting a box** shows that model's definition in the selection panel, as
  selecting its card does. Double-click, or `Focus on this model`, makes it the
  root, and the breadcrumb keeps the trail back.
- **Leaving.** `Clear focus`, `Schema` in the breadcrumb, or `Escape` return to
  the Schema view as it was left, kept behind the focus as the Data view is.

It is read from the schema already loaded (node models, edge models and their
legal directions), whole, whatever the schema filter says.
Nothing is fetched and the gateway has no part in it. It is apart from a record
focus: each tab keeps its own, and neither shows in the other.

Schemas are cyclic and can be densely linked, and a tree shows a graph only by
repeating what it meets twice. At one link out the tree is the plain answer to
"what may this model link to and from". Further out, a well-connected schema
repeats models often, and the tree grows quickly; the bounded tree with repeats
is what this view offers, and the Schema view itself remains the place to see
every link at once.

The gateway fetches a record focus by traversal from the chosen record, not from the
snapshot, so it is complete for that record whatever the snapshot limit:

```text
GET /api/workspaces/<workspace>/focus?model=<NodeModel>&id=<record id>[&depth=1..3][&cap=1..2000][&incoming=true|false]
```

`depth` defaults to 2 and is clamped to 1..3. `cap` is the most records one
response holds; it defaults to 500 and is clamped to 1..2000. `incoming`
defaults to false; when true, records whose links arrive at a walked record
are returned one hop out and never walked from. The response carries the records and links, the schema, the
distance of each record from the root, and the bounds that were applied. When
the cap stops the walk, `truncated` is true, `truncatedAtDepth` says how far
out it stopped and `partialReason` says so in words; the view shows that
warning above the tree. An unknown model or an id that is not a whole number
is a 400, and a record that does not exist is a 404.

A level is fetched whole, not record by record. The service has no filter for
"one of these ids", so the gateway asks for a traversal `node.find` from the
focused record along the path of relationship models that reaches the level:
once for the level's links of one relationship model (`return=edge`), and once
more for the records at their far ends when some are new. The number of
requests therefore follows the relationship models that touch each level's
models, not the number of records: a roadmap item costs the same with two
work slices as with two hundred. Two paths that reach records of the same
model are fetched separately, since one traversal follows one path. At most
8,000 links are read for one relationship model across one level; more than
that is reported as a truncation.

Limits, plainly:

- It is only as live as the graph. It shows what has been written to the
  workspace, as of the last fetch or refresh. There are no push updates; an
  agent's progress appears when the agent writes a status and the view is
  refreshed.
- It is bounded: three links out and 2,000 records at most, 500 by default in
  the UI, and the tree stops drawing at 4,000 boxes. A truncated result fills
  breadth first, so the records nearest the root arrive first and later
  branches are the ones cut.
- It is read-only. Nothing can be edited from it, and the endpoint has no write
  form.
- One focus at a time, in 3D only, whichever view opened it: moving between
  the Data and Design tabs carries it along. A browser without WebGL is
  returned to the graph with a message.
- The query bar's search and filters apply to the graph, not to the focus
  tree, and executing a query leaves the focus view to show its result.
- Records in the graph and in the tree are picked with a pointer. Keyboard
  users can reach a record by entering its model and id, and then use the
  selection panel's buttons.
- Records in the 3D force layouts drift a little for a few seconds after any
  click on one, focused or not.
- In fixture mode the focus walks the fixture snapshot plus a small set of
  subordinate records (acceptance criteria, effort estimates, risks, open
  questions and decisions) that the snapshot itself does not load, much as a
  service focus reaches records a bounded snapshot leaves out.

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
From 300 records the Data view opens in the By model layout instead of the
force layout; see [Cheap Layout](#cheap-layout).

Selection details collapse completely, leaving a reopen icon in the graph
toolbar rather than an empty rail. The panel's left edge is a separator: drag
it to trade width between the details and the graph, or focus it and use the
arrow keys (16px a step, 64px with Shift; `Home` and `End` go to the narrowest
and widest). Double-click it, or press `Enter` on it, to return to the default
310px. The panel is never narrower than 240px or wider than 720px, and gives
way before the graph beside it drops under 480px, so a smaller window or an
open Schema catalogue narrows the panel and a larger one gives the chosen width
back. The width is the same in Data (2D, 3D and the focus view), Schema and the
Design preview, and is remembered in this browser under
`grm-flight-deck.selection-panel-width.v1`; it is a layout preference like the
hidden bars, not part of a profile or workspace. Below 980px the panel stacks
under the graph at full width and has no edge to drag. The 2D graph follows the
edge as it moves, framed below its toolbar whatever height the toolbar has at
that width. A new canvas size moves no record in a layout that places records
by their links and groups (force, by model, groups, circle, container map,
ordered bands): only the framing changes, so opening the selection panel beside a
force layout leaves the records being looked at where they are. A layout
arranged to the shape of the canvas (grid, hierarchy) is laid out again once
the edge stops. A force layout, spread to the proportions of the canvas it was
made for, is made again only when the window itself is resized. The focus view is framed again
the same way once its size settles, unless the camera has been orbited, zoomed
or panned by hand since the last fit; `Fit` takes it back. The Design preview uses the same layout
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
separately. Every workspace, fixture or service-backed, starts in Edge-network
mode with the generated projection; container maps appear only after a local
Design rule configures them, and "Reset to generated defaults" returns there.

Gateway HTTP regression tests use an isolated service and temporary workspace:
`cargo test -p grm-flight-deck-gateway`. They cover the focus endpoint's depth
bound, record cap and truncation flag, unknown records and models, typed ids,
and link direction.

## Summary

Summary is where a workspace opens, small or large. It is a written and counted
overview of what the workspace holds, and it costs the same whatever the size
of the workspace, because no record is read to make it.

On connecting the app makes four gateway calls: the security status, the audit
status, the visual projection (labels and colours, from the schema) and

```text
GET /api/workspaces/<workspace>/summary
```

which answers with the schema (each model's id field and fields, each link
model's two ends) and the aggregate counts (records per model, links per link
model, and the four totals). The gateway gets these from the service's schema
list and its typed Summary request. It makes no find call. Nothing else is
asked until a tab that draws records is opened.

The page has these parts, and is built so that another can be added (the
workspace's MCP connection details are the next one planned):

- **A description** in a few plain sentences, always in the same order: what
  the workspace holds, the largest model, the models with no records, the most
  used link model, the link models with no links, and the models no link model
  touches. A sentence with nothing to say is left out.
- **Totals**: records, links, models, link models.
- **Ways on**: open Data, focus on one record by model and id, or open Schema.
  The first says how many records Data would load at the connection's limit
  and whether that is over the [drawing budget](#drawing-budget). A focus from
  here fetches that record's tree only; the snapshot is loaded when the focus
  is cleared.
- **Models**: each model's record count and share of all records, and its
  fields with their types. Most records first, then by name. A model's fields
  are its id field, then the required ones by name, then the optional ones
  (marked `?`) by name. The Schema tab stays the detailed view.
- **Links between models**: for each link model, the model it leaves, the model
  it arrives at and how many links it has. Most links first, then by link
  model name. A link model has one model at each end, so its count is the count
  for that pair of models in that direction.

It is deterministic: the same schema and counts give the same page, whatever
order the gateway lists them in (`src/workspaceSummary.ts`, and
`tests/workspaceSummary.test.ts`). Names are compared by code unit, not by
locale. No language model has a part in it, no record is sampled, and nothing
is inferred about what the data means: every figure is a count from the
service or a fact of the schema.

Fixture mode has no gateway, so its summary comes from the fixture's own
totals. The fixture lists no fields, so the page shows none for it.

If the records fail to load when Data is opened, the connection stays, the
Data view says what went wrong and offers to try again, and Summary is
unaffected.

## Drawing Budget

When the Data tab is first opened the app asks the gateway for a snapshot of
up to **Limit** records of each model, then lays it out and draws it. The gateway answers quickly; the
layout and the drawing run on the browser's main thread, and at a few thousand
records they hold it for long enough to lock the tab.

So each view has a drawing budget: the most records it lays out and draws
without asking first.

| View | Budget | Constant (`src/drawingBudget.ts`) |
| --- | --- | --- |
| 2D | 5,000 records | `DRAWING_BUDGET_2D` |
| 3D | 1,500 records | `DRAWING_BUDGET_3D` |

A snapshot at or under the budget is drawn exactly as before. Over it, nothing
is laid out or drawn, and the place of the graph is taken by a page region,
"Too many records to draw", with the number of records and links, the number of
records of each model, and three ways on:

- **Focus on one record.** Choose a model and name a record, by its name or its
  id; the loaded records of that model are offered as you type. This opens the
  [focus view](#focus-view), exactly as the query bar's Focus does, and an id
  that was not loaded works too.
- **Load fewer records.** Reload with a lower per-model limit. The limit offered
  is the largest that would have loaded no more than the budget. The new limit
  is the connection's from then on, as if typed into the connection dialog; the
  stored profile keeps its own limit until you save the profile.
- **Draw anyway.** Lays out and draws everything. It is remembered until you
  disconnect, connect again, change profile or reload the page, and it is never
  written to browser storage.

When the other view has room for the snapshot (the 2D budget is the larger), the
region says so, and the 2D/3D switch in its corner draws it there.

The budget counts the records about to be drawn: the loaded snapshot after the
query bar's filter, or the result of an executed query. A filter that brings the
records under the budget draws them. The same decision is made wherever records
are drawn (connect, Refresh, the 2D/3D switch, every layout and view of the Data
tab, the Design tab's preview, and on leaving the focus view), because it is
made in one place from the records and the view. The focus view is exempt: it
has its own record cap. So is the Schema tab, which draws models, not records.

Links are not counted. Measured in the force layout with half, the same, twice
and four times the links of a real workspace, the time follows the records:
more links than about 1.7 for each record cost nothing more, and fewer make the
layout quicker.

A snapshot drawn after "Draw anyway" is laid out as any large snapshot is: by
model, unless another layout was chosen (see [Cheap Layout](#cheap-layout)).

### How the budgets were set

`npm run measure:drawing-budget` connects to generated workspaces of several
sizes (`tests/largeFixture.ts`, 1.72 links for each record, as a real project
memory has) and reports the longest single stretch for which the main thread
was held (the longest "long task") from Connect until the layout has settled
and been drawn, and in 2D how long a frame takes while the drawn graph is
panned and zoomed. All figures here are from the Playwright container on two
cores of an Apple M-series machine. The owner's own machine is at most about
twice as fast.

The 2D view opens a snapshot of this size in the By model layout (see
[Cheap Layout](#cheap-layout)):

| Records | Links | Main thread held for | All blocking | A frame of pan or zoom |
| ---: | ---: | ---: | ---: | ---: |
| 1,000 | 1,720 | 0.24 s | 0.24 s | 19 ms |
| 2,000 | 3,440 | 0.49 s | 0.54 s | 29 ms |
| 3,000 | 5,160 | 0.69 s | 0.81 s | 51 ms |
| 5,000 | 8,600 | 0.97 s | 1.28 s | 56 ms |
| 8,000 | 13,760 | 1.44 s | 2.02 s | 83 ms |
| 12,000 | 20,640 | 2.18 s | 3.38 s | 258 ms |

The layout itself is no part of that: placing 5,000 records by model takes a
few milliseconds. The time is Cytoscape's: building its elements (0.7 s at
5,000 records), the first drawing, and then every frame. So the 2D budget is
5,000 records, where opening holds the page for one second and the graph still
moves at about 18 frames a second in a container with no GPU. Twice that many
open in under two seconds, but a frame then takes a tenth of a second or more.
5,000 also covers the real workspace of 4,437 records and 7,642 links that the
budget was first made to stop.

The other 2D layouts were measured at 5,000 records, each stored for the
workspace before the app started (`MEASURE_LAYOUT`, `MEASURE_OVERLAY`):

| Layout at 5,000 records | Main thread held for | All blocking | A frame of pan or zoom |
| --- | ---: | ---: | ---: |
| By model | 0.97 s | 1.28 s | 56 ms |
| Grid | 0.98 s | 1.30 s | 55 ms |
| Circle | 1.01 s | 1.31 s | 94 ms |
| Groups | 1.08 s | 1.41 s | 55 ms |
| Hierarchy | 1.30 s | 1.61 s | 53 ms |
| Container map (one rule, Ticket holds Commit) | 1.69 s | 2.48 s | 243 ms |
| Ordered bands (Ticket by status) | 0.11 s | 0.07 s | 17 ms |

The container map is the slowest: it opens in under two seconds, but its
regions make each frame cost a quarter of a second at this size. Ordered bands
draw only the banded model's records and what they hold, so they are quick.

Before this was measured, a layout that moved every record also ran a search
for the selected record once for each record moved (the selection reticule
follows it). That grew with the square of the records and held the page for
2.3 s of the 3.3 s that 5,000 records then took. The reticule now waits for
the layout to stop.

The force layout is why there was a budget of 1,000 before. Opening straight
into it (which no longer happens from 300 records) was measured as:

| Records | Links | Main thread held for |
| ---: | ---: | ---: |
| 150 | 258 | 0.3 s |
| 200 | 344 | 0.6 s |
| 250 | 430 | 0.8 s |
| 300 | 516 | 1.1 s |
| 400 | 688 | 1.9 s |
| 500 | 860 | 2.8 s |
| 600 | 1,032 | 4.1 s |
| 800 | 1,376 | 7.2 s |
| 1,000 | 1,720 | 11.6 s |
| 1,500 | 2,580 | 26.7 s |
| 2,000 | 3,440 | 45.2 s |
| 3,000 | 5,160 | 105.3 s |
| 5,000 | 8,600 | 280.7 s |

The force layout works out every pair of records, so twice the records take
four times as long: 11.6 s for each million pairs, that is for the square of
the records in thousands.

The 3D budget could not be set this way. The container has no GPU and draws
WebGL in software, where every frame holds the main thread (1.0 s at 250
records, 5.7 s at 1,500), and a profile of those runs puts 97% of that time in
the software renderer and under a second, in all, in the layout and scene code.
The 3D layout runs a little each frame instead of all at once, so on a machine
with a GPU it is the drawing that sets the limit, and that was not measured.
The 3D budget is the figure between a real workspace that draws well (895
records, 1,422 links) and one that locked the tab (4,437 records, 7,642 links).
Measure on the hardware in use before raising either constant.

## Cheap Layout

The force layout (Cytoscape's `cose`) runs all at once on the main thread, and
nothing can interrupt it: the page is held until it ends. By the table above
that is a second at 300 records and over ten at 1,000. So from
`CHEAP_LAYOUT_THRESHOLD` records (300, in `src/cheapLayout.ts`), a 2D view that
would have opened in the force layout opens in **By model** instead, and one
line under the Layout control says so:

> Opened in By model because there are 1,000 records. Force layout may take
> over a minute.

**By model** stands the records of each model (or of each group, where the
projection groups models) in a block of their own, in the order they were
loaded, and sets the blocks out in rows, the largest first. It was chosen over
the layouts the app already had because those do not read well at this size:
the gateway returns records in id order, not by model, so Grid is a field of
mixed colours, and Groups (concentric rings by model) draws rings of specks.
All of them cost the same, because none of the time is the layout's. By model
is in the Layout control and the Design tab's Layout style like any other, at
any size.

What is kept:

- **Under 300 records** nothing changes: the view opens in the force layout,
  and nothing is said. That goes for a filter or a query result that brings
  the records under 300, whatever the size of the snapshot.
- **A layout other than force**, stored for the workspace or chosen now, is
  used as it is at any size. Layout choices are stored for each profile and
  workspace in `grm-flight-deck.visual-overlays.v1` (`layout.style`), by the
  Layout control and by the Design tab alike. The page choosing By model for
  itself stores nothing.
- **Force chosen now** is run, on any size, with no dialog. The line has
  already given the wait, the notice at the foot of the graph repeats it while
  the layout runs, and the line then reads "Force layout of 400 records. Each
  run may take about 2 seconds." The choice lasts as "Draw anyway" does: until
  you disconnect, connect again, change profile or reload the page. It covers
  Refresh, the 2D/3D switch, the Design preview and both Layout controls, on
  snapshots up to half as large again as the one it was made on
  (`FORCE_CHOICE_GROWTH`); on a larger one the view opens by model and says so
  again, because the wait would be more than twice the one accepted.
- **Force stored earlier** (chosen in another session, so the stored style is
  `force`) is *not* run on 300 records or more. The page cannot warn before a
  layout it then cannot interrupt, and a choice made on some earlier day, on a
  snapshot that may have been a tenth of the size, is not a request to hold
  the page for minutes now. The view opens by model, the line reads "Force
  layout, the stored choice, may take ...", and choosing Force in the control
  runs it. The stored style is left as it is, so the same workspace under 300
  records, or filtered under 300, is laid out by force as before.

The same decision is made wherever a 2D layout is run, because it is made in
one place (`layoutDecision`) from the records about to be drawn: connect,
Refresh, the switch from 3D to 2D, the Design tab's preview, and "Draw anyway".
Returning from the focus view runs no layout at all. The focus view, the Schema
tab, the container map and ordered bands are not affected.

### The estimate

The line's estimate is for the test container, and the owner's machine is up
to twice as fast, which is why it says "may take". Up to 900 records it is the
quadratic above, 11.6 s for each million pairs. Above 900 it is 79 s for each
million pairs, because that is what was measured when the force layout is
chosen after another layout has been drawn, which is now the only way a large
snapshot meets it (`MEASURE_FORCE=1`):

| Records | Opened straight into force | Force chosen after By model |
| ---: | ---: | ---: |
| 300 | 1.1 s | 1.1 s |
| 600 | 4.1 s | 4.1 s |
| 900 | (9.4 s by the quadratic) | 8.9 s |
| 950 | (10.5 s by the quadratic) | 68.9 s |
| 1,000 | 11.6 s | 78.5 s |
| 1,100 | (14.0 s by the quadratic) | 98.1 s |
| 1,500 | 26.7 s | 177.5 s |

The cause is not known. A profile shows the same four functions of the `cose`
layout doing the same work about seven times more slowly, in the development
and the production build alike; it does not happen at 900 records or fewer, or
when the force layout was the first one the page ran (a later force run is
then quick, even after another layout). It looks like the browser's JavaScript
engine settling on slower code for that loop. It may be particular to this
container, this Chromium or the generated workspace, so the wait on a real
workspace could be several times shorter than the line says above 900 records.
It has not been measured above 1,500 records this way.

The wording rounds as far as the figure deserves: "about a second", whole
seconds to ten, then the nearest five ("about 25 seconds"), "about a minute",
"over a minute", then whole minutes.

### The default limit

A connection whose profile has no limit of its own starts at 300 records for
each model (`DEFAULT_MODEL_LIMIT` in `src/graphStore.ts`): a new profile, and
the first profile of a browser that has never opened the app. A stored profile
carries its own limit, which is read as it is and never rewritten to the
default: profiles stored with the old default of 5,000 still ask for 5,000, and
now meet the drawing budget instead of locking the tab.

## Browser Regression Tests

Run `npm run test:e2e` from `grm-flight-deck`. Playwright starts its own Vite
server and drives the app on its local fixtures: no GRM service or gateway is
needed and no live datasource records are read or modified. Headless Chromium
draws WebGL in software (SwiftShader) where there is no GPU, as in CI and in a
container, so none is needed.

The tests' server listens on `127.0.0.1:18581`, not on 8081, so a run never
drives a flight deck you already have open or deployed there. If the port is
taken the run fails instead of using whatever is listening.

| Variable | Effect |
| --- | --- |
| `GRM_FLIGHT_DECK_E2E_PORT` | Port for the tests' Vite server (default 18581). |
| `GRM_FLIGHT_DECK_E2E_REUSE_SERVER=1` | Use a dev server already on that port instead of failing. Off by default. |
| `PLAYWRIGHT_CHROMIUM_EXECUTABLE` | Chromium to run. Without it, `/snap/bin/chromium` if present (never in CI), otherwise the Chromium from `npx playwright install chromium`. |

`npm run test:unit` bundles every `tests/*.test.ts` file into `.test-build/`
(git-ignored, emptied first) and runs them with `node --test`. A new unit test
file is picked up by its name; there is no list to add it to.

### Run the tests in a container

Without a local Node toolchain, run everything in the Playwright image whose
tag matches the `@playwright/test` version in `package-lock.json` (1.55.0
today). From `grm-flight-deck`:

```bash
docker run --rm --init --shm-size=1g \
  -v "$PWD":/work -v grm-flight-deck-node-modules:/work/node_modules -w /work \
  mcr.microsoft.com/playwright:v1.55.0-noble \
  sh -c "npm ci && npm run build && npm run test:unit && npm run test:e2e"
```

The named volume keeps Linux `node_modules` out of the checkout. No port is
published: the browser and the Vite server are both inside the container.

### CI

The `flight-deck-ui` job in `.github/workflows/ci.yml` runs `npm ci`,
`npm run build`, `npm run test:unit` and `npm run test:e2e` on every push and
pull request, with the Chromium that `npx playwright install` downloads. It
uploads `playwright-report/` and `test-results/` as an artifact.

Coverage includes node shapes, density, roles and palette; edge styles,
direction, weights, stroke patterns and label visibility; container presentation
and collapse; all layout presets on desktop and mobile; layout persistence,
manual arrangement, Fit, panel toggles, the selection panel's width (drag,
keys, bounds, persistence), connection/profile actions, the ordered bands'
status lanes (their order, labels and colours, each card in its lane, the same
grouping on the 3D floors, a model without a status, dragging, and framing
after a layout, a resize and Fit), and the
focus view (entry by id and from a selection, depth and direction, drill-down,
the breadcrumb trail, refresh, clear, and a missing record; entry from every
2D and 3D view and the Design preview with the view restored on return, the
two ends of a link, the remembered direction and depth, the keyboard, and the
selection panel at its narrowest; and the schema focus from the 2D and 3D
Schema views). Tests
inspect rendered Cytoscape styles and canvas pixels, not just selected controls.
Failures retain screenshots and traces; `npx playwright show-report` opens the
HTML report.

The 3D tests do not sleep for fixed times. They wait for the canvas to report
`data-layout="settled"` (the force layout has stopped and the fit has begun),
for the camera to stop moving, and for a frame that has resolved what is under
the pointer; see `layoutSettled3d`, `cameraAtRest` and `pointerResolved` in
`tests/flightDeckHelpers.ts`, which every spec imports. Use those in new 3D
tests instead of `waitForTimeout`. Records that can be dragged are moved again
by the force layout for about four seconds after any press on one, long after
the layout first settled; the canvas reports that in `data-simulation`
(`running`, then `resting`), and `sceneAtRest3d` in the browser spec waits for
the camera and for that. A click also flies the camera to the record, after
which another record can stand in front of it for good: a test that goes on to
point at a selected record must ask the scene whether the pointer is on it (the
`.hover-preview` status line), and choose another record when it is not, as
`selectUnderPointer3d` does. The 3D tests also
have a 120s limit instead of the 30s default: the force layout alone runs for
four seconds of wall time on every rebuild.

A graph canvas answers a change of its size (a dragged panel edge, a resized
window) once the size has held still: the 2D graph is framed again (and laid
out again when its layout is a grid or a hierarchy, or a force layout whose
window was resized), the focus view is framed again. Both report it with `data-size` (`settling`, then
`settled`) and count each answer in `data-size-generation`; the focus view also
counts its camera fits in `data-fit-generation`. `sizeSettled`, `sizeAtRest`
and `focusAtRest` in the helpers wait on those.

A 2D graph names the layout it last ran to its end in `data-layout-mode`
(`force`, `models`, `groups`, `hierarchy`, `circle`, `grid`, `map`, `bands`) and
counts those runs in `data-layout-generation`, on the element with
`data-testid="graph-2d"`; `laidOutAgain2d` in the helpers waits on the count.
The line under the Layout control is `data-testid="layout-note"`, with
`data-reason` (`cheap` or `force-chosen`) and `data-records`.

The cheap layout has its own spec, `tests/cheapLayout.visual.spec.ts`: 1,000
records opening by model with the main thread held for less than five seconds
(the force layout takes over eleven), the line and its count, choosing force
(on 400 records, where it takes two seconds), 299 and 300 records, a stored
layout, a stored force choice, a filter under the threshold, Refresh, the
switch from 3D to 2D, Draw anyway over the budget, the Design preview, the
focus view and back, and the line at 1440px and 390px.

The drawing budget has its own spec, `tests/drawingBudget.visual.spec.ts`,
picked up by its name like any `*.visual.spec.ts`. It serves generated
workspaces of up to 8,000 records through a stand-in for the gateway
(`tests/largeFixture.ts`) and covers the choice shown over the budget and its
per-model counts, the page staying responsive, Draw anyway, reloading with a
lower limit, Refresh, the 2D/3D switch, every layout and tab, the focus view and
back, a filter, a stored profile's limit, the default limit, the keyboard, and
the layout at 1440px and 390px. The region carries `data-records`,
`data-links`, `data-budget` and `data-limit` for tests to wait on.

The Summary page has its own spec, `tests/summary.visual.spec.ts`. It watches
the gateway calls the page makes: a small workspace (60 records) and a large
one (8,000) both open on Summary, at 1440px and 390px, with the four connecting
calls and no snapshot, focus or query call, until Data is opened. It also
covers the fixture, empty models, a focus from Summary (which fetches the tree
and not the snapshot), Schema from Summary with no records loaded, refreshing
the summary, landing on Summary again after reconnecting, and records that
fail to load. The page is `data-testid="workspace-summary"`, with `data-state`
(`idle`, `connecting`, `ready`), `data-records` and `data-links`; its parts are
`summary-description`, `summary-totals`, `summary-ways-on`, `summary-models`
and `summary-links`, and its rows carry `data-model` or `data-link-model` and
`data-count`.

Because a workspace opens on Summary, a test of the Data view starts with
`openData` from the helpers (or `connectService`, which ends with it): it
waits for the connection, opens the Data tab and waits for the records. While
they are on their way the place of the graph is taken by
`data-testid="records-pending"`, so there is no graph canvas to read too early.

Neither spec waits on the "Snapshot refreshed" notice to know that a refresh
has been applied. The notice goes away by itself after 2.8 seconds, and a
refresh that redraws thousands of records holds the page for part or all of
that time on a slow machine, so a test may never get a look at it. A drawn
graph is waited on with `laidOutAgain2d`; a snapshot that is not drawn, by the
gateway having been asked again and the Refresh button being enabled again.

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
  GRM service workspace and asks for typed schema, summary, node.find,
  edge.find, explain, and profile requests through the existing gRPC workspace
  client.
- The Summary page is fed by a read-only gateway endpoint that asks for the
  typed schema list and summary only, and reads no records.
- The focus view is fed by a read-only gateway endpoint that walks outwards
  from one record through typed edge.find and node.find requests, bounded by
  depth and a record cap.
- The gateway has a read-only select endpoint, `POST
  /api/workspaces/<workspace>/select`, for rows of several columns (the typed
  `select` request of ADR 0017). No view of the app calls it yet. Its body is
  `{"select": {...}}`, the typed select as structured arguments
  (`grm_rs::SelectArguments`: `model`, `filters`, `steps`, `columns`, `order`,
  `distinct`, `limit`, `offset`), with an optional `limit` beside it. It takes
  no command line and no query text: a body with `command`, `query` or any
  other key is a 400. The gateway sends the service the typed request. The answer has `columns` (name, kind and model or
  type), `rows` (lists of cells: a value, a whole node or edge with a `kind`,
  or `null`), `rowLimit`, `offset`, `truncated` and `partialReason`. It returns
  at most 5,000 rows unless the select or the body's `limit` says otherwise,
  and never more than 25,000. A select that the service refuses is a 400 with
  the engine's message. A select that would match more paths than the service
  allows is a 422 with the engine's message and no rows: part of a result is
  never returned as the result.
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
