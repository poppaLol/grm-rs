use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{env, fs, io};

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

use grm_service_api::{
    GrpcServerTlsOptions, GrpcWorkspaceService, SecurityAuditRetention, SecurityPolicyReloader,
    ServiceSecurityConfig,
};
use tonic::transport::Server;

const GRM_SERVICE_SECURITY_PROFILE_ENV: &str = "GRM_SERVICE_SECURITY_PROFILE";
const GRM_SERVICE_SECURITY_CONFIG_ENV: &str = "GRM_SERVICE_SECURITY_CONFIG";
const GRM_SERVICE_AUDIT_MAX_EVENTS_ENV: &str = "GRM_SERVICE_AUDIT_MAX_EVENTS";
const GRM_SERVICE_AUDIT_MAX_BYTES_ENV: &str = "GRM_SERVICE_AUDIT_MAX_BYTES";
const GRM_SERVICE_AUDIT_MAX_AGE_DAYS_ENV: &str = "GRM_SERVICE_AUDIT_MAX_AGE_DAYS";
const GRM_SERVICE_MAX_SELECT_PATHS_ENV: &str = "GRM_SERVICE_MAX_SELECT_PATHS";

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let addr: SocketAddr = args
        .next()
        .unwrap_or_else(|| "127.0.0.1:50051".into())
        .parse()?;
    let workspace_root = prepare_workspace_root(args.next().map(PathBuf::from))?;

    let mut security = service_security_config_from_env(|key| env::var_os(key))?;
    if let Some(max_select_paths) = max_select_paths_from_env(|key| env::var_os(key))? {
        security = security.with_max_select_paths(max_select_paths);
    }
    println!(
        "a select may match at most {} paths ({GRM_SERVICE_MAX_SELECT_PATHS_ENV})",
        security.max_select_paths()
    );
    let security = security.with_durable_audit_retention(
        &workspace_root,
        audit_retention_from_env(|key| env::var_os(key))?,
    )?;
    security.validate_bind_addr(addr)?;
    // Taken after the durable audit store is selected so reloads are audited there.
    let reloader = security.policy_reloader();
    let service =
        GrpcWorkspaceService::with_local_workspace_root(&workspace_root, security).into_server();
    let tls = GrpcServerTlsOptions::from_env()?;
    let mut server = Server::builder();
    let transport = if let Some(tls) = tls {
        let requires_client_authentication = tls.requires_client_authentication();
        server = server.tls_config(tls.server_tls_config()?)?;
        if requires_client_authentication {
            "mutual TLS"
        } else {
            "TLS"
        }
    } else {
        "insecure local gRPC"
    };

    println!(
        "serving local GRM workspace gRPC shell on {addr}; workspace root: {}; transport: {transport}",
        workspace_root.display()
    );
    if let Some(reloader) = reloader {
        spawn_policy_reload_on_hangup(reloader)?;
    }
    server.add_service(service).serve(addr).await?;

    Ok(())
}

/// Reload certificate mappings and the permission table from the security
/// config file on SIGHUP. Only installed for the secured profile loaded from
/// `GRM_SERVICE_SECURITY_CONFIG`; other profiles keep the default SIGHUP
/// behaviour.
#[cfg(unix)]
fn spawn_policy_reload_on_hangup(reloader: SecurityPolicyReloader) -> io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};

    let mut hangups = signal(SignalKind::hangup())?;
    println!(
        "security policy reload: send SIGHUP to re-read {}",
        reloader.source().display()
    );
    tokio::spawn(async move {
        while hangups.recv().await.is_some() {
            let reloader = reloader.clone();
            match tokio::task::spawn_blocking(move || reloader.reload()).await {
                Ok(Ok(outcome)) => println!(
                    "security policy reloaded: {} -> {}",
                    outcome.previous_policy_version.as_deref().unwrap_or("none"),
                    outcome.policy_version.as_deref().unwrap_or("none"),
                ),
                Ok(Err(error)) => eprintln!("{error}; the previous policy remains active"),
                Err(_) => eprintln!(
                    "security policy reload task failed; the previous policy remains active"
                ),
            }
        }
    });
    Ok(())
}

