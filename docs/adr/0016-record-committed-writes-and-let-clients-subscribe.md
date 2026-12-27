# ADR 0016: Let Clients Subscribe To Workspace Changes, Then Record Them In A Service-Owned Change Log

Status: Proposed (draft for the owner's review)

Date: 2026-12-26, revised 2026-12-27

## Context

Several people and agents are about to share one workspace. Today each of them
finds out what the others changed only by asking again: every call in the
workspace service is a single request and a single response, and nothing tells
a client that the workspace has changed. The Flight Deck has a manual refresh
button for the same reason.

[ADR 0014](0014-attribute-project-memory-to-end-user-principals.md) already
decided that every committed write gets one record, written by the service. Its
full form needs things that change what a workspace stores: pointers from each
node and edge to its records, and a baseline record for data that existed
before. [ADR 0015](0015-version-workspaces-and-record-migrations.md) defers the
migration work that those would need, because nothing else needs it yet.

This ADR covers two things that need no change to stored workspaces: telling
clients about changes as they happen, and keeping the part of ADR 0014's
record that the service can keep in a store of its own.

Three facts about the service as it stands shape the design:

- Permissions are granted per model (`node.read` and `edge.read` on a named
  model or on any model), not per workspace as a whole.
- The security audit store (ADR 0009) is already a service-owned, append-only,
  bounded store with its own sequence numbers and a generation ID that changes
  when the store is recreated. It is a working pattern to follow.
- The write-ahead log is not a substitute for a change log. It is cut back at
  each checkpoint, it holds property values, and it does not say who made a
  change.

How other systems let a client subscribe falls into three patterns:

| Pattern | Examples | The client must know | Across a disconnect |
|---|---|---|---|
| Live only | Redis Pub/Sub, Postgres `LISTEN/NOTIFY`, core NATS | Nothing | Changes sent meanwhile are lost, and the client cannot tell |
| The client holds a bookmark | MongoDB change streams, Redis Streams, Kubernetes watch | Nothing at first; each event carries a token to hand back | Nothing is lost while the server's log reaches back far enough |
| The server holds the bookmark | Kafka consumer groups, Postgres replication slots, NATS JetStream | A subscription name | Nothing is lost, but the server keeps state for each subscriber, and an abandoned one holds the log open |

None of them asks a new subscriber to name a starting point. This ADR follows
the second pattern, the way MongoDB change streams do: a subscriber gets what
happens from now on, and the bookmark is something the service hands out and
client libraries use on the subscriber's behalf.

## Decision

The service offers a **subscribe** call that tells a client about each
committed write, starting from the moment it subscribes. It is built in two
stages behind one call:

- **Stage 1, live.** The service announces each committed write from memory.
  A subscriber that was away is told to reload.
- **Stage 2, change log.** The service also keeps a durable **change log** for
  each workspace, in a store it owns. The same call then resumes across
  disconnects and service restarts, and the log is the first, trimmed form of
  ADR 0014's attribution record.

A client written for stage 1 works unchanged in stage 2. It is told to reload
less often.

### 1. One change record per committed request

Every request that commits a change to a workspace produces exactly one
record. A batch is one request and one record. In stage 1 the record exists
only in memory; in stage 2 it is also stored.

| Field | Filled in by | Meaning |
|---|---|---|
| `position` | service | An opaque bookmark for this record. See section 3. |
| `workspace` | service | The workspace the write committed in. |
| `requestId` | service | The request the service executed. |
| `principal` | service | The authenticated `(issuer, subject)` that made the request. |
| `recordedAt` | service | The service clock at commit. |
| `actorName` | client | The existing `x-grm-actor-id` header, as received. Empty when not sent. |
| `changes` | service | One entry per node, edge, or schema definition touched: its kind (`node`, `edge`, `schema`), its model, its ID, and what happened (`created`, `updated`, `deleted`, `defined`). An `updated` entry also lists the names of the fields the write changed. |

A record says **that** something changed. The values it changed to travel with
the record when it is sent to a subscriber (section 2) and are never stored in
the change log.

An `updated` entry names the fields the write changed, without their values,
so a client can tell what a write touched and ignore changes it does not care
about. Field names are schema, which anyone who may read the model can already
see. Accepted by the owner on 2026-12-27.

Records are numbered while the service holds the workspace's commit lock, so
two writers cannot produce records out of commit order.

### 2. Subscribing

A new server-streaming call on the workspace service:

```text
SubscribeWorkspace(workspace, models: optional list,
                   values: optional bool, default true,
                   resumeFrom: optional position)
  -> stream of Subscribed | Reload | ChangeRecord | Heartbeat
```

**From now on.** A subscriber names no starting point. The stream's first
message is `Subscribed`, carrying the current position, and every write that
commits after it is delivered. A client that wants a complete picture
subscribes first, waits for `Subscribed`, and then reads the state it cares
about; reading first would leave a gap between the read and the subscription.

**Values travel with the stream.** Each `created` or `updated` entry is sent
with the entity's properties, and for an edge its two endpoints, so one
message is enough to update a client's copy in place.

- **Live records** carry the values as that write committed them.
- **Catch-up records**, sent when a client resumes, carry the entity's state
  at the moment of sending, because no values are kept. Each entry says which
  of the two it is.
- **Deletes** carry only the model and ID.
- If an entity no longer exists by the time a catch-up record is sent, its
  entry is marked as gone and carries no values. The delete record follows
  later in the stream.
- Values attached to a record are never older than that record. A client that
  applies records in order therefore always ends at the current state, even
  when catch-up shows it a newer state earlier than the live stream would
  have.
- A record whose values would exceed a size limit, such as a very large
  batch, is sent with those entries marked as values omitted, and the client
  reads them itself.
- A client that only wants to know that something changed asks for
  `values: false`.

**Resuming.** Every record and heartbeat carries a `position`. It is opaque: a
client stores the last one it handled and hands it back as `resumeFrom` when
it reconnects, and never reads or compares it. The client libraries (the Rust
client, Python, `grm-mcp`, the Flight Deck gateway) do this themselves, so an
application sees one continuous stream.

- If the service can show that nothing was missed, it sends `Subscribed`, then
  every record after that position as catch-up, then continues live.
- If it cannot, it sends `Reload` in place of `Subscribed`, carrying the
  current position and the reason. The stream stays open and continues live
  from that point. The client's correct response is to read again the state
  it cares about. The service never silently skips records, which is the
  weakness of live-only systems.
- A client library passes `Reload` up to the application. It is the one event
  an application must handle.

What the service can resume from differs by stage and is described in
sections 4 and 5.

The rest of the call:

- **Delivery.** In order, at least once. A client that resumes may see a
  record twice; the client libraries drop the repeats.
- **Heartbeats.** When nothing has changed for a while the service sends the
  current position, so a client can tell an idle workspace from a dead
  connection.
- **Slow subscribers.** Each subscriber has a buffer bounded by size as well
  as by count, since records carry values. A subscriber that falls behind it
  is disconnected with a distinct error and resumes from its last position. A
  subscriber can never slow down or block a writer.
- **Limits.** A cap on subscribers per workspace, and a maximum lifetime per
  stream after which the service closes it cleanly and the client resumes.
  The reconnect is what makes an expired certificate or a removed principal
  take effect on long-lived streams.

### 3. Who may subscribe, and what they see

- Subscribing needs at least one read permission in the workspace. There is
  no new permission.
- Each record is filtered for the subscriber: it sees only the `changes`
  entries for models it may read, and so only the values of those models. A
  record with no visible entries is not sent.
- Values are attached after that filter, at the moment of sending, under the
  same read check an ordinary read would apply. The stream never carries a
  value the subscriber could not have read with a find.
- Permission is checked when the stream opens and again for every record
  sent. If a permission reload removes the subscriber's access, the stream
  ends with a permission error at the next record or heartbeat.
- Subscribers see the `principal` and `actorName` of each record. In a shared
  workspace, who changed something is the point of the record (ADR 0014).
- Opening and closing a subscription are security audit events.

### 4. Stage 1: live, from memory

The service announces each committed write to the workspace's subscribers
after the commit succeeds. Nothing new is written to disk, so a write costs no
extra durable append and no workspace needs to be switched on: the call is
available for every workspace the service serves.

- **Position.** The ID of the service run (the one workspace handles already
  carry) and a counter kept in memory for each workspace.
- **Recent records.** The service keeps a bounded number of recent records in
  memory for each workspace, without values. A client that reconnects within
  the same service run, and within that window, resumes without a `Reload`.
  This covers a network drop and the stream lifetime limit.
- **Reload.** A position from an earlier service run, or older than the
  in-memory window, gets `Reload`. After a restart or an upgrade every
  subscriber reloads once.
- **Crashes.** A write that committed just before a crash may never be
  announced. Its subscribers lost their streams in the same crash and get
  `Reload` when they reconnect, so none of them is left with a stale copy.

Stage 1 keeps no history. "Who changed this, and when" can be seen as it
happens and cannot be looked up afterwards.

### 5. Stage 2: the change log

The service stores each change record in one append-only log per workspace,
kept under the service's own data directory and never inside the workspace's
files. No client can write to it. This is the first form of ADR 0014's
attribution record.

- **Position.** The store's generation ID and the record's sequence number: a
  whole number issued by the store, rising by one per record within a
  workspace. The generation ID changes if the store is recreated or restored
  from somewhere else. Clients still treat a position as opaque.
- **Resuming.** A client resumes from any position the log still keeps,
  across service restarts and upgrades. A position the log no longer keeps,
  or one from another generation or from stage 1, gets `Reload`.
- **Bounded.** The log keeps a configured number of records and a configured
  age, whichever limit is reached first, and drops the oldest. Proposed
  default: 100,000 records or 30 days.
- **No values.** The log holds identifiers only, so it adds no new place where
  workspace content is kept, backed up, or has to be protected.
- **Write order.** The record is written before the workspace commit, under
  the commit lock, and a write whose record cannot be written fails, as
  ADR 0014 requires. Accepted by the owner on 2026-12-27 with this
  limitation: a crash between the two writes can leave a record for a write
  that never committed. A subscriber is not misled, because live records are
  sent only after the commit, and in catch-up such a record carries the
  entity's true current state. It is a false entry in the attribution record
  until a commit counter stored in the workspace can tie the two together,
  which is a stored format change and waits for ADR 0015's deferred work.
- **Service mode only.** A workspace opened directly by the CLI or Python
  without the service has no change log.

Left out of this first form, on purpose:

- `createdAttribution` and `updatedAttribution` pointers on nodes and edges,
  and the legacy baseline. Both change stored workspaces.
- The rest of ADR 0014's client envelope (`actorKind`, `onBehalfOf`,
  `sessionId`, `intent`, `workRef`). These are added fields on the same
  record and need client changes, not a new store.
