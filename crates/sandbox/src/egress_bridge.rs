//! In-sandbox loopback TCP-to-UDS bridge for namespace-enforced `--unshare-net` egress proxies.
//!
//! Inside a `bwrap --unshare-all` sandbox, the kernel provides an isolated network namespace with
//! only a private loopback interface (`lo`). The host [`crate::EgressProxy`] listens on a Unix
//! domain socket bind-mounted read-only at [`EGRESS_SOCKET_ZIEL`]. This bridge binds `127.0.0.1:0`
//! inside the isolated namespace, forwards every TCP stream to the host Unix socket, exports
//! standard proxy environment variables pointing to its local listener, and spawns the target CLI.
//!
//! Processes that ignore proxy environment variables cannot reach host loopback, LAN, or external
//! addresses because the isolated network namespace has no outbound routes.

#[cfg(unix)]
use std::ffi::OsString;
#[cfg(unix)]
use std::io::{ErrorKind, Write};
#[cfg(unix)]
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;
#[cfg(unix)]
use std::path::PathBuf;
#[cfg(unix)]
use std::process::Command;
#[cfg(unix)]
use std::sync::Arc;
#[cfg(unix)]
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
#[cfg(unix)]
use std::thread::{self, JoinHandle};
#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
use crate::egress_proxy::EgressFehler;

/// Internal argv marker enabling the in-sandbox egress TCP-to-UDS bridge.
pub const EGRESS_BRIDGE_MARKER: &str = "__kalnor_egress_bridge__";

/// Sandbox mount target for the host egress proxy Unix domain socket.
pub const EGRESS_SOCKET_ZIEL: &str = "/tmp/kalnor-egress.sock";

/// Sandbox mount target for the read-only mounted `kalnor` bridge executable.
pub const EGRESS_BRIDGE_ZIEL: &str = "/tmp/kalnor-bridge";

#[cfg(unix)]
const MAX_BRIDGE_CONNS: usize = 64;

/// Running loopback TCP-to-Unix-socket bridge inside an isolated network namespace.
#[cfg(unix)]
pub struct EgressBridge {
    adresse: SocketAddr,
    stopp: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
}

#[cfg(unix)]
struct ActiveConnGuard(Arc<AtomicUsize>);

#[cfg(unix)]
impl Drop for ActiveConnGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

#[cfg(unix)]
impl EgressBridge {
    /// Starts the TCP-to-UDS bridge forwarding `127.0.0.1:0` to `socket_pfad`.
    ///
    /// # Errors
    /// Returns [`EgressFehler::Bind`] if `socket_pfad` does not exist or the local TCP listener
    /// cannot be bound.
    pub fn starten(socket_pfad: PathBuf) -> Result<Self, EgressFehler> {
        if !socket_pfad.exists() {
            return Err(EgressFehler::Bind(format!(
                "Unix socket missing: {}",
                socket_pfad.display()
            )));
        }
        let listener =
            TcpListener::bind("127.0.0.1:0").map_err(|e| EgressFehler::Bind(e.to_string()))?;
        let adresse = listener
            .local_addr()
            .map_err(|e| EgressFehler::Bind(e.to_string()))?;
        let _ = listener.set_nonblocking(true);

        let stopp = Arc::new(AtomicBool::new(false));
        let aktive = Arc::new(AtomicUsize::new(0));
        let stopp_cl = Arc::clone(&stopp);
        let accept_thread = thread::spawn(move || {
            while !stopp_cl.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((tcp, _)) => {
                        if stopp_cl.load(Ordering::Relaxed) {
                            break;
                        }
                        if aktive.fetch_add(1, Ordering::AcqRel) >= MAX_BRIDGE_CONNS {
                            aktive.fetch_sub(1, Ordering::AcqRel);
                            let _ = tcp.shutdown(Shutdown::Both);
                            continue;
                        }
                        let sock = socket_pfad.clone();
                        let ak = Arc::clone(&aktive);
                        thread::spawn(move || {
                            let _guard = ActiveConnGuard(ak);
                            bridge_connection(tcp, &sock);
                        });
                    }
                    Err(ref e) if e.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(15));
                    }
                    Err(_) => break,
                }
            }
        });

        Ok(Self {
            adresse,
            stopp,
            accept_thread: Some(accept_thread),
        })
    }

    /// Loopback TCP address inside the current network namespace.
    #[must_use]
    pub fn adresse(&self) -> SocketAddr {
        self.adresse
    }

    /// Proxy URL (`http://127.0.0.1:<port>`) pointing to this bridge.
    #[must_use]
    pub fn url(&self) -> String {
        format!("http://{}", self.adresse)
    }
}

