# Workspace Storage Format Versions

Status: Current implementation note

Date: 2026-12-23

This note describes how local workspace files are versioned today, how a
workspace opts in to a versioned format, and what the format migration runner
does. It follows [ADR 0015](adr/0015-version-workspaces-and-record-migrations.md)
(sections 2 and 4) and covers its first step only: the version header and the
0-to-1 format migration. Schema versioning (`AppliedProfile` records), the schema
revision counter, the add-field operation, migration plan files, online
migration and automatic upgrades are not implemented.

## Versions

| Version | What it is | Who writes it |
| --- | --- | --- |
| 0 | Today's headerless layout: the checkpoint is the graph store and schema catalog, the append log is JSON lines. | Every runtime, for good. The default for new workspaces. |
| 1 | A header in front of the same, unchanged version-0 storage layout. | Only the format migration, or creation that asks for it and runs the migration. |

Versioning is opt-in. A workspace that never opts in stays at version 0, keeps
working exactly as before, and gets no warning.

Every runtime reads and writes both versions, and a workspace keeps its version:
opening a workspace rewrites its checkpoint in the version it already has, and
saving a session writes the version it was loaded in. Only the migration moves a
workspace from version 0 to version 1.

### The version-1 header

Each header is built so that a runtime that predates it fails to read the file
instead of misreading it and writing it back as version 0:

- **Binary checkpoint:** an 8-byte magic value `GRM-FMT\x89`, a little-endian
  `u32` format version, a little-endian `u32` header length (at most 64 KiB), a
  JSON header `{runtimeVersion, build, migration}`, then the version-0 bincode
  payload.
- **JSON checkpoint:** `{"grmFormat": {header}, "workspace": {"graph": …,
  "catalog": …}}`.
- **Append log:** the first line is `{"grmFormat": {header}}`, written together
  with the first record.

`migration` names the migration that moved the workspace to version 1.
`runtimeVersion` is the crate version, and `build` is the `GRM_BUILD_REVISION`
the binary was built with (`sha-<short sha>` for published images) or `dev`.

A log must match its checkpoint: same version and same migration id. A file in a
version this runtime does not read is refused, naming the file and its version,
and the `.bak` copy is not tried. Runtimes from before version 1 refuse a
version-1 file with their generic "failed to deserialize" error.

## Files beside a workspace

For a workspace file `<file>` (for example `<workspace-ref>.bin`):

| File | Purpose |
| --- | --- |
| `<file>` | Checkpoint. |
| `<file>.bak` | Backup checkpoint, the same bytes as the checkpoint. |
| `<file>.log` | Append log. |
| `<file>.lock` | Advisory workspace lock file. Holds no data; see below. |
| `<file>.migrations.jsonl` | Format migration log, one JSON line per event. |
| `<file>.format-backups/<migration id>/` | The backup each migration took. |

The service's "workspace already exists" check counts the migration log as well
as the checkpoint, `.bak` and `.log`. A leftover lock file on its own means
nothing.

## The format migration (0 to 1)

The runner lives in the runtime library (`grm_rs::upgrade_storage_format`) and
has exactly one built-in plan, `storage-format-0-to-1`. Version 1 carries the
version-0 storage layout over unchanged; the SOML models and the data are
carried over untouched as data. A run holds the workspace lock throughout and
has five stages:

1. **Preflight.** The checkpoint is version 0 and loads from the primary file,
   not the `.bak`. An already-version-1 workspace, a missing checkpoint, or one
   that only loads from its `.bak` is refused here, and nothing is written.
   Nodes, edges, node models and edge models are counted.
2. **Backup.** The checkpoint, `.bak` and `.log` are copied into
   `<file>.format-backups/<migration id>/` and synced. The copy is then loaded
   and must hold exactly the same data. There is always a backup, even of an
   empty workspace. If the backup fails, the run stops and the workspace files
   are unchanged.
3. **Apply.** First the ordinary version-0 checkpoint folds the append log into
   the checkpoint and clears the log. Then version 1 is written over the
   checkpoint and the `.bak`, with no log.
4. **Verify.** The workspace is read again from disk. The checkpoint and the
   `.bak` must both be version 1 with this migration's id, no log may be left,
   and the data must match the preflight exactly.
