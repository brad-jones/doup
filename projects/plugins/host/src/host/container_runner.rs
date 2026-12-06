//! Runs the short lived containers that guests request through `doup:plugin/host-api`.
//!
//! Containers are managed with [testcontainers], which despite the name is simply an ergonomic
//! wrapper around the Docker API that suits our "start, wait for exit, collect output, remove"
//! lifecycle. The usual `DOCKER_HOST` etc. environment variables are honoured.
//!
//! A container never reaches the network directly, unless the bot config has disabled the proxy (see
//! [`ContainerNetwork::Direct`]). With [`ContainerNetwork::Proxied`] a [`SidecarProxy`] is started
//! first, on a new internal network that only the container & the proxy are on, & the container reaches everything
//! through it, see [`crate::network`]. Otherwise the container has no network at all.

use super::state::host_api::{self, RunOutput, RunRequest};
use doup_proxy::spec::{CacheOptions, GithubIdToken, ProxyConfig, ProxyEvent, SessionSpec};
use doup_proxy::{CA_CERT_PATH, CACHE_DIR as PROXY_CACHE_DIR, PROXY_ALIAS};
use futures_util::StreamExt;
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use testcontainers::bollard::Docker;
use testcontainers::bollard::container::LogOutput;
use testcontainers::bollard::models::{
  ContainerCreateBody, EndpointSettings, HostConfig, Mount as DockerMount, MountType, NetworkConnectRequest,
  NetworkCreateRequest, NetworkingConfig,
};
use testcontainers::bollard::query_parameters::{AttachContainerOptions, CreateImageOptions, RemoveContainerOptions};
use testcontainers::core::logs::LogFrame;
use testcontainers::core::wait::ExitWaitStrategy;
use testcontainers::core::{AccessMode, Mount, WaitFor};
use testcontainers::runners::AsyncRunner;
use testcontainers::{ContainerAsync, GenericImage, ImageExt};
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::sync::{OnceCell, oneshot};
use tracing::{debug, warn};

/// Where the guest's workspace is mounted inside the container.
const WORKSPACE_DIR: &str = "/workspace";

/// Where the guest's `/container-init` dir is mounted inside the container.
const INIT_DIR: &str = "/container-init";

/// Where the cache dir is mounted inside the container.
const CACHE_DIR: &str = "/container-cache";

/// The longest a container may take, including pulling its image, before it is killed.
const RUN_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// How much of a failed command's stderr is included in the error returned to the guest.
const MAX_ERROR_STDERR: usize = 4096;

/// The longest a sidecar proxy may take to start, including pulling its image.
const PROXY_START_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// Isolated bridge gateways, which keep a plugin's network from reaching the host, came with Docker Engine 28.
const MIN_DOCKER_MAJOR: u64 = 28;

/// Everything doup creates in docker is labelled with this.
const MANAGED_LABEL: (&str, &str) = ("dev.doup.managed", "true");

/// Every way running a container can fail.
#[derive(Debug, thiserror::Error)]
pub enum ContainerError {
  #[error("running containers is not permitted here")]
  NotPermitted,

  #[error("a container command must be given")]
  EmptyCommand,

  /// The container could not be created, started or inspected, `action` describes which.
  /// Boxed as a `TestcontainersError` is large and would bloat every `Result`.
  #[error("failed to {action} {image}")]
  Runtime { image: String, action: &'static str, source: Box<testcontainers::TestcontainersError> },

  /// The container's sidecar proxy could not be started.
  #[error("failed to start the proxy for {image}")]
  Proxy { image: String, source: Box<ProxyError> },

  /// The command ran but did not exit successfully, `code` is none if the runtime didn't report one.
  #[error(
    "`{command}` in {image} exited with code {}",
    code.map_or_else(|| "unknown".to_string(), |code| code.to_string())
  )]
  Exited { image: String, command: String, code: Option<i64>, stdout: String, stderr: String },
}

/// The guest only sees `run-error`, which can't nest, so a runtime failure's causes are flattened into its message.
impl From<ContainerError> for host_api::RunError {
  fn from(error: ContainerError) -> Self {
    match error {
      ContainerError::NotPermitted => Self::NotPermitted,
      ContainerError::EmptyCommand => Self::InvalidRequest(error.to_string()),
      ContainerError::Runtime { .. } | ContainerError::Proxy { .. } => Self::Runtime(error_chain(&error)),
      ContainerError::Exited { code, stdout, stderr, .. } => {
        Self::Exited(host_api::RunExit { code, stdout, stderr: tail(stderr.trim_end(), MAX_ERROR_STDERR).to_string() })
      }
    }
  }
}

