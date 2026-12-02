//! Managed OpenCode mode: launch, supervise, and connect to a local
//! `opencode serve` process from within openchat.
//!
//! Unlike attach mode (where the user starts the server themselves and hands
//! openchat a base URL), managed mode spawns the binary, picks a free port,
//! wires up an authenticated `OpenCodeClient`, waits for the server to become
//! healthy, and performs a clean shutdown on drop.

use crate::OpenCodeClient;
use std::io;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// How long to wait for the spawned server to answer health checks.
const DEFAULT_STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
/// Delay between health-check probes.
const HEALTH_POLL_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Debug)]
pub enum ManagedError {
    /// The `opencode` executable could not be found or failed to spawn.
    Spawn(String),
    /// The server did not become healthy within the startup timeout.
    StartupTimeout { base_url: String, elapsed_secs: u64 },
    /// The server process exited on its own.
    ProcessExited { code: Option<i32> },
    /// A probe or request failed.
    Io(String),
}

impl std::fmt::Display for ManagedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ManagedError::Spawn(why) => write!(f, "failed to spawn opencode: {why}"),
            ManagedError::StartupTimeout { base_url, elapsed_secs } => write!(
                f,
                "opencode server at {base_url} did not become healthy within {elapsed_secs}s"
            ),
            ManagedError::ProcessExited { code } => write!(
                f,
                "opencode server process exited unexpectedly (code: {code:?})"
            ),
            ManagedError::Io(why) => write!(f, "opencode managed io error: {why}"),
        }
    }
}

impl std::error::Error for ManagedError {}

impl From<io::Error> for ManagedError {
    fn from(error: io::Error) -> Self {
        ManagedError::Io(error.to_string())
    }
}

/// Configuration for a managed OpenCode server.
#[derive(Debug, Clone)]
pub struct ManagedConfig {
    /// Path or name of the server binary. Defaults to "opencode".
    pub binary: String,
    /// Extra arguments passed before `serve` (e.g. `--print-logs`).
    pub extra_args: Vec<String>,
    /// Password for the server's basic auth. Generated when `None`.
    pub password: Option<String>,
    /// Startup health-check timeout. Defaults to 30s.
    pub startup_timeout: Duration,
    /// Working directory for the spawned process. Defaults to inherited.
    pub working_dir: Option<std::path::PathBuf>,
}

impl Default for ManagedConfig {
    fn default() -> Self {
        Self {
            binary: "opencode".to_string(),
            extra_args: Vec::new(),
            password: None,
            startup_timeout: DEFAULT_STARTUP_TIMEOUT,
            working_dir: None,
        }
    }
}

/// A supervised, locally spawned OpenCode server.
///
/// On drop, the child process is killed and reaped. The intended ownership is
/// one supervisor per openchat session/window; dropping the app (or closing
/// the OpenCode panel) tears the server down.
pub struct ManagedServer {
    child: Child,
    base_url: String,
    password: String,
    client: OpenCodeClient,
}

impl ManagedServer {
    /// Spawn `opencode serve` and wait until it is healthy.
    pub fn start(config: ManagedConfig) -> Result<Self, ManagedError> {
        let password = config
            .password
            .clone()
            .unwrap_or_else(random_password);
        let port = pick_free_port()?;
        let base_url = format!("http://127.0.0.1:{port}");

        let mut command = Command::new(&config.binary);
        command
            .args(&config.extra_args)
            .arg("serve")
            .arg("--port")
            .arg(port.to_string())
            .arg("--hostname")
            .arg("127.0.0.1")
            .env("OPENCODE_SERVER_PASSWORD", &password)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(dir) = &config.working_dir {
            command.current_dir(dir);
        }

        let mut child = command
            .spawn()
            .map_err(|error| ManagedError::Spawn(error.to_string()))?;

        let supervisor = Self {
            base_url: base_url.clone(),
            password: password.clone(),
            client: OpenCodeClient::new(&base_url, None),
            child,
        };
        supervisor
            .wait_until_healthy(config.startup_timeout)
            .map_err(|error| {
                // Best-effort cleanup on failed startup.
                let _ = supervisor.child.kill();
                let _ = supervisor.child.wait();
                error
            })?;

        // Health OK; rebuild the client with the auth password now that the
        // server is confirmed up.
        Ok(Self {
            client: OpenCodeClient::new(&base_url, Some(password)),
            ..supervisor
        })
    }

