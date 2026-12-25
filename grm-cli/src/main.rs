use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, BufRead, BufReader, IsTerminal, Write};
use std::path::PathBuf;

use grm_rs::runtime::{
    KeyValueArg, SessionCommand, ensure_binding_available, parse_command_line, parse_int_id,
    parse_link_define_args, parse_model_define_args, reject_introspection_format_terms,
    resolve_binding_or_id, typed_value_payload, unknown_link_error, unknown_model_error,
    write_link_show, write_model_show,
};
use grm_rs::{
    CliSession, EdgeCreateRequest, EdgeDeleteRequest, EdgeFindRequest, EdgeUpdateRequest,
    ExplainRequest, NodeCreateRequest, NodeDeleteRequest, NodeFindRequest, NodeUpdateRequest,
    ProfileRequest, PropertyPredicate, QueryRequest, QueryTerm, RuntimeField, RuntimeNodeModel,
    RuntimeRelModel, RuntimeSchemaListResponse, StoredNode, StoredRel, TraversalDirection,
};
use grm_service_api::{
    DurabilityFormat, GrpcClientTlsOptions, GrpcWorkspaceClient, GrpcWorkspaceClientError,
    GrpcWorkspaceMode, proto,
};
use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StartupLoadFormat {
    Json,
    Binary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StartupAutocommit {
    Default,
    On,
    Off,
}

#[derive(Debug, PartialEq, Eq)]
enum SessionStartup {
    Fresh,
    Script {
        path: PathBuf,
    },
    Load {
        format: StartupLoadFormat,
        path: PathBuf,
        autocommit: StartupAutocommit,
    },
}

fn should_enable_color() -> bool {
    io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none()
}

#[tokio::main]
async fn main() {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("session") => {
            let startup = match parse_session_startup(args.collect()) {
                Ok(startup) => startup,
                Err(message) => {
                    eprintln!("{message}");
                    eprintln!("{}", session_usage());
                    std::process::exit(1);
                }
            };
            let stdout = io::stdout();
            let writer = stdout.lock();
            if std::env::var("GRM_BACKEND").ok().as_deref() == Some("grpc") {
                let script = match startup {
                    SessionStartup::Fresh => None,
                    SessionStartup::Script { path } => Some(path),
                    SessionStartup::Load { .. } => {
                        eprintln!(
                            "--load is not supported in gRPC service mode; use GRM_SERVICE_WORKSPACE_MODE=open"
                        );
                        std::process::exit(1);
                    }
                };
                let stdin = io::stdin();
                let reader = BufReader::new(stdin.lock());
                if let Err(err) =
                    run_service_session(reader, writer, should_enable_color(), script).await
                {
                    eprintln!("{err}");
                    std::process::exit(1);
                }
                return;
            }
            match startup {
                SessionStartup::Script { path } => {
                    let file = match File::open(&path) {
                        Ok(file) => file,
                        Err(err) => {
                            eprintln!("failed to open script '{}': {err}", path.display());
                            std::process::exit(1);
                        }
                    };
                    let reader = BufReader::new(file);
                    let mut session =
                        CliSession::new_with_color(reader, writer, should_enable_color());
                    if let Err(err) = session.run_script().await {
                        eprintln!("{err}");
                        std::process::exit(1);
                    }

                    let (state, _, writer) = session.into_parts();
                    let stdin = io::stdin();
                    let reader = BufReader::new(stdin.lock());
                    let mut session = CliSession::with_state_and_color(
                        state,
                        reader,
                        writer,
                        should_enable_color(),
                    );
                    if let Err(err) = session.continue_interactive().await {
                        eprintln!("{err}");
                        std::process::exit(1);
                    }
                }
                SessionStartup::Load {
                    format,
                    path,
                    autocommit,
                } => {
                    let stdin = io::stdin();
                    let reader = BufReader::new(stdin.lock());
                    let mut session =
                        CliSession::new_with_color(reader, writer, should_enable_color());

                    let load_result = match format {
                        StartupLoadFormat::Json => session.load_session_json(&path),
                        StartupLoadFormat::Binary => session.load_session_binary(&path),
                    };
                    if let Err(err) = load_result {
                        eprintln!("{err}");
                        std::process::exit(1);
                    }

                    let autocommit_result = match (format, autocommit) {
                        (_, StartupAutocommit::Default | StartupAutocommit::Off) => {
                            session.write_startup_autocommit_off()
                        }
                        (StartupLoadFormat::Json, StartupAutocommit::On) => session
                            .enable_autocommit_json(&path)
                            .and_then(|_| session.write_startup_autocommit_on(&path)),
                        (StartupLoadFormat::Binary, StartupAutocommit::On) => session
                            .enable_autocommit_binary(&path)
                            .and_then(|_| session.write_startup_autocommit_on(&path)),
                    };
                    if let Err(err) = autocommit_result {
                        eprintln!("{err}");
                        std::process::exit(1);
                    }

                    if let Err(err) = session.continue_loaded_interactive().await {
                        eprintln!("{err}");
                        std::process::exit(1);
                    }
                }
                SessionStartup::Fresh => {
                    let stdin = io::stdin();
                    let reader = BufReader::new(stdin.lock());
                    let mut session =
                        CliSession::new_with_color(reader, writer, should_enable_color());
                    if let Err(err) = session.run().await {
                        eprintln!("{err}");
                        std::process::exit(1);
                    }
                }
            }
        }
        Some("workspace") => {
            let args: Vec<String> = args.collect();
            let stdout = io::stdout();
            let mut writer = stdout.lock();
            match run_workspace_command(&args, &mut writer) {
                Ok(()) => {}
                Err(WorkspaceCommandError::Usage(message)) => {
                    eprintln!("{message}");
                    eprintln!("{}", workspace_usage());
                    std::process::exit(2);
                }
                Err(WorkspaceCommandError::Failed(err)) => {
                    eprintln!("{err}");
                    std::process::exit(1);
                }
            }
        }
        _ => {
            eprintln!("{}", session_usage());
            eprintln!();
            eprintln!("{}", workspace_usage());
            std::process::exit(1);
        }
    }
}

enum WorkspaceCommandError {
    Usage(String),
    Failed(grm_rs::GrmError),
}

impl From<grm_rs::GrmError> for WorkspaceCommandError {
    fn from(err: grm_rs::GrmError) -> Self {
        Self::Failed(err)
    }
}

impl From<io::Error> for WorkspaceCommandError {
    fn from(err: io::Error) -> Self {
        Self::Failed(err.into())
    }
}

fn workspace_usage() -> &'static str {
    concat!(
        "Usage: grm workspace upgrade-format --bin|--json <path> --operator <name>\n\n",
        "Moves a local workspace from storage format version 0 to version 1 as a recorded\n",
        "migration: preflight, backup into <path>.format-backups/<migration id>/, apply,\n",
        "verify, and a record in <path>.migrations.jsonl. The workspace must not be open\n",
        "in a running service or session: the command refuses to run while another\n",
        "process holds the workspace lock. The operator name is recorded as claimed,\n",
        "not verified."
    )
}

/// `grm workspace ...`: offline commands against a local workspace that no
/// service or session has open.
fn run_workspace_command<W: Write>(
    args: &[String],
    writer: &mut W,
) -> Result<(), WorkspaceCommandError> {
    let usage = |message: &str| WorkspaceCommandError::Usage(message.to_string());
    let Some((command, rest)) = args.split_first() else {
        return Err(usage("missing workspace command"));
    };
    if command != "upgrade-format" {
        return Err(usage(&format!("unknown workspace command '{command}'")));
    }
    let mut target = None;
    let mut operator = None;
    let mut rest = rest.iter();
    while let Some(flag) = rest.next() {
        let value = rest
            .next()
            .ok_or_else(|| usage(&format!("{flag} requires a value")))?;
        match flag.as_str() {
            "--bin" | "--json" if target.is_none() => {
                let format = if flag == "--bin" {
                    grm_rs::DurabilityFormat::Binary
                } else {
                    grm_rs::DurabilityFormat::Json
                };
                target = Some((format, PathBuf::from(value)));
            }
            "--operator" if operator.is_none() => operator = Some(value.clone()),
            _ => return Err(usage(&format!("unexpected argument '{flag}'"))),
        }
    }
    let (format, path) =
        target.ok_or_else(|| usage("one of --bin <path> or --json <path> is required"))?;
    let operator = operator.ok_or_else(|| usage("--operator <name> is required"))?;
    let operator = grm_rs::MigrationOperator::claimed(operator);

    let report = grm_rs::upgrade_storage_format(format, &path, &operator)?;
    for interrupted in &report.interrupted {
        writeln!(
            writer,
            "Warning: the migration log has an earlier run that started and never finished: {interrupted}"
        )?;
    }
    writeln!(
        writer,
        "Upgraded '{}' to storage format version 1.",
        path.display()
    )?;
    writeln!(writer, "Migration: {}", report.migration_id)?;
    writeln!(
        writer,
        "Operator: {} (claimed, not verified)",
        operator.name()
    )?;
    writeln!(
        writer,
        "Verified: {} nodes, {} edges, {} node models, {} edge models.",
        report.counts.nodes,
        report.counts.edges,
        report.counts.node_models,
        report.counts.edge_models
    )?;
    writeln!(writer, "Backup: {}", report.backup_dir.display())?;
    writeln!(writer, "Record: {}", report.migration_log.display())?;
    writeln!(
        writer,
        "Runtimes older than storage format version 1 can no longer open this workspace; \
         to go back, restore the backup files over it."
    )?;
    Ok(())
}

