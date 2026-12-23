# ADR 0015: Version Workspaces And Apply Breaking Changes Through Recorded Migrations

Status: Proposed

Date: 2026-12-18

## Context

GRM workspaces are now long-lived and shared. The GRM project memory has run
since 2026-10-08, it has moved from Neo4j to GRM's own service and then to the
secured profile, and its SOML profile is about to change. GRM has no defined way
to change a workspace's schema or storage format once it holds data.

### What exists today

- **Schema can only grow by whole models.** `model.define` and `link.define`
  fail with "already exists" for a name that is already defined
  (`SessionModelCatalog::register_node_model` and `register_rel_model`). There
  is no operation to add a field, rename anything, change a type, or remove a
  model. Project Memory profile 0.2.0 can be applied only because it adds new
  models and changes none.
- **Workspaces do not record which profile or version they implement.** The
  profile JSON tells consumers to "compare `profileVersion` before applying
  future migrations", but nothing in a workspace says which version it is on.
- **The storage format has no version.** A checkpoint is the graph store and
  schema catalog serialised directly (`PersistedSession` and
  `BinaryPersistedSession`), with no header. The binary checkpoint, the
  default, uses bincode 1, which writes fields by position without names: any
  change to a stored structure makes older binary checkpoints unreadable. JSON
  checkpoints tolerate added fields with serde defaults. WAL entries are JSON
  lines.
- **The principle is already accepted, but not the mechanism.** The persistence
  contract says that schema drift "is not an ordinary graph write" and that a
  change making existing data invalid needs "a special schema-evolution or
  migration path" that is explicit about "validation, compatibility,
  backfill/default behavior, rollback, and durable records". ADR 0005 and the
  persistence contract both list "no schema migration engine" as a non-goal,
  ADR 0001 leaves versioning and migration as an open question, and the future
  roadmap lists the wish: versioned schema, migration commands, renames,
  backfill, and preflight validation.
- **Past changes left no record in the workspace.** The move from Neo4j used
  export, rebuild, and private local tooling. The workspace itself cannot say
  what was done to it, when, or by whom.

### What forces the decision now

ADR 0014 (attribution) needs three different kinds of change to one live
workspace:

1. new system models for attribution records (a schema change, additive);
2. creation and last-change pointers stored on every node and edge (a storage
   format change, breaking for binary checkpoints); and
3. a legacy baseline record linked to every existing entity (a data
   migration).

Doing those by hand, or with one-off tooling, would repeat the Neo4j move:
correct on the day and unexplained afterwards. This ADR defines the smallest
approach that handles all three, and uses them as its first worked case.

## Decision

**Versioning is opt-in, for now.** GRM may already hold data that its owners
care about in workspaces this ADR knows nothing about, not only throwaway
analysis instances. Today's storage format is therefore kept as format version 0: a
supported, unversioned baseline, not a stage on the way to version 1. A
workspace that never opts in keeps working exactly as it does today, with no
warnings and no deadline. Opting in is always the owner's explicit act: they
run the recorded format migration on an existing workspace, or ask for a
versioned workspace when creating one. The same holds for schema versioning:
a workspace with no `AppliedProfile` records has an unversioned schema, and
schema operations behave as they do today. Features that change what is
stored, starting with the attribution pointers of ADR 0014, are available
only on versioned workspaces; that is the reason to opt in, not a
requirement.

Opt-in is the starting point, not a lasting product stance. The format
version is plumbing, and an owner has little reason to stay on an older
storage layout: staying means going without newer features and the
reliability work that needs them. The opt-in rule exists to protect
rollback, not to offer a choice for its own sake. Making format upgrades
happen without the owner having to act, while keeping rollback safe, is open
question 7.

### 1. Three kinds of change are kept distinct

| Kind | What changes | Owned by | Example |
| --- | --- | --- | --- |
| Format | How a workspace is stored: checkpoint, WAL, envelope layout | GRM releases | Adding attribution pointers to stored entities |
| Schema | Models, relationships, and fields | The workspace and the profiles it applies | Adding the collaboration domain from profile 0.2.0 |
| Data | Entities rewritten or added so that data fits a schema or runtime change | A migration plan | The attribution legacy baseline |

A single migration may contain steps of more than one kind, but each step
declares its kind, because each has different checks and a different way to go
wrong.

### 2. Workspaces carry versions