#[cfg(unix)]
impl Drop for EgressBridge {
    fn drop(&mut self) {
        self.stopp.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect_timeout(&self.adresse, Duration::from_millis(200));
        if let Some(t) = self.accept_thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(unix)]
fn bridge_connection(mut tcp: TcpStream, socket_pfad: &std::path::Path) {
    let _ = tcp.set_nonblocking(false);
    let Ok(mut uds) = UnixStream::connect(socket_pfad) else {
        let _ = tcp.shutdown(Shutdown::Both);
        return;
    };
    let (Ok(mut tcp_read), Ok(mut uds_write)) = (tcp.try_clone(), uds.try_clone()) else {
        let _ = tcp.shutdown(Shutdown::Both);
        let _ = uds.shutdown(Shutdown::Both);
        return;
    };
    let forward = thread::spawn(move || {
        let _ = std::io::copy(&mut tcp_read, &mut uds_write);
        let _ = uds_write.shutdown(Shutdown::Write);
    });
    let _ = std::io::copy(&mut uds, &mut tcp);
    let _ = tcp.shutdown(Shutdown::Write);
    let _ = forward.join();
}

/// Entrypoint invoked inside the sandbox when argv[1] is [`EGRESS_BRIDGE_MARKER`].
///
/// Expected argv layout:
/// `<exe> __kalnor_egress_bridge__ <unix_socket_path> -- <target> [target_args...]`
#[cfg(unix)]
pub fn egress_bridge_ausfuehren(args: Vec<OsString>) -> ! {
    let mut iter = args.into_iter().skip(1);
    let Some(marker) = iter.next() else {
        let _ = writeln!(std::io::stderr(), "egress-bridge: missing marker argument");
        std::process::exit(64);
    };
    if marker != EGRESS_BRIDGE_MARKER {
        let _ = writeln!(std::io::stderr(), "egress-bridge: invalid marker argument");
        std::process::exit(64);
    }
    let Some(socket_arg) = iter.next() else {
        let _ = writeln!(std::io::stderr(), "egress-bridge: missing socket path");
        std::process::exit(64);
    };
    let Some(sep) = iter.next() else {
        let _ = writeln!(std::io::stderr(), "egress-bridge: missing -- separator");
        std::process::exit(64);
    };
    if sep != "--" {
        let _ = writeln!(std::io::stderr(), "egress-bridge: expected -- separator");
        std::process::exit(64);
    }
    let Some(target) = iter.next() else {
        let _ = writeln!(std::io::stderr(), "egress-bridge: missing target command");
        std::process::exit(64);
    };
    let target_args: Vec<OsString> = iter.collect();

    let bridge = match EgressBridge::starten(PathBuf::from(socket_arg)) {
        Ok(b) => b,
        Err(err) => {
            let _ = writeln!(std::io::stderr(), "egress-bridge: {err}");
            std::process::exit(1);
        }
    };

    let url = bridge.url();
    let mut cmd = Command::new(&target);
    cmd.args(&target_args);
    for var in [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
    ] {
        cmd.env(var, &url);
    }
    cmd.env("NO_PROXY", "127.0.0.1,localhost");
    cmd.env("no_proxy", "127.0.0.1,localhost");

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            let _ = writeln!(
                std::io::stderr(),
                "egress-bridge: failed to spawn target: {err}"
            );
            drop(bridge);
            std::process::exit(127);
        }
    };
    let status = child.wait();
    drop(bridge);
    match status {
        Ok(st) => {
            if let Some(code) = st.code() {
                std::process::exit(code);
            }
            if let Some(sig) = st.signal() {
                std::process::exit(128 + sig);
            }
            std::process::exit(1);
        }
        Err(err) => {
            let _ = writeln!(std::io::stderr(), "egress-bridge: wait failed: {err}");
            std::process::exit(1);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::egress_proxy::{EgressPolitik, EgressProxy};
    use std::io::Read;

    #[test]
    fn bridge_forwards_connect_allowlist_and_ssrf_blocks_via_uds() {
        let echo = TcpListener::bind("127.0.0.1:0").unwrap();
        let echo_port = echo.local_addr().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_cl = Arc::clone(&stop);
        let echo_thread = thread::spawn(move || {
            let _ = echo.set_nonblocking(true);
            while !stop_cl.load(Ordering::Relaxed) {
                if let Ok((mut s, _)) = echo.accept() {
                    let _ = s.set_nonblocking(false);
                    let mut buf = [0_u8; 64];
                    if let Ok(n) = s.read(&mut buf) {
                        let _ = s.write_all(&buf[..n]);
                    }
                } else {
                    thread::sleep(Duration::from_millis(10));
                }
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("egress");
        std::fs::create_dir(&sub).unwrap();
        let sock = sub.join("egress.sock");

        // 1) SSRF protection active: allowlisted 127.0.0.1 must still return 403.
        let mut p_ssrf = EgressPolitik::default();
        p_ssrf.host_hinzufuegen("127.0.0.1").unwrap();
        p_ssrf.erlaubte_ports.insert(echo_port);
        let proxy = EgressProxy::starten_unix(p_ssrf, sock.clone(), Some(sub.clone())).unwrap();
        assert_eq!(proxy.socket_pfad(), Some(sock.as_path()));
        let bridge = EgressBridge::starten(sock.clone()).unwrap();

        let mut c = TcpStream::connect(bridge.adresse()).unwrap();
        c.write_all(
            format!(
                "CONNECT 127.0.0.1:{echo_port} HTTP/1.1\r\nHost: 127.0.0.1:{echo_port}\r\n\r\n"
            )
            .as_bytes(),
        )
        .unwrap();
        let mut resp = String::new();
        c.read_to_string(&mut resp).unwrap();
        assert!(resp.starts_with("HTTP/1.1 403"), "{resp}");
        assert!(resp.contains("ssrf_private_address_blocked"), "{resp}");

        let mut c2 = TcpStream::connect(bridge.adresse()).unwrap();
        c2.write_all(b"CONNECT evil.example:443 HTTP/1.1\r\nHost: evil.example:443\r\n\r\n")
            .unwrap();
        let mut resp2 = String::new();
        c2.read_to_string(&mut resp2).unwrap();
        assert!(resp2.starts_with("HTTP/1.1 403"), "{resp2}");
        assert!(resp2.contains("host_not_in_allowlist"), "{resp2}");
        assert_eq!(proxy.geblockte_ereignisse().len(), 2);

        drop(bridge);
        drop(proxy);
        assert!(!sock.exists(), "socket file should be cleaned up on Drop");
        assert!(!sub.exists(), "cleanup dir should be removed on Drop");

        // 2) With private_ziele_erlaubt=true, tunnel passes payload cleanly.
        let sock_ok = dir.path().join("egress_ok.sock");
        let mut p_ok = EgressPolitik::default();
        p_ok.host_hinzufuegen("127.0.0.1").unwrap();
        p_ok.erlaubte_ports.insert(echo_port);
        p_ok.private_ziele_erlaubt = true;
        let proxy_ok = EgressProxy::starten_unix(p_ok, sock_ok.clone(), None).unwrap();
        let bridge_ok = EgressBridge::starten(sock_ok.clone()).unwrap();

        let mut c3 = TcpStream::connect(bridge_ok.adresse()).unwrap();
        c3.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        c3.write_all(
            format!(
                "CONNECT 127.0.0.1:{echo_port} HTTP/1.1\r\nHost: 127.0.0.1:{echo_port}\r\n\r\n"
            )
            .as_bytes(),
        )
        .unwrap();
        let mut head = [0_u8; 64];
        let n = c3.read(&mut head).unwrap();
        assert!(
            String::from_utf8_lossy(&head[..n]).starts_with("HTTP/1.1 200"),
            "{}",
            String::from_utf8_lossy(&head[..n])
        );
        c3.write_all(b"ping-uds").unwrap();
        let mut echoed = [0_u8; 8];
        c3.read_exact(&mut echoed).unwrap();
        assert_eq!(&echoed, b"ping-uds");

        drop(bridge_ok);
        drop(proxy_ok);
        stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(format!("127.0.0.1:{echo_port}"));
        let _ = echo_thread.join();
    }
}