fn parse_session_startup(args: Vec<String>) -> Result<SessionStartup, String> {
    if args.is_empty() {
        return Ok(SessionStartup::Fresh);
    }

    let mut script = None;
    let mut load = None;
    let mut autocommit = StartupAutocommit::Default;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--script" => {
                let Some(path) = args.get(index + 1) else {
                    return Err("--script requires <path>".to_string());
                };
                script = Some(PathBuf::from(path));
                index += 2;
            }
            "--load" => {
                let Some(format) = args.get(index + 1) else {
                    return Err("--load requires json|bin and <path>".to_string());
                };
                let Some(path) = args.get(index + 2) else {
                    return Err("--load requires json|bin and <path>".to_string());
                };
                let format = match format.as_str() {
                    "json" => StartupLoadFormat::Json,
                    "bin" => StartupLoadFormat::Binary,
                    other => {
                        return Err(format!("unknown --load format '{other}'"));
                    }
                };
                load = Some((format, PathBuf::from(path)));
                index += 3;
            }
            "--autocommit" => {
                let Some(value) = args.get(index + 1) else {
                    return Err("--autocommit requires on|off".to_string());
                };
                autocommit = match value.as_str() {
                    "on" => StartupAutocommit::On,
                    "off" => StartupAutocommit::Off,
                    other => {
                        return Err(format!("unknown --autocommit value '{other}'"));
                    }
                };
                index += 2;
            }
            other => {
                return Err(format!("unknown session option '{other}'"));
            }
        }
    }

    if script.is_some() && load.is_some() {
        return Err("--script and --load cannot be combined yet".to_string());
    }

    if let Some(path) = script {
        if autocommit != StartupAutocommit::Default {
            return Err("--autocommit requires --load".to_string());
        }
        return Ok(SessionStartup::Script { path });
    }

    if let Some((format, path)) = load {
        return Ok(SessionStartup::Load {
            format,
            path,
            autocommit,
        });
    }

    if autocommit != StartupAutocommit::Default {
        return Err("--autocommit requires --load".to_string());
    }

    Ok(SessionStartup::Fresh)
}

fn session_usage() -> &'static str {
    concat!(
        "Usage: grm session [--script <path> | --load json|bin <path> ",
        "[--autocommit on|off]]\n\n",
        "Local mode:\n  cargo run --bin grm -- session\n\n",
        "Service-backed workspace mode:\n",
        "  GRM_BACKEND=grpc GRM_SERVICE_ENDPOINT=<url> GRM_WORKSPACE_REF=<ref> ",
        "\\\n",
        "    GRM_SERVICE_WORKSPACE_MODE=create|open cargo run --bin grm -- session ",
        "[--script <path>]\n\n",
        "Set GRM_SERVICE_TLS_CA_CERT and GRM_SERVICE_TLS_DOMAIN_NAME for ",
        "server-authenticated TLS.\n",
        "Set GRM_SERVICE_TLS_CLIENT_CERT and GRM_SERVICE_TLS_CLIENT_KEY when ",
        "the service requires mutual TLS.\n",
        "GRM_SERVICE_WORKSPACE_MODE defaults to open when omitted.\n",
        "GRM_SERVICE_WORKSPACE_FORMAT defaults to binary; set json only as ",
        "an explicit opt-in.\n",
        "GRM_SERVICE_WORKSPACE_FORMAT_VERSION=1 with GRM_SERVICE_WORKSPACE_MODE=create ",
        "creates a storage format version 1 workspace (default 0).\n",
        "Service scripts are parsed by the CLI and supported commands route ",
        "through ExecuteWorkspace.\n",
        "--load remains local-only; reopen a service workspace with ",
        "GRM_SERVICE_WORKSPACE_MODE=open."
    )
}

async fn run_service_session<R: BufRead, W: Write>(
    reader: R,
    mut writer: W,
    color_enabled: bool,
    script: Option<PathBuf>,
) -> grm_rs::Result<()> {
    let endpoint = required_env("GRM_SERVICE_ENDPOINT")?;
    let workspace_ref = required_env("GRM_WORKSPACE_REF")?;
    let mode = match std::env::var("GRM_SERVICE_WORKSPACE_MODE").ok().as_deref() {
        Some("create") => GrpcWorkspaceMode::Create,
        Some("open") | None => GrpcWorkspaceMode::Open,
        Some(other) => {
            return Err(grm_rs::GrmError::Constraint(format!(
                "unsupported GRM_SERVICE_WORKSPACE_MODE '{other}'; expected 'create' or 'open'"
            )));
        }
    };
    let format_env = std::env::var("GRM_SERVICE_WORKSPACE_FORMAT").ok();
    let format = match format_env.as_deref() {
        Some("json") => DurabilityFormat::Json,
        Some("bin" | "binary") | None => DurabilityFormat::Binary,
        Some(other) => {
            return Err(grm_rs::GrmError::Constraint(format!(
                "unsupported GRM_SERVICE_WORKSPACE_FORMAT '{other}'; expected 'json', 'bin', or 'binary'"
            )));
        }
    };
    let format_version = match std::env::var("GRM_SERVICE_WORKSPACE_FORMAT_VERSION").ok() {
        None => 0,
        Some(raw) => raw.trim().parse::<u32>().map_err(|_| {
            grm_rs::GrmError::Constraint(format!(
                "unsupported GRM_SERVICE_WORKSPACE_FORMAT_VERSION '{raw}'; expected 0 or 1"
            ))
        })?,
    };
    let tls = GrpcClientTlsOptions::from_env().map_err(grm_rs::GrmError::from)?;
    let tls_enabled = tls.is_some();
    let client_certificate_configured =
        tls.as_ref().is_some_and(GrpcClientTlsOptions::has_identity);
    let mut client = GrpcWorkspaceClient::connect_with_format_version_and_tls(
        &endpoint,
        &workspace_ref,
        mode,
        format,
        format_version,
        tls,
    )
    .await
    .map_err(|error| grm_rs::GrmError::Backend(error.to_string()))?;

    writeln!(
        writer,
        "Welcome to GRM-RS CLI.\nService-backed workspace session ready."
    )?;
    writeln!(writer, "Backend: gRPC workspace storage")?;
    writeln!(writer, "Endpoint: {endpoint}")?;
    writeln!(
        writer,
        "Transport: {}",
        if client_certificate_configured {
            "TLS with client certificate"
        } else if tls_enabled {
            "TLS"
        } else {
            "insecure local gRPC"
        }
    )?;
    writeln!(writer, "Workspace: {workspace_ref}")?;
    writeln!(writer, "Mode: {}", service_mode_display(mode))?;
    writeln!(
        writer,
        "Persistence format: {}{}",
        durability_format_display(format),
        if format_env.is_some() {
            " (explicit)"
        } else {
            " (default)"
        }
    )?;
    if format_version != 0 {
        writeln!(
            writer,
            "Storage format version: {format_version} (created through the recorded format migration)"
        )?;
    }
    writeln!(
        writer,
        "Scope: ExecuteWorkspace. Unsupported commands stay local-only or unavailable in this mode."
    )?;
    let mut session = ServiceCliSession::new(
        &mut client,
        ServiceSessionInfo {
            endpoint,
            mode,
            format,
            format_explicit: format_env.is_some(),
        },
        color_enabled,
    );
    if let Some(path) = script {
        let file = File::open(&path).map_err(|error| {
            grm_rs::GrmError::Backend(format!(
                "failed to open service script '{}': {error}",
                path.display()
            ))
        })?;
        writeln!(writer, "Running service setup script: {}", path.display())?;
        for (index, line) in BufReader::new(file).lines().enumerate() {
            let line = line?;
            let line = strip_service_script_comment(&line);
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            match session.handle_command(&mut writer, trimmed, true).await {
                Ok(true) => break,
                Ok(false) => {}
                Err(error) => {
                    return Err(grm_rs::GrmError::Constraint(format!(
                        "service script '{}' line {} failed: {error}",
                        path.display(),
                        index + 1
                    )));
                }
            }
        }
        writeln!(writer, "Service setup script complete.")?;
    }
    let mut lines = reader.lines();
    loop {
        write!(writer, "grm(service)> ")?;
        writer.flush()?;
        let Some(line) = lines.next() else {
            writeln!(writer)?;
            break;
        };
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match session.handle_command(&mut writer, trimmed, false).await {
            Ok(true) => break,
            Ok(false) => {}
            Err(err) => writeln!(writer, "{err}")?,
        }
    }
    Ok(())
}