/// Whether a session's guest may run containers via `doup:plugin/host-api`.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum ContainerPolicy {
  /// Every `run` is rejected.
  #[default]
  Denied,

  /// Containers may be run, with these host directories mounted into them.
  Allowed {
    /// The name of the plugin running the containers, attached to the log output of each one.
    plugin: String,
    mounts: ContainerMounts,
    /// How the containers reach the network.
    network: ContainerNetwork,
  },
}

/// How a container reaches the network.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum ContainerNetwork {
  /// Not at all.
  #[default]
  None,

  /// Only through a sidecar proxy, see [`Sidecar`].
  Proxied(Arc<Sidecar>),

  /// Straight onto Docker's default network, with no proxy: no rules are enforced. Only for when the bot config has
  /// disabled the proxy.
  Direct,
}

/// The sidecar proxy run beside every container, see [`crate::network`].
#[derive(Debug, Clone, PartialEq)]
pub struct Sidecar {
  /// The plugin running the containers, attached to the proxy's logs.
  pub plugin: String,
  /// The proxy's image.
  pub image: String,
  /// The plugin's view of the network.
  pub session: SessionSpec,
  /// The shared response cache's dir on the host & its limits, `None` when it's off.
  pub cache: Option<(PathBuf, CacheOptions)>,
  /// For OIDC secrets.
  pub id_token: Option<GithubIdToken>,
}

/// Every way starting a sidecar proxy can fail.
#[derive(Debug, thiserror::Error)]
pub enum ProxyError {
  #[error("failed to {action}")]
  Docker { action: &'static str, source: testcontainers::bollard::errors::Error },

  #[error(
    "Docker Engine {MIN_DOCKER_MAJOR} or newer is needed to isolate plugin containers from the host, found {version}"
  )]
  DockerTooOld { version: String },

  #[error("the proxy has no address on its network")]
  NoAddress,

  #[error("the proxy did not start: {0}")]
  NotReady(String),

  #[error("timed out starting the proxy")]
  Timeout,

  #[error("failed to talk to the proxy")]
  Io(#[from] std::io::Error),
}

/// The host directories mounted into every container a guest runs.
#[derive(Debug, Clone, PartialEq)]
pub struct ContainerMounts {
  /// Mounted at `/workspace`, this should be the same dir the guest sees as `/workspace`.
  pub workspace: PathBuf,

  /// Should match the permissions the guest has to `/workspace`.
  pub workspace_access: AccessMode,

  /// Mounted at `/container-init`, this should be the same dir the guest sees as `/container-init`.
  pub init: PathBuf,

  /// How containers may access `/container-init`, usually read-only as it only holds what the guest hands to them.
  pub init_access: AccessMode,

  /// Mounted read-write at `/container-cache`. Unlike the other dirs the guest has no view of it, it's
  /// only seen by containers, so whatever one writes (eg: downloads) is there for the next.
  /// The host attaches no meaning to the contents, how long this dir lives is up to whoever creates it.
  pub cache: PathBuf,
}

/// Runs `request` to completion, as permitted by `policy`.
pub async fn run(policy: &ContainerPolicy, request: RunRequest) -> Result<RunOutput, ContainerError> {
  let ContainerPolicy::Allowed { plugin, mounts, network } = policy else {
    return Err(ContainerError::NotPermitted);
  };
  if request.command.is_empty() {
    return Err(ContainerError::EmptyCommand);
  }

  let proxy = match network {
    ContainerNetwork::None | ContainerNetwork::Direct => None,
    ContainerNetwork::Proxied(sidecar) => Some(
      SidecarProxy::start(sidecar)
        .await
        .map_err(|source| ContainerError::Proxy { image: request.image.clone(), source: Box::new(source) })?,
    ),
  };
  let output = async {
    let direct = matches!(network, ContainerNetwork::Direct);
    let container =
      start(plugin, mounts, &request, proxy.as_ref(), direct).await.map_err(runtime_error(&request, "run"))?;
    let output = collect(&container, &request).await;
    if let Err(err) = container.rm().await {
      warn!(image = %request.image, error = &err as &dyn std::error::Error, "failed to remove a container");
    }
    output
  }
  .await;
  if let Some(proxy) = proxy {
    proxy.stop().await;
  }
  output
}