#[cfg(not(unix))]
fn spawn_policy_reload_on_hangup(_reloader: SecurityPolicyReloader) -> io::Result<()> {
    println!("security policy reload on SIGHUP is not available on this platform");
    Ok(())
}

fn service_security_config_from_env(
    getenv: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> io::Result<ServiceSecurityConfig> {
    let config_path = getenv(GRM_SERVICE_SECURITY_CONFIG_ENV).map(PathBuf::from);
    let Some(profile) = getenv(GRM_SERVICE_SECURITY_PROFILE_ENV) else {
        if let Some(config_path) = config_path {
            return ServiceSecurityConfig::secured_from_config_file(config_path)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()));
        }
        return Ok(ServiceSecurityConfig::anonymous_local());
    };
    match profile.to_string_lossy().as_ref() {
        "anonymous_local" => Ok(ServiceSecurityConfig::anonymous_local()),
        "docker_local_insecure" => Ok(ServiceSecurityConfig::docker_local_insecure()),
        "secured" => match config_path {
            Some(config_path) => ServiceSecurityConfig::secured_from_config_file(config_path)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string())),
            None => Ok(ServiceSecurityConfig::secured()),
        },
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "{GRM_SERVICE_SECURITY_PROFILE_ENV} must be one of anonymous_local, docker_local_insecure, secured"
            ),
        )),
    }
}

/// How much audit history to keep. Unset values keep their default. An invalid value
/// stops the service rather than silently keeping less evidence than asked for.
fn audit_retention_from_env(
    getenv: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> io::Result<SecurityAuditRetention> {
    let positive = |key: &str| {
        getenv(key)
            .map(|value| {
                value
                    .to_str()
                    .and_then(|value| value.trim().parse::<u32>().ok())
                    .filter(|value| *value > 0)
                    .ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!("{key} must be a whole number from 1 to {}", u32::MAX),
                        )
                    })
            })
            .transpose()
    };
    let mut retention = SecurityAuditRetention::default();
    if let Some(events) = positive(GRM_SERVICE_AUDIT_MAX_EVENTS_ENV)? {
        retention.max_events = events as usize;
    }
    if let Some(bytes) = positive(GRM_SERVICE_AUDIT_MAX_BYTES_ENV)? {
        retention.max_bytes = bytes as usize;
    }
    if let Some(days) = positive(GRM_SERVICE_AUDIT_MAX_AGE_DAYS_ENV)? {
        retention.max_age = Duration::from_secs(u64::from(days) * 24 * 60 * 60);
    }
    Ok(retention)
}

/// The most paths one select may match, when the operator has set it. Unset
/// keeps the default. An invalid value stops the service rather than running
/// with a bound the operator did not ask for.
fn max_select_paths_from_env(
    getenv: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> io::Result<Option<usize>> {
    getenv(GRM_SERVICE_MAX_SELECT_PATHS_ENV)
        .map(|value| {
            value
                .to_str()
                .and_then(|value| value.trim().parse::<usize>().ok())
                .filter(|value| *value > 0)
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!(
                            "{GRM_SERVICE_MAX_SELECT_PATHS_ENV} must be a whole number from 1 \
                             to {}",
                            usize::MAX
                        ),
                    )
                })
        })
        .transpose()
}

fn prepare_workspace_root(explicit: Option<PathBuf>) -> io::Result<PathBuf> {
    let root = match explicit {
        Some(root) => root,
        None => default_workspace_root()?,
    };
    match fs::symlink_metadata(&root) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            create_private_workspace_root(&root)?;
        }
        Err(error) => return Err(error),
    }
    validate_workspace_root(&root)?;
    Ok(root)
}

fn default_workspace_root() -> io::Result<PathBuf> {
    default_workspace_root_from_env(|key| env::var_os(key))
}

fn default_workspace_root_from_env(
    getenv: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> io::Result<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        let base = getenv("LOCALAPPDATA")
            .or_else(|| getenv("APPDATA"))
            .map(PathBuf::from)
            .ok_or_else(missing_user_data_dir)?;
        Ok(base.join("GRM").join("service-workspaces"))
    }

    #[cfg(target_os = "macos")]
    {
        let home = getenv("HOME")
            .map(PathBuf::from)
            .ok_or_else(missing_user_data_dir)?;
        Ok(home
            .join("Library")
            .join("Application Support")
            .join("grm")
            .join("service-workspaces"))
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let base = getenv("XDG_DATA_HOME")
            .filter(|value| Path::new(value).is_absolute())
            .map(PathBuf::from)
            .or_else(|| getenv("HOME").map(|home| PathBuf::from(home).join(".local/share")))
            .ok_or_else(missing_user_data_dir)?;
        Ok(base.join("grm").join("service-workspaces"))
    }
}