struct ServiceCliSession<'a> {
    client: &'a mut GrpcWorkspaceClient,
    info: ServiceSessionInfo,
    bindings: BTreeMap<String, i64>,
    colors: CliColors,
    /// The schema as last read, kept so that a script of writes does not read it
    /// again before every command. Models and links cannot be redefined, so a
    /// model found here is current; one not found here is looked for again in a
    /// fresh read before it is reported as unknown.
    schema: Option<RuntimeSchemaListResponse>,
    /// Whether this session has already warned that the schema could not be read.
    schema_warning_shown: bool,
}

/// What a service-mode command failed with: an error raised by this CLI, or the
/// message the service answered with.
#[derive(Debug)]
enum ServiceCliError {
    Runtime(grm_rs::GrmError),
    Service(String),
}

type ServiceCliResult<T> = std::result::Result<T, ServiceCliError>;

impl std::fmt::Display for ServiceCliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ServiceCliError::Runtime(error) => write!(f, "{error}"),
            ServiceCliError::Service(message) => write!(f, "{message}"),
        }
    }
}

impl From<grm_rs::GrmError> for ServiceCliError {
    fn from(error: grm_rs::GrmError) -> Self {
        ServiceCliError::Runtime(error)
    }
}

impl From<io::Error> for ServiceCliError {
    fn from(error: io::Error) -> Self {
        ServiceCliError::Runtime(error.into())
    }
}

#[derive(Debug, Clone)]
struct ServiceSessionInfo {
    endpoint: String,
    mode: GrpcWorkspaceMode,
    format: DurabilityFormat,
    format_explicit: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ServiceOutputFormat {
    Default,
    Jsonl,
    Table,
    Graph,
}

impl<'a> ServiceCliSession<'a> {
    fn new(
        client: &'a mut GrpcWorkspaceClient,
        info: ServiceSessionInfo,
        color_enabled: bool,
    ) -> ServiceCliSession<'a> {
        ServiceCliSession {
            client,
            info,
            bindings: BTreeMap::new(),
            colors: CliColors::for_terminal(color_enabled),
            schema: None,
            schema_warning_shown: false,
        }
    }

    async fn handle_command<W: Write>(
        &mut self,
        writer: &mut W,
        line: &str,
        fail_fast: bool,
    ) -> ServiceCliResult<bool> {
        match parse_command_line(line)? {
            SessionCommand::Help => write_service_help(writer, &self.colors)?,
            SessionCommand::Exit => return Ok(true),
            SessionCommand::SessionDescribe { verbose } => {
                self.write_summary(writer, verbose).await?;
            }
            SessionCommand::ModelList | SessionCommand::LinkList => {
                let colors = self.colors;
                let schema = self.read_schema().await?;
                write_service_schema(writer, &schema.node_models, &schema.edge_models, &colors)?;
            }
            SessionCommand::ModelShow { name } => {
                let schema = self.read_schema().await?;
                let model = schema.node_models.iter().find(|model| model.name == name);
                write_model_show(writer, &name, model)?;
            }
            SessionCommand::LinkShow { name } => {
                let schema = self.read_schema().await?;
                let link = schema.edge_models.iter().find(|link| link.name == name);
                write_link_show(writer, &name, link)?;
            }
            SessionCommand::ModelDefine { args } => {
                let request = parse_model_define_args(&args)?;
                self.schema = None;
                self.client
                    .define_node(request)
                    .await
                    .map_err(service_error)?;
                writeln!(writer, "Defined node model")?;
            }
            SessionCommand::LinkDefine { args } => {
                let request = parse_link_define_args(&args)?;
                self.schema = None;
                self.client
                    .define_edge(request)
                    .await
                    .map_err(service_error)?;
                writeln!(writer, "Defined edge model")?;
            }
            SessionCommand::NodeCreate {
                binding,
                model_name,
                assignments,
            } => {
                if let Some(binding) = &binding {
                    ensure_binding_available(&self.bindings, binding)?;
                }
                let props = match self.known_model(&model_name).await? {
                    Some(model) => model.validate_instance_input(&assignment_text(assignments))?,
                    None => guessed_assignments(assignments),
                };
                let node = self
                    .client
                    .create_node(NodeCreateRequest {
                        model: model_name,
                        props,
                    })
                    .await
                    .map_err(service_error)?;
                if let Some(binding) = binding {
                    self.bindings.insert(binding, node.id);
                }
                write_node(writer, &node, &self.colors)?;
            }
            SessionCommand::NodeFind { model_name, terms } => {
                self.known_model(&model_name).await?;
                let format = service_output_format(&terms)?;
                if format == ServiceOutputFormat::Graph {
                    return Err(grm_rs::GrmError::NotSupported(
                        "format=graph is not supported in gRPC CLI mode because the service response does not currently include traversal path rows",
                    )
                    .into());
                }
                let request = self.node_find_request(model_name, terms).await?;
                let found = self
                    .client
                    .find_node_results(request)
                    .await
                    .map_err(service_error)?;
                write_service_find_results(
                    writer,
                    &found.nodes,
                    &found.edges,
                    format,
                    &self.colors,
                )?;
            }
            SessionCommand::NodeUpdate {
                model_name,
                id,
                assignments,
            } => {
                let model = self.known_model(&model_name).await?;
                let id = self.id_or_binding(&id, "node id")?;
                let props = match model {
                    Some(model) => model.validate_update_input(&assignment_text(assignments))?,
                    None => guessed_assignments(assignments),
                };
                let node = self
                    .client
                    .update_node(NodeUpdateRequest {
                        model: model_name,
                        id,
                        props,
                    })
                    .await
                    .map_err(service_error)?;
                write_node(writer, &node, &self.colors)?;
            }
            SessionCommand::NodeDelete { model_name, id } => {
                self.known_model(&model_name).await?;
                let deleted = self
                    .client
                    .delete_node(NodeDeleteRequest {
                        model: model_name,
                        id: self.id_or_binding(&id, "node id")?,
                    })
                    .await
                    .map_err(service_error)?;
                writeln!(writer, "Deleted node {} id={}", deleted.model, deleted.id)?;
            }
            SessionCommand::EdgeCreate {
                model_name,
                assignments,
            } => {
                let link = self.known_link(&model_name).await?;
                // Read in the order the local session reads them, so a command
                // with more than one mistake reports the same one in both modes.
                let mut values = assignment_text(assignments);
                let from = values.remove("from").ok_or_else(|| {
                    grm_rs::GrmError::Constraint("edge.create requires from=<id>".into())
                })?;
                let to = values.remove("to").ok_or_else(|| {
                    grm_rs::GrmError::Constraint("edge.create requires to=<id>".into())
                })?;
                let from = resolve_binding_or_id(&self.bindings, &from, "from")?;
                let to = resolve_binding_or_id(&self.bindings, &to, "to")?;
                let from = parse_int_id(&from, "from node")?;
                let to = parse_int_id(&to, "to node")?;
                let props = match link {
                    Some(link) => link.validate_instance_input(&values)?,
                    None => guessed_values(values),
                };
                let edge = self
                    .client
                    .create_edge(EdgeCreateRequest {
                        model: model_name,
                        from,
                        to,
                        props,
                    })
                    .await
                    .map_err(service_error)?;
                write_edge(writer, &edge, &self.colors)?;
            }
            SessionCommand::EdgeFind { model_name, terms } => {
                self.known_link(&model_name).await?;
                let format = service_output_format(&terms)?;
                if format == ServiceOutputFormat::Graph {
                    return Err(grm_rs::GrmError::NotSupported(
                        "format=graph is only supported for graph-shaped node.find results and is not available in gRPC CLI mode",
                    )
                    .into());
                }
                let request = self.edge_find_request(model_name, terms).await?;
                let found = self
                    .client
                    .find_edges(request)
                    .await
                    .map_err(service_error)?;
                write_service_find_results(writer, &[], &found.edges, format, &self.colors)?;
            }
            SessionCommand::EdgeUpdate {
                model_name,
                id,
                assignments,
            } => {
                let link = self.known_link(&model_name).await?;
                let id = self.id_or_binding(&id, "edge id")?;
                let props = match link {
                    Some(link) => link.validate_update_input(&assignment_text(assignments))?,
                    None => guessed_assignments(assignments),
                };
                let edge = self
                    .client
                    .update_edge(EdgeUpdateRequest {
                        model: model_name,
                        id,
                        props,
                    })
                    .await
                    .map_err(service_error)?;
                write_edge(writer, &edge, &self.colors)?;
            }
            SessionCommand::EdgeDelete { model_name, id } => {
                self.known_link(&model_name).await?;
                let deleted = self
                    .client
                    .delete_edge(EdgeDeleteRequest {
                        model: model_name,
                        id: self.id_or_binding(&id, "edge id")?,
                    })
                    .await
                    .map_err(service_error)?;
                writeln!(writer, "Deleted edge {} id={}", deleted.model, deleted.id)?;
            }
            SessionCommand::SessionExplainNodeFind {
                model_name,
                terms,
                verbose: _,
            } => {
                self.known_model(&model_name).await?;
                reject_introspection_format_terms(&terms)?;
                let request = self.node_find_request(model_name, terms).await?;
                let explain = self
                    .client
                    .explain(ExplainRequest {
                        query: QueryRequest::NodeFind(request),
                    })
                    .await
                    .map_err(service_error)?;
                write_service_explain(writer, &explain)?;
            }
            SessionCommand::SessionProfileNodeFind {
                model_name,
                terms,
                verbose: _,
            } => {
                self.known_model(&model_name).await?;
                reject_introspection_format_terms(&terms)?;
                let request = self.node_find_request(model_name, terms).await?;
                let profile = self
                    .client
                    .profile(ProfileRequest {
                        query: QueryRequest::NodeFind(request),
                    })
                    .await
                    .map_err(service_error)?;
                write_service_profile(writer, &profile)?;
            }
            SessionCommand::SessionExplainEdgeFind {
                model_name,
                terms,
                verbose: _,
            } => {
                self.known_link(&model_name).await?;
                reject_introspection_format_terms(&terms)?;
                let request = self.edge_find_request(model_name, terms).await?;
                let explain = self
                    .client
                    .explain(ExplainRequest {
                        query: QueryRequest::EdgeFind(request),
                    })
                    .await
                    .map_err(service_error)?;
                write_service_explain(writer, &explain)?;
            }
            SessionCommand::SessionProfileEdgeFind {
                model_name,
                terms,
                verbose: _,
            } => {
                self.known_link(&model_name).await?;
                reject_introspection_format_terms(&terms)?;
                let request = self.edge_find_request(model_name, terms).await?;
                let profile = self
                    .client
                    .profile(ProfileRequest {
                        query: QueryRequest::EdgeFind(request),
                    })
                    .await
                    .map_err(service_error)?;
                write_service_profile(writer, &profile)?;
            }
            SessionCommand::Unknown { .. } if fail_fast => {
                return Err(
                    grm_rs::GrmError::Constraint(format!("unknown command: {line}")).into(),
                );
            }
            SessionCommand::Unknown { .. } => writeln!(writer, "Unknown command: {line}")?,
            SessionCommand::SessionSave { args: _ }
            | SessionCommand::SessionLoad { args: _ }
            | SessionCommand::SessionImport { args: _ }
            | SessionCommand::SessionExport { args: _ }
            | SessionCommand::SessionCompact
            | SessionCommand::SessionAutocommit { args: _ }
            | SessionCommand::SessionIndexes { .. }
            | SessionCommand::TxBegin
            | SessionCommand::TxCommit => {
                let message = "command is local-only or not supported in gRPC service CLI mode yet";
                if fail_fast {
                    return Err(grm_rs::GrmError::NotSupported(message).into());
                }
                writeln!(
                    writer,
                    "Command is local-only or not supported in gRPC service CLI mode yet"
                )?;
            }
        }
        Ok(false)
    }

