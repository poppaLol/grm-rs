//! On-disk storage formats of a workspace: checkpoints (JSON and binary) and the
//! append log (WAL).
//!
//! See ADR 0015, section 2. Format version 0 is today's headerless layout and is
//! supported for good. Format version 1 adds a header in front of the same,
//! frozen, version-0 layout ("same storage layout, new header"). Every runtime
//! reads and writes both, and a workspace keeps the format it was loaded in.
//!
//! # Headers
//!
//! Each header is built so that a runtime that predates it fails to read the file
//! instead of misreading it:
//!
//! - **Binary checkpoint:** [`BINARY_MAGIC`] (8 bytes), a little-endian `u32`
//!   format version, a little-endian `u32` header length (at most
//!   [`MAX_BINARY_HEADER_LEN`]), that many bytes of JSON header, then the
//!   version-0 bincode payload. The last magic byte is at least `0x80`, so read as
//!   the first field of a version-0 file (`next_node_id`, a little-endian `i64`)
//!   the magic would be negative, which a version-0 file never holds.
//! - **JSON checkpoint:** `{"grmFormat": {header}, "workspace": {"graph": …,
//!   "catalog": …}}`. The payload is nested so that an older runtime finds no
//!   `graph` field and refuses the file rather than reading it and writing it back
//!   as version 0.
//! - **Append log:** the first line is `{"grmFormat": {header}}`, written together
//!   with the first record when a version-1 log is created.
//!
//! A file in a format version this runtime does not know is refused outright,
//! naming the file, its version and the versions this runtime reads. The `.bak`
//! copy is not tried: it holds the same bytes.
//!
//! # Changing the stored types
//!
//! The types written to disk are the frozen copies in [`v0`], not the live
//! runtime types. Converting a live value to `v0` matches exhaustively, so a new
//! live field or enum variant does not compile until its storage is decided.
//!
//! Once the live types and `v0` diverge, some live values cannot be stored in
//! version 0 (a new value type, for example). Such a value **must be refused when
//! the operation that introduces it is accepted** (a schema define or a node or
//! edge upsert on a workspace whose format cannot store it), never when a
//! checkpoint or log record is written. By then the change is in memory and may
//! already be in the append log, and a workspace that cannot checkpoint what it
//! holds is stuck. Today the live types and `v0` are identical, so every
//! conversion is infallible and nothing needs refusing.

pub(crate) mod v0;

use bincode::Options;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use crate::backend::GraphStore;
use crate::{GrmError, Result, SessionModelCatalog};

/// The storage format of a workspace's files.
///
/// A session remembers the format it was loaded in (version 0 for a new session)
/// and every save writes that format again. Only an explicit migration changes
/// it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum StorageFormat {
    /// Format version 0: today's headerless layout.
    #[default]
    V0,
    /// Format version 1: a header in front of the version-0 layout.
    V1 {
        /// The migration that moved the workspace to this format, if any.
        migration: Option<String>,
    },
}

impl StorageFormat {
    /// The format version number: 0 or 1.
    pub fn version(&self) -> u32 {
        match self {
            Self::V0 => 0,
            Self::V1 { .. } => 1,
        }
    }
}

/// The format versions this runtime reads and writes, for error messages.
pub(crate) const SUPPORTED_VERSIONS: &str = "0 (no header) and 1";

/// The first 8 bytes of a binary checkpoint that has a header.
pub(crate) const BINARY_MAGIC: [u8; 8] = *b"GRM-FMT\x89";

/// The largest binary JSON header accepted.
pub(crate) const MAX_BINARY_HEADER_LEN: u32 = 64 * 1024;

const BINARY_PREFIX_LEN: usize = BINARY_MAGIC.len() + 8;

/// The runtime version written into headers.
pub(crate) const RUNTIME_VERSION: &str = env!("CARGO_PKG_VERSION");