    /// HTTP base URL of the managed server.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// A ready-to-use authenticated client pointed at the managed server.
    pub fn client(&self) -> &OpenCodeClient {
        &self.client
    }

    /// Whether the child process is still running.
    pub fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// Poll `GET /api/info` until the server responds, or the deadline passes.
    fn wait_until_healthy(&self, timeout: Duration) -> Result<(), ManagedError> {
        let deadline = Instant::now() + timeout;
        loop {
            // If the process already died, fail fast with its exit code.
            if let Ok(Some(status)) = self.child.try_wait() {
                return Err(ManagedError::ProcessExited {
                    code: status.code(),
                });
            }
            if probe(&self.base_url).is_ok() {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(ManagedError::StartupTimeout {
                    base_url: self.base_url.clone(),
                    elapsed_secs: timeout.as_secs(),
                });
            }
            thread::sleep(HEALTH_POLL_INTERVAL);
        }
    }

    /// Restart the server in place (kill + respawn with the same password).
    pub fn restart(&mut self, config: &ManagedConfig) -> Result<(), ManagedError> {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let restarted = Self::start(ManagedConfig {
            password: Some(self.password.clone()),
            ..config.clone()
        })?;
        *self = restarted;
        Ok(())
    }

    /// Stop the server and consume the supervisor.
    pub fn stop(mut self) -> Result<(), ManagedError> {
        let result = self.shutdown();
        // Prevent Drop from killing again after a clean wait.
        std::mem::forget(self.child);
        result
    }

    fn shutdown(&mut self) -> Result<(), ManagedError> {
        let _ = self.child.kill();
        self.child
            .wait()
            .map(|_| ())
            .map_err(|error| ManagedError::Io(error.to_string()))
    }
}

impl Drop for ManagedServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Quick liveness probe against `/api/info`.
fn probe(base_url: &str) -> Result<(), ManagedError> {
    let host_port = base_url
        .trim_start_matches("http://")
        .trim_start_matches("https://");
    let mut stream = TcpStream::connect(host_port)?;
    stream.write_all(
        format!("GET /api/info HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\n\r\n")
            .as_bytes(),
    )?;
    let mut buffer = [0u8; 16];
    let read = stream.read(&mut buffer)?;
    let head = String::from_utf8_lossy(&buffer[..read]).to_string();
    if head.starts_with("HTTP") {
        Ok(())
    } else {
        Err(ManagedError::Io("unexpected probe response".to_string()))
    }
}

/// Bind port 0 on localhost and report the assigned port, then release it.
/// There is an inherent TOCTOU window; the startup timeout covers it.
fn pick_free_port() -> Result<u16, ManagedError> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let port = listener.local_addr()?.port();
    drop(listener);
    Ok(port)
}

fn random_password() -> String {
    // Entropy from the OS clock + PID; sufficient to keep a localhost-only
    // server from being driven by unrelated local processes.
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("oc-{:x}-{}", nanos, std::process::id())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pick_free_port_returns_bound_port() {
        let port = pick_free_port().unwrap();
        assert!(port > 0);
    }

    #[test]
    fn start_fails_cleanly_for_missing_binary() {
        let result = ManagedServer::start(ManagedConfig {
            binary: "definitely-not-a-real-binary-oc".to_string(),
            startup_timeout: Duration::from_secs(1),
            ..ManagedConfig::default()
        });
        assert!(matches!(result, Err(ManagedError::Spawn(_))));
    }
}