/// Creates & starts the container, returning once its command has exited.
async fn start(
  plugin: &str,
  mounts: &ContainerMounts,
  request: &RunRequest,
  proxy: Option<&SidecarProxy>,
  direct: bool,
) -> testcontainers::core::error::Result<ContainerAsync<GenericImage>> {
  let (name, tag) = split_image(&request.image);
  let mut image = GenericImage::new(name, tag).with_wait_for(WaitFor::exit(ExitWaitStrategy::new()));
  if let Some(entrypoint) = &request.entrypoint {
    image = image.with_entrypoint(entrypoint);
  }

  let (plugin, log_image) = (plugin.to_owned(), request.image.clone());
  let mut container = image
    .with_cmd(&request.command)
    .with_working_dir(request.working_dir.as_deref().unwrap_or(WORKSPACE_DIR))
    .with_mount(Mount::bind_mount(path_str(&mounts.workspace), WORKSPACE_DIR).with_access_mode(mounts.workspace_access))
    .with_mount(Mount::bind_mount(path_str(&mounts.init), INIT_DIR).with_access_mode(mounts.init_access))
    .with_mount(Mount::bind_mount(path_str(&mounts.cache), CACHE_DIR))
    .with_label("dev.doup.managed", "true")
    .with_startup_timeout(RUN_TIMEOUT)
    .with_log_consumer(move |frame: &LogFrame| stream_log(&plugin, &log_image, frame));
  for (key, value) in &request.env {
    container = container.with_env_var(key, value);
  }
  container = match proxy {
    // Its only route anywhere is the proxy, set last so the plugin can't point the container elsewhere.
    Some(proxy) => {
      for (key, value) in doup_proxy::proxy_env() {
        container = container.with_env_var(key, value);
      }
      container.with_network(proxy.network()).with_mount(
        Mount::bind_mount(path_str(proxy.ca_file.path()), CA_CERT_PATH).with_access_mode(AccessMode::ReadOnly),
      )
    }
    None if direct => container,
    None => container.with_network("none"),
  };
  if let Some(user) = workspace_owner(&mounts.workspace) {
    container = container.with_user(user);
  }

  container.start().await
}

/// A [`Sidecar`] proxy that's running, on a network of its own. Must be [`Self::stop`]ped, one that's dropped instead
/// (eg: the run was cancelled) is removed in the background, as well as it can be.
struct SidecarProxy {
  docker: Docker,
  /// The internal network the proxy & the container it serves are on, `None` once removed.
  network: Option<String>,
  container: Option<String>,
  /// The proxy's stdin, it stops once this is closed. In a mutex only to make it `Sync`.
  stdin: Option<tokio::sync::Mutex<Pin<Box<dyn AsyncWrite + Send>>>>,
  /// The proxy's CA certificate, mounted into the container it serves.
  ca_file: tempfile::NamedTempFile,
}

/// Whether the Docker Engine is new enough, checked once per process.
static DOCKER_CHECKED: OnceCell<()> = OnceCell::const_new();

impl SidecarProxy {
  async fn start(sidecar: &Sidecar) -> Result<Self, ProxyError> {
    let docker_error = |action| move |source| ProxyError::Docker { action, source };
    let docker = Docker::connect_with_defaults().map_err(docker_error("connect to docker"))?;
    DOCKER_CHECKED
      .get_or_try_init(|| async {
        let version = docker.version().await.map_err(docker_error("get the docker version"))?;
        let version = version.version.unwrap_or_default();
        let major = version.split('.').next().and_then(|major| major.parse::<u64>().ok());
        match major {
          Some(major) if major >= MIN_DOCKER_MAJOR => Ok(()),
          _ => Err(ProxyError::DockerTooOld { version }),
        }
      })
      .await?;

    // Everything that can fail without leaving anything behind comes before the network is created.
    let ca_file = tempfile::NamedTempFile::new()?;
    let random = doup_config::resolve::new_placeholder();
    let network = format!("doup-{}", &random[doup_proxy::PLACEHOLDER_PREFIX.len()..][..12]);
    docker
      .create_network(NetworkCreateRequest {
        name: network.clone(),
        internal: Some(true),
        labels: Some(HashMap::from([(MANAGED_LABEL.0.to_string(), MANAGED_LABEL.1.to_string())])),
        // Otherwise the host has an address on the network & the container could reach its services directly.
        options: Some(HashMap::from([
          ("com.docker.network.bridge.gateway_mode_ipv4".to_string(), "isolated".to_string()),
          ("com.docker.network.bridge.gateway_mode_ipv6".to_string(), "isolated".to_string()),
        ])),
        ..Default::default()
      })
      .await
      .map_err(docker_error("create the plugin's network"))?;

    let mut proxy = Self { docker, network: Some(network), container: None, stdin: None, ca_file };
    match tokio::time::timeout(PROXY_START_TIMEOUT, proxy.run(sidecar)).await {
      Ok(Ok(())) => Ok(proxy),
      Ok(Err(err)) => {
        proxy.stop().await;
        Err(err)
      }
      Err(_) => {
        proxy.stop().await;
        Err(ProxyError::Timeout)
      }
    }
  }

  /// The internal network the proxy & the container it serves are on.
  fn network(&self) -> &str {
    self.network.as_deref().unwrap_or_default()
  }

