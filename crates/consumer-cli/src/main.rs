use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use axum::{
    Json, Router,
    body::Body,
    extract::State,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use clap::{Parser, Subcommand};
use protocol::{AnthropicMessageRequest, ChatCompletionRequest, ChatMessage};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tracing::{error, info, warn};

const DEFAULT_HUB_URL: &str = "https://hub.white-box.cc";

/// Persisted local configuration stored at `~/.token-rent/consumer.json`
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct LocalConfig {
    hub_url: Option<String>,
    api_key: Option<String>,
    tenant_id: Option<String>,
}

fn config_path() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join(".token-rent").join("consumer.json")
}

fn load_config() -> LocalConfig {
    let path = config_path();
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_config(cfg: &LocalConfig) {
    let path = config_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(cfg) {
        if let Err(e) = std::fs::write(&path, json) {
            warn!("failed to save local config to {}: {e}", path.display());
        }
    }
}

#[derive(Parser, Debug)]
#[command(
    name = "consumer-cli",
    about = "Local OpenAI/Anthropic HTTP proxy & account CLI for Token Rent Hub"
)]
struct Cli {
    /// Cloudflare Hub base URL (saved to ~/.token-rent/consumer.json)
    #[arg(long, global = true, env = "HUB_HTTP_URL")]
    hub_url: Option<String>,

    /// Consumer API key (saved to ~/.token-rent/consumer.json)
    #[arg(long, global = true, env = "CONSUMER_API_KEY")]
    api_key: Option<String>,

    /// Reuse an existing tenant ID (e.g. when switching computers)
    #[arg(long, global = true, env = "TENANT_ID")]
    tenant_id: Option<String>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Authenticate in the browser and automatically receive api_key + tenant_id
    Login,
    /// Start local HTTP proxy for Coding Agents (auto-runs browser login if not authenticated)
    Serve {
        /// Local address to bind the HTTP proxy
        #[arg(long, default_value = "127.0.0.1:8787")]
        listen: SocketAddr,
    },
    /// Show saved local config (~/.token-rent/consumer.json) including tenant_id
    Config,
    /// Show current consumer balance and recent transactions
    Balance,
    /// Top up consumer balance
    Topup {
        /// Amount in USD
        #[arg(long)]
        amount: f64,
        /// Optional payment reference
        #[arg(long)]
        reference: Option<String>,
    },
    /// Show recent session token usage and spend
    Usage,
    /// Preview pay-as-you-go cost & split for a given model and token count
    Estimate {
        #[arg(long, default_value = "claude-sonnet-4")]
        model: String,
        #[arg(long, default_value_t = 10_000)]
        input_tokens: u64,
        #[arg(long, default_value_t = 2_000)]
        output_tokens: u64,
    },
}

struct AppState {
    client: Client,
    hub_url: String,
    api_key: String,
    tenant_id: String,
}

fn open_browser(url: &str) {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(url).spawn();
    #[cfg(target_os = "linux")]
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("cmd")
        .args(["/C", "start", "", url])
        .spawn();
}

