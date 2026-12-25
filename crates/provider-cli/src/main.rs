mod runner;

use std::sync::Arc;
use std::time::Duration;

use clap::{Parser, Subcommand};
use futures_util::{SinkExt, StreamExt};
use protocol::{AgentBackend, HubToProvider, ProviderCapabilities, ProviderToHub};
use reqwest::Client;
use tokio::sync::{Semaphore, mpsc};
use tokio_tungstenite::{connect_async, tungstenite::Message};
use tracing::{error, info, warn};
use uuid::Uuid;

#[derive(Parser, Debug)]
#[command(
    name = "provider-cli",
    about = "Rent out local claude/codex/opencode CLI capacity & manage provider earnings"
)]
struct Cli {
    /// Cloudflare Hub HTTP base URL (used for status/earnings/withdraw)
    #[arg(
        long,
        global = true,
        env = "HUB_HTTP_URL",
        default_value = "https://hub.white-box.cc"
    )]
    hub_http_url: String,

    /// Provider API key issued by the Hub
    #[arg(long, global = true, env = "PROVIDER_API_KEY")]
    api_key: String,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Start hosting local claude/codex/opencode CLIs and connect to Hub
    Serve {
        /// Cloudflare Hub WebSocket URL
        #[arg(
            long,
            env = "HUB_WS_URL",
            default_value = "wss://hub.white-box.cc/ws/provider"
        )]
        hub_ws_url: String,

        /// Unique provider node ID
        #[arg(long, env = "PROVIDER_ID", default_value = "provider-local-1")]
        provider_id: String,

        /// Enabled backends (comma-separated: claude,codex,opencode,antigravity)
        #[arg(long, value_delimiter = ',', default_value = "claude,codex,opencode,antigravity")]
        backends: Vec<String>,

        /// Maximum concurrent local CLI processes (keeps local CPU/RAM low)
        #[arg(long, default_value_t = 2)]
        max_concurrency: u32,

        /// Per-request timeout in seconds
        #[arg(long, default_value_t = 120)]
        timeout_secs: u64,
    },
    /// Show provider account status, pending earnings, and Hub health
    Status,
    /// Show recent rented sessions (token usage & earnings per request)
    Earnings,
    /// Request a withdrawal of provider earnings
    Withdraw {
        /// Amount in USD to withdraw
        #[arg(long)]
        amount: f64,
        /// Payout destination (Alipay / USDT / Bank)
        #[arg(long)]
        to: String,
    },
}

fn parse_backends(raw: &[String]) -> Vec<AgentBackend> {
    raw.iter()
        .filter_map(|s| match s.trim().to_lowercase().as_str() {
            "claude" => Some(AgentBackend::Claude),
            "codex" => Some(AgentBackend::Codex),
            "opencode" => Some(AgentBackend::OpenCode),
            "antigravity" | "agy" => Some(AgentBackend::Antigravity),
            other => {
                warn!("ignoring unknown backend: {other}");
                None
            }
        })
        .collect()
}

fn fmt_usd(micro: i64) -> String {
    format!("${:.4}", micro as f64 / 1_000_000.0)
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter("provider_cli=info")
        .init();

    let cli = Cli::parse();
    let base = cli.hub_http_url.trim_end_matches('/').to_string();

    match cli.command {
        Commands::Serve {
            hub_ws_url,
            provider_id,
            backends,
            max_concurrency,
            timeout_secs,
        } => {
            run_serve(
                hub_ws_url,
                cli.api_key,
                provider_id,
                parse_backends(&backends),
                max_concurrency,
                timeout_secs,
            )
            .await;
        }
        Commands::Status => {
            let client = Client::new();
            let resp = client
                .get(format!("{base}/v1/wallet/balance"))
                .bearer_auth(&cli.api_key)
                .send()
                .await;
            match resp {
                Ok(r) if r.status().is_success() => {
                    let v: serde_json::Value = r.json().await.unwrap_or_default();
                    println!("=== Provider Status ===");
                    println!("Account ID : {}", v["id"].as_str().unwrap_or("-"));
                    println!("Role       : {}", v["role"].as_str().unwrap_or("-"));
                    println!(
                        "Earnings   : {} (withdrawable)",
                        fmt_usd(v["earnings_micro_usd"].as_i64().unwrap_or(0))
                    );
                    println!(
                        "Balance    : {} (consumer)",
                        fmt_usd(v["balance_micro_usd"].as_i64().unwrap_or(0))
                    );
                }
                Ok(r) => eprintln!("Error ({}): {}", r.status(), r.text().await.unwrap_or_default()),
                Err(e) => eprintln!("Failed to reach Hub: {e}"),
            }
        }
        Commands::Earnings => {
            let client = Client::new();
            let resp = client
                .get(format!("{base}/v1/wallet/usage"))
                .bearer_auth(&cli.api_key)
                .send()
                .await;
            match resp {
                Ok(r) if r.status().is_success() => {
                    let rows: Vec<serde_json::Value> = r.json().await.unwrap_or_default();
                    if rows.is_empty() {
                        println!("No rented sessions recorded yet.");
                        return;
                    }
                    println!(
                        "{:<10} {:<10} {:<18} {:>8} {:>8} {:>10}",
                        "REQ_ID", "BACKEND", "MODEL", "IN_TOK", "OUT_TOK", "EARNED"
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
                            fmt_usd(row["provider_earn_micro_usd"].as_i64().unwrap_or(0)),
                        );
                    }
                }
                Ok(r) => eprintln!("Error ({}): {}", r.status(), r.text().await.unwrap_or_default()),
                Err(e) => eprintln!("Failed to reach Hub: {e}"),
            }
        }
        Commands::Withdraw { amount, to } => {
            let client = Client::new();
            let resp = client
                .post(format!("{base}/v1/wallet/withdraw"))
                .bearer_auth(&cli.api_key)
                .json(&serde_json::json!({ "amount_usd": amount, "destination": to }))
                .send()
                .await;
            match resp {
                Ok(r) if r.status().is_success() => {
                    let v: serde_json::Value = r.json().await.unwrap_or_default();
                    println!(
                        "Withdrawal submitted! tx_id={} status={}",
                        v["tx_id"].as_str().unwrap_or("-"),
                        v["status"].as_str().unwrap_or("pending")
                    );
                }
                Ok(r) => eprintln!("Withdraw failed ({}): {}", r.status(), r.text().await.unwrap_or_default()),
                Err(e) => eprintln!("Failed to reach Hub: {e}"),
            }
        }
    }
}