/// The build revision written into headers: `GRM_BUILD_REVISION` at compile
/// time, such as `sha-ab144de`, or `dev` when it is unset or empty.
pub(crate) const BUILD_REVISION: &str = match option_env!("GRM_BUILD_REVISION") {
    Some(revision) if !revision.is_empty() => revision,
    _ => "dev",
};

/// Largest binary checkpoint accepted, header included.
pub(crate) const MAX_BINARY_CHECKPOINT_BYTES: u64 = 128 * 1024 * 1024;

/// Why a checkpoint could not be decoded.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DecodeError {
    /// The file declares a format version this runtime does not read. It must be
    /// refused outright, without trying the backup.
    UnsupportedVersion(u32),
    /// The file is damaged or truncated, like any unreadable file before
    /// headers existed. The loader may try the backup.
    Corrupt,
}

/// The error for a file in a format version this runtime does not read.
pub(crate) fn unsupported_version_error(path: &std::path::Path, version: u32) -> GrmError {
    GrmError::StorageFormat(format!(
        "'{}' is in storage format version {version}, which this runtime does not read \
         (it reads format versions {SUPPORTED_VERSIONS}); open it with a newer GRM runtime. \
         The backup copy was not tried",
        path.display()
    ))
}

/// The JSON header of a binary checkpoint, after the version.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BinaryHeader {
    runtime_version: String,
    build: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    migration: Option<String>,
}

/// The `grmFormat` header of a JSON checkpoint or append log.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JsonHeader {
    version: u32,
    runtime_version: String,
    build: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    migration: Option<String>,
}

#[derive(Deserialize)]
struct VersionProbe {
    version: u32,
}

fn writer_header(format: &StorageFormat) -> Option<JsonHeader> {
    match format {
        StorageFormat::V0 => None,
        StorageFormat::V1 { migration } => Some(JsonHeader {
            version: 1,
            runtime_version: RUNTIME_VERSION.to_string(),
            build: BUILD_REVISION.to_string(),
            migration: migration.clone(),
        }),
    }
}

/// Read a `grmFormat` header: its version first, so that an unknown version is
/// reported as such whatever else the header holds.
fn read_json_header(raw: &RawValue) -> std::result::Result<StorageFormat, DecodeError> {
    let probe: VersionProbe = serde_json::from_str(raw.get()).map_err(|_| DecodeError::Corrupt)?;
    if probe.version != 1 {
        return Err(DecodeError::UnsupportedVersion(probe.version));
    }
    let header: JsonHeader = serde_json::from_str(raw.get()).map_err(|_| DecodeError::Corrupt)?;
    Ok(StorageFormat::V1 {
        migration: header.migration,
    })
}

/// How many leading bytes of a checkpoint [`declared_format_version`] needs: a
/// binary header's version, or a JSON checkpoint's `grmFormat` object, which
/// this runtime writes first and keeps small.
pub(crate) const FORMAT_PROBE_LEN: u64 = 64 * 1024;

/// The storage format version the first bytes of a checkpoint declare in a
/// header, read from the header alone: `None` when they start with no header
/// this runtime recognizes, as a version-0 checkpoint does.
///
/// It reads either checkpoint kind, whichever the bytes are, so that it also
/// sees a binary workspace about to be overwritten by a JSON save. It is only a
/// probe: it does not check the rest of the file, and a damaged or foreign file
/// reads as `None`.
pub(crate) fn declared_format_version(prefix: &[u8]) -> Option<u32> {
    if has_binary_magic(prefix) {
        let version = prefix.get(BINARY_MAGIC.len()..BINARY_MAGIC.len() + 4)?;
        return Some(u32::from_le_bytes(version.try_into().expect("4 bytes")));
    }
    // The prefix may end inside a character; the header comes well before that.
    let text = match std::str::from_utf8(prefix) {
        Ok(text) => text,
        Err(err) => std::str::from_utf8(&prefix[..err.valid_up_to()]).expect("valid prefix"),
    };
    let header = text
        .trim_start()
        .strip_prefix('{')?
        .trim_start()
        .strip_prefix("\"grmFormat\"")?
        .trim_start()
        .strip_prefix(':')?;
    // The first value is the header object; what follows it does not matter.
    let probe = serde_json::Deserializer::from_str(header)
        .into_iter::<VersionProbe>()
        .next()?
        .ok()?;
    Some(probe.version)
}

