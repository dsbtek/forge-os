use std::{
    fs,
    io::Write,
    net::IpAddr,
    path::{Path, PathBuf},
    process::Stdio,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use anyhow::{bail, Context, Result};
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
    time::timeout,
};
use tracing::{debug, error, info_span, Instrument};

use crate::{
    observability::format_error_chain,
    storage::{create_private_file, data_home_directory, ensure_private_directory},
};

const MCP_FORMAT_VERSION: u32 = 1;
const MAX_MCP_CONFIG_BYTES: usize = 64 * 1024;
const MCP_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum McpTransport {
    Stdio { command: String, args: Vec<String> },
    Http { url: String },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct McpServerConfig {
    pub name: String,
    pub transport: McpTransport,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct McpServerStore {
    format_version: u32,
    servers: Vec<McpServerConfig>,
}

impl Default for McpServerStore {
    fn default() -> Self {
        Self {
            format_version: MCP_FORMAT_VERSION,
            servers: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct McpToolInfo {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(rename = "inputSchema", default)]
    pub input_schema: Option<Value>,
}

pub fn list_servers() -> Result<Vec<McpServerConfig>> {
    Ok(load_store(&mcp_config_path()?)?.servers)
}

pub fn add_stdio_server(name: &str, command: &str, args: Vec<String>) -> Result<McpServerConfig> {
    add_stdio_server_at(&mcp_config_path()?, name, command, args)
}

fn add_stdio_server_at(
    path: &Path,
    name: &str,
    command: &str,
    args: Vec<String>,
) -> Result<McpServerConfig> {
    validate_server_name(name)?;
    if command.trim().is_empty() {
        bail!("MCP server command must not be empty");
    }
    let entry = McpServerConfig {
        name: name.to_owned(),
        transport: McpTransport::Stdio {
            command: command.to_owned(),
            args,
        },
    };
    insert_server_at(path, entry.clone())?;
    Ok(entry)
}

pub fn add_http_server(name: &str, raw_url: &str) -> Result<McpServerConfig> {
    add_http_server_at(&mcp_config_path()?, name, raw_url)
}

fn add_http_server_at(path: &Path, name: &str, raw_url: &str) -> Result<McpServerConfig> {
    validate_server_name(name)?;
    let url = validate_mcp_http_url(raw_url)?;
    let entry = McpServerConfig {
        name: name.to_owned(),
        transport: McpTransport::Http {
            url: url.to_string(),
        },
    };
    insert_server_at(path, entry.clone())?;
    Ok(entry)
}

pub fn remove_server(name: &str) -> Result<bool> {
    remove_server_at(&mcp_config_path()?, name)
}

fn remove_server_at(path: &Path, name: &str) -> Result<bool> {
    let mut store = load_store(path)?;
    let before = store.servers.len();
    store.servers.retain(|s| s.name != name);
    let removed = store.servers.len() < before;
    if removed {
        save_store(path, &store)?;
    }
    Ok(removed)
}

pub fn get_server(name: &str) -> Result<McpServerConfig> {
    load_store(&mcp_config_path()?)?
        .servers
        .into_iter()
        .find(|s| s.name == name)
        .with_context(|| format!("No MCP server registered with name '{name}'"))
}

pub async fn list_tools(server: &McpServerConfig) -> Result<Vec<McpToolInfo>> {
    let transport_kind = match &server.transport {
        McpTransport::Stdio { .. } => "stdio",
        McpTransport::Http { .. } => "http",
    };
    let span = info_span!(
        "mcp.tools",
        server = %server.name,
        transport = transport_kind,
    );
    async move {
        let started = Instant::now();
        let result = timeout(
            MCP_REQUEST_TIMEOUT,
            execute_rpc(&server.transport, "tools/list", json!({})),
        )
        .await
        .context("MCP tools/list timed out")
        .and_then(|inner| inner)
        .inspect_err(|err| {
            error!(
                elapsed_ms = started.elapsed().as_millis() as u64,
                error = %err,
                error_chain = %format_error_chain(err),
                "MCP tools/list failed"
            );
        })?;
        let tools_val = result
            .get("tools")
            .cloned()
            .unwrap_or_else(|| Value::Array(Vec::new()));
        let tools: Vec<McpToolInfo> =
            serde_json::from_value(tools_val).context("Invalid MCP tools/list response")?;
        debug!(
            tools_count = tools.len(),
            elapsed_ms = started.elapsed().as_millis() as u64,
            "MCP tools/list succeeded"
        );
        Ok(tools)
    }
    .instrument(span)
    .await
}

pub async fn call_tool(
    server: &McpServerConfig,
    tool_name: &str,
    arguments: Value,
) -> Result<Value> {
    if !arguments.is_object() {
        bail!("MCP tool arguments must be a JSON object");
    }
    let transport_kind = match &server.transport {
        McpTransport::Stdio { .. } => "stdio",
        McpTransport::Http { .. } => "http",
    };
    let span = info_span!(
        "mcp.call",
        server = %server.name,
        tool = tool_name,
        transport = transport_kind,
    );
    async move {
        let started = Instant::now();
        let res = timeout(
            MCP_REQUEST_TIMEOUT,
            execute_rpc(
                &server.transport,
                "tools/call",
                json!({
                    "name": tool_name,
                    "arguments": arguments
                }),
            ),
        )
        .await
        .context("MCP tools/call timed out")
        .and_then(|inner| inner);
        match &res {
            Ok(_) => debug!(
                elapsed_ms = started.elapsed().as_millis() as u64,
                "MCP tools/call succeeded"
            ),
            Err(err) => error!(
                elapsed_ms = started.elapsed().as_millis() as u64,
                error = %err,
                error_chain = %format_error_chain(err),
                "MCP tools/call failed"
            ),
        }
        res
    }
    .instrument(span)
    .await
}

async fn execute_rpc(transport: &McpTransport, method: &str, params: Value) -> Result<Value> {
    match transport {
        McpTransport::Stdio { command, args } => {
            execute_stdio_rpc(command, args, method, params).await
        }
        McpTransport::Http { url } => execute_http_rpc(url, method, params).await,
    }
}

async fn execute_stdio_rpc(
    command: &str,
    args: &[String],
    method: &str,
    params: Value,
) -> Result<Value> {
    let mut child = Command::new(command)
        .args(args)
        .env_remove("API_KEY").env_remove("GEMINI_API_KEY")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("Could not spawn MCP server '{command}'"))?;

    let mut stdin = child.stdin.take().context("MCP child has no stdin")?;
    let stdout = child.stdout.take().context("MCP child has no stdout")?;
    let mut reader = BufReader::new(stdout).lines();

    let init_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "forgeos", "version": env!("CARGO_PKG_VERSION") }
        }
    });
    write_json_line(&mut stdin, &init_req).await?;
    let _init_resp = read_rpc_response(&mut reader, 1).await?;

    let initialized_notif = json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized"
    });
    write_json_line(&mut stdin, &initialized_notif).await?;

    let call_req = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": method,
        "params": params
    });
    write_json_line(&mut stdin, &call_req).await?;
    let result = read_rpc_response(&mut reader, 2).await?;

    drop(stdin);
    let _ = child.kill().await;
    Ok(result)
}