    /// A node or edge id given as an integer or as a binding of this session.
    fn id_or_binding(&self, raw: &str, subject: &str) -> grm_rs::Result<i64> {
        match self.bindings.get(raw) {
            Some(id) => Ok(*id),
            None => parse_int_id(raw, subject),
        }
    }

    /// The node model a command names. A name the schema does not define is an
    /// error naming it, as in the local session. `None` means the schema could not
    /// be read, so the command is sent for the service to judge.
    async fn known_model(&mut self, name: &str) -> grm_rs::Result<Option<RuntimeNodeModel>> {
        let find = |schema: &RuntimeSchemaListResponse| {
            schema
                .node_models
                .iter()
                .find(|model| model.name == name)
                .cloned()
        };
        if let Some(model) = self.schema.as_ref().and_then(find) {
            return Ok(Some(model));
        }
        match self.fresh_schema_for_typing().await {
            Some(schema) => find(schema)
                .map(Some)
                .ok_or_else(|| unknown_model_error(name)),
            None => Ok(None),
        }
    }

    /// The link a command names; see `known_model`.
    async fn known_link(&mut self, name: &str) -> grm_rs::Result<Option<RuntimeRelModel>> {
        let find = |schema: &RuntimeSchemaListResponse| {
            schema
                .edge_models
                .iter()
                .find(|link| link.name == name)
                .cloned()
        };
        if let Some(link) = self.schema.as_ref().and_then(find) {
            return Ok(Some(link));
        }
        match self.fresh_schema_for_typing().await {
            Some(schema) => find(schema)
                .map(Some)
                .ok_or_else(|| unknown_link_error(name)),
            None => Ok(None),
        }
    }

    /// Builds a `node.find` request whose filter values carry the schema's field types.
    async fn node_find_request(
        &mut self,
        model_name: String,
        terms: Vec<QueryTerm>,
    ) -> grm_rs::Result<NodeFindRequest> {
        let mut request = NodeFindRequest::from_adapter_query_terms(model_name, terms)?;
        let has_predicates = !(request.predicates.is_empty()
            && request.end_predicates.is_empty()
            && request.edge_predicates.is_empty());
        if has_predicates && let Some(schema) = self.schema_for_typing().await {
            type_node_find_predicates(&mut request, schema)?;
        }
        Ok(request)
    }

    /// Builds an `edge.find` request whose filter values carry the schema's field types.
    async fn edge_find_request(
        &mut self,
        model_name: String,
        terms: Vec<QueryTerm>,
    ) -> grm_rs::Result<EdgeFindRequest> {
        let mut request = EdgeFindRequest::from_adapter_filter_values(
            model_name,
            terms_to_json_filters(terms, &self.bindings, true)?,
        )?;
        if request.predicates.is_empty() {
            return Ok(request);
        }
        match self.schema_for_typing().await {
            Some(schema) => type_edge_find_predicates(&mut request, schema)?,
            // Without the schema, keep the earlier guess from the text alone so
            // int, float and bool filters go on working for such a principal.
            None => {
                for predicate in &mut request.predicates {
                    if let Value::String(raw) = &predicate.value {
                        predicate.value = parse_scalar(raw);
                    }
                }
            }
        }
        Ok(request)
    }

    /// Reads the schema from the service for a command that shows it, and keeps it.
    async fn read_schema(&mut self) -> ServiceCliResult<&RuntimeSchemaListResponse> {
        let schema = self.client.schema_list().await.map_err(service_error)?;
        Ok(self.schema.insert(schema))
    }

    /// The schema used to type filter and assignment text: the one this session
    /// last read, or a fresh read if it has none. See `fresh_schema_for_typing`.
    async fn schema_for_typing(&mut self) -> Option<&RuntimeSchemaListResponse> {
        if self.schema.is_none() {
            return self.fresh_schema_for_typing().await;
        }
        self.schema.as_ref()
    }

    /// Reads the schema again for typing. When it cannot be read (for example a
    /// principal without schema-inspect permission) values are sent as they were
    /// before schema typing existed, and the service answers under its strict
    /// contract. The first such failure in a session prints a warning to stderr,
    /// so a rejected typed value is not a mystery.
    async fn fresh_schema_for_typing(&mut self) -> Option<&RuntimeSchemaListResponse> {
        match self.client.schema_list().await {
            Ok(schema) => Some(self.schema.insert(schema)),
            Err(err) => {
                self.schema = None;
                if !self.schema_warning_shown {
                    self.schema_warning_shown = true;
                    eprintln!(
                        "warning: could not read the schema ({err}), so filter and assignment \
                         values are sent without their field types; filters and writes on \
                         non-string fields may be rejected"
                    );
                }
                None
            }
        }
    }