5. **Record.** The migration log gets a `started` line after the backup and
   before apply, and a final `verified` or `failed` line.

### Crash safety

The apply order means every crash point leaves a workspace that opens with the
same data, without restoring the backup:

- before or during the version-0 checkpoint: a version-0 workspace, possibly
  with the old log beside the folded checkpoint, which replays over it to the
  same state;
- after the version-0 checkpoint: a version-0 workspace with no log;
- between the version-1 checkpoint and its `.bak`: a version-1 checkpoint with
  a version-0 `.bak` holding the same data, and no log;
- after the version-1 write: a version-1 workspace that was not verified or
  recorded as finished.

A run that stopped part way leaves a `started` line with no final line. The next
run reports it: the upgrade command prints a warning, and a preflight refusal
names it.

### Migration log records

Each line is a JSON object whose fields follow the ADR 0015 `Migration` model,
so that the record can move into the workspace once ADR 0015 open question 1 is
settled:

`migrationId`, `name` (`storage-format-0-to-1`), `kind` (`format`), `status`
(`started`, `verified` or `failed`), `fromVersion` (`"0"`), `toVersion`
(`"1"`), `operator`, `operatorSource`, `operatorIssuer` (mTLS only),
`runtimeVersion`, `build`, `backupRef` (the backup folder, relative to the
workspace's folder), `counts` (`nodes`, `edges`, `nodeModels`, `edgeModels`),
`startedAt`, `finishedAt` (final line only) and `error` (failed runs only).

### The operator and its source

| Where the run comes from | `operator` | `operatorSource` |
| --- | --- | --- |
| Secured service, creating at version 1 | Subject of the authenticated mTLS principal (issuer in `operatorIssuer`) | `mtls-certificate` |
| Service request without a principal, with an `x-grm-actor-id` header | The asserted actor | `claimed` |
| Service request with neither | `anonymous` | `unauthenticated` |
| Offline upgrade command, local CLI, Python or MCP creation | The `--operator` / `operator` value | `claimed` |

A claimed name is never recorded as verified.

### Rollback

Rollback is restoring the backup folder's files over the workspace while nothing
has it open. It discards every write made since the migration. Runtimes that
predate version 1 can open the restored version-0 files again.

## Upgrading an existing workspace

The offline command runs against a workspace that no service or session has
open:

```text
grm workspace upgrade-format --bin|--json <path> --operator <name>
```

It refuses to run while another process holds the workspace lock, so stop the
service first. The `grm` CLI is not part of the service image; for a Docker
deployment, run the published `lauriebart/grm-cli` image, at the same tag as
the service, against the stopped volume. Try it on a restored copy before the live
workspace.

## Creating a workspace at version 1

Every surface maps onto one runtime entry point,
`Autocommit::create_with_options` (`Workspace::create_local` for a new, empty
workspace), with `WorkspaceCreateOptions { format_version, operator }`. Creating
at version 1 creates the workspace at version 0 and then runs the same recorded
0-to-1 migration, backup and record included, before the workspace is used.
Version 0 is the default and is byte-for-byte the workspace created without
options. Any version other than 0 and 1 is refused.

| Surface | Option |
| --- | --- |
| gRPC service | `WorkspaceCreateRequest.format_version` (proto3 default 0). Version 1 needs local autocommit mode and is refused for in-memory workspaces. The service runs the migration in-process before the workspace is served. Workspace create permission is enough. |
| CLI, service mode | `GRM_SERVICE_WORKSPACE_FORMAT_VERSION=1` with `GRM_SERVICE_WORKSPACE_MODE=create` |
| CLI, local session | `session.autocommit --json|--bin <path> --format-version 1 --operator <name>` |
| Python | `Session(autocommit=True, autocommit_path=..., format_version=1, operator=...)`, `ServiceSession(mode="create", format_version=1)` |
| MCP, local | `--autocommit-json|--autocommit-bin <path> --format-version 1 --operator <name>` |
| MCP, service mode | `GRM_SERVICE_WORKSPACE_FORMAT_VERSION=1` with `GRM_SERVICE_WORKSPACE_MODE=create` |

Open modes refuse a format version (service clients), or require that the
existing workspace already has it (Python and MCP local, which open a file that
exists instead of creating it). Opening never changes a workspace's format.

If the migration fails during creation, the create fails and a version-0
workspace may be left at the path.

## The workspace lock

Every autocommit session (runtime `Workspace` and `Autocommit`, the service, the
interactive CLI, MCP local mode and the embedded Python `Session`) holds an
exclusive advisory lock on `<file>.lock` for as long as it has the workspace
open. The format migration takes the same lock. A second autocommit session or
a migration on a workspace that is in use is refused with "workspace in use"
(`FAILED_PRECONDITION` over gRPC). Two sessions in the same process conflict as
well. Read-only loads, such as `session.load` or `Workspace::load`, take no lock.

The lock is on a dedicated file because every save replaces the checkpoint by an
atomic rename, and a lock on a file that has been renamed over guards nothing.
It is the operating system's whole-file lock (`flock` on Unix, `LockFileEx` on
Windows), which is released when the process ends, so a crashed session leaves
no stale lock. It is advisory: it keeps out other GRM runtimes, not other
programs, and it is not a lease or a multi-writer protocol.