// ---------------------------------------------------------------------------
// Binary checkpoints.

/// Whether `bytes` start with the binary header magic. Anything else is read as
/// a headerless version-0 checkpoint, exactly as before headers existed.
pub(crate) fn has_binary_magic(bytes: &[u8]) -> bool {
    bytes.starts_with(&BINARY_MAGIC)
}

fn bincode_options() -> impl Options {
    bincode::options()
        .with_fixint_encoding()
        .with_limit(MAX_BINARY_CHECKPOINT_BYTES)
}

/// Serialize a binary checkpoint of `store` and `catalog` in `format`.
pub(crate) fn encode_binary_checkpoint(
    format: &StorageFormat,
    store: &GraphStore,
    catalog: &SessionModelCatalog,
) -> Result<Vec<u8>> {
    let failed = |_| GrmError::SaveAborted("failed to serialize session as binary");
    let payload = v0::BinarySessionRef::new(store, catalog);
    let Some(header) = writer_header(format) else {
        // The configuration of `bincode::serialize`, which version 0 has always
        // been written with, without its separate pass to size the buffer.
        let mut bytes = Vec::new();
        bincode::serialize_into(&mut bytes, &payload).map_err(failed)?;
        return Ok(bytes);
    };
    let header = serde_json::to_vec(&BinaryHeader {
        runtime_version: header.runtime_version,
        build: header.build,
        migration: header.migration,
    })
    .map_err(|_| GrmError::SaveAborted("failed to serialize storage format header"))?;
    let header_len = u32::try_from(header.len())
        .ok()
        .filter(|len| *len <= MAX_BINARY_HEADER_LEN)
        .ok_or(GrmError::SaveAborted("storage format header is too large"))?;
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&BINARY_MAGIC);
    bytes.extend_from_slice(&format.version().to_le_bytes());
    bytes.extend_from_slice(&header_len.to_le_bytes());
    bytes.extend_from_slice(&header);
    bincode::serialize_into(&mut bytes, &payload).map_err(failed)?;
    Ok(bytes)
}

/// Decode a binary checkpoint: its format and its version-0 payload.
pub(crate) fn decode_binary_checkpoint(
    bytes: &[u8],
) -> std::result::Result<(StorageFormat, v0::BinarySession), DecodeError> {
    if !has_binary_magic(bytes) {
        let session = deserialize_binary_payload(bytes)?;
        return Ok((StorageFormat::V0, session));
    }
    let word = |at: usize| {
        bytes
            .get(at..at + 4)
            .map(|word| u32::from_le_bytes(word.try_into().expect("4 bytes")))
            .ok_or(DecodeError::Corrupt)
    };
    let version = word(BINARY_MAGIC.len())?;
    if version != 1 {
        return Err(DecodeError::UnsupportedVersion(version));
    }
    let header_len = word(BINARY_MAGIC.len() + 4)?;
    if header_len > MAX_BINARY_HEADER_LEN {
        return Err(DecodeError::Corrupt);
    }
    let payload_start = BINARY_PREFIX_LEN + header_len as usize;
    let header = bytes
        .get(BINARY_PREFIX_LEN..payload_start)
        .ok_or(DecodeError::Corrupt)?;
    let header: BinaryHeader = serde_json::from_slice(header).map_err(|_| DecodeError::Corrupt)?;
    let session = deserialize_binary_payload(&bytes[payload_start..])?;
    Ok((
        StorageFormat::V1 {
            migration: header.migration,
        },
        session,
    ))
}

fn deserialize_binary_payload(bytes: &[u8]) -> std::result::Result<v0::BinarySession, DecodeError> {
    bincode_options()
        .deserialize(bytes)
        .map_err(|_| DecodeError::Corrupt)
}

// ---------------------------------------------------------------------------
// JSON checkpoints.