    async fn write_summary<W: Write>(
        &mut self,
        writer: &mut W,
        verbose: bool,
    ) -> ServiceCliResult<()> {
        let schema = self.read_schema().await?.clone();
        writeln!(writer, "Session Summary")?;
        writeln!(writer, "Backend: gRPC workspace storage")?;
        writeln!(writer, "Endpoint: {}", self.info.endpoint)?;
        writeln!(writer, "Workspace: {}", self.client.workspace_ref().id)?;
        writeln!(writer, "Mode: {}", service_mode_display(self.info.mode))?;
        writeln!(
            writer,
            "Persistence format: {}{}",
            durability_format_display(self.info.format),
            if self.info.format_explicit {
                " (explicit)"
            } else {
                " (default)"
            }
        )?;
        writeln!(writer, "Scope: ExecuteWorkspace")?;

        writeln!(writer, "Types defined:")?;
        if schema.node_models.is_empty() && schema.edge_models.is_empty() {
            writeln!(writer, "  none")?;
        } else {
            if !schema.node_models.is_empty() {
                let nodes = schema
                    .node_models
                    .iter()
                    .map(|model| self.colors.type_name(&model.name))
                    .collect::<Vec<_>>()
                    .join(", ");
                writeln!(writer, "  nodes: {nodes}")?;
            }
            if !schema.edge_models.is_empty() {
                let edges = schema
                    .edge_models
                    .iter()
                    .map(|model| self.colors.type_name(&model.name))
                    .collect::<Vec<_>>()
                    .join(", ");
                writeln!(writer, "  links: {edges}")?;
            }
        }

        let summary = self.client.summary().await.map_err(service_error)?;
        if summary.node_model_count != schema.node_models.len() as u64
            || summary.edge_model_count != schema.edge_models.len() as u64
        {
            return Err(grm_rs::GrmError::Constraint(
                "service summary model metadata did not match schema".into(),
            )
            .into());
        }

        let node_counts = summary
            .node_counts
            .iter()
            .map(|count| (count.model.as_str(), count.count))
            .collect::<BTreeMap<_, _>>();
        let edge_counts = summary
            .edge_counts
            .iter()
            .map(|count| (count.model.as_str(), count.count))
            .collect::<BTreeMap<_, _>>();
        let mut rows = Vec::new();
        for model in &schema.node_models {
            let count = *node_counts.get(model.name.as_str()).ok_or_else(|| {
                grm_rs::GrmError::Constraint(format!(
                    "service summary omitted node model '{}'",
                    model.name
                ))
            })?;
            if count > 0 {
                rows.push(vec![
                    "node".to_string(),
                    self.colors.type_name(&model.name),
                    count.to_string(),
                ]);
            }
        }
        for model in &schema.edge_models {
            let count = *edge_counts.get(model.name.as_str()).ok_or_else(|| {
                grm_rs::GrmError::Constraint(format!(
                    "service summary omitted edge model '{}'",
                    model.name
                ))
            })?;
            if count > 0 {
                rows.push(vec![
                    "edge".to_string(),
                    self.colors.type_name(&model.name),
                    count.to_string(),
                ]);
            }
        }

        writeln!(
            writer,
            "Stored rows: {} nodes, {} edges",
            summary.node_count, summary.edge_count
        )?;
        writeln!(writer, "By type:")?;
        if rows.is_empty() {
            writeln!(writer, "  none")?;
        } else {
            write_cli_table(
                writer,
                &["kind", "type", "count"],
                &[
                    TableHeaderKind::Plain,
                    TableHeaderKind::Type,
                    TableHeaderKind::Property,
                ],
                &rows,
                &self.colors,
            )?;
        }

        writeln!(writer, "Autocommit: service-managed local workspace")?;
        if verbose {
            writeln!(
                writer,
                "Supported traversal subset: node.find via/end/edge filters with return=root|end|edge, plus session.explain/profile for node.find and edge.find. Unsupported in gRPC CLI mode: local session save/load/import/export, transactions, free-form query parity, and session.indexes"
            )?;
        }
        Ok(())
    }
}

fn strip_service_script_comment(line: &str) -> String {
    let mut quote: Option<char> = None;
    let mut chars = line.char_indices().peekable();

    while let Some((index, ch)) = chars.next() {
        match quote {
            Some(quote_char) => match ch {
                '\\' => {
                    chars.next();
                }
                _ if ch == quote_char => quote = None,
                _ => {}
            },
            None => match ch {
                '"' | '\'' => quote = Some(ch),
                '#' => return line[..index].trim_end().to_string(),
                _ => {}
            },
        }
    }

    line.to_string()
}

fn service_mode_display(mode: GrpcWorkspaceMode) -> &'static str {
    match mode {
        GrpcWorkspaceMode::Create => "create",
        GrpcWorkspaceMode::Open => "open",
    }
}

fn durability_format_display(format: DurabilityFormat) -> &'static str {
    match format {
        DurabilityFormat::Json => "json",
        DurabilityFormat::Binary => "binary",
    }
}

fn write_service_help<W: Write>(writer: &mut W, colors: &CliColors) -> grm_rs::Result<()> {
    writeln!(writer, "Available commands in gRPC service mode:")?;
    writeln!(
        writer,
        "  {} <Name> <id_field> [field:type:required|optional ...]",
        colors.property_name("model.define")
    )?;
    writeln!(
        writer,
        "  {} <Name> <from_model> <to_model> <id_field> [field:type:required|optional ...]",
        colors.property_name("link.define")
    )?;
    writeln!(
        writer,
        "  {} | {} | {}",
        colors.property_name("model.list"),
        colors.property_name("link.list"),
        colors.property_name("session.describe")
    )?;
    writeln!(
        writer,
        "  {} <name> | {} <name>",
        colors.property_name("model.show"),
        colors.property_name("link.show")
    )?;
    writeln!(
        writer,
        "  {} <ModelName> [field=value ...]",
        colors.property_name("node.create")
    )?;
    writeln!(
        writer,
        "  let <name> = {} <ModelName> [field=value ...]",
        colors.property_name("node.create")
    )?;
    writeln!(
        writer,
        "  {} <ModelName> [field=value|field!=value|field>value|field>=value|field<value|field<=value|field~value ...] [via=<out|in|both>:<LinkName|*>:<EndModel> ...] [end.<field>=value ...] [edge.<field>=value ...] [return=root|end|edge] [order=<field>:asc|desc[,<field>:asc|desc ...]] [limit=<n>] [offset=<n>] [format=default|jsonl|table]",
        colors.property_name("node.find")
    )?;
    writeln!(
        writer,
        "  {} <ModelName> <id|binding> [field=value ...]",
        colors.property_name("node.update")
    )?;
    writeln!(
        writer,
        "  {} <ModelName> <id|binding>",
        colors.property_name("node.delete")
    )?;
    writeln!(
        writer,
        "  {} <LinkName> from=<id|binding> to=<id|binding> [field=value ...]",
        colors.property_name("edge.create")
    )?;
    writeln!(
        writer,
        "  {} <LinkName> [from=<id|binding>] [to=<id|binding>] [field=value|field!=value|field>value|field>=value|field<value|field<=value|field~value ...] [order=<field>:asc|desc[,<field>:asc|desc ...]] [limit=<n>] [offset=<n>] [format=default|jsonl|table]",
        colors.property_name("edge.find")
    )?;
    writeln!(
        writer,
        "  {} <LinkName> <id|binding> [field=value ...]",
        colors.property_name("edge.update")
    )?;
    writeln!(
        writer,
        "  {} <LinkName> <id|binding>",
        colors.property_name("edge.delete")
    )?;
    writeln!(
        writer,
        "  {} [--verbose]",
        colors.property_name("session.describe")
    )?;
    writeln!(writer, "  {}", colors.property_name("session.help"))?;
    writeln!(writer, "  {}", colors.property_name("session.exit"))?;
    writeln!(writer)?;
    writeln!(
        writer,
        "Local-only or unsupported in gRPC service mode: session.save/load/import/export, session.autocommit, session.compact, tx.begin/commit, free-form query parity, and session.indexes."
    )?;
    Ok(())
}

fn write_service_schema<W: Write>(
    writer: &mut W,
    nodes: &[RuntimeNodeModel],
    edges: &[RuntimeRelModel],
    colors: &CliColors,
) -> grm_rs::Result<()> {
    writeln!(writer, "Service Schema")?;
    let mut rows = Vec::new();
    for node in nodes {
        rows.push(vec![
            "node".to_string(),
            colors.type_name(&node.name),
            colors.property_name(&node.id_field_name),
            String::new(),
        ]);
    }
    for edge in edges {
        rows.push(vec![
            "edge".to_string(),
            colors.type_name(&edge.name),
            colors.property_name(&edge.id_field_name),
            format!(
                "{} -> {}",
                colors.type_name(&edge.from_model),
                colors.type_name(&edge.to_model)
            ),
        ]);
    }
    if rows.is_empty() {
        writeln!(writer, "  none")?;
    } else {
        write_cli_table(
            writer,
            &["kind", "type", "id field", "endpoints"],
            &[
                TableHeaderKind::Plain,
                TableHeaderKind::Type,
                TableHeaderKind::Property,
                TableHeaderKind::Plain,
            ],
            &rows,
            colors,
        )?;
    }
    Ok(())
}