async fn run_browser_login(
    client: &Client,
    base: &str,
    requested_tenant: Option<&str>,
) -> Result<(String, String), String> {
    let start_resp = client
        .post(format!("{base}/v1/cli-auth/start"))
        .json(&serde_json::json!({ "tenant_id": requested_tenant }))
        .send()
        .await
        .map_err(|e| format!("failed to start CLI auth: {e}"))?;

    if !start_resp.status().is_success() {
        return Err(format!(
            "CLI auth start failed ({}): {}",
            start_resp.status(),
            start_resp.text().await.unwrap_or_default()
        ));
    }

    let start_json: serde_json::Value = start_resp
        .json()
        .await
        .map_err(|e| format!("invalid auth start json: {e}"))?;
    let device_code = start_json["device_code"]
        .as_str()
        .ok_or("missing device_code")?
        .to_string();
    let user_code = start_json["user_code"].as_str().unwrap_or("-");
    let verify_url = start_json["verify_url"]
        .as_str()
        .ok_or("missing verify_url")?;

    println!("=== Token Rent CLI Browser Authorization ===");
    println!("Code : {user_code}");
    println!("URL  : {verify_url}");
    println!("Opening browser... Please log in and click 'Approve' on the web page.");
    open_browser(verify_url);

    for _ in 0..300 {
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        let poll_resp = client
            .get(format!("{base}/v1/cli-auth/poll?device_code={device_code}"))
            .send()
            .await;
        let Ok(resp) = poll_resp else { continue };
        if !resp.status().is_success() {
            continue;
        }
        let v: serde_json::Value = resp.json().await.unwrap_or_default();
        match v["status"].as_str() {
            Some("approved") => {
                let api_key = v["api_key"]
                    .as_str()
                    .ok_or("missing api_key in approval")?
                    .to_string();
                let tenant_id = v["tenant_id"]
                    .as_str()
                    .ok_or("missing tenant_id in approval")?
                    .to_string();
                println!("Authorized! Assigned tenant_id = {tenant_id}");
                return Ok((api_key, tenant_id));
            }
            Some("expired") => return Err("Authorization code expired. Please retry.".into()),
            _ => {}
        }
    }
    Err("Authorization timed out.".into())
}

fn fmt_usd(micro: i64) -> String {
    format!("${:.4}", micro as f64 / 1_000_000.0)
}