- **Format version.** Every checkpoint and WAL segment starts with a header:
  a GRM magic value, the format version, and the version of the GRM runtime
  that wrote it. Files without a header are format version 0.

  **Format version 0 is supported for good.** Every runtime reads and writes
  it, and a version-0 workspace is never upgraded unless its owner runs the
  format migration. Its storage structures are frozen as their own legacy
  types, separate from the live ones, so that a change to the live structures
  cannot silently change the version-0 layout (the binary form is positional
  bincode, where any drift makes files unreadable). Version 0 receives no
  features that change what is stored.

  **New workspaces are created at version 0 by default.** A versioned
  workspace is an explicit choice when it is created. Changing that default,
  or upgrading existing workspaces automatically, is a separate decision
  (open question 7), to be taken once versioning has proven itself on the GRM
  project memory (section 6).

  **Versioned formats keep a two-version window.** A runtime on format N
  reads **and writes** formats N and N−1, as well as version 0. When it opens
  a workspace in any format it supports, it serves it normally and keeps
  writing that workspace's format to its checkpoints and WAL segments. For an
  N−1 workspace it reports that an upgrade is available and names the
  command. For a version-0 workspace it does not warn while opt-in is the
  rule, though it may say which features need a versioned workspace. The
  format changes only when an upgrade runs
  as a recorded migration (section 4), never as a side effect of opening.

  This matters because opening a workspace rewrites its checkpoint. If a newer
  runtime wrote its own format on open, an older runtime could not read the
  workspace again, and going back would need a backup restore. With this
  rule, installing a newer runtime changes nothing on disk, so it can be
  undone by going back to the previous runtime (for a container deployment,
  the previous image tag). Only the migration moves the workspace forward, and
  the backup it takes is the way back.

  The window is counted in format versions, not releases: a runtime keeps the
  N−1 reader and writer until format N+1 ships. A versioned workspace older
  than N−1 is upgraded one format at a time, by running each in-between
  runtime's format migration in turn. No format is dropped without its own
  recorded deprecation decision and at least one release that warns first;
  version 0 is never dropped.

  A new WAL segment carries the workspace's format, not the runtime's.

  In the anonymous-local profile only, the service may be started with an
  explicit `--upgrade-on-open` option. It then runs the format migration when
  an N−1 workspace opens, with the same backup and `Migration` record as any
  other migration. It never moves a version-0 workspace to version 1, because
  leaving version 0 is the owner's choice. The option is off by default,
  because switching branches between builds is common in local development
  and an automatic upgrade would lock older builds out. Secured profiles
  refuse the option.
- **Applied profiles.** The workspace records each SOML profile it implements,
  with its version, when it was applied, and the migration that applied it:

  ```text
  model.define AppliedProfile appliedProfileId profileId:string:required profileVersion:string:required appliedAt:datetime:required
  ```

  A workspace may apply several profiles, for example
  `soml.profile.software-project-memory` and the attribution system models.
  Applying a profile is how a workspace opts in to schema versioning. A
  workspace with no applied profiles has an unversioned schema, whatever its
  format version. `AppliedProfile` and `Migration` are ordinary records, so
  they do not by themselves need a versioned format (where they live is open
  question 1).
- **Schema revision.** The catalog keeps a counter that increases with every
  schema change, so clients that cache schema (such as `grm-mcp`) can tell
  when to reload it. A versioned workspace stores the counter. A version-0
  workspace cannot, because its layout is frozen, so the service reports a
  revision made of a value that is fresh each time the workspace is opened
  plus a counter held in memory, which is enough for clients to know when to
  reload.

### 3. Additive schema changes stay ordinary operations

These changes cannot make existing data invalid, so they remain ordinary
durable schema operations and need no migration:

- a new node model or relationship model;
- a new **optional** field on an existing model, through a new operation
  (for example `model.add_field <Model> <name>:<type>:optional`); and
- a new optional field on an existing relationship model.

They still require schema permission in the secured profile, are attributed
like any other write (ADR 0014), and increase the schema revision.

Everything else is breaking and is allowed only inside a migration: renaming a
model, relationship, or field; changing a field's type or a relationship's
endpoints; adding a required field; making an optional field required;
removing a model, relationship, or field; and changing an ID type.

### 4. A migration is a planned, checked, recorded run

A migration plan names its steps and what it expects. Running it has five
stages:

1. **Preflight.** A dry run that changes nothing. It reports, per step, how
   many entities are affected and every entity that would fail validation
   afterwards. A plan with failures does not run unless the plan itself says
   how to handle them (for example a default or a backfill rule).
2. **Backup.** The service writes a checkpoint copy before anything changes and
   records where it is. A migration without a successful backup does not run.
3. **Apply.** The steps run as one durable group, all or nothing. In the
   secured profile the service refuses other writes to the workspace while a
   migration applies.
4. **Verify.** The plan's declared postconditions are checked, including that
   every entity validates against the resulting schema.
5. **Record.** A `Migration` record is written in the workspace, and the run is
   attributed under ADR 0014 with the migration's name as its intent:

   ```text
   model.define Migration migrationId name:string:required kind:string:required status:string:required intent:string:required profileId:string:optional fromVersion:string:optional toVersion:string:optional stepCount:int:required preflightSummary:string:optional backupRef:string:optional startedAt:datetime:optional finishedAt:datetime:optional
   link.define PROFILE_APPLIED_BY AppliedProfile Migration profileAppliedById
   ```

   `status` is one of `planned`, `preflight-failed`, `applied`, `verified`,
   `failed`, or `rolled-back`.

**Rollback is restoring the backup.** There are no reverse migrations in this
first approach. Restoring discards every write made after the migration, so a
rollback is an owner decision, and it is itself recorded as a `Migration` with
status `rolled-back`. A failed apply needs no rollback, because the group did
not commit.

Running a migration is a separate permission from defining schema. An agent
that may add a model may not run a migration unless the permission table says
so.

### 5. Profiles ship with their migrations