fn write_node<W: Write>(
    writer: &mut W,
    node: &StoredNode,
    colors: &CliColors,
) -> grm_rs::Result<()> {
    writeln!(
        writer,
        "Node {} id={} {}",
        colors.type_name(node.labels.first().map(String::as_str).unwrap_or("")),
        node.id,
        props_display(&node.props, colors)
    )?;
    Ok(())
}

fn write_edge<W: Write>(
    writer: &mut W,
    edge: &StoredRel,
    colors: &CliColors,
) -> grm_rs::Result<()> {
    writeln!(
        writer,
        "Edge {} id={} from={} to={} {}",
        colors.type_name(&edge.rel_type),
        edge.id,
        edge.from,
        edge.to,
        props_display(&edge.props, colors)
    )?;
    Ok(())
}

fn service_output_format(terms: &[QueryTerm]) -> grm_rs::Result<ServiceOutputFormat> {
    let Some(raw) = terms
        .iter()
        .find(|term| term.key == "format")
        .map(|term| term.value.as_str())
    else {
        return Ok(ServiceOutputFormat::Default);
    };
    match raw {
        "default" => Ok(ServiceOutputFormat::Default),
        "jsonl" => Ok(ServiceOutputFormat::Jsonl),
        "table" => Ok(ServiceOutputFormat::Table),
        "graph" => Ok(ServiceOutputFormat::Graph),
        _ => Err(grm_rs::GrmError::Constraint(
            "format must be one of: default, jsonl, table, graph".into(),
        )),
    }
}

fn write_service_find_results<W: Write>(
    writer: &mut W,
    nodes: &[StoredNode],
    edges: &[StoredRel],
    format: ServiceOutputFormat,
    colors: &CliColors,
) -> grm_rs::Result<()> {
    match format {
        ServiceOutputFormat::Default => {
            for node in nodes {
                write_node(writer, node, colors)?;
            }
            for edge in edges {
                write_edge(writer, edge, colors)?;
            }
        }
        ServiceOutputFormat::Jsonl => {
            for node in nodes {
                writeln!(
                    writer,
                    "{}",
                    json!({
                        "kind": "node",
                        "model": node.labels.first().cloned().unwrap_or_default(),
                        "id": node.id,
                        "labels": node.labels,
                        "props": node.props,
                    })
                )?;
            }
            for edge in edges {
                writeln!(
                    writer,
                    "{}",
                    json!({
                        "kind": "edge",
                        "model": edge.rel_type,
                        "id": edge.id,
                        "from": edge.from,
                        "to": edge.to,
                        "type": edge.rel_type,
                        "props": edge.props,
                    })
                )?;
            }
        }
        ServiceOutputFormat::Table => {
            if !nodes.is_empty() {
                write_service_node_table(writer, nodes, colors)?;
            }
            if !edges.is_empty() {
                write_service_edge_table(writer, edges, colors)?;
            }
            if nodes.is_empty() && edges.is_empty() {
                writeln!(writer, "No results.")?;
            }
        }
        ServiceOutputFormat::Graph => {
            return Err(grm_rs::GrmError::NotSupported(
                "format=graph is not supported by flat service find responses",
            ));
        }
    }
    Ok(())
}

fn write_service_node_table<W: Write>(
    writer: &mut W,
    nodes: &[StoredNode],
    colors: &CliColors,
) -> grm_rs::Result<()> {
    let property_names = nodes
        .iter()
        .flat_map(|node| node.props.keys().cloned())
        .collect::<BTreeSet<_>>();
    let mut headers = vec!["id".to_string(), "labels".to_string()];
    headers.extend(property_names.iter().cloned());
    let header_refs = headers.iter().map(String::as_str).collect::<Vec<_>>();
    let header_kinds =
        std::iter::repeat_n(TableHeaderKind::Property, headers.len()).collect::<Vec<_>>();
    let rows = nodes
        .iter()
        .map(|node| {
            let mut row = vec![node.id.to_string(), node.labels.join(",")];
            row.extend(
                property_names
                    .iter()
                    .map(|name| service_table_value(node.props.get(name), colors)),
            );
            row
        })
        .collect::<Vec<_>>();
    write_cli_table(writer, &header_refs, &header_kinds, &rows, colors)
}

fn write_service_edge_table<W: Write>(
    writer: &mut W,
    edges: &[StoredRel],
    colors: &CliColors,
) -> grm_rs::Result<()> {
    let property_names = edges
        .iter()
        .flat_map(|edge| edge.props.keys().cloned())
        .collect::<BTreeSet<_>>();
    let mut headers = vec![
        "id".to_string(),
        "from".to_string(),
        "to".to_string(),
        "type".to_string(),
    ];
    headers.extend(property_names.iter().cloned());
    let header_refs = headers.iter().map(String::as_str).collect::<Vec<_>>();
    let header_kinds =
        std::iter::repeat_n(TableHeaderKind::Property, headers.len()).collect::<Vec<_>>();
    let rows = edges
        .iter()
        .map(|edge| {
            let mut row = vec![
                edge.id.to_string(),
                edge.from.to_string(),
                edge.to.to_string(),
                colors.type_name(&edge.rel_type),
            ];
            row.extend(
                property_names
                    .iter()
                    .map(|name| service_table_value(edge.props.get(name), colors)),
            );
            row
        })
        .collect::<Vec<_>>();
    write_cli_table(writer, &header_refs, &header_kinds, &rows, colors)
}

fn write_service_explain<W: Write>(
    writer: &mut W,
    explain: &proto::ExplainResponse,
) -> grm_rs::Result<()> {
    writeln!(writer, "Current logical plan for {}", explain.plan_kind)?;
    write_service_plan_steps(writer, &explain.steps)?;
    Ok(())
}

fn write_service_profile<W: Write>(
    writer: &mut W,
    profile: &proto::ProfileResponse,
) -> grm_rs::Result<()> {
    let plan = profile.plan.as_ref().ok_or_else(|| {
        grm_rs::GrmError::Constraint("service profile response is missing plan".into())
    })?;
    writeln!(writer, "Profile for {}", plan.plan_kind)?;
    write_service_plan_steps(writer, &plan.steps)?;
    writeln!(writer, "Result rows: {}", profile.row_count)?;
    writeln!(writer, "Elapsed: {}us", profile.elapsed_micros)?;
    Ok(())
}

fn write_service_plan_steps<W: Write>(writer: &mut W, steps: &[String]) -> grm_rs::Result<()> {
    writeln!(writer, "Plan steps:")?;
    for (index, step) in steps.iter().enumerate() {
        writeln!(writer, "  {}. {}", index + 1, step)?;
    }
    Ok(())
}

fn props_display(props: &BTreeMap<String, Value>, colors: &CliColors) -> String {
    if props.is_empty() {
        return "{}".to_string();
    }
    let values = props
        .iter()
        .map(|(key, value)| {
            format!(
                "{}={}",
                colors.property_name(key),
                scalar_display(value, colors)
            )
        })
        .collect::<Vec<_>>()
        .join(" ");
    format!("{{{values}}}")
}

fn scalar_display(value: &Value, colors: &CliColors) -> String {
    if let Some(text) = typed_value_payload(value) {
        return text.to_string();
    }
    match value {
        Value::String(value) if value.contains(char::is_whitespace) => {
            colors.string_value(&format!("\"{value}\""))
        }
        Value::String(value) => colors.string_value(value),
        _ => value.to_string(),
    }
}

fn service_table_value(value: Option<&Value>, colors: &CliColors) -> String {
    value
        .map(|value| scalar_display(value, colors))
        .unwrap_or_default()
}

fn write_cli_table<W: Write>(
    writer: &mut W,
    headers: &[&str],
    header_kinds: &[TableHeaderKind],
    rows: &[Vec<String>],
    colors: &CliColors,
) -> grm_rs::Result<()> {
    let mut widths: Vec<usize> = headers.iter().map(|header| header.len()).collect();
    for row in rows {
        for (index, cell) in row.iter().enumerate() {
            widths[index] = widths[index].max(visible_width(cell));
        }
    }

    let border = format_table_border(&widths);
    writeln!(writer, "{border}")?;
    writeln!(
        writer,
        "{}",
        format_table_header_row(headers, header_kinds, &widths, colors)
    )?;
    writeln!(writer, "{border}")?;
    for row in rows {
        writeln!(writer, "{}", format_table_row(row, &widths))?;
    }
    writeln!(writer, "{border}")?;
    Ok(())
}