async fn resolve_tenant(
    client: &Client,
    base: &str,
    api_key: &str,
    requested_tenant: Option<&str>,
) -> String {
    let resp = client
        .post(format!("{base}/v1/tenants/resolve"))
        .bearer_auth(api_key)
        .json(&serde_json::json!({ "tenant_id": requested_tenant }))
        .send()
        .await;

    match resp {
        Ok(r) if r.status().is_success() => {
            let v: serde_json::Value = r.json().await.unwrap_or_default();
            if let Some(tid) = v["tenant_id"].as_str() {
                let reused = v["reused"].as_bool().unwrap_or(false);
                info!(tenant_id = %tid, reused, "tenant resolved with hub");
                return tid.to_string();
            }
        }
        Ok(r) => {
            warn!(
                "hub tenant resolve returned {}: {}",
                r.status(),
                r.text().await.unwrap_or_default()
            );
        }
        Err(e) => warn!("could not reach hub to resolve tenant: {e}"),
    }

    requested_tenant
        .map(|s| s.to_string())
        .unwrap_or_else(|| "ten_local".to_string())
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter("consumer_cli=info")
        .init();

    let cli = Cli::parse();
    let mut cfg = load_config();

    let hub_url = cli
        .hub_url
        .or_else(|| cfg.hub_url.clone())
        .unwrap_or_else(|| DEFAULT_HUB_URL.to_string())
        .trim_end_matches('/')
        .to_string();

    let api_key = cli.api_key.or_else(|| cfg.api_key.clone()).unwrap_or_default();

    if matches!(cli.command, Commands::Config) {
        println!("Config file : {}", config_path().display());
        println!("Hub URL     : {hub_url}");
        println!(
            "API Key     : {}",
            if api_key.is_empty() {
                "(not set)"
            } else {
                &api_key[..api_key.len().min(14)]
            }
        );
        println!(
            "Tenant ID   : {}",
            cfg.tenant_id.as_deref().unwrap_or("(not allocated yet)")
        );
        return;
    }

    let client = Client::new();

    if matches!(cli.command, Commands::Login) {
        let requested = cli.tenant_id.as_deref().or(cfg.tenant_id.as_deref());
        match run_browser_login(&client, &hub_url, requested).await {
            Ok((new_key, new_tid)) => {
                cfg.hub_url = Some(hub_url);
                cfg.api_key = Some(new_key);
                cfg.tenant_id = Some(new_tid);
                save_config(&cfg);
                println!("Saved credentials to {}", config_path().display());
            }
            Err(e) => {
                eprintln!("Login failed: {e}");
                std::process::exit(1);
            }
        }
        return;
    }

    if api_key.is_empty() && !matches!(cli.command, Commands::Estimate { .. } | Commands::Serve { .. }) {
        eprintln!("Not logged in. Run `consumer-cli login` first.");
        std::process::exit(1);
    }

    match cli.command {
        Commands::Config | Commands::Login => unreachable!(),
        Commands::Serve { listen } => {
            let requested = cli.tenant_id.as_deref().or(cfg.tenant_id.as_deref());
            let (api_key, tenant_id) = if api_key.is_empty() {
                match run_browser_login(&client, &hub_url, requested).await {
                    Ok((k, t)) => (k, t),
                    Err(e) => {
                        eprintln!("Browser authorization failed: {e}");
                        std::process::exit(1);
                    }
                }
            } else {
                let tid = resolve_tenant(&client, &hub_url, &api_key, requested).await;
                (api_key, tid)
            };

            // Persist hub_url, api_key, and tenant_id locally for future runs
            cfg.hub_url = Some(hub_url.clone());
            cfg.api_key = Some(api_key.clone());
            cfg.tenant_id = Some(tenant_id.clone());
            save_config(&cfg);

            let state = Arc::new(AppState {
                client,
                hub_url,
                api_key,
                tenant_id: tenant_id.clone(),
            });
            let app = Router::new()
                .route("/health", get(health))
                .route("/v1/chat/completions", post(openai_chat_completions))
                .route("/v1/messages", post(anthropic_messages))
                .with_state(state);

            info!(%listen, %tenant_id, config = %config_path().display(), "consumer-cli local proxy listening");
            info!(
                "Point your coding agent to: OPENAI_BASE_URL=http://{}/v1 or ANTHROPIC_BASE_URL=http://{}",
                listen, listen
            );

            let listener = tokio::net::TcpListener::bind(listen)
                .await
                .expect("failed to bind local port");
            axum::serve(listener, app).await.expect("server error");
        }
        Commands::Balance => {
            let resp = client
                .get(format!("{hub_url}/v1/wallet/balance"))
                .bearer_auth(&api_key)
                .send()
                .await;
            match resp {
                Ok(r) if r.status().is_success() => {
                    let v: serde_json::Value = r.json().await.unwrap_or_default();
                    println!("=== Consumer Wallet ===");
                    println!("Account ID : {}", v["id"].as_str().unwrap_or("-"));
                    println!(
                        "Tenant ID  : {}",
                        cfg.tenant_id.as_deref().unwrap_or("(not allocated yet)")
                    );
                    println!(
                        "Balance    : {}",
                        fmt_usd(v["balance_micro_usd"].as_i64().unwrap_or(0))
                    );
                }
                Ok(r) => eprintln!("Error ({}): {}", r.status(), r.text().await.unwrap_or_default()),
                Err(e) => eprintln!("Failed to reach Hub: {e}"),
            }
        }
        Commands::Topup { amount, reference } => {
            let resp = client
                .post(format!("{hub_url}/v1/wallet/topup"))
                .bearer_auth(&api_key)
                .json(&serde_json::json!({ "amount_usd": amount, "reference": reference }))
                .send()
                .await;
            match resp {
                Ok(r) if r.status().is_success() => {
                    let v: serde_json::Value = r.json().await.unwrap_or_default();
                    println!(
                        "Top-up completed! tx_id={} credited={}",
                        v["tx_id"].as_str().unwrap_or("-"),
                        fmt_usd(v["credited_micro_usd"].as_i64().unwrap_or(0))
                    );
                }
                Ok(r) => eprintln!("Top-up failed ({}): {}", r.status(), r.text().await.unwrap_or_default()),
                Err(e) => eprintln!("Failed to reach Hub: {e}"),
            }
        }
        Commands::Usage => {
            let resp = client
                .get(format!("{hub_url}/v1/wallet/usage"))
                .bearer_auth(&api_key)
                .send()
                .await;
            match resp {
                Ok(r) if r.status().is_success() => {
                    let rows: Vec<serde_json::Value> = r.json().await.unwrap_or_default();
                    if rows.is_empty() {
                        println!("No sessions recorded yet.");
                        return;
                    }
                    println!(
                        "{:<10} {:<10} {:<18} {:>8} {:>8} {:>10}",
                        "REQ_ID", "BACKEND", "MODEL", "IN_TOK", "OUT_TOK", "COST"
                    );
                    for row in rows {
                        let id = row["request_id"].as_str().unwrap_or("-");
                        let short_id = &id[..id.len().min(8)];
                        println!(
                            "{:<10} {:<10} {:<18} {:>8} {:>8} {:>10}",
                            short_id,
                            row["backend"].as_str().unwrap_or("-"),
                            row["model"].as_str().unwrap_or("-"),
                            row["input_tokens"].as_i64().unwrap_or(0),
                            row["output_tokens"].as_i64().unwrap_or(0),
                            fmt_usd(row["consumer_charge_micro_usd"].as_i64().unwrap_or(0)),
                        );
                    }
                }
                Ok(r) => eprintln!("Error ({}): {}", r.status(), r.text().await.unwrap_or_default()),
                Err(e) => eprintln!("Failed to reach Hub: {e}"),
            }
        }
        Commands::Estimate {
            model,
            input_tokens,
            output_tokens,
        } => {
            let resp = client
                .post(format!("{hub_url}/v1/billing/preview"))
                .json(&serde_json::json!({
                    "model": model,
                    "usage": {
                        "input_tokens": input_tokens,
                        "cache_read_tokens": 0,
                        "output_tokens": output_tokens
                    }
                }))
                .send()
                .await;
            match resp {
                Ok(r) if r.status().is_success() => {
                    let s: serde_json::Value = r.json().await.unwrap_or_default();
                    println!("=== Billing Estimate ({model}) ===");
                    println!(
                        "Official Baseline : {}",
                        fmt_usd(s["baseline_micro_usd"].as_i64().unwrap_or(0))
                    );
                    println!(
                        "You Pay (60%)     : {}",
                        fmt_usd(s["consumer_charge_micro_usd"].as_i64().unwrap_or(0))
                    );
                    println!(
                        "Provider Earns    : {}",
                        fmt_usd(s["provider_earn_micro_usd"].as_i64().unwrap_or(0))
                    );
                    println!(
                        "Platform Fee      : {}",
                        fmt_usd(s["platform_earn_micro_usd"].as_i64().unwrap_or(0))
                    );
                }
                Ok(r) => eprintln!("Error ({}): {}", r.status(), r.text().await.unwrap_or_default()),
                Err(e) => eprintln!("Failed to reach Hub: {e}"),
            }
        }
    }
}

