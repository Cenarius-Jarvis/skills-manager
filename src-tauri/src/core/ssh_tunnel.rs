//! Managed SSH local port forwarding (`ssh -N -L ...`) for direct device
//! connections. Each device gets at most one cached tunnel process, torn down
//! cleanly on invalidation, app shutdown, or drop.

use anyhow::{bail, Context, Result};
use std::collections::HashMap;
use std::io::Read;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x08000000;

const TUNNEL_STARTUP_TIMEOUT: Duration = Duration::from_secs(8);
const TUNNEL_POLL_INTERVAL: Duration = Duration::from_millis(100);
const TCP_PROBE_TIMEOUT: Duration = Duration::from_millis(200);

/// Validate an SSH host or `user@host` target against option injection and
/// control characters before passing it to `ssh`.
pub fn validate_ssh_host(ssh_host: &str) -> Result<String> {
    let trimmed = ssh_host.trim();
    if trimmed.is_empty() || trimmed.len() > 253 {
        bail!("SSH host must be 1-253 characters");
    }
    if trimmed.starts_with('-') {
        bail!("SSH host must not start with '-'");
    }
    if trimmed
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || c == '\0')
    {
        bail!("SSH host must not contain whitespace or control characters");
    }
    Ok(trimmed.to_string())
}

fn probe_local_port(local_port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], local_port));
    TcpStream::connect_timeout(&addr, TCP_PROBE_TIMEOUT).is_ok()
}

fn read_stderr_tail(child: &mut Child) -> String {
    let Some(mut stderr) = child.stderr.take() else {
        return String::new();
    };
    let mut buf = String::new();
    let _ = stderr.read_to_string(&mut buf);
    let cleaned: String = buf
        .trim()
        .chars()
        .map(|c| if c.is_control() && c != '\n' { ' ' } else { c })
        .take(400)
        .collect();
    cleaned
}

fn build_ssh_command(
    ssh_host: &str,
    ssh_port: Option<u16>,
    local_port: u16,
    remote_port: u16,
) -> Command {
    let mut cmd = Command::new("ssh");
    cmd.args([
        "-N",
        "-T",
        "-o",
        "BatchMode=yes",
        "-o",
        "ExitOnForwardFailure=yes",
        "-o",
        "ServerAliveInterval=15",
        "-o",
        "ServerAliveCountMax=3",
        "-o",
        "ConnectTimeout=8",
    ]);
    if let Some(port) = ssh_port {
        cmd.args(["-p", &port.to_string()]);
    }
    cmd.args([
        "-L",
        &format!("127.0.0.1:{local_port}:127.0.0.1:{remote_port}"),
        ssh_host,
    ]);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

struct ActiveTunnel {
    ssh_host: String,
    ssh_port: Option<u16>,
    remote_port: u16,
    local_port: u16,
    child: Child,
}

impl Drop for ActiveTunnel {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Default)]
pub struct SshTunnelManager {
    tunnels: Mutex<HashMap<String, ActiveTunnel>>,
}

impl SshTunnelManager {
    pub fn new() -> Self {
        Self {
            tunnels: Mutex::new(HashMap::new()),
        }
    }