  /// Runs the proxy, returning once it's ready.
  async fn run(&mut self, sidecar: &Sidecar) -> Result<(), ProxyError> {
    let docker_error = |action| move |source| ProxyError::Docker { action, source };
    let network = self.network().to_string();
    if self.docker.inspect_image(&sidecar.image).await.is_err() {
      let (from_image, tag) = split_image(&sidecar.image);
      let options = CreateImageOptions {
        from_image: Some(from_image.to_string()),
        tag: Some(tag.to_string()),
        ..Default::default()
      };
      let mut pull = self.docker.create_image(Some(options), None, None);
      while let Some(progress) = pull.next().await {
        progress.map_err(docker_error("pull the proxy's image"))?;
      }
    }

    let cache = sidecar.cache.as_ref();
    let config = ContainerCreateBody {
      image: Some(sidecar.image.clone()),
      labels: Some(HashMap::from([(MANAGED_LABEL.0.to_string(), MANAGED_LABEL.1.to_string())])),
      // As the cache's owner, so what it writes there stays owned by them.
      user: Some(cache.and_then(|(dir, _)| workspace_owner(dir)).unwrap_or_else(|| "65534:65534".to_string())),
      attach_stdin: Some(true),
      attach_stdout: Some(true),
      attach_stderr: Some(true),
      open_stdin: Some(true),
      stdin_once: Some(true),
      tty: Some(false),
      host_config: Some(HostConfig {
        network_mode: Some(network.clone()),
        cap_drop: Some(vec!["ALL".to_string()]),
        security_opt: Some(vec!["no-new-privileges".to_string()]),
        readonly_rootfs: Some(true),
        mounts: cache.map(|(dir, _)| {
          vec![DockerMount {
            target: Some(PROXY_CACHE_DIR.to_string()),
            source: Some(path_str(dir)),
            typ: Some(MountType::BIND),
            read_only: Some(false),
            ..Default::default()
          }]
        }),
        ..Default::default()
      }),
      networking_config: Some(NetworkingConfig {
        endpoints_config: Some(HashMap::from([(
          network.clone(),
          EndpointSettings { aliases: Some(vec![PROXY_ALIAS.to_string()]), ..Default::default() },
        )])),
      }),
      ..Default::default()
    };
    let id = self
      .docker
      .create_container(None::<testcontainers::bollard::query_parameters::CreateContainerOptions>, config)
      .await
      .map_err(docker_error("create the proxy's container"))?
      .id;
    self.container = Some(id.clone());
    // Its route to the internet.
    let bridge = NetworkConnectRequest { container: id.clone(), endpoint_config: None };
    self.docker.connect_network("bridge", bridge).await.map_err(docker_error("connect the proxy to the internet"))?;

    let options =
      AttachContainerOptions { stdin: true, stdout: true, stderr: true, stream: true, ..Default::default() };
    let attached =
      self.docker.attach_container(&id, Some(options)).await.map_err(docker_error("attach to the proxy"))?;
    self.stdin = Some(tokio::sync::Mutex::new(attached.input));
    let ready = forward_events(sidecar.plugin.clone(), attached.output);
    self.docker.start_container(&id, None).await.map_err(docker_error("start the proxy"))?;

    let inspected = self.docker.inspect_container(&id, None).await.map_err(docker_error("inspect the proxy"))?;
    let endpoint = inspected.network_settings.and_then(|settings| settings.networks?.remove(&network));
    let address = endpoint
      .and_then(|endpoint| endpoint.ip_address.filter(|ip| !ip.is_empty()).or(endpoint.global_ipv6_address))
      .and_then(|ip| ip.parse().ok())
      .ok_or(ProxyError::NoAddress)?;

    // The config holds secrets, so it only ever goes over stdin, never in the env or args.
    let config = ProxyConfig {
      listen_address: address,
      port: doup_proxy::PROXY_PORT,
      session: sidecar.session.clone(),
      cache: cache.map(|(_, options)| *options),
      id_token: sidecar.id_token.clone(),
    };
    let mut line = serde_json::to_vec(&config).map_err(std::io::Error::other)?;
    line.push(b'\n');
    let mut stdin = self.stdin.as_ref().ok_or(ProxyError::NotReady("its stdin is closed".into()))?.lock().await;
    stdin.write_all(&line).await?;
    stdin.flush().await?;
    drop(stdin);

    let ca = ready.await.unwrap_or_else(|_| Err("it exited".to_string())).map_err(ProxyError::NotReady)?;
    self.ca_file.write_all(ca.as_bytes())?;
    self.ca_file.flush()?;
    readable_by_all(self.ca_file.path())?;
    Ok(())
  }

  /// Stops & removes the proxy & its network. Never fails, what can't be removed is logged.
  async fn stop(mut self) {
    if let Some(stdin) = self.stdin.take() {
      let _ = stdin.into_inner().shutdown().await;
    }
    remove(&self.docker, self.container.take(), self.network.take()).await;
  }
}