On a file system that does not support file locks, autocommit runs without the
lock, as before; the format migration, and creation at version 1, refuse to run
there. "Does not support file locks" means the lock attempt failed with an
unsupported-operation error (`ENOSYS`, `EOPNOTSUPP` or `ENOTSUP`), with
`ENOLCK` (NFS without a lock daemon), or on Windows with `ERROR_NOT_SUPPORTED`
or `ERROR_CALL_NOT_IMPLEMENTED`. Any other lock error, `EINVAL` included, is
treated as a real failure and autocommit refuses the workspace.

Running unlocked is never silent. `Autocommit::running_unlocked` and
`Workspace::running_unlocked` give the reason, and each surface shows one
warning line, "warning: autocommit on '<path>' runs without the workspace
lock, ...", when it opens or creates the workspace:

| Surface | Where the warning appears |
| --- | --- |
| gRPC service (`grm-local-workspace-server`) | stderr, as `workspace '<id>': warning: ...`, on each create or open |
| CLI, local session | the session's output, like its other warnings, when autocommit is enabled; `session.autocommit status` repeats it |
| MCP, local | stderr, as `grm-mcp: warning: ...`, at startup |
| Python `Session` | a Python `RuntimeWarning` from the constructor |

The runtime also passes the same line to `log::warn!` for programs that install
a logger.

## Saving over a newer-format workspace

A plain save (`session.save`, Python `save_json`/`save_binary`, MCP `grm_save`,
`SessionState::save_workspace`, `Workspace::save`) never moves a workspace back
to an older format. Before it writes, it reads the header of the file at the
target path, and if that header declares a newer storage format version than
the session's, the save is refused with a storage format error that names the
file and both versions, and nothing is written. Saving to a new path, over a
file in the same or an older format, or over a file with no header this runtime
recognizes behaves as before. Plain saves take no workspace lock.

## What the tests cover

- `tests/runtime_storage_format.rs`: version-0 bytes are unchanged against
  fixtures written before format versions existed, version 1 round-trips, and
  unknown versions and mismatched logs are refused.
- `tests/runtime_format_migration.rs`: upgrade with a non-empty log, the backup
  of an empty workspace, a failed backup leaving the workspace bytes unchanged,
  preflight refusals, the migration log lines, an unfinished run being reported,
  each crash point of apply, writes after the upgrade, the lock (including a
  file system without locks, simulated), and creation at versions 0, 1 and 2,
  including a CLI create that fails after the version-1 write.
- `tests/runtime_storage_format.rs` also covers a plain save refused over a
  newer-format workspace, and allowed over the same or an older format, a new
  path, or a file without a header.
- Surface tests: the gRPC service (`grm-service-api/tests/proto_contract.rs`,
  `security_workspace.rs`), the CLI (`grm-cli/tests/cli_workspace_format.rs`),
  MCP (`grm-mcp/tests/stdio.rs`) and Python (`tests/python_bindings_smoke.py`,
  `tests/python_service_smoke.py`).

Crash points are simulated by stopping the runner at each step, or by rebuilding
the files a crash would leave; there is no power-loss or kill-based fault
injection yet.