    /// Return a healthy forwarded local port for `device_id`, spawning `ssh`
    /// if no matching tunnel is alive.
    pub fn ensure_tunnel(
        &self,
        device_id: &str,
        ssh_host: &str,
        ssh_port: Option<u16>,
        remote_port: u16,
    ) -> Result<u16> {
        let host = validate_ssh_host(ssh_host)?;
        if remote_port == 0 {
            bail!("remote_port must be non-zero");
        }
        if ssh_port == Some(0) {
            bail!("ssh_port must be non-zero");
        }

        let stale = {
            let mut guard = self.tunnels.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = guard.get_mut(device_id) {
                let same_target = existing.ssh_host == host
                    && existing.ssh_port == ssh_port
                    && existing.remote_port == remote_port;
                let alive = matches!(existing.child.try_wait(), Ok(None));
                if same_target && alive && probe_local_port(existing.local_port) {
                    return Ok(existing.local_port);
                }
            }
            guard.remove(device_id)
        };
        drop(stale);

        let listener = TcpListener::bind("127.0.0.1:0")
            .context("failed to bind ephemeral local port for SSH tunnel")?;
        let local_port = listener
            .local_addr()
            .context("failed to read local port for SSH tunnel")?
            .port();
        drop(listener);

        let mut child = build_ssh_command(&host, ssh_port, local_port, remote_port)
            .spawn()
            .with_context(|| format!("failed to launch ssh for {host}"))?;

        let deadline = Instant::now() + TUNNEL_STARTUP_TIMEOUT;
        loop {
            if let Some(status) = child
                .try_wait()
                .context("failed to inspect ssh tunnel process")?
            {
                let stderr = read_stderr_tail(&mut child);
                if stderr.is_empty() {
                    bail!("SSH tunnel to {host} exited early ({status})");
                }
                bail!("SSH tunnel to {host} exited early ({status}): {stderr}");
            }
            if probe_local_port(local_port) {
                let previous = {
                    let mut guard = self.tunnels.lock().unwrap_or_else(|e| e.into_inner());
                    guard.insert(
                        device_id.to_string(),
                        ActiveTunnel {
                            ssh_host: host,
                            ssh_port,
                            remote_port,
                            local_port,
                            child,
                        },
                    )
                };
                drop(previous);
                return Ok(local_port);
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                let stderr = read_stderr_tail(&mut child);
                if stderr.is_empty() {
                    bail!("timed out waiting for SSH tunnel to {host} (port {local_port})");
                }
                bail!(
                    "timed out waiting for SSH tunnel to {host} (port {local_port}): {stderr}"
                );
            }
            std::thread::sleep(TUNNEL_POLL_INTERVAL);
        }
    }

    pub fn invalidate(&self, device_id: &str) {
        let removed = {
            let mut guard = self.tunnels.lock().unwrap_or_else(|e| e.into_inner());
            guard.remove(device_id)
        };
        drop(removed);
    }

    pub fn shutdown_all(&self) {
        let drained: Vec<ActiveTunnel> = {
            let mut guard = self.tunnels.lock().unwrap_or_else(|e| e.into_inner());
            guard.drain().map(|(_, tunnel)| tunnel).collect()
        };
        drop(drained);
    }
}

impl Drop for SshTunnelManager {
    fn drop(&mut self) {
        self.shutdown_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_host_validation_rejects_option_injection_and_whitespace() {
        assert_eq!(validate_ssh_host("E470C").unwrap(), "E470C");
        assert_eq!(
            validate_ssh_host("  john@192.168.60.58  ").unwrap(),
            "john@192.168.60.58"
        );
        assert!(validate_ssh_host("").is_err());
        assert!(validate_ssh_host("   ").is_err());
        assert!(validate_ssh_host("-oProxyCommand=sh").is_err());
        assert!(validate_ssh_host("-Jjump").is_err());
        assert!(validate_ssh_host("host name").is_err());
        assert!(validate_ssh_host("host\n-oFoo").is_err());
        assert!(validate_ssh_host("host\0").is_err());
    }

    #[test]
    fn build_ssh_command_includes_expected_hardening_flags() {
        let cmd = build_ssh_command("E470C", Some(2222), 51234, 17420);
        let args: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert!(args.contains(&"-N".to_string()));
        assert!(args.contains(&"-T".to_string()));
        assert!(args.contains(&"BatchMode=yes".to_string()));
        assert!(args.contains(&"ExitOnForwardFailure=yes".to_string()));
        assert!(args.contains(&"-p".to_string()));
        assert!(args.contains(&"2222".to_string()));
        assert!(args.contains(&"127.0.0.1:51234:127.0.0.1:17420".to_string()));
        assert_eq!(args.last().map(String::as_str), Some("E470C"));
    }

    #[test]
    fn ensure_tunnel_rejects_zero_ports_and_bad_hosts_before_spawning() {
        let mgr = SshTunnelManager::new();
        assert!(mgr.ensure_tunnel("dev-1", "-oProxyCommand=true", None, 17420).is_err());
        assert!(mgr.ensure_tunnel("dev-1", "E470C", None, 0).is_err());
        assert!(mgr.ensure_tunnel("dev-1", "E470C", Some(0), 17420).is_err());
        mgr.invalidate("dev-1");
        mgr.shutdown_all();
    }
}