fn missing_user_data_dir() -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        "workspace root must be provided when no per-user data directory is available",
    )
}

fn create_private_workspace_root(root: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700).create(root)
    }

    #[cfg(not(unix))]
    {
        fs::create_dir_all(root)
    }
}

fn validate_workspace_root(root: &Path) -> io::Result<()> {
    let symlink_metadata = fs::symlink_metadata(root)?;
    if symlink_metadata.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("workspace root '{}' must not be a symlink", root.display()),
        ));
    }
    if !symlink_metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("workspace root '{}' must be a directory", root.display()),
        ));
    }

    #[cfg(unix)]
    validate_unix_workspace_root(root, &symlink_metadata)?;

    Ok(())
}

#[cfg(unix)]
fn validate_unix_workspace_root(root: &Path, metadata: &fs::Metadata) -> io::Result<()> {
    let current_uid = unsafe { libc::geteuid() };
    if metadata.uid() != current_uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "workspace root '{}' must be owned by the current user",
                root.display()
            ),
        ));
    }

    let mode = metadata.permissions().mode();
    if mode & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "workspace root '{}' must not be accessible by group or other users",
                root.display()
            ),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_workspace_root_uses_per_user_data_directory() {
        let root = default_workspace_root_from_env(|key| match key {
            "XDG_DATA_HOME" => Some("/home/alice/.local/state".into()),
            "HOME" => Some("/home/alice".into()),
            _ => None,
        })
        .unwrap();

        assert!(root.ends_with(Path::new("grm").join("service-workspaces")));
        assert!(!root.starts_with(env::temp_dir()));
    }

    #[test]
    fn default_workspace_root_requires_user_data_directory() {
        let err = default_workspace_root_from_env(|_| None).unwrap_err();

        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn explicit_workspace_root_is_created_and_accepted() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("private-root");

        let prepared = prepare_workspace_root(Some(root.clone())).unwrap();

        assert_eq!(prepared, root);
        assert!(prepared.is_dir());
    }

    #[test]
    fn local_server_durable_audit_wiring_reopens_after_service_reconstruction() {
        let temp = tempfile::tempdir().unwrap();
        let root = prepare_workspace_root(Some(temp.path().join("private-root"))).unwrap();
        let security = ServiceSecurityConfig::anonymous_local()
            .with_durable_audit_store(&root)
            .unwrap();
        drop(GrpcWorkspaceService::with_local_workspace_root(
            &root, security,
        ));
        let security = ServiceSecurityConfig::anonymous_local()
            .with_durable_audit_store(&root)
            .unwrap();
        drop(GrpcWorkspaceService::with_local_workspace_root(
            &root, security,
        ));
        assert!(root.join("audit/store-metadata").is_file());
    }

    #[test]
    fn default_security_profile_is_anonymous_local() {
        let security = service_security_config_from_env(|_| None).unwrap();
        let public: SocketAddr = "0.0.0.0:50051".parse().unwrap();

        assert!(security.validate_bind_addr(public).is_err());
    }

    #[test]
    fn docker_local_insecure_profile_allows_container_bind() {
        let security = service_security_config_from_env(|key| {
            (key == GRM_SERVICE_SECURITY_PROFILE_ENV).then_some("docker_local_insecure".into())
        })
        .unwrap();
        let public: SocketAddr = "0.0.0.0:50051".parse().unwrap();

        assert!(security.validate_bind_addr(public).is_ok());
    }

    #[test]
    fn audit_retention_comes_from_the_environment_and_rejects_invalid_values() {
        assert_eq!(
            audit_retention_from_env(|_| None).unwrap(),
            SecurityAuditRetention::default()
        );

        let retention = audit_retention_from_env(|key| match key {
            GRM_SERVICE_AUDIT_MAX_EVENTS_ENV => Some("1000".into()),
            GRM_SERVICE_AUDIT_MAX_AGE_DAYS_ENV => Some("7".into()),
            _ => None,
        })
        .unwrap();
        assert_eq!(retention.max_events, 1000);
        assert_eq!(
            retention.max_bytes,
            SecurityAuditRetention::default().max_bytes
        );
        assert_eq!(retention.max_age, Duration::from_secs(7 * 24 * 60 * 60));

        for invalid in ["0", "-1", "lots", ""] {
            let error = audit_retention_from_env(|key| {
                (key == GRM_SERVICE_AUDIT_MAX_EVENTS_ENV).then_some(invalid.into())
            })
            .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{invalid:?}");
        }
    }

    #[test]
    fn the_select_path_bound_comes_from_the_environment_and_rejects_invalid_values() {
        assert_eq!(max_select_paths_from_env(|_| None).unwrap(), None);
        // Unset, the service keeps the runtime's default.
        assert_eq!(
            service_security_config_from_env(|_| None)
                .unwrap()
                .max_select_paths(),
            grm_rs::DEFAULT_MAX_SELECT_PATHS
        );

        let set = |value: &'static str| {
            max_select_paths_from_env(move |key| {
                (key == GRM_SERVICE_MAX_SELECT_PATHS_ENV).then_some(value.into())
            })
        };
        assert_eq!(set("250000").unwrap(), Some(250_000));
        assert_eq!(set(" 1 ").unwrap(), Some(1));
        for invalid in ["0", "-1", "lots", "", "1.5"] {
            let error = set(invalid).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{invalid:?}");
        }
    }

    #[test]
    fn unknown_security_profile_is_rejected() {
        let result = service_security_config_from_env(|key| {
            (key == GRM_SERVICE_SECURITY_PROFILE_ENV).then_some("surprise".into())
        });
        let Err(err) = result else {
            panic!("unknown security profile should be rejected");
        };

        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn security_config_file_selects_secured_profile() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("security.json");
        fs::write(
            &config,
            r#"{
              "certificate_mappings": [
                {
                  "fingerprint_sha256": "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f",
                  "principal": { "issuer": "local-demo", "subject": "client" }
                }
              ],
              "permission_table": {
                "version": "test-policy-v1",
                "assignments": [
                  {
                    "principal": { "issuer": "local-demo", "subject": "client" },
                    "scope": { "kind": "service" },
                    "permissions": [
                      { "action": "workspace.create", "resource": { "kind": "service" } }
                    ]
                  }
                ]
              }
            }"#,
        )
        .unwrap();

        let security = service_security_config_from_env(|key| match key {
            GRM_SERVICE_SECURITY_PROFILE_ENV => Some("secured".into()),
            GRM_SERVICE_SECURITY_CONFIG_ENV => Some(config.clone().into_os_string()),
            _ => None,
        })
        .unwrap();
        let public: SocketAddr = "0.0.0.0:50051".parse().unwrap();

        assert!(security.validate_bind_addr(public).is_ok());
    }

    #[test]
    fn invalid_security_config_file_is_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("security.json");
        fs::write(&config, r#"{"certificate_mappings":[]}"#).unwrap();

        let Err(err) = service_security_config_from_env(|key| match key {
            GRM_SERVICE_SECURITY_PROFILE_ENV => Some("secured".into()),
            GRM_SERVICE_SECURITY_CONFIG_ENV => Some(config.clone().into_os_string()),
            _ => None,
        }) else {
            panic!("invalid security config should be rejected");
        };

        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn workspace_root_rejects_non_directory_final_path() {
        let file = tempfile::NamedTempFile::new().unwrap();

        let err = prepare_workspace_root(Some(file.path().to_path_buf())).unwrap_err();

        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[cfg(unix)]
    #[test]
    fn workspace_root_rejects_symlink_final_path() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("target");
        let link = temp.path().join("link");
        fs::create_dir(&target).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let err = prepare_workspace_root(Some(link)).unwrap_err();

        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[cfg(unix)]
    #[test]
    fn workspace_root_rejects_group_or_other_accessible_directory() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("open-root");
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();

        let err = prepare_workspace_root(Some(root)).unwrap_err();

        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    }
}