#[derive(Serialize)]
struct JsonCheckpointRef<'a> {
    #[serde(rename = "grmFormat")]
    grm_format: JsonHeader,
    workspace: v0::SessionRef<'a>,
}

/// Serialize a JSON checkpoint of `store` and `catalog` in `format`.
pub(crate) fn encode_json_checkpoint(
    format: &StorageFormat,
    store: &GraphStore,
    catalog: &SessionModelCatalog,
) -> Result<String> {
    let workspace = v0::SessionRef::new(store, catalog);
    let json = match writer_header(format) {
        None => serde_json::to_string_pretty(&workspace),
        Some(grm_format) => serde_json::to_string_pretty(&JsonCheckpointRef {
            grm_format,
            workspace,
        }),
    };
    json.map_err(|_| GrmError::SaveAborted("failed to serialize session as JSON"))
}

/// A JSON checkpoint of either version, read in one pass when it is version 0.
#[derive(Deserialize)]
struct JsonCheckpointFile<'a> {
    #[serde(rename = "grmFormat", borrow, default)]
    grm_format: Option<&'a RawValue>,
    #[serde(borrow, default)]
    workspace: Option<&'a RawValue>,
    #[serde(default)]
    graph: Option<v0::Graph>,
    #[serde(default)]
    catalog: Option<v0::Catalog>,
}

/// Only the header of a JSON checkpoint, for a file whose payload did not parse.
#[derive(Deserialize)]
struct JsonHeaderProbe<'a> {
    #[serde(rename = "grmFormat", borrow, default)]
    grm_format: Option<&'a RawValue>,
}

/// Decode a JSON checkpoint: its format and its version-0 payload.
pub(crate) fn decode_json_checkpoint(
    json: &str,
) -> std::result::Result<(StorageFormat, v0::Session), DecodeError> {
    let file = match serde_json::from_str::<JsonCheckpointFile>(json) {
        Ok(file) => file,
        Err(_) => {
            // A newer format may lay out its payload differently; its header still
            // says which version it is.
            if let Ok(JsonHeaderProbe {
                grm_format: Some(raw),
            }) = serde_json::from_str(json)
            {
                read_json_header(raw)?;
            }
            return Err(DecodeError::Corrupt);
        }
    };
    match file.grm_format {
        None => match (file.graph, file.catalog) {
            (Some(graph), Some(catalog)) => {
                Ok((StorageFormat::V0, v0::Session::from_parts(graph, catalog)))
            }
            _ => Err(DecodeError::Corrupt),
        },
        Some(raw) => {
            let format = read_json_header(raw)?;
            if file.graph.is_some() || file.catalog.is_some() {
                return Err(DecodeError::Corrupt);
            }
            let workspace = file.workspace.ok_or(DecodeError::Corrupt)?;
            let session =
                serde_json::from_str(workspace.get()).map_err(|_| DecodeError::Corrupt)?;
            Ok((format, session))
        }
    }
}

// ---------------------------------------------------------------------------
// Append logs.

#[derive(Serialize)]
struct WalHeaderRef<'a> {
    #[serde(rename = "grmFormat")]
    grm_format: &'a JsonHeader,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WalHeaderLine<'a> {
    #[serde(rename = "grmFormat", borrow)]
    grm_format: &'a RawValue,
}

/// The header line, newline included, that starts a new append log in `format`,
/// or `None` for version 0, whose logs have no header.
pub(crate) fn wal_header_line(format: &StorageFormat) -> Result<Option<Vec<u8>>> {
    let Some(header) = writer_header(format) else {
        return Ok(None);
    };
    let mut line = serde_json::to_vec(&WalHeaderRef {
        grm_format: &header,
    })
    .map_err(|_| GrmError::SaveAborted("failed to serialize storage format header"))?;
    line.push(b'\n');
    Ok(Some(line))
}

/// What the first complete line of an append log is.
pub(crate) enum WalFirstLine {
    /// A record: the log has no header.
    Record,
    /// A header for this format.
    Header(StorageFormat),
}