fn format_table_border(widths: &[usize]) -> String {
    let mut line = String::new();
    line.push('+');
    for width in widths {
        line.push_str(&"-".repeat(*width + 2));
        line.push('+');
    }
    line
}

fn format_table_header_row(
    headers: &[&str],
    header_kinds: &[TableHeaderKind],
    widths: &[usize],
    colors: &CliColors,
) -> String {
    let styled = headers
        .iter()
        .zip(header_kinds.iter())
        .map(|(header, kind)| match kind {
            TableHeaderKind::Plain => (*header).to_string(),
            TableHeaderKind::Property => colors.property_name(header),
            TableHeaderKind::Type => colors.type_name(header),
        })
        .collect::<Vec<_>>();
    format_table_row(&styled, widths)
}

fn format_table_row(cells: &[String], widths: &[usize]) -> String {
    let mut line = String::new();
    line.push('|');
    for (cell, width) in cells.iter().zip(widths.iter()) {
        let padding = width.saturating_sub(visible_width(cell));
        line.push(' ');
        line.push_str(cell);
        line.push_str(&" ".repeat(padding));
        line.push_str(" |");
    }
    line
}

#[derive(Debug, Clone, Copy)]
enum TableHeaderKind {
    Plain,
    Property,
    Type,
}

#[derive(Debug, Clone, Copy)]
struct CliColors {
    enabled: bool,
}

impl CliColors {
    const GREEN: &'static str = "\x1b[32m";
    const BLUE: &'static str = "\x1b[34m";
    const ORANGE: &'static str = "\x1b[38;5;208m";
    const RESET: &'static str = "\x1b[0m";

    fn for_terminal(enabled: bool) -> Self {
        Self { enabled }
    }

    fn type_name(&self, text: &str) -> String {
        self.wrap(text, Self::GREEN)
    }

    fn property_name(&self, text: &str) -> String {
        self.wrap(text, Self::BLUE)
    }

    fn string_value(&self, text: &str) -> String {
        self.wrap(text, Self::ORANGE)
    }

    fn wrap(&self, text: &str, color: &str) -> String {
        if self.enabled {
            format!("{color}{text}{}", Self::RESET)
        } else {
            text.to_string()
        }
    }
}

fn visible_width(text: &str) -> usize {
    let bytes = text.as_bytes();
    let mut index = 0;
    let mut width = 0;

    while index < bytes.len() {
        if bytes[index] == 0x1b {
            index += 1;
            if index < bytes.len() && bytes[index] == b'[' {
                index += 1;
                while index < bytes.len() && bytes[index] != b'm' {
                    index += 1;
                }
                if index < bytes.len() {
                    index += 1;
                }
                continue;
            }
        }

        if let Some(ch) = text[index..].chars().next() {
            width += 1;
            index += ch.len_utf8();
        } else {
            break;
        }
    }

    width
}

/// The `key=value` text of a write; a later assignment to the same key replaces an
/// earlier one.
fn assignment_text(assignments: Vec<KeyValueArg>) -> BTreeMap<String, String> {
    assignments
        .into_iter()
        .map(|assignment| (assignment.key, assignment.value))
        .collect()
}

/// Assignment values typed by guessing from the text alone. Used only when the
/// schema could not be read; the service then reports whatever is wrong under its
/// strict contract.
fn guessed_assignments(assignments: Vec<KeyValueArg>) -> BTreeMap<String, Value> {
    guessed_values(assignment_text(assignments))
}

fn guessed_values(values: BTreeMap<String, String>) -> BTreeMap<String, Value> {
    values
        .into_iter()
        .map(|(key, raw)| {
            let value = parse_scalar(&raw);
            (key, value)
        })
        .collect()
}

/// Turns `edge.find` terms into the adapter filter map. Values stay as the text the
/// user typed (`from`/`to` bindings become ids); `type_edge_find_predicates` then
/// types property filters from the schema.
fn terms_to_json_filters(
    terms: Vec<grm_rs::QueryTerm>,
    bindings: &BTreeMap<String, i64>,
    resolve_endpoint_ids: bool,
) -> grm_rs::Result<BTreeMap<String, Value>> {
    terms
        .into_iter()
        .map(|term| {
            let binding = (resolve_endpoint_ids && matches!(term.key.as_str(), "from" | "to"))
                .then(|| bindings.get(&term.value).copied())
                .flatten();
            let value = binding.map_or(Value::String(term.value), Value::from);
            Ok((term.key, value))
        })
        .collect()
}

/// Types the lexical filter values of a service-mode `node.find` from the declared
/// field types, as the local session does, so the service receives canonical typed
/// values. Root filters use the root model, `end.` filters the last traversal step's
/// end model, and `edge.`/`rel.` filters its link model.
///
/// Models, links and fields the schema does not know are left as text so the
/// service reports them.
fn type_node_find_predicates(
    request: &mut NodeFindRequest,
    schema: &RuntimeSchemaListResponse,
) -> grm_rs::Result<()> {
    let node_model = |name: &str| schema.node_models.iter().find(|model| model.name == name);
    let Some(root) = node_model(&request.model) else {
        return Ok(());
    };
    type_lexical_predicates(&mut request.predicates, &root.fields, "model", &root.name)?;

    let mut current = root;
    let mut last_link = None;
    for step in &request.traversals {
        let Some(end) = node_model(&step.end_model) else {
            return Ok(());
        };
        last_link = match &step.edge_model {
            Some(name) => schema.edge_models.iter().find(|model| &model.name == name),
            None => sole_link_between(schema, &current.name, &end.name, step.direction),
        };
        current = end;
    }
    if request.traversals.is_empty() {
        return Ok(());
    }
    type_lexical_predicates(
        &mut request.end_predicates,
        &current.fields,
        "model",
        &current.name,
    )?;
    if let Some(link) = last_link {
        type_lexical_predicates(
            &mut request.edge_predicates,
            &link.fields,
            "link",
            &link.name,
        )?;
    }
    Ok(())
}

/// Types the lexical filter values of a service-mode `edge.find`; see
/// `type_node_find_predicates`.
fn type_edge_find_predicates(
    request: &mut EdgeFindRequest,
    schema: &RuntimeSchemaListResponse,
) -> grm_rs::Result<()> {
    if let Some(link) = schema
        .edge_models
        .iter()
        .find(|model| model.name == request.model)
    {
        type_lexical_predicates(&mut request.predicates, &link.fields, "link", &link.name)?;
    }
    Ok(())
}

/// The link a `via=<dir>:*:<End>` step resolves to: the only link joining the two
/// models in that direction. Anything else is left for the service to report.
fn sole_link_between<'a>(
    schema: &'a RuntimeSchemaListResponse,
    start: &str,
    end: &str,
    direction: TraversalDirection,
) -> Option<&'a RuntimeRelModel> {
    let forward = |link: &RuntimeRelModel| link.from_model == start && link.to_model == end;
    let backward = |link: &RuntimeRelModel| link.to_model == start && link.from_model == end;
    let mut links = schema.edge_models.iter().filter(|link| match direction {
        TraversalDirection::Out => forward(link),
        TraversalDirection::In => backward(link),
        TraversalDirection::Both => forward(link) || backward(link),
    });
    let link = links.next()?;
    links.next().is_none().then_some(link)
}

/// Parses each filter value still held as text with its field's declared type,
/// through the same `parse_typed_value` rules the local session applies. Id fields
/// are not declared fields, so they pass through for the service to parse.
fn type_lexical_predicates(
    predicates: &mut [PropertyPredicate],
    fields: &[RuntimeField],
    owner_kind: &str,
    owner_name: &str,
) -> grm_rs::Result<()> {
    for predicate in predicates {
        let Value::String(raw) = &predicate.value else {
            continue;
        };
        let Some(field) = fields.iter().find(|field| field.name == predicate.field) else {
            continue;
        };
        predicate.value = field.parse_text(raw, "predicate field", owner_kind, owner_name)?;
    }
    Ok(())
}

fn parse_scalar(raw: &str) -> Value {
    if raw == "true" {
        Value::Bool(true)
    } else if raw == "false" {
        Value::Bool(false)
    } else if let Ok(value) = raw.parse::<i64>() {
        Value::from(value)
    } else if let Ok(value) = raw.parse::<f64>() {
        Value::from(value)
    } else {
        Value::String(raw.to_string())
    }
}

fn required_env(name: &str) -> grm_rs::Result<String> {
    std::env::var(name)
        .map_err(|_| grm_rs::GrmError::Constraint(format!("{name} must be set in gRPC mode")))
}