A profile version that changes an earlier version ships with a migration plan
from that version. Purely additive versions can use a generated plan that
applies their new definitions and records the `AppliedProfile`. The profile
JSON gains a `migrations` section listing the plans by source version.

### 6. First worked case: the GRM project memory

Run in this order, each first on a restored copy of the workspace (as the Codex
certificates were tested), and on the live service only with the owner's
go-ahead:

| # | Kind | Migration |
| --- | --- | --- |
| 1 | Format | Add the version header to checkpoints and WAL segments (version 0 to 1). This is the project memory opting in. Deploying the version-1 runtime changes nothing on disk: it keeps writing version 0, with no header, until this migration runs. |
| 2 | Schema | Record `soml.profile.software-project-memory` 0.1.0 as applied. Preflight checks that the live schema matches the profile exactly; today it has the same 24 models and 49 relationships. |
| 3 | Schema | Add the attribution system models from ADR 0014. Additive. |
| 4 | Format and data | Add attribution pointers to stored entities and write the legacy baseline (ADR 0014), linking every existing node and edge. |
| 5 | Schema | Apply profile 0.2.0 (collaboration domain) once it is accepted. Additive. |

## Consequences

Positive:

- Schema and format changes become visible, checked, and reversible by
  restore, instead of being done by hand and explained afterwards.
- Every workspace can say what it is: format version, profiles and versions,
  schema revision, and its migration history.
- The attribution work in ADR 0014 gets a safe path onto live data, and its
  legacy baseline is a recorded migration rather than an unexplained backfill.
- Additive changes stay quick, so the common case does not pay for the safety
  of the rare one.

Negative:

- Version headers and the add-field operation touch the runtime, the
  persistence layer, the service, and every client that defines schema.
- Every runtime carries the version-0 reader and writer for good, as frozen
  legacy types, and the reader and writer for the previous versioned format
  until the next one ships. For version 0 the payload matches today's, but it
  must stay fixed while the live structures move on, so each change to stored
  structures also needs a version-0 conversion. The cost grows when a format
  change alters stored records, as worked-case step 4 does.
- Two kinds of workspace coexist: unversioned ones without the newer stored
  features, and versioned ones. Documentation and tools have to say which
  features need a versioned workspace.
- A versioned workspace that is several format versions behind has to be
  stepped up through each in-between runtime.
- One atomic group per migration limits migration size by memory and WAL
  size. Large workspaces may need chunked migrations later.
- Rollback by restore loses later writes, so migrations need a quiet window on
  shared workspaces.

## Non-goals

- Reverse (down) migrations.
- Zero-downtime or online migration of large workspaces.
- Coordinating migrations across several workspaces or services.
- Schema migration inside external backends such as Neo4j, whose schema memory
  lives outside the graph. This ADR covers GRM-owned workspaces.
- Changes to the interchange export format, which already has its own
  `version`.

## Open questions

1. Where do `Migration` and `AppliedProfile` records live: as read-only system
   models inside the workspace, so that the workspace carries its own history,
   or in a service-owned store with attribution records (ADR 0014, open
   question 1)? Keeping them in the workspace is preferred, because a
   workspace's history should travel with it.
2. How is a migration plan written: a SOML command script, a list of typed
   requests, or both?
3. ~~How long does a runtime keep reading old format versions?~~ Settled
   2026-12-23: version 0, today's unversioned format, is read and written by
   every runtime for good. Versioned formats keep a window of N and N−1, read
   and written, until format N+1 ships; an older versioned workspace is
   stepped up through the in-between runtimes. Dropping any format needs its
   own recorded deprecation decision and a release that warns first
   (section 2).
4. When must a migration be split into chunks, and what replaces
   all-or-nothing then?
5. ~~Should a format upgrade on open be allowed to run automatically in the
   anonymous-local profile, after a backup, to keep local development
   simple?~~ Settled 2026-12-23: versioning is opt-in for now (see question 7).
   Opening a workspace
   never changes its format by default, in any profile, and new workspaces
   are created at version 0 unless versioning is chosen. Anonymous-local
   allows an explicit, off-by-default `--upgrade-on-open` option that runs the
   normal recorded migration from N−1 to N, never from version 0; secured
   profiles refuse it (section 2).
6. Should the bincode checkpoint move to a self-describing or explicitly
   versioned encoding, so that adding a stored field stops being a breaking
   format change?
7. Should format upgrades later happen without the owner having to act? The
   leading option follows the pattern some distributed databases use for
   rolling upgrades (CockroachDB's upgrade finalisation, for example; to be
   checked before relying on it):
   1. **Binaries first.** A new runtime can read the new format but keeps
      writing the old one, so going back is still only a change of runtime.
   2. **Automatic finalisation.** Once the new runtime has run for an agreed
      period with no rollback, it runs the format migration on its own: the
      same plan, backup, and `Migration` record as a manual upgrade.
   3. **A pin to opt out.** An owner who wants to keep the way back sets a
      setting that holds the workspace at its current format, and
      finalisation waits.

   To be decided once the GRM project memory has run on version 1. The same
   decision covers whether new workspaces should then default to the newest
   format.
