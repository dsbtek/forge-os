use std::{
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use anyhow::{bail, Context, Result};
use serde_json::Value;
use tracing::{debug, debug_span, warn};

use crate::observability::format_error_chain;

use super::protocol::{
    default_socket_path, default_token_path, read_auth_token, IpcRequest, IpcRequestKind,
    IpcResponse, IPC_PROTOCOL_VERSION, MAX_IPC_MESSAGE_BYTES,
};

pub struct IpcClient {
    socket_path: PathBuf,
    auth_token: String,
}

impl IpcClient {
    pub fn connect_default() -> Result<Self> {
        let socket_path = default_socket_path()?;
        let token_path = default_token_path()?;
        Self::connect_at(&socket_path, &token_path)
    }

    pub fn connect_at(socket_path: &Path, token_path: &Path) -> Result<Self> {
        let auth_token = read_auth_token(token_path)?;
        Ok(Self {
            socket_path: socket_path.to_path_buf(),
            auth_token,
        })
    }

    #[cfg(test)]
    pub fn with_token(socket_path: PathBuf, auth_token: String) -> Self {
        Self {
            socket_path,
            auth_token,
        }
    }

    #[cfg(unix)]
    pub fn send(&self, kind: IpcRequestKind, payload: Value) -> Result<IpcResponse> {
        use std::os::unix::net::UnixStream;

        static NEXT_REQ_ID: AtomicU64 = AtomicU64::new(1);
        let request_id = format!(
            "cli-{}-{}",
            std::process::id(),
            NEXT_REQ_ID.fetch_add(1, Ordering::Relaxed)
        );
        let span = debug_span!("ipc.client", request_id = %request_id, kind = ?kind);
        let _enter = span.enter();
        let started = Instant::now();
        let request = IpcRequest {
            protocol_version: IPC_PROTOCOL_VERSION,
            request_id: request_id.clone(),
            auth_token: self.auth_token.clone(),
            kind,
            payload,
        };
        let mut encoded = serde_json::to_vec(&request)?;
        encoded.push(b'\n');
        if encoded.len() > MAX_IPC_MESSAGE_BYTES {
            bail!("IPC request exceeds {MAX_IPC_MESSAGE_BYTES}-byte limit");
        }

        let mut stream = UnixStream::connect(&self.socket_path).with_context(|| {
            format!(
                "Could not connect to ForgeOS service at {}. Start it with `forgeos service serve`.",
                self.socket_path.display()
            )
        }).inspect_err(|err| {
            warn!(
                socket = %self.socket_path.display(),
                elapsed_ms = started.elapsed().as_millis() as u64,
                error = %err,
                error_chain = %format_error_chain(err),
                "IPC client failed to connect to background service"
            );
        })?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        stream.set_write_timeout(Some(Duration::from_secs(5)))?;
        stream.write_all(&encoded)?;
        stream.flush()?;

        let mut reader = BufReader::new(&stream);
        let mut line = String::new();
        let n = reader
            .read_line(&mut line)
            .context("Failed to read IPC response from ForgeOS service")
            .inspect_err(|err| {
                warn!(
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    error = %err,
                    "IPC client failed to read response"
                );
            })?;
        if n == 0 {
            bail!("ForgeOS service closed the IPC connection without responding");
        }
        if n > MAX_IPC_MESSAGE_BYTES {
            bail!("IPC response exceeded {MAX_IPC_MESSAGE_BYTES}-byte limit");
        }
        let response: IpcResponse = serde_json::from_str(line.trim())
            .context("ForgeOS service returned a malformed IPC JSON response")?;
        if response.protocol_version != IPC_PROTOCOL_VERSION {
            bail!(
                "Unexpected IPC response protocol_version {}",
                response.protocol_version
            );
        }
        debug!(
            ok = response.ok,
            elapsed_ms = started.elapsed().as_millis() as u64,
            "IPC client request completed"
        );
        Ok(response)
    }

    #[cfg(not(unix))]
    pub fn send(&self, _kind: IpcRequestKind, _payload: Value) -> Result<IpcResponse> {
        bail!("Unix domain socket IPC client is currently supported only on Unix platforms")
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        path::PathBuf,
        sync::{
            atomic::{AtomicBool, AtomicU64, Ordering},
            Arc,
        },
        time::Duration,
    };

    use serde_json::json;

    use crate::service::{
        protocol::IpcRequestKind,
        server::{serve_uds, ServiceConfig},
    };

    use super::IpcClient;

    fn temp_service_paths() -> (PathBuf, PathBuf, PathBuf) {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "forgeos-svc-test-{}-{nanos}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        let sock = root.join("forgeos").join("service.sock");
        let tok = root.join("forgeos").join("service.token");
        (root, sock, tok)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn uds_service_enforces_auth_preserves_tasks_and_shuts_down_cleanly() {
        let (root, sock, tok) = temp_service_paths();
        let shutdown = Arc::new(AtomicBool::new(false));
        let cfg = ServiceConfig {
            socket_path: sock.clone(),
            token_path: tok.clone(),
            provider: crate::config::ModelProviderSelection::Local,
            llama_url: "http://127.0.0.1:1".to_owned(),
            model: "test-model".to_owned(),
            gemini_base_url: "https://generativelanguage.googleapis.com".to_owned(),
            gemini_model: "gemini-4-hydrogen".to_owned(),
        };
        let server_flag = Arc::clone(&shutdown);
        let server_handle = tokio::spawn(async move { serve_uds(cfg, server_flag).await });

        // Wait up to 2s for socket and token to appear.
        for _ in 0..40 {
            if sock.exists() && tok.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(sock.exists(), "socket should be bound");
        assert_eq!(fs::metadata(&sock).unwrap().permissions().mode() & 0o077, 0);
        assert_eq!(fs::metadata(&tok).unwrap().permissions().mode() & 0o077, 0);

        // 1. Unauthorized client is rejected.
        let bad_client = IpcClient::with_token(sock.clone(), "wrong-token-value".to_owned());
        let bad_resp = bad_client.send(IpcRequestKind::Health, json!({})).unwrap();
        assert!(!bad_resp.ok);
        assert!(bad_resp
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("Unauthorized"));

        // 2. Authorized client checks health.
        let client1 = IpcClient::connect_at(&sock, &tok).unwrap();
        let health = client1.send(IpcRequestKind::Health, json!({})).unwrap();
        assert!(health.ok);

        // 3. Submit a task, drop client1, reconnect with client2, inspect & cancel.
        let submit = client1
            .send(
                IpcRequestKind::TaskSubmit,
                json!({ "task": "Check status across disconnect" }),
            )
            .unwrap();
        assert!(submit.ok);
        let task_id = submit.data.unwrap()["task_id"]
            .as_str()
            .unwrap()
            .to_owned();
        drop(client1);

        let client2 = IpcClient::connect_at(&sock, &tok).unwrap();
        let status = client2
            .send(IpcRequestKind::TaskStatus, json!({ "task_id": task_id }))
            .unwrap();
        assert!(status.ok);
        assert_eq!(status.data.unwrap()["task_id"], task_id);

        let cancel = client2
            .send(IpcRequestKind::TaskCancel, json!({ "task_id": task_id }))
            .unwrap();
        assert!(cancel.ok);

        // 4. Graceful shutdown cleans up socket and token files.
        let stop = client2
            .send(IpcRequestKind::ServiceShutdown, json!({}))
            .unwrap();
        assert!(stop.ok);

        server_handle.await.unwrap().unwrap();
        assert!(!sock.exists());
        assert!(!tok.exists());
        let _ = fs::remove_dir_all(&root);
    }
}
