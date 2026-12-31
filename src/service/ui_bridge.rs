use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use tracing::{debug, error, info, info_span, warn};

use crate::observability::format_error_chain;

use super::{
    client::IpcClient,
    protocol::{IpcRequestKind, MAX_IPC_MESSAGE_BYTES},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BridgeRequest {
    kind: IpcRequestKind,
    #[serde(default)]
    payload: Value,
}

/// Serve the Control Center static UI + `/api/ipc` bridge to the Phase 5 UDS service.
/// Binds to `127.0.0.1` by default and enforces loopback Host headers to mitigate DNS rebinding.
pub async fn serve_ui_bridge(host: &str, port: u16, ui_dist_dir: PathBuf) -> Result<()> {
    let addr = format!("{host}:{port}");
    let listener = TcpListener::bind(&addr)
        .with_context(|| format!("Could not bind Control Center UI bridge on {addr}"))?;
    listener.set_nonblocking(true)?;

    let shutdown = Arc::new(AtomicBool::new(false));
    let ctrl_c = Arc::clone(&shutdown);
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            ctrl_c.store(true, Ordering::Relaxed);
        }
    });

    let display_host = if host == "0.0.0.0" { "127.0.0.1" } else { host };
    info!(
        bind_addr = %addr,
        ui_url = %format!("http://{display_host}:{port}"),
        overlay_url = %format!("http://{display_host}:{port}/overlay"),
        dist_dir = %ui_dist_dir.display(),
        "ForgeOS Control Center UI bridge listening"
    );
    eprintln!(
        "ForgeOS Control Center UI available at http://{display_host}:{port} (Ambient Overlay at http://{display_host}:{port}/overlay; listening on {addr}; Ctrl+C to stop)."
    );

    while !shutdown.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _peer)) => {
                let dist = ui_dist_dir.clone();
                tokio::task::spawn_blocking(move || {
                    if let Err(err) = handle_http_connection(stream, &dist) {
                        warn!(
                            error = %err,
                            error_chain = %format_error_chain(&err),
                            "UI bridge HTTP connection failed"
                        );
                    }
                });
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(err) => {
                warn!(error = %err, "UI bridge accept error");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }
    info!("ForgeOS Control Center UI bridge stopped cleanly");
    Ok(())
}

fn handle_http_connection(mut stream: TcpStream, dist_dir: &Path) -> Result<()> {
    let started = Instant::now();
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;

    let mut buf = vec![0u8; MAX_IPC_MESSAGE_BYTES];
    let n = match stream.read(&mut buf) {
        Ok(0) => return Ok(()),
        Ok(n) => n,
        Err(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) =>
        {
            debug!("UI bridge idle connection timed out before sending request");
            return Ok(());
        }
        Err(err) => return Err(err.into()),
    };
    let req_str = String::from_utf8_lossy(&buf[..n]);
    let mut lines = req_str.lines();
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let path = parts.next().unwrap_or_default();

    let span = info_span!("ui_bridge.http", method = method, path = path);
    let _enter = span.enter();

    // Enforce local Host header to mitigate DNS rebinding.
    let mut host_ok = false;
    let mut raw_host = "";
    for line in req_str.lines().skip(1) {
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.eq_ignore_ascii_case("host") {
                raw_host = v.trim();
                if is_allowed_host(v) {
                    host_ok = true;
                }
            }
        }
    }
    if !host_ok {
        warn!(
            host = raw_host,
            status = 403u16,
            elapsed_ms = started.elapsed().as_millis() as u64,
            "Rejected UI bridge request with non-loopback Host header"
        );
        return write_response(
            &mut stream,
            "403 Forbidden",
            "application/json",
            br#"{"ok":false,"error":"Non-loopback Host rejected"}"#,
        );
    }

    match (method, path) {
        ("GET", p) if resolve_static_asset(p).is_some() => {
            let (filename, content_type) = resolve_static_asset(p).unwrap();
            let asset_path = dist_dir.join(filename);
            let res = serve_static(&mut stream, &asset_path, content_type);
            debug!(
                asset = filename,
                elapsed_ms = started.elapsed().as_millis() as u64,
                ok = res.is_ok(),
                "Served static UI asset"
            );
            res
        }
        ("POST", "/api/ipc") => {
            let body = req_str.split("\r\n\r\n").nth(1).unwrap_or_default();
            let parsed: BridgeRequest = match serde_json::from_str(body.trim()) {
                Ok(r) => r,
                Err(err) => {
                    warn!(
                        error = %err,
                        status = 400u16,
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        "Invalid /api/ipc bridge payload"
                    );
                    let msg = json!({ "ok": false, "error": format!("Invalid bridge payload: {err}") });
                    return write_response(
                        &mut stream,
                        "400 Bad Request",
                        "application/json",
                        msg.to_string().as_bytes(),
                    );
                }
            };
            // Never allow browser JS to shut down the background service implicitly.
            if parsed.kind == IpcRequestKind::ServiceShutdown {
                warn!(
                    ipc_kind = ?parsed.kind,
                    status = 403u16,
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "Blocked browser attempt to call service.shutdown"
                );
                return write_response(
                    &mut stream,
                    "403 Forbidden",
                    "application/json",
                    br#"{"ok":false,"error":"service.shutdown is restricted to the CLI"}"#,
                );
            }
            let kind = parsed.kind;
            match IpcClient::connect_default().and_then(|c| c.send(kind, parsed.payload)) {
                Ok(resp) => {
                    let elapsed_ms = started.elapsed().as_millis() as u64;
                    if !resp.ok {
                        warn!(
                            ipc_kind = ?kind,
                            request_id = %resp.request_id,
                            status = 200u16,
                            elapsed_ms,
                            ipc_error = resp.error.as_deref().unwrap_or("unknown"),
                            "IPC bridge call returned application error"
                        );
                    } else {
                        debug!(
                            ipc_kind = ?kind,
                            request_id = %resp.request_id,
                            status = 200u16,
                            elapsed_ms,
                            "IPC bridge call succeeded"
                        );
                    }
                    let bytes = serde_json::to_vec(&resp)?;
                    write_response(&mut stream, "200 OK", "application/json", &bytes)
                }
                Err(err) => {
                    error!(
                        ipc_kind = ?kind,
                        status = 503u16,
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        error = %err,
                        error_chain = %format_error_chain(&err),
                        "IPC bridge could not reach background service"
                    );
                    let msg = json!({ "ok": false, "error": err.to_string() });
                    write_response(
                        &mut stream,
                        "503 Service Unavailable",
                        "application/json",
                        msg.to_string().as_bytes(),
                    )
                }
            }
        }
        _ => {
            debug!(
                status = 404u16,
                elapsed_ms = started.elapsed().as_millis() as u64,
                "UI bridge route not found"
            );
            write_response(
                &mut stream,
                "404 Not Found",
                "text/plain; charset=utf-8",
                b"Not found",
            )
        }
    }
}