impl Drop for SidecarProxy {
  fn drop(&mut self) {
    let (container, network) = (self.container.take(), self.network.take());
    if (container.is_some() || network.is_some())
      && let Ok(runtime) = tokio::runtime::Handle::try_current()
    {
      let docker = self.docker.clone();
      runtime.spawn(async move { remove(&docker, container, network).await });
    }
  }
}

/// Removes a proxy's container & network, logging what can't be removed.
async fn remove(docker: &Docker, container: Option<String>, network: Option<String>) {
  if let Some(id) = container {
    let options = RemoveContainerOptions { force: true, ..Default::default() };
    if let Err(err) = docker.remove_container(&id, Some(options)).await {
      warn!(container = %id, error = &err as &dyn std::error::Error, "failed to remove a proxy container");
    }
  }
  if let Some(network) = network
    && let Err(err) = docker.remove_network(&network).await
  {
    warn!(network = %network, error = &err as &dyn std::error::Error, "failed to remove a plugin network");
  }
}

/// Reads the proxy's events: its CA certificate (or why it failed) once it's ready, then its logs.
fn forward_events(
  plugin: String,
  mut output: Pin<
    Box<dyn futures_util::Stream<Item = Result<LogOutput, testcontainers::bollard::errors::Error>> + Send>,
  >,
) -> oneshot::Receiver<Result<String, String>> {
  let (ready, receiver) = oneshot::channel();
  tokio::spawn(async move {
    let mut ready = Some(ready);
    let mut buffer = Vec::new();
    while let Some(Ok(output)) = output.next().await {
      match output {
        LogOutput::StdOut { message } => {
          buffer.extend_from_slice(&message);
          while let Some(end) = buffer.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = buffer.drain(..=end).collect();
            match serde_json::from_slice::<ProxyEvent>(&line) {
              Ok(ProxyEvent::Ready { ca_cert_pem, .. }) => {
                if let Some(ready) = ready.take() {
                  let _ = ready.send(Ok(ca_cert_pem));
                }
              }
              Ok(ProxyEvent::Log(entry)) => doup_proxy::session::trace(&plugin, &entry),
              Ok(ProxyEvent::Error { message }) => match ready.take() {
                Some(ready) => _ = ready.send(Err(message)),
                None => warn!(plugin, "the proxy failed: {message}"),
              },
              Err(_) => debug!(plugin, "proxy: {}", String::from_utf8_lossy(&line).trim_end()),
            }
          }
        }
        LogOutput::StdErr { message } => {
          for line in String::from_utf8_lossy(&message).lines().filter(|line| !line.trim().is_empty()) {
            debug!(plugin, "proxy: {line}");
          }
        }
        _ => {}
      }
    }
    if let Some(ready) = ready.take() {
      let _ = ready.send(Err("it exited before it was ready".to_string()));
    }
  });
  receiver
}

/// The CA certificate is read by the container as whoever it runs as.
#[cfg(unix)]
fn readable_by_all(path: &Path) -> std::io::Result<()> {
  use std::os::unix::fs::PermissionsExt;
  std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644))
}

#[cfg(not(unix))]
fn readable_by_all(_path: &Path) -> std::io::Result<()> {
  Ok(())
}

/// Reads the output of an exited container, failing if its command exited with a non-zero code.
async fn collect(container: &ContainerAsync<GenericImage>, request: &RunRequest) -> Result<RunOutput, ContainerError> {
  let exit_code = container.exit_code().await.map_err(runtime_error(request, "get the exit code of"))?;
  let stdout = container.stdout_to_vec().await.map_err(runtime_error(request, "read the stdout of"))?;
  let stderr = container.stderr_to_vec().await.map_err(runtime_error(request, "read the stderr of"))?;
  let stdout = String::from_utf8_lossy(&stdout).into_owned();
  let stderr = String::from_utf8_lossy(&stderr).into_owned();

  match exit_code {
    Some(0) => Ok(RunOutput { stdout, stderr }),
    code => Err(ContainerError::Exited {
      image: request.image.clone(),
      command: request.command.join(" "),
      code,
      stdout,
      stderr,
    }),
  }
}

/// Wraps a testcontainers error as a [`ContainerError::Runtime`] while trying to `action` the request's image.
fn runtime_error(
  request: &RunRequest,
  action: &'static str,
) -> impl FnOnce(testcontainers::TestcontainersError) -> ContainerError {
  let image = request.image.clone();
  move |source| ContainerError::Runtime { image, action, source: Box::new(source) }
}

/// Renders `error` & every one of its causes, separated by `: `.
fn error_chain(error: &dyn std::error::Error) -> String {
  std::iter::successors(Some(error), |err| err.source()).map(ToString::to_string).collect::<Vec<_>>().join(": ")
}