async fn write_json_line(stdin: &mut tokio::process::ChildStdin, value: &Value) -> Result<()> {
    let mut line = serde_json::to_string(value)?;
    line.push('\n');
    stdin
        .write_all(line.as_bytes())
        .await
        .context("Failed writing JSON-RPC message to MCP server")?;
    stdin.flush().await?;
    Ok(())
}

async fn read_rpc_response(
    lines: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    expected_id: u64,
) -> Result<Value> {
    while let Some(line) = lines
        .next_line()
        .await
        .context("Failed reading JSON-RPC response from MCP server")?
    {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(_) => continue,
        };
        if msg.get("id").and_then(|v| v.as_u64()) != Some(expected_id) {
            continue;
        }
        if let Some(error) = msg.get("error") {
            bail!("MCP server returned JSON-RPC error: {error}");
        }
        return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
    }
    bail!("MCP server closed stdout before responding to request id {expected_id}")
}

async fn execute_http_rpc(url: &str, method: &str, params: Value) -> Result<Value> {
    let client = Client::builder()
        .timeout(MCP_REQUEST_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()?;

    let init_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "forgeos", "version": env!("CARGO_PKG_VERSION") }
        }
    });
    let _ = client.post(url).json(&init_req).send().await?;

    let req = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": method,
        "params": params
    });
    let resp = client
        .post(url)
        .json(&req)
        .send()
        .await
        .context("Could not reach HTTP MCP server")?;
    if !resp.status().is_success() {
        bail!("HTTP MCP server returned status {}", resp.status());
    }
    let msg: Value = resp
        .json()
        .await
        .context("Invalid JSON-RPC response from HTTP MCP")?;
    if let Some(error) = msg.get("error") {
        bail!("MCP server returned JSON-RPC error: {error}");
    }
    Ok(msg.get("result").cloned().unwrap_or(Value::Null))
}

fn validate_server_name(name: &str) -> Result<()> {
    let valid = (2..=64).contains(&name.len())
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b));
    if !valid {
        bail!("MCP server name must match ^[a-z][a-z0-9._-]{{1,63}}$");
    }
    Ok(())
}