/// Classify the first complete line of an append log.
pub(crate) fn read_wal_first_line(line: &[u8]) -> std::result::Result<WalFirstLine, DecodeError> {
    match serde_json::from_slice::<WalHeaderLine>(line) {
        Ok(header) => read_json_header(header.grm_format).map(WalFirstLine::Header),
        Err(_) => Ok(WalFirstLine::Record),
    }
}

/// Serialize one append log record, without its newline.
pub(crate) fn encode_wal_record(op: &crate::DurableOperation) -> serde_json::Result<Vec<u8>> {
    serde_json::to_vec(&v0::OperationRef::from(op))
}

/// Parse one append log record.
pub(crate) fn decode_wal_record(line: &[u8]) -> serde_json::Result<crate::DurableOperation> {
    serde_json::from_slice::<v0::Operation>(line).map(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_magic_cannot_be_a_version_0_checkpoint() {
        // A version-0 checkpoint starts with `next_node_id`, a little-endian i64
        // that is never negative. Read that way, the magic is negative.
        assert!(i64::from_le_bytes(BINARY_MAGIC) < 0);
        assert!(BINARY_MAGIC[7] >= 0x80);

        assert!(has_binary_magic(&BINARY_MAGIC));
        let mut with_more = BINARY_MAGIC.to_vec();
        with_more.extend_from_slice(&[1, 0, 0, 0]);
        assert!(has_binary_magic(&with_more));

        assert!(!has_binary_magic(&BINARY_MAGIC[..7]));
        assert!(!has_binary_magic(&1i64.to_le_bytes()));
        assert!(!has_binary_magic(&i64::MAX.to_le_bytes()));
        assert!(!has_binary_magic(&[]));
        let mut almost = BINARY_MAGIC;
        almost[7] = 0x88;
        assert!(!has_binary_magic(&almost));
    }

    fn checkpoint(format: &StorageFormat, json: bool) -> Vec<u8> {
        let store = GraphStore::default();
        let catalog = SessionModelCatalog::default();
        if json {
            encode_json_checkpoint(format, &store, &catalog)
                .unwrap()
                .into_bytes()
        } else {
            encode_binary_checkpoint(format, &store, &catalog).unwrap()
        }
    }

    #[test]
    fn declared_format_version_reads_the_header_alone() {
        let v1 = StorageFormat::V1 {
            migration: Some("m".into()),
        };
        for json in [true, false] {
            assert_eq!(
                declared_format_version(&checkpoint(&StorageFormat::V0, json)),
                None
            );
            let bytes = checkpoint(&v1, json);
            assert_eq!(declared_format_version(&bytes), Some(1));
            // The header is enough: the payload is not read.
            let header_end = if json {
                bytes.iter().position(|b| *b == b'}').unwrap() + 1
            } else {
                BINARY_PREFIX_LEN
            };
            assert_eq!(declared_format_version(&bytes[..header_end]), Some(1));
        }
    }

    #[test]
    fn declared_format_version_reports_newer_versions_and_ignores_the_rest() {
        let mut binary = BINARY_MAGIC.to_vec();
        binary.extend_from_slice(&7u32.to_le_bytes());
        assert_eq!(declared_format_version(&binary), Some(7));
        assert_eq!(declared_format_version(&BINARY_MAGIC), None);
        assert_eq!(
            declared_format_version(
                b"{ \"grmFormat\" : {\"version\": 2, \"later\": true}, \"x\": ["
            ),
            Some(2)
        );
        // A header that is cut off, or not first, or not a header.
        assert_eq!(declared_format_version(b"{\"grmFormat\": {\"vers"), None);
        assert_eq!(
            declared_format_version(b"{\"graph\": {}, \"grmFormat\": {\"version\": 1}}"),
            None
        );
        assert_eq!(declared_format_version(b"{\"grmFormat\": 1}"), None);
        assert_eq!(declared_format_version(b""), None);
        assert_eq!(declared_format_version(&[0xff, 0xfe, 0x00]), None);
    }
}
