use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, BufRead, BufReader, IsTerminal, Write};
use std::path::PathBuf;

use grm_rs::runtime::{KeyValueArg, SessionCommand, parse_command_line};
use grm_rs::{
    CliSession, DefineEdgeRequest, DefineNodeRequest, EdgeCreateRequest, EdgeDeleteRequest,
    EdgeFindRequest, EdgeUpdateRequest, ExplainRequest, FieldSpec, FieldValueType,
    NodeCreateRequest, NodeDeleteRequest, NodeFindRequest, NodeUpdateRequest, ProfileRequest,
    PropertyPredicate, QueryRequest, QueryTerm, RuntimeField, RuntimeNodeModel, RuntimeRelModel,
    RuntimeSchemaListResponse, RuntimeValueType, StoredNode, StoredRel, TraversalDirection,
};
use grm_service_api::{
    DurabilityFormat, GrpcClientTlsOptions, GrpcWorkspaceClient, GrpcWorkspaceMode, proto,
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
    .map_err(service_error)?;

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
    /// Whether this session has already warned that the schema could not be read.
    schema_warning_shown: bool,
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
            schema_warning_shown: false,
        }
    }

    async fn handle_command<W: Write>(
        &mut self,
        writer: &mut W,
        line: &str,
        fail_fast: bool,
    ) -> grm_rs::Result<bool> {
        match parse_command_line(line)? {
            SessionCommand::Help => write_service_help(writer, &self.colors)?,
            SessionCommand::Exit => return Ok(true),
            SessionCommand::SessionDescribe { verbose } => {
                self.write_summary(writer, verbose).await?;
            }
            SessionCommand::ModelList | SessionCommand::LinkList => {
                let schema = self.client.schema_list().await.map_err(service_error)?;
                write_service_schema(
                    writer,
                    &schema.node_models,
                    &schema.edge_models,
                    &self.colors,
                )?;
            }
            SessionCommand::ModelDefine { args } => {
                let request = parse_model_define_args(args)?;
                self.client
                    .define_node(request)
                    .await
                    .map_err(service_error)?;
                writeln!(writer, "Defined node model")?;
            }
            SessionCommand::LinkDefine { args } => {
                let request = parse_link_define_args(args)?;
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
                let props = self
                    .typed_assignments(FieldOwner::Model, &model_name, assignments)
                    .await?;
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
                let format = service_output_format(&terms)?;
                if format == ServiceOutputFormat::Graph {
                    return Err(grm_rs::GrmError::NotSupported(
                        "format=graph is not supported in gRPC CLI mode because the service response does not currently include traversal path rows",
                    ));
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
                let id = parse_i64_or_binding(&id, "node id", &self.bindings)?;
                let props = self
                    .typed_assignments(FieldOwner::Model, &model_name, assignments)
                    .await?;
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
                let deleted = self
                    .client
                    .delete_node(NodeDeleteRequest {
                        model: model_name,
                        id: parse_i64_or_binding(&id, "node id", &self.bindings)?,
                    })
                    .await
                    .map_err(service_error)?;
                writeln!(writer, "Deleted node {} id={}", deleted.model, deleted.id)?;
            }
            SessionCommand::EdgeCreate {
                model_name,
                assignments,
            } => {
                let mut assignments = assignments;
                let from = take_required_id_or_binding(&mut assignments, "from", &self.bindings)?;
                let to = take_required_id_or_binding(&mut assignments, "to", &self.bindings)?;
                let props = self
                    .typed_assignments(FieldOwner::Link, &model_name, assignments)
                    .await?;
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
                let format = service_output_format(&terms)?;
                if format == ServiceOutputFormat::Graph {
                    return Err(grm_rs::GrmError::NotSupported(
                        "format=graph is only supported for graph-shaped node.find results and is not available in gRPC CLI mode",
                    ));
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
                let id = parse_i64_or_binding(&id, "edge id", &self.bindings)?;
                let props = self
                    .typed_assignments(FieldOwner::Link, &model_name, assignments)
                    .await?;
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
                let deleted = self
                    .client
                    .delete_edge(EdgeDeleteRequest {
                        model: model_name,
                        id: parse_i64_or_binding(&id, "edge id", &self.bindings)?,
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
                return Err(grm_rs::GrmError::Constraint(format!(
                    "unknown command: {line}"
                )));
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
            | SessionCommand::TxCommit
            | SessionCommand::ModelShow { .. }
            | SessionCommand::LinkShow { .. } => {
                let message = "command is local-only or not supported in gRPC service CLI mode yet";
                if fail_fast {
                    return Err(grm_rs::GrmError::NotSupported(message));
                }
                writeln!(
                    writer,
                    "Command is local-only or not supported in gRPC service CLI mode yet"
                )?;
            }
        }
        Ok(false)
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
            type_node_find_predicates(&mut request, &schema)?;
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
            Some(schema) => type_edge_find_predicates(&mut request, &schema)?,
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

    /// Types the `key=value` assignments of a service-mode write from the declared
    /// field types of the model or link being written; see `type_assignments`.
    async fn typed_assignments(
        &mut self,
        owner: FieldOwner,
        owner_name: &str,
        assignments: Vec<KeyValueArg>,
    ) -> grm_rs::Result<BTreeMap<String, Value>> {
        if assignments.is_empty() {
            return Ok(BTreeMap::new());
        }
        let schema = self.schema_for_typing().await;
        type_assignments(assignments, schema.as_ref(), owner, owner_name)
    }

    /// The schema used to type filter and assignment text. When it cannot be read
    /// (for example a principal without schema-inspect permission) values are sent
    /// as they were before schema typing existed, and the service answers under its
    /// strict contract. The first such failure in a session prints a warning to
    /// stderr, so a rejected typed value is not a mystery.
    async fn schema_for_typing(&mut self) -> Option<RuntimeSchemaListResponse> {
        match self.client.schema_list().await {
            Ok(schema) => Some(schema),
            Err(err) => {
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
    ) -> grm_rs::Result<()> {
        let schema = self.client.schema_list().await.map_err(service_error)?;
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
            ));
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
        "Local-only or unsupported in gRPC service mode: session.save/load/import/export, session.autocommit, session.compact, tx.begin/commit, free-form query parity, session.indexes, model.show, and link.show."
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

fn parse_model_define_args(args: Vec<String>) -> grm_rs::Result<DefineNodeRequest> {
    if args.len() < 2 {
        return Err(grm_rs::GrmError::Constraint(
            "usage: model.define <Name> <id_field> [field:type:required|optional ...]".into(),
        ));
    }
    Ok(DefineNodeRequest {
        name: args[0].clone(),
        id_field: args[1].clone(),
        fields: parse_field_args(&args[2..])?,
    })
}

fn parse_link_define_args(args: Vec<String>) -> grm_rs::Result<DefineEdgeRequest> {
    if args.len() < 4 {
        return Err(grm_rs::GrmError::Constraint(
            "usage: link.define <Name> <from_model> <to_model> <id_field> [field:type:required|optional ...]".into(),
        ));
    }
    Ok(DefineEdgeRequest {
        name: args[0].clone(),
        from_model: args[1].clone(),
        to_model: args[2].clone(),
        id_field: args[3].clone(),
        fields: parse_field_args(&args[4..])?,
    })
}

fn parse_field_args(args: &[String]) -> grm_rs::Result<Vec<FieldSpec>> {
    args.iter()
        .map(|arg| {
            let parts = arg.split(':').collect::<Vec<_>>();
            if parts.len() != 3 {
                return Err(grm_rs::GrmError::Constraint(format!(
                    "field spec '{arg}' must be name:type:required|optional"
                )));
            }
            Ok(FieldSpec {
                name: parts[0].to_string(),
                value_type: field_value_type(parts[1]).ok_or_else(|| {
                    grm_rs::GrmError::Constraint(format!(
                        "unsupported field type '{}' in '{arg}'; expected string, int, float, \
                         bool, bytes, decimal, date, datetime, duration, or uuid",
                        parts[1]
                    ))
                })?,
                required: match parts[2] {
                    "required" => true,
                    "optional" => false,
                    other => {
                        return Err(grm_rs::GrmError::Constraint(format!(
                            "unsupported field requirement '{other}'"
                        )));
                    }
                },
            })
        })
        .collect()
}

/// The field type a `model.define` or `link.define` keyword names. Keywords are
/// read by `RuntimeValueType::parse_keyword`, as the local session reads them.
fn field_value_type(keyword: &str) -> Option<FieldValueType> {
    Some(match RuntimeValueType::parse_keyword(keyword)? {
        RuntimeValueType::String => FieldValueType::String,
        RuntimeValueType::Int => FieldValueType::Int,
        RuntimeValueType::Float => FieldValueType::Float,
        RuntimeValueType::Bool => FieldValueType::Bool,
        RuntimeValueType::Bytes => FieldValueType::Bytes,
        RuntimeValueType::Decimal => FieldValueType::Decimal,
        RuntimeValueType::Date => FieldValueType::Date,
        RuntimeValueType::DateTime => FieldValueType::DateTime,
        RuntimeValueType::Duration => FieldValueType::Duration,
        RuntimeValueType::Uuid => FieldValueType::Uuid,
    })
}

/// Whether a write's assignments belong to a node model or to a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FieldOwner {
    Model,
    Link,
}

impl FieldOwner {
    fn kind(self) -> &'static str {
        match self {
            FieldOwner::Model => "model",
            FieldOwner::Link => "link",
        }
    }

    fn fields<'a>(
        self,
        schema: &'a RuntimeSchemaListResponse,
        name: &str,
    ) -> Option<&'a [RuntimeField]> {
        match self {
            FieldOwner::Model => schema
                .node_models
                .iter()
                .find(|model| model.name == name)
                .map(|model| model.fields.as_slice()),
            FieldOwner::Link => schema
                .edge_models
                .iter()
                .find(|model| model.name == name)
                .map(|model| model.fields.as_slice()),
        }
    }
}

/// Types the `key=value` assignments of a service-mode `node.create`, `node.update`,
/// `edge.create` or `edge.update` from the declared field types, as the local
/// session does, so the service receives canonical typed values. A later
/// assignment to the same field replaces an earlier one.
///
/// Without the schema, and for a model, link or field the schema does not know,
/// the type is guessed from the text alone as before, and the service reports
/// whatever is wrong under its strict contract.
fn type_assignments(
    assignments: Vec<KeyValueArg>,
    schema: Option<&RuntimeSchemaListResponse>,
    owner: FieldOwner,
    owner_name: &str,
) -> grm_rs::Result<BTreeMap<String, Value>> {
    let fields = schema
        .and_then(|schema| owner.fields(schema, owner_name))
        .unwrap_or_default();
    let mut props = BTreeMap::new();
    for assignment in assignments {
        let value = match fields.iter().find(|field| field.name == assignment.key) {
            Some(field) => {
                parse_field_text(field, &assignment.value, "field", owner.kind(), owner_name)?
            }
            None => parse_scalar(&assignment.value),
        };
        props.insert(assignment.key, value);
    }
    Ok(props)
}

/// Parses `raw` with the field's declared type through the shared
/// `parse_typed_value` rules the local session applies. A value that does not parse
/// is rejected with the field, its owner, the expected type and the reason.
fn parse_field_text(
    field: &RuntimeField,
    raw: &str,
    role: &str,
    owner_kind: &str,
    owner_name: &str,
) -> grm_rs::Result<Value> {
    field.value_type.parse_value(raw).map_err(|error| {
        let detail = match error {
            grm_rs::GrmError::Constraint(detail) => detail,
            other => other.to_string(),
        };
        grm_rs::GrmError::Constraint(format!(
            "{role} '{}' for {owner_kind} '{owner_name}' must be {}: {detail}, got '{raw}'",
            field.name,
            field.value_type.keyword(),
        ))
    })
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
        predicate.value = parse_field_text(field, raw, "predicate field", owner_kind, owner_name)?;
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

/// Takes the last `key=<id or binding>` out of an `edge.create`'s assignments.
fn take_required_id_or_binding(
    assignments: &mut Vec<KeyValueArg>,
    key: &str,
    bindings: &BTreeMap<String, i64>,
) -> grm_rs::Result<i64> {
    let mut raw = None;
    assignments.retain(|assignment| {
        if assignment.key == key {
            raw = Some(assignment.value.clone());
            false
        } else {
            true
        }
    });
    let raw = raw
        .ok_or_else(|| grm_rs::GrmError::Constraint(format!("edge.create requires {key}=<id>")))?;
    bindings
        .get(&raw)
        .copied()
        .or_else(|| raw.parse::<i64>().ok())
        .ok_or_else(|| grm_rs::GrmError::Constraint(format!("{key} must be an integer id")))
}

fn parse_i64(raw: &str, name: &str) -> grm_rs::Result<i64> {
    raw.parse::<i64>()
        .map_err(|_| grm_rs::GrmError::Constraint(format!("{name} must be an integer")))
}

fn parse_i64_or_binding(
    raw: &str,
    name: &str,
    bindings: &BTreeMap<String, i64>,
) -> grm_rs::Result<i64> {
    bindings
        .get(raw)
        .copied()
        .map(Ok)
        .unwrap_or_else(|| parse_i64(raw, name))
}

fn ensure_binding_available(bindings: &BTreeMap<String, i64>, binding: &str) -> grm_rs::Result<()> {
    if bindings.contains_key(binding) {
        return Err(grm_rs::GrmError::Constraint(format!(
            "binding '{binding}' already exists"
        )));
    }
    Ok(())
}

fn required_env(name: &str) -> grm_rs::Result<String> {
    std::env::var(name)
        .map_err(|_| grm_rs::GrmError::Constraint(format!("{name} must be set in gRPC mode")))
}

fn service_error(error: grm_service_api::GrpcWorkspaceClientError) -> grm_rs::GrmError {
    grm_rs::GrmError::Backend(error.to_string())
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

    fn assignment(key: &str, value: &str) -> KeyValueArg {
        KeyValueArg {
            key: key.to_string(),
            value: value.to_string(),
        }
    }

    fn schema_with_event_model() -> RuntimeSchemaListResponse {
        let field = |name: &str, value_type| RuntimeField {
            name: name.to_string(),
            value_type,
            required: false,
        };
        let model = RuntimeNodeModel::new(
            "Event",
            "eventId",
            grm_rs::BackendIdType::Int64,
            vec![
                field("day", RuntimeValueType::Date),
                field("note", RuntimeValueType::String),
            ],
        )
        .unwrap();
        RuntimeSchemaListResponse {
            node_models: vec![model],
            edge_models: Vec::new(),
            backend_id_type: grm_rs::BackendIdType::Int64,
        }
    }

    #[test]
    fn assignments_use_declared_field_types_when_the_schema_is_known() {
        let schema = schema_with_event_model();
        let props = type_assignments(
            vec![
                assignment("day", "2026-10-09"),
                assignment("note", "1"),
                assignment("note", "2026"),
                assignment("undeclared", "7"),
            ],
            Some(&schema),
            FieldOwner::Model,
            "Event",
        )
        .unwrap();
        assert_eq!(
            props,
            BTreeMap::from([
                (
                    "day".to_string(),
                    grm_rs::parse_typed_value(grm_rs::PrimitiveKind::Date, "2026-10-09").unwrap()
                ),
                // A string field keeps numeric-looking text; the last assignment wins.
                ("note".to_string(), json!("2026")),
                // A field the schema does not know is left for the service to report.
                ("undeclared".to_string(), json!(7)),
            ])
        );

        let error = type_assignments(
            vec![assignment("day", "tomorrow")],
            Some(&schema),
            FieldOwner::Model,
            "Event",
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("field 'day' for model 'Event' must be date")
                && error.contains("got 'tomorrow'"),
            "{error}"
        );
    }

    #[test]
    fn assignments_fall_back_to_guessed_types_without_the_schema() {
        let assignments = || {
            vec![
                assignment("day", "2026-10-09"),
                assignment("note", "2026"),
                assignment("score", "1.5"),
                assignment("done", "true"),
            ]
        };
        let guessed = BTreeMap::from([
            ("day".to_string(), json!("2026-10-09")),
            ("note".to_string(), json!(2026)),
            ("score".to_string(), json!(1.5)),
            ("done".to_string(), json!(true)),
        ]);
        // The schema could not be read.
        assert_eq!(
            type_assignments(assignments(), None, FieldOwner::Model, "Event").unwrap(),
            guessed
        );
        // The schema does not know the model or link; the service reports it.
        let schema = schema_with_event_model();
        for (owner, name) in [(FieldOwner::Model, "Other"), (FieldOwner::Link, "Event")] {
            assert_eq!(
                type_assignments(assignments(), Some(&schema), owner, name).unwrap(),
                guessed
            );
        }
    }

    #[test]
    fn field_type_keywords_cover_every_declared_type() {
        for keyword in [
            "string", "int", "float", "bool", "bytes", "decimal", "date", "datetime", "duration",
            "uuid",
        ] {
            let value_type = field_value_type(keyword).unwrap();
            assert_eq!(RuntimeValueType::from(value_type).keyword(), keyword);
        }
        assert_eq!(field_value_type("DateTime"), Some(FieldValueType::DateTime));
        assert_eq!(field_value_type("timestamp"), None);
    }

    #[test]
    fn visible_width_ignores_ansi_colors() {
        let colors = CliColors::for_terminal(true);
        assert_eq!(visible_width(&colors.type_name("User")), 4);
        assert_eq!(visible_width(&colors.property_name("name")), 4);
    }
}
