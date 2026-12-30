use thiserror::Error;

#[derive(Debug, Error)]
pub enum GrmError {
    /// Backend-specific failure that does not fit a narrower portable category,
    /// such as an adapter error, driver failure, or unsupported native query
    /// path that predates `NotSupported`.
    #[error("backend error: {0}")]
    Backend(String),

    /// The library could not map between typed/runtime data and kernel rows,
    /// values, schemas, or query shapes.
    #[error("mapping error: {0}")]
    Mapping(String),

    /// Requested entity was not found when the caller expected one.
    #[error("not found")]
    NotFound,

    /// A user-visible invariant or schema/data constraint was violated.
    #[error("constraint violation: {0}")]
    Constraint(String),

    /// A request was refused because carrying it out would exceed a
    /// configured bound on the work one request may do. The message names
    /// the bound, its value and how to make the request smaller. Nothing was
    /// changed and no partial result is returned.
    #[error("limit exceeded: {0}")]
    LimitExceeded(String),

    /// A transaction wrapper was used after it had already been consumed.
    #[error("tx already committed/rolled back")]
    TransactionClosed,

    /// The backend or surface intentionally does not implement this operation.
    #[error("operation not supported by backend: {0}")]
    NotSupported(&'static str),

    /// Persistence refused to save because the target or format is invalid.
    #[error("cannot save to file: {0}")]
    SaveAborted(&'static str),

    /// Persistence refused to load because the source or format is invalid.
    #[error("cannot load from file: {0}")]
    LoadAborted(&'static str),

    /// Persistence refused a file because of its storage format version: a
    /// version this runtime does not read, an append log whose format does not
    /// match its checkpoint, or a newer-format file loaded into an older-format
    /// workspace. Unlike a damaged file, the backup copy is not tried.
    #[error("cannot load from file: {0}")]
    StorageFormat(String),

    /// The local workspace is in use: another autocommit session or format
    /// migration holds its advisory lock file.
    #[error("workspace in use: {0}")]
    WorkspaceInUse(String),

    /// A storage format migration was refused or did not complete. The message
    /// says which stage stopped it and what state the workspace is in.
    #[error("storage format migration: {0}")]
    FormatMigration(String),
}

pub type Result<T> = std::result::Result<T, GrmError>;