async fn run_serve(
    hub_ws_url: String,
    api_key: String,
    provider_id: String,
    backends: Vec<AgentBackend>,
    max_concurrency: u32,
    timeout_secs: u64,
) {
    let semaphore = Arc::new(Semaphore::new(max_concurrency as usize));

    info!(
        hub = %hub_ws_url,
        %provider_id,
        ?backends,
        max_concurrency,
        "starting provider-cli"
    );

    loop {
        match connect_async(&hub_ws_url).await {
            Ok((ws_stream, _)) => {
                info!("connected to hub");
                let (mut ws_tx, mut ws_rx) = ws_stream.split();
                let (out_tx, mut out_rx) = mpsc::channel::<ProviderToHub>(256);

                let reg = ProviderToHub::Register {
                    api_key: api_key.clone(),
                    capabilities: ProviderCapabilities {
                        provider_id: provider_id.clone(),
                        backends: backends.clone(),
                        models: vec![
                            "claude-sonnet-4".into(),
                            "codex".into(),
                            "opencode".into(),
                            "antigravity".into(),
                        ],
                        max_concurrency,
                    },
                };
                let _ = out_tx.send(reg).await;

                let writer = tokio::spawn(async move {
                    while let Some(msg) = out_rx.recv().await {
                        if let Ok(json) = serde_json::to_string(&msg) {
                            if ws_tx.send(Message::Text(json.into())).await.is_err() {
                                break;
                            }
                        }
                    }
                });

                let hb_tx = out_tx.clone();
                let hb_sem = semaphore.clone();
                let heartbeat = tokio::spawn(async move {
                    let mut interval = tokio::time::interval(Duration::from_secs(25));
                    loop {
                        interval.tick().await;
                        let active = max_concurrency.saturating_sub(hb_sem.available_permits() as u32);
                        if hb_tx
                            .send(ProviderToHub::Heartbeat {
                                active_tasks: active,
                            })
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                });

                while let Some(Ok(Message::Text(text))) = ws_rx.next().await {
                    match serde_json::from_str::<HubToProvider>(&text) {
                        Ok(HubToProvider::Registered { node_id }) => {
                            info!(%node_id, "registered with hub");
                        }
                        Ok(HubToProvider::HeartbeatAck) => {}
                        Ok(HubToProvider::Invoke {
                            request_id,
                            backend,
                            model,
                            system_prompt,
                            prompt,
                            ..
                        }) => {
                            spawn_invocation(
                                request_id,
                                backend,
                                model,
                                system_prompt,
                                prompt,
                                Duration::from_secs(timeout_secs),
                                semaphore.clone(),
                                out_tx.clone(),
                            );
                        }
                        Ok(HubToProvider::Cancel { request_id }) => {
                            warn!(%request_id, "received cancel request");
                        }
                        Err(e) => warn!("invalid hub message: {e}"),
                    }
                }

                heartbeat.abort();
                writer.abort();
                warn!("disconnected from hub, reconnecting in 3s...");
            }
            Err(e) => {
                error!("failed to connect to hub: {e}, retrying in 3s...");
            }
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_invocation(
    request_id: Uuid,
    backend: AgentBackend,
    model: String,
    system_prompt: Option<String>,
    prompt: String,
    timeout: Duration,
    semaphore: Arc<Semaphore>,
    out_tx: mpsc::Sender<ProviderToHub>,
) {
    tokio::spawn(async move {
        let Ok(_permit) = semaphore.try_acquire_owned() else {
            let _ = out_tx
                .send(ProviderToHub::Error {
                    request_id,
                    code: "overloaded".into(),
                    message: "provider at max concurrency".into(),
                })
                .await;
            return;
        };

        let (chunk_tx, mut chunk_rx) = mpsc::channel::<String>(64);
        let forward_tx = out_tx.clone();
        let forwarder = tokio::spawn(async move {
            while let Some(delta) = chunk_rx.recv().await {
                if forward_tx
                    .send(ProviderToHub::Chunk { request_id, delta })
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });

        let result = runner::run_local_cli(
            backend,
            &model,
            system_prompt.as_deref(),
            &prompt,
            timeout,
            chunk_tx,
        )
        .await;

        let _ = forwarder.await;

        match result {
            Ok(usage) => {
                let _ = out_tx
                    .send(ProviderToHub::Done {
                        request_id,
                        usage,
                        finish_reason: "stop".into(),
                    })
                    .await;
            }
            Err(message) => {
                let _ = out_tx
                    .send(ProviderToHub::Error {
                        request_id,
                        code: "execution_failed".into(),
                        message,
                    })
                    .await;
            }
        }
    });
}