/// Splits an image reference into the name & tag testcontainers wants, which it rejoins with a `:`.
///
/// The tag is whatever follows the last `:` of the final path segment, so a digest such as
/// `rust@sha256:abc` splits into `rust@sha256` & `abc`, which rejoin to the original reference.
fn split_image(image: &str) -> (&str, &str) {
  let last_segment = image.rfind('/').map_or(0, |i| i + 1);
  match image[last_segment..].rfind(':') {
    Some(i) => (&image[..last_segment + i], &image[last_segment + i + 1..]),
    None => (image, "latest"),
  }
}

/// Docker wants mount sources as strings, a lossy conversion only matters for non UTF-8 paths.
fn path_str(path: &Path) -> String {
  path.to_string_lossy().into_owned()
}

/// The `uid:gid` owning `workspace`, so files the container creates there aren't owned by root.
#[cfg(unix)]
fn workspace_owner(workspace: &Path) -> Option<String> {
  use std::os::unix::fs::MetadataExt;
  std::fs::metadata(workspace).ok().map(|m| format!("{}:{}", m.uid(), m.gid()))
}

/// Docker Desktop maps file ownership itself on other platforms.
#[cfg(not(unix))]
fn workspace_owner(_workspace: &Path) -> Option<String> {
  None
}

/// Emits container output as DEBUG events, skipping lines that are only whitespace.
fn stream_log(plugin: &str, image: &str, frame: &LogFrame) {
  let bytes = match frame {
    LogFrame::StdOut(bytes) | LogFrame::StdErr(bytes) => bytes,
  };
  for line in String::from_utf8_lossy(bytes).lines().filter(|line| !line.trim().is_empty()) {
    debug!(plugin, image, "{line}");
  }
}