fn is_allowed_host(raw_host: &str) -> bool {
    let h = raw_host.trim().to_ascii_lowercase();
    let host_only = if let Some(rest) = h.strip_prefix("[::1]") {
        if rest.is_empty() || rest.starts_with(':') {
            "[::1]"
        } else {
            return false;
        }
    } else {
        h.split(':').next().unwrap_or_default()
    };
    matches!(host_only, "127.0.0.1" | "localhost" | "[::1]" | "0.0.0.0")
}

fn resolve_static_asset(path: &str) -> Option<(&'static str, &'static str)> {
    match path {
        "/" | "/index.html" => Some(("index.html", "text/html; charset=utf-8")),
        "/styles.css" => Some(("styles.css", "text/css; charset=utf-8")),
        "/app.js" => Some(("app.js", "application/javascript; charset=utf-8")),
        "/overlay" | "/overlay.html" => Some(("overlay.html", "text/html; charset=utf-8")),
        "/overlay.css" => Some(("overlay.css", "text/css; charset=utf-8")),
        "/overlay.js" => Some(("overlay.js", "application/javascript; charset=utf-8")),
        _ => None,
    }
}

fn serve_static(stream: &mut TcpStream, path: &Path, content_type: &str) -> Result<()> {
    match fs::read(path) {
        Ok(bytes) => write_response(stream, "200 OK", content_type, &bytes),
        Err(_) => write_response(
            stream,
            "404 Not Found",
            "text/plain; charset=utf-8",
            b"Control Center asset not found",
        ),
    }
}

fn write_response(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &[u8],
) -> Result<()> {
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{is_allowed_host, resolve_static_asset};

    #[test]
    fn allows_local_hosts_and_rejects_external_hosts() {
        assert!(is_allowed_host("127.0.0.1:4789"));
        assert!(is_allowed_host("localhost:4789"));
        assert!(is_allowed_host("localhost"));
        assert!(is_allowed_host("[::1]:4789"));
        assert!(is_allowed_host("0.0.0.0:4789"));
        assert!(!is_allowed_host("localhost.evil.com:4789"));
        assert!(!is_allowed_host("example.com:4789"));
    }

    #[test]
    fn resolves_control_center_and_ambient_overlay_assets_strictly() {
        assert_eq!(
            resolve_static_asset("/"),
            Some(("index.html", "text/html; charset=utf-8"))
        );
        assert_eq!(
            resolve_static_asset("/overlay"),
            Some(("overlay.html", "text/html; charset=utf-8"))
        );
        assert_eq!(
            resolve_static_asset("/overlay.css"),
            Some(("overlay.css", "text/css; charset=utf-8"))
        );
        assert_eq!(
            resolve_static_asset("/overlay.js"),
            Some(("overlay.js", "application/javascript; charset=utf-8"))
        );
        assert_eq!(resolve_static_asset("/../Cargo.toml"), None);
        assert_eq!(resolve_static_asset("/etc/passwd"), None);
    }
}