- The hash chain that links each record to the one before it. The store's
  file format carries a version so the chain can be added without replacing
  the store.
- The values each change replaced, which session seals will need.

### 6. What uses it, in order

Each of these is built on stage 1 and gains resuming from stage 2 without
change.

1. **The service, the Rust client, Python and the CLI.** A Python iterator on
   `ServiceSession`, and a CLI command that prints records as they arrive.
   This is enough to prove the design.
2. **The Flight Deck.** The gateway holds one subscription per open workspace
   and relays records to the browser. The UI updates the affected nodes
   and edges in place from the values in each record. On `Reload`, or for an
   entry marked as values omitted, it fetches again, as the refresh button
   does today. The focus view is the first screen to use it.
3. **Agents over MCP.** `grm-mcp` exposes workspace changes as a resource that
   a client can subscribe to, and sends the standard resource-updated
   notification. Whether a given agent harness acts on those notifications is
   outside GRM's control and is not yet checked for any harness.

## Consequences

Positive:

- Clients and the Flight Deck stop polling and stop showing stale state.
- A subscriber needs to know nothing in advance, and a client library hides
  the bookmark, so the simplest use is one call and one loop.
- Stage 1 changes nothing on disk and adds no cost to a write beyond handing
  the record to subscribers. It can ship without the questions the stored log
  raises.