/// The last `max` bytes of `text`, adjusted to a char boundary.
fn tail(text: &str, max: usize) -> &str {
  let mut start = text.len().saturating_sub(max);
  while !text.is_char_boundary(start) {
    start += 1;
  }
  &text[start..]
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn images_are_split_into_name_and_tag() {
    assert_eq!(split_image("rust"), ("rust", "latest"));
    assert_eq!(split_image("rust:slim"), ("rust", "slim"));
    assert_eq!(split_image("docker.io/library/rust:1.90-slim"), ("docker.io/library/rust", "1.90-slim"));
    assert_eq!(split_image("localhost:5000/rust"), ("localhost:5000/rust", "latest"));
    assert_eq!(split_image("localhost:5000/rust:slim"), ("localhost:5000/rust", "slim"));
    assert_eq!(split_image("rust@sha256:abc"), ("rust@sha256", "abc"));
  }

  #[test]
  fn tail_keeps_the_end_on_a_char_boundary() {
    assert_eq!(tail("hello", 10), "hello");
    assert_eq!(tail("hello", 3), "llo");
    assert_eq!(tail("aé", 1), "");
  }

  fn request(command: &[&str]) -> RunRequest {
    RunRequest {
      image: "docker.io/library/busybox:stable".to_string(),
      entrypoint: None,
      command: command.iter().map(ToString::to_string).collect(),
      env: vec![("GREETING".to_string(), "hello".to_string())],
      working_dir: None,
    }
  }

  /// Whether a container runtime is reachable, tests that need one are skipped otherwise.
  async fn docker_available() -> bool {
    let Ok(docker) = testcontainers::bollard::Docker::connect_with_defaults() else { return false };
    let available = docker.ping().await.is_ok();
    if !available {
      eprintln!("skipped, docker is unavailable");
    }
    available
  }

  #[tokio::test]
  async fn runs_are_denied_by_default() {
    let err = run(&ContainerPolicy::Denied, request(&["true"])).await.unwrap_err();
    assert!(matches!(err, ContainerError::NotPermitted), "{err}");
    assert!(matches!(host_api::RunError::from(err), host_api::RunError::NotPermitted));
  }

  #[test]
  fn exits_keep_the_tail_of_stderr_for_the_guest() {
    let err = ContainerError::Exited {
      image: "busybox".to_string(),
      command: "false".to_string(),
      code: Some(1),
      stdout: "out".to_string(),
      stderr: format!("{}tail\n", "x".repeat(MAX_ERROR_STDERR)),
    };
    assert_eq!(err.to_string(), "`false` in busybox exited with code 1");
    let host_api::RunError::Exited(exit) = host_api::RunError::from(err) else { panic!("expected an exit") };
    assert_eq!((exit.code, exit.stdout.as_str(), exit.stderr.len()), (Some(1), "out", MAX_ERROR_STDERR));
    assert!(exit.stderr.ends_with("tail"), "{}", exit.stderr);
  }

  #[tokio::test]
  async fn runs_against_the_mounted_dirs() {
    if !docker_available().await {
      return;
    }
    let (workspace, init, cache) =
      (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(init.path().join("run.sh"), "echo \"$GREETING from $(pwd)\" | tee out.txt\n").unwrap();
    let policy = ContainerPolicy::Allowed {
      plugin: "test".to_string(),
      mounts: ContainerMounts {
        workspace: workspace.path().to_path_buf(),
        workspace_access: AccessMode::ReadWrite,
        init: init.path().to_path_buf(),
        init_access: AccessMode::ReadOnly,
        cache: cache.path().to_path_buf(),
      },
      network: ContainerNetwork::None,
    };

    let output = run(&policy, request(&["sh", "/container-init/run.sh"])).await.unwrap();
    assert_eq!(output.stdout, "hello from /workspace\n");
    let out = workspace.path().join("out.txt");
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "hello from /workspace\n");
    #[cfg(unix)]
    {
      use std::os::unix::fs::MetadataExt;
      let (dir, file) = (std::fs::metadata(workspace.path()).unwrap(), std::fs::metadata(&out).unwrap());
      assert_eq!((file.uid(), file.gid()), (dir.uid(), dir.gid()));
    }

    let err = run(&policy, request(&["touch", "/container-init/new"])).await.unwrap_err();
    assert!(matches!(err, ContainerError::Exited { code: Some(1), .. }), "{err}");
    assert!(!init.path().join("new").exists());

    // The cache is writable & persists between runs.
    run(&policy, request(&["sh", "-c", "echo cached > /container-cache/hit"])).await.unwrap();
    let output = run(&policy, request(&["cat", "/container-cache/hit"])).await.unwrap();
    assert_eq!(output.stdout, "cached\n");
  }

  #[tokio::test]
  async fn a_failed_command_is_an_error() {
    if !docker_available().await {
      return;
    }
    let (workspace, init, cache) =
      (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let policy = ContainerPolicy::Allowed {
      plugin: "test".to_string(),
      mounts: ContainerMounts {
        workspace: workspace.path().to_path_buf(),
        workspace_access: AccessMode::ReadOnly,
        init: init.path().to_path_buf(),
        init_access: AccessMode::ReadOnly,
        cache: cache.path().to_path_buf(),
      },
      network: ContainerNetwork::None,
    };

    let err = run(&policy, request(&["sh", "-c", "echo oops >&2; exit 3"])).await.unwrap_err();
    assert!(matches!(&err, ContainerError::Exited { code: Some(3), stderr, .. } if stderr == "oops\n"), "{err}");
  }

  /// Needs the proxy's image, eg: `DOUP_TEST_PROXY_IMAGE=ghcr.io/brad-jones/doup/proxy:<version>` after
  /// `task build:proxy:image`.
  #[tokio::test]
  async fn proxied_containers_only_reach_the_network_through_their_proxy() {
    let Ok(image) = std::env::var("DOUP_TEST_PROXY_IMAGE") else {
      eprintln!("skipped, DOUP_TEST_PROXY_IMAGE is unset");
      return;
    };
    if !docker_available().await {
      return;
    }
    let (workspace, init, cache, proxy_cache) = (
      tempfile::tempdir().unwrap(),
      tempfile::tempdir().unwrap(),
      tempfile::tempdir().unwrap(),
      tempfile::tempdir().unwrap(),
    );
    let sidecar = Sidecar {
      plugin: "test".to_string(),
      image,
      session: SessionSpec {
        id: "test".into(),
        allow: vec!["allowed.example".into()],
        deny: vec![],
        bot_allow: vec![],
        cache: true,
        secrets: vec![],
      },
      cache: Some((proxy_cache.path().to_path_buf(), CacheOptions::default())),
      id_token: None,
    };
    let policy = ContainerPolicy::Allowed {
      plugin: "test".to_string(),
      mounts: ContainerMounts {
        workspace: workspace.path().to_path_buf(),
        workspace_access: AccessMode::ReadWrite,
        init: init.path().to_path_buf(),
        init_access: AccessMode::ReadOnly,
        cache: cache.path().to_path_buf(),
      },
      network: ContainerNetwork::Proxied(Arc::new(sidecar)),
    };

    let script = "head -1 $SSL_CERT_FILE; echo $HTTP_PROXY; wget -q -O- http://denied.example/ 2>&1; \
      env -u http_proxy -u HTTP_PROXY wget -T 3 -q -O- http://1.1.1.1/ >/dev/null 2>&1 || echo direct-failed";
    let output = run(&policy, request(&["sh", "-c", script])).await.unwrap();
    assert!(output.stdout.contains("-----BEGIN CERTIFICATE-----"), "{}", output.stdout);
    assert!(output.stdout.contains("http://doup-proxy:3128"), "{}", output.stdout);
    assert!(output.stdout.contains("403"), "{}", output.stdout);
    assert!(output.stdout.contains("direct-failed"), "{}", output.stdout);

    // The proxy & its network are gone.
    let docker = testcontainers::bollard::Docker::connect_with_defaults().unwrap();
    let filters = HashMap::from([("label".to_string(), vec!["dev.doup.managed=true".to_string()])]);
    let options = testcontainers::bollard::query_parameters::ListNetworksOptions { filters: Some(filters) };
    let networks = docker.list_networks(Some(options)).await.unwrap();
    assert!(networks.iter().all(|network| !network.name.as_deref().unwrap_or_default().starts_with("doup-")));
  }

  /// Benchmarks the sidecar proxy against no proxy at all, with what the cargo plugin really does: resolving this
  /// repo's workspace against the crates.io sparse index, with a cold & a warm `CARGO_HOME`. Needs the network & the
  /// proxy's image, so it's ignored:
  ///
  /// ```sh
  /// task build:proxy:image
  /// DOUP_TEST_PROXY_IMAGE=ghcr.io/brad-jones/doup/proxy:<version> \
  ///   pixi run -- mbx test -p doup-plugin-host --lib bench_ -- --ignored --nocapture
  /// ```
  #[tokio::test(flavor = "multi_thread")]
  #[ignore = "needs the network & the proxy's image"]
  async fn bench_cargo_through_the_sidecar() {
    let Ok(image) = std::env::var("DOUP_TEST_PROXY_IMAGE") else {
      eprintln!("skipped, DOUP_TEST_PROXY_IMAGE is unset");
      return;
    };
    if !docker_available().await {
      return;
    }
    let workspace = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    let init = tempfile::tempdir().unwrap();
    std::fs::write(
      init.path().join("cargo.sh"),
      "set -eu\nexport RUSTUP_TOOLCHAIN=\"$(rustup default | cut -d ' ' -f 1)\"\n\
       export CARGO_HOME=/container-cache/cargo-home\n\
       if [ -n \"${SSL_CERT_FILE:-}\" ]; then export CARGO_HTTP_CAINFO=\"$SSL_CERT_FILE\"; fi\n\
       exec cargo \"$@\"\n",
    )
    .unwrap();
    let proxy_cache = tempfile::tempdir().unwrap();
    let policy = |network: ContainerNetwork, cache: &Path| ContainerPolicy::Allowed {
      plugin: "bench".to_string(),
      mounts: ContainerMounts {
        workspace: workspace.clone(),
        workspace_access: AccessMode::ReadOnly,
        init: init.path().to_path_buf(),
        init_access: AccessMode::ReadOnly,
        cache: cache.to_path_buf(),
      },
      network,
    };
    let proxied = |cache: bool| {
      ContainerNetwork::Proxied(Arc::new(Sidecar {
        plugin: "bench".to_string(),
        image: image.clone(),
        session: SessionSpec {
          id: "bench".into(),
          allow: vec![],
          deny: vec![],
          bot_allow: vec![],
          cache,
          secrets: vec![],
        },
        cache: cache.then(|| (proxy_cache.path().to_path_buf(), CacheOptions::default())),
        id_token: None,
      }))
    };
    let cargo = RunRequest {
      image: "docker.io/library/rust:slim".to_string(),
      entrypoint: None,
      command: ["sh", "/container-init/cargo.sh", "update", "--workspace", "--dry-run"]
        .map(ToString::to_string)
        .to_vec(),
      env: vec![],
      working_dir: None,
    };
    let noop = RunRequest { command: vec!["true".to_string()], ..cargo.clone() };
    // Pulls the images, so they aren't part of any timing.
    run(&policy(proxied(false), init.path()), noop.clone()).await.unwrap();

    let time = async |name: &str, network: ContainerNetwork, cargo_home: &Path, request: &RunRequest| {
      let started = std::time::Instant::now();
      let output = run(&policy(network, cargo_home), request.clone()).await;
      let elapsed = started.elapsed().as_secs_f64();
      println!("{name:<44} {elapsed:>7.2}s {}", if output.is_ok() { "" } else { "FAILED" });
      if let Err(err) = output {
        println!("{err}");
      }
    };
    time("start & stop only, direct", ContainerNetwork::Direct, init.path(), &noop).await;
    time("start & stop only, proxied", proxied(true), init.path(), &noop).await;

    let home = tempfile::tempdir().unwrap();
    time("direct, cold cargo", ContainerNetwork::Direct, home.path(), &cargo).await;
    time("direct, warm cargo", ContainerNetwork::Direct, home.path(), &cargo).await;

    let home = tempfile::tempdir().unwrap();
    time("proxied, no cache, cold cargo", proxied(false), home.path(), &cargo).await;
    time("proxied, no cache, warm cargo", proxied(false), home.path(), &cargo).await;

    let home = tempfile::tempdir().unwrap();
    time("proxied, cold cache, cold cargo", proxied(true), home.path(), &cargo).await;
    time("proxied, warm cache, warm cargo", proxied(true), home.path(), &cargo).await;
    let home = tempfile::tempdir().unwrap();
    time("proxied, warm cache, cold cargo", proxied(true), home.path(), &cargo).await;
  }
}
