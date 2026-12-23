# Storage format version 0 fixtures

Workspace files written by the GRM runtime before storage format versions
existed (ADR 0015, section 2), used by `tests/runtime_storage_format.rs` to show
that the current runtime still reads and writes format version 0 byte for byte.

They were generated from commit `a4b1b79` (`docs(adr-0015): keep opt-in as the
starting point and open Q7 on automatic upgrades`), the last commit on `main`
before format versions, by the program in `generator/`:

```sh
git worktree add /tmp/grm-a4b1b79 a4b1b79 --detach
mkdir /tmp/grm-a4b1b79/examples/storage_v0_fixtures
cp tests/fixtures/storage-format-v0/generator/*.rs /tmp/grm-a4b1b79/examples/storage_v0_fixtures/
(cd /tmp/grm-a4b1b79 && cargo run --example storage_v0_fixtures -- "$PWD/tests/fixtures/storage-format-v0")
git worktree remove --force /tmp/grm-a4b1b79
```

Run the commands from the repository root. Regenerating against any later commit
defeats the purpose: these files are what the old runtime wrote.

`generator/scenario.rs` holds the data. The test file compiles it too, to replay
the same operations on the current runtime. `generator/main.rs` is only compiled
by the command above.

## Files

Each fixture exists as `.json` (JSON checkpoint) and `.bin` (binary checkpoint).
`<name>.after-open.<ext>` is the checkpoint the old runtime wrote after opening
`<name>.<ext>` with `Workspace::open_autocommit`, which replays the log and
checkpoints straight away. Its `.bak` was identical and its log was removed.

| Fixture | What it is |
| --- | --- |
| `empty` | A new workspace, as `Workspace::enable_autocommit` creates it. |
| `populated` | Every operation of the scenario folded into the checkpoint, no log. |
| `with-log` | The schema in the checkpoint, the data in `with-log.<ext>.log`. |
| `torn-log` | `with-log`, with half a record after the last complete one in its log. |
| `all-operations.log` | The log bytes for the whole scenario, appended to an empty workspace one operation at a time. The same for both checkpoint formats. |

The scenario covers every `RuntimeValueType`, both `RuntimeSchemaOrigin` values,
both `BackendIdType` values, a batch, updates and deletes.