- A client is always told when it may have missed something. There is no
  silent gap at either stage.
- One message per change is enough to keep a client's copy current; there is
  no second call in the normal case.
- No stored workspace changes at either stage, so no migration and no new
  storage format.
- From stage 2, "who changed this workspace, and when" becomes a read of one
  log, for every write made through the service from the day the log exists,
  and the later parts of ADR 0014 (the envelope, the chain, seals) extend that
  record and that store.

Negative:

- Until stage 2, every service restart or upgrade makes every subscriber
  reload, and an agent that was disconnected for longer than the in-memory
  window must read again what it cares about.
- Until stage 2 there is no attribution record to look back at.
- Live and catch-up records differ: a live record shows each intermediate
  state, while catch-up shows only the current one. A client must not treat
  catch-up values as the history of what each write did.
- The service does more work per subscriber: it holds committed values until
  each live record is sent, and reads current state for every catch-up
  record. Streams use more bandwidth and more memory per subscriber than
  identifiers alone would.
- From stage 2, every committed write costs one more durable append. The cost
  is not yet measured.
- The log is bounded, so it is not a complete history, and "who created
  this?" has no answer for anything older than the log or older than the day
  it was turned on.
- Without the pointers of ADR 0014, "who last changed this entity?" is a
  search of the log by ID, not a single read.
- Long-lived streams are new to the service: connection limits, shutdown, and
  proxies all need handling that single-response calls did not.

## Non-goals

- Exactly-once delivery.
- Subscriptions whose position the server remembers for a named subscriber.
- Filters finer than a model, such as by field or by value.
- Subscriptions across workspaces, or delivery to an external broker.
- A complete or permanent history of a workspace.
- Deciding who may write, or resolving conflicting edits. Compare-and-set is
  ADR 0014's open question 6 and its own roadmap step.

## Open questions

None of these blocks stage 1.

1. **Can the write-ahead log tie a commit to its record?** Stage 2 writes the
   record first and accepts a possible false entry after a crash. Not yet
   checked: whether the write-ahead log already carries anything that could
   tie a commit to its record without a stored format change.
2. **How many recent records does stage 1 keep in memory?** It must cover a
   network drop and the stream lifetime limit on a busy workspace. Proposed:
   10,000 records per workspace, configurable.
3. **Stage 2 retention defaults.** Are 100,000 records and 30 days the right
   bounds, and should they be set per workspace?
4. **Should every subscriber see the writer's principal,** or only
   subscribers with a further permission?
5. **Turning stage 2 on.** On for every workspace in the secured profile from
   the release that adds the log, or opt-in per workspace first? Stage 1
   needs no switch.
6. **Existing security audit store.** The audit store and the change log are
   two logs with the same shape. Sharing the storage code is intended; whether
   they should later share one hash chain is left to the chain's own design.