/// What to print for a failed service call. The service answers a rejected command
/// with the engine's own error text, which is printed as the local session prints
/// it; the gRPC status wrapping and its metadata are not shown.
fn service_error(error: GrpcWorkspaceClientError) -> ServiceCliError {
    match error {
        GrpcWorkspaceClientError::Status(status) => {
            ServiceCliError::Service(service_status_text(&status))
        }
        GrpcWorkspaceClientError::Runtime(error) => ServiceCliError::Runtime(error),
        other => ServiceCliError::Runtime(grm_rs::GrmError::Backend(other.to_string())),
    }
}

fn service_status_text(status: &tonic::Status) -> String {
    let message = status.message();
    match status.code() {
        // The message is the engine error as the local session would print it.
        tonic::Code::InvalidArgument if !message.is_empty() => message.to_string(),
        // The service sends an unsupported operation as its bare reason.
        tonic::Code::Unimplemented => format!("operation not supported by backend: {message}"),
        code if message.is_empty() => format!("service error ({code:?})"),
        code => format!("service error ({code:?}): {message}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_stream::wrappers::TcpListenerStream;
    use tonic::transport::Server;

    #[test]
    fn parses_fresh_session() {
        assert_eq!(
            parse_session_startup(vec![]).unwrap(),
            SessionStartup::Fresh
        );
    }

    #[test]
    fn parses_load_json_with_autocommit_on() {
        assert_eq!(
            parse_session_startup(vec![
                "--load".to_string(),
                "json".to_string(),
                "session.json".to_string(),
                "--autocommit".to_string(),
                "on".to_string(),
            ])
            .unwrap(),
            SessionStartup::Load {
                format: StartupLoadFormat::Json,
                path: PathBuf::from("session.json"),
                autocommit: StartupAutocommit::On,
            }
        );
    }

    #[test]
    fn rejects_autocommit_without_load() {
        assert!(
            parse_session_startup(vec!["--autocommit".to_string(), "on".to_string(),])
                .unwrap_err()
                .contains("--load")
        );
    }

    #[tokio::test]
    async fn service_command_adapter_routes_supported_commands_through_grpc() {
        let tempdir = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let service = grm_service_api::GrpcWorkspaceService::with_local_workspace_root(
            tempdir.path(),
            grm_service_api::ServiceSecurityConfig::anonymous_local(),
        )
        .into_server();
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            Server::builder()
                .add_service(service)
                .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                    let _ = shutdown_rx.await;
                })
                .await
        });

        let mut client = GrpcWorkspaceClient::connect(
            format!("http://{addr}"),
            "cli-service-smoke",
            GrpcWorkspaceMode::Create,
        )
        .await
        .unwrap();
        let mut session = ServiceCliSession::new(
            &mut client,
            ServiceSessionInfo {
                endpoint: format!("http://{addr}"),
                mode: GrpcWorkspaceMode::Create,
                format: DurabilityFormat::Binary,
                format_explicit: false,
            },
            false,
        );
        let mut output = Vec::new();
        session
            .handle_command(
                &mut output,
                "model.define User userId name:string:required",
                false,
            )
            .await
            .unwrap();
        session
            .handle_command(
                &mut output,
                "model.define Post postId title:string:required",
                false,
            )
            .await
            .unwrap();
        session
            .handle_command(
                &mut output,
                "link.define AUTHORED User Post authoredId year:int:required",
                false,
            )
            .await
            .unwrap();
        session
            .handle_command(&mut output, "let alice = node.create User name=Ada", false)
            .await
            .unwrap();
        session
            .handle_command(
                &mut output,
                "let post = node.create Post title=Notes",
                false,
            )
            .await
            .unwrap();
        session
            .handle_command(
                &mut output,
                "edge.create AUTHORED from=alice to=post year=2026",
                false,
            )
            .await
            .unwrap();
        session
            .handle_command(&mut output, "node.find User name=Ada", false)
            .await
            .unwrap();
        session
            .handle_command(&mut output, "node.find User name=Ada format=jsonl", false)
            .await
            .unwrap();
        session
            .handle_command(&mut output, "node.find User name=Ada format=table", false)
            .await
            .unwrap();
        session
            .handle_command(&mut output, "edge.find AUTHORED from=alice", false)
            .await
            .unwrap();
        session
            .handle_command(
                &mut output,
                "edge.find AUTHORED from=alice format=jsonl",
                false,
            )
            .await
            .unwrap();
        session
            .handle_command(
                &mut output,
                "edge.find AUTHORED from=alice format=table",
                false,
            )
            .await
            .unwrap();
        let graph_error = session
            .handle_command(&mut output, "node.find User name=Ada format=graph", false)
            .await
            .unwrap_err();
        assert!(
            graph_error
                .to_string()
                .contains("does not currently include traversal path rows")
        );
        session
            .handle_command(&mut output, "node.create Post title=alice", false)
            .await
            .unwrap();
        session
            .handle_command(&mut output, "node.find Post title=alice", false)
            .await
            .unwrap();
        session
            .handle_command(&mut output, "session.describe", false)
            .await
            .unwrap();
        session
            .handle_command(&mut output, "session.help", false)
            .await
            .unwrap();

        drop(session);
        drop(client);
        shutdown_tx.send(()).unwrap();
        server.await.unwrap().unwrap();

        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("Defined node model"));
        assert!(output.contains("Node User id=1 {name=Ada}"));
        assert!(output.contains(
            r#"{"id":1,"kind":"node","labels":["User"],"model":"User","props":{"name":"Ada"}}"#
        ));
        assert!(output.contains("| id | labels | name |"));
        assert!(output.contains("Node Post id=3 {title=alice}"));
        assert!(output.contains("Edge AUTHORED id=1 from=1 to=2 {year=2026}"));
        assert!(output.contains(
            r#"{"from":1,"id":1,"kind":"edge","model":"AUTHORED","props":{"year":2026},"to":2,"type":"AUTHORED"}"#
        ));
        assert!(output.contains("| id | from | to | type     | year |"));
        assert!(output.contains("Session Summary"));
        assert!(output.contains("Stored rows: 3 nodes, 1 edges"));
        assert!(output.contains("+------+----------+-------+"));
        assert!(output.contains("| node | User     | 1     |"));
        assert!(output.contains("| node | Post     | 2     |"));
        assert!(output.contains("| edge | AUTHORED | 1     |"));
        assert!(output.contains("Backend: gRPC workspace storage"));
        assert!(output.contains("Mode: create"));
        assert!(output.contains("Persistence format: binary (default)"));
        assert!(output.contains("Available commands in gRPC service mode:"));
        assert!(output.contains("let <name> = node.create"));
        assert!(output.contains("edge.create <LinkName> from=<id|binding> to=<id|binding>"));
        assert!(tempdir.path().join("cli-service-smoke.bin").exists());
    }

    #[test]
    fn guessed_assignments_type_from_the_text_alone() {
        let assignment = |key: &str, value: &str| KeyValueArg {
            key: key.to_string(),
            value: value.to_string(),
        };
        assert_eq!(
            guessed_assignments(vec![
                assignment("day", "2026-10-09"),
                assignment("note", "1"),
                // The last assignment to a key wins.
                assignment("note", "2026"),
                assignment("score", "1.5"),
                assignment("done", "true"),
            ]),
            BTreeMap::from([
                ("day".to_string(), json!("2026-10-09")),
                ("note".to_string(), json!(2026)),
                ("score".to_string(), json!(1.5)),
                ("done".to_string(), json!(true)),
            ])
        );
    }

    #[test]
    fn service_errors_print_the_message_without_the_grpc_status() {
        let text = |status| service_error(GrpcWorkspaceClientError::Status(Box::new(status)));
        assert_eq!(
            text(tonic::Status::invalid_argument(
                "constraint violation: missing required field 'when'"
            ))
            .to_string(),
            "constraint violation: missing required field 'when'"
        );
        assert_eq!(
            text(tonic::Status::unimplemented("no graph rows")).to_string(),
            grm_rs::GrmError::NotSupported("no graph rows").to_string()
        );
        assert_eq!(
            text(tonic::Status::permission_denied("schema inspect denied")).to_string(),
            "service error (PermissionDenied): schema inspect denied"
        );
        assert_eq!(
            text(tonic::Status::unavailable("")).to_string(),
            "service error (Unavailable)"
        );
    }

    #[test]
    fn visible_width_ignores_ansi_colors() {
        let colors = CliColors::for_terminal(true);
        assert_eq!(visible_width(&colors.type_name("User")), 4);
        assert_eq!(visible_width(&colors.property_name("name")), 4);
    }
}