async fn health(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    Json(serde_json::json!({
        "status": "ok",
        "service": "consumer-cli",
        "tenant_id": state.tenant_id
    }))
}

async fn openai_chat_completions(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ChatCompletionRequest>,
) -> Response {
    forward_to_hub(&state, &req).await
}

async fn anthropic_messages(
    State(state): State<Arc<AppState>>,
    Json(req): Json<AnthropicMessageRequest>,
) -> Response {
    let mut messages = Vec::with_capacity(req.messages.len() + 1);
    if let Some(sys) = req.system {
        messages.push(ChatMessage {
            role: "system".into(),
            content: sys,
        });
    }
    messages.extend(req.messages);

    let unified = ChatCompletionRequest {
        model: req.model,
        messages,
        stream: req.stream,
        max_tokens: req.max_tokens,
        temperature: None,
    };
    forward_to_hub(&state, &unified).await
}

async fn forward_to_hub(state: &AppState, payload: &ChatCompletionRequest) -> Response {
    let url = format!("{}/v1/chat/completions", state.hub_url);
    match state
        .client
        .post(&url)
        .bearer_auth(&state.api_key)
        .header("X-Tenant-Id", &state.tenant_id)
        .json(payload)
        .send()
        .await
    {
        Ok(resp) => {
            let status =
                StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            let content_type = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("application/json")
                .to_string();
            let stream = resp.bytes_stream();
            Response::builder()
                .status(status)
                .header(header::CONTENT_TYPE, content_type)
                .body(Body::from_stream(stream))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
        Err(e) => {
            error!("failed calling hub: {e}");
            (StatusCode::BAD_GATEWAY, format!("hub connection error: {e}")).into_response()
        }
    }
}