fn validate_mcp_http_url(raw_url: &str) -> Result<Url> {
    let url = Url::parse(raw_url).context("MCP URL must be an absolute HTTP or HTTPS URL")?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        bail!("MCP URL must be an HTTP(S) URL without embedded credentials");
    }
    let host = url.host_str().unwrap_or_default();
    let is_loopback = host.eq_ignore_ascii_case("localhost")
        || matches!(host.parse::<IpAddr>(), Ok(ip) if ip.is_loopback());
    if url.scheme() == "http" && !is_loopback {
        bail!("Use HTTPS for a non-loopback MCP server URL");
    }
    Ok(url)
}

fn insert_server_at(path: &Path, entry: McpServerConfig) -> Result<()> {
    let mut store = load_store(path)?;
    if store.servers.iter().any(|s| s.name == entry.name) {
        bail!(
            "MCP server '{}' is already registered; remove it first to replace",
            entry.name
        );
    }
    store.servers.push(entry);
    store.servers.sort_by(|a, b| a.name.cmp(&b.name));
    save_store(path, &store)
}

fn mcp_config_path() -> Result<PathBuf> {
    Ok(data_home_directory()?
        .join("forgeos")
        .join("mcp-servers.json"))
}

fn load_store(path: &Path) -> Result<McpServerStore> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(McpServerStore::default())
        }
        Err(err) => {
            return Err(err)
                .with_context(|| format!("Could not inspect MCP server file {}", path.display()))
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        bail!("MCP server config path must be a regular file");
    }
    if metadata.len() > MAX_MCP_CONFIG_BYTES as u64 {
        bail!("MCP server config exceeds {MAX_MCP_CONFIG_BYTES} bytes");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            bail!("MCP server config has permissions broader than 0600");
        }
    }
    let bytes = fs::read(path)
        .with_context(|| format!("Could not read MCP server config {}", path.display()))?;
    let store: McpServerStore =
        serde_json::from_slice(&bytes).context("MCP server config is not valid JSON")?;
    if store.format_version != MCP_FORMAT_VERSION {
        bail!(
            "Unsupported MCP server config version {}",
            store.format_version
        );
    }
    Ok(store)
}

fn save_store(path: &Path, store: &McpServerStore) -> Result<()> {
    let dir = path
        .parent()
        .context("MCP server config path has no parent directory")?;
    ensure_private_directory(dir, "mcp servers")?;
    let bytes =
        serde_json::to_vec_pretty(store).context("Could not serialize MCP server config")?;
    if bytes.len() > MAX_MCP_CONFIG_BYTES {
        bail!("MCP server config exceeds {MAX_MCP_CONFIG_BYTES} bytes");
    }

    static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);
    let (temp_path, mut file) = (0..32)
        .find_map(|_| {
            let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let temp = dir.join(format!(".mcp-servers-{}-{id}.tmp", std::process::id()));
            match create_private_file(&temp) {
                Ok(f) => Some(Ok((temp, f))),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => None,
                Err(e) => Some(Err(e)),
            }
        })
        .context("Could not allocate temporary MCP server config")??;

    let write_res = file.write_all(&bytes).and_then(|()| file.sync_all());
    drop(file);
    if let Err(err) = write_res {
        let _ = fs::remove_file(&temp_path);
        return Err(err).context("Could not write temporary MCP server config");
    }
    if let Err(err) = fs::rename(&temp_path, path) {
        let _ = fs::remove_file(&temp_path);
        return Err(err).context("Could not atomically update MCP server config");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    use super::{
        add_http_server_at, add_stdio_server_at, load_store, remove_server_at, McpTransport,
    };

    fn test_path() -> PathBuf {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "forgeos-mcp-test-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        root.join("forgeos").join("mcp-servers.json")
    }

    #[test]
    fn registers_lists_and_removes_stdio_and_http_servers() {
        let path = test_path();
        let slack = add_stdio_server_at(
            &path,
            "slack",
            "npx",
            vec!["-y".into(), "@modelcontextprotocol/server-slack".into()],
        )
        .unwrap();
        assert_eq!(slack.name, "slack");
        assert!(matches!(slack.transport, McpTransport::Stdio { .. }));

        assert!(add_stdio_server_at(&path, "slack", "npx", vec![]).is_err());
        assert!(add_http_server_at(&path, "remote", "http://192.0.2.10:3000/mcp").is_err());
        assert!(add_http_server_at(&path, "remote", "https://mcp.example.com/mcp").is_ok());

        let store = load_store(&path).unwrap();
        assert_eq!(store.servers.len(), 2);

        assert!(remove_server_at(&path, "slack").unwrap());
        assert!(!remove_server_at(&path, "slack").unwrap());
        assert_eq!(load_store(&path).unwrap().servers.len(), 1);

        fs::remove_dir_all(path.parent().unwrap().parent().unwrap()).unwrap();
    }
}
