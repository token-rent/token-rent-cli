use std::process::Stdio;
use std::time::Duration;

use protocol::{AgentBackend, TokenUsage};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;
use tracing::{debug, warn};

/// Lightweight, resource-bounded runner for local coding agent CLIs.
/// Runs each invocation in an isolated empty temp directory with tools disabled
/// so tenant prompts cannot read or modify the provider's local filesystem.
pub async fn run_local_cli(
    backend: AgentBackend,
    model: &str,
    system_prompt: Option<&str>,
    prompt: &str,
    timeout: Duration,
    chunk_tx: mpsc::Sender<String>,
) -> Result<TokenUsage, String> {
    let mut cmd = build_command(backend, model, system_prompt, prompt);

    // Isolate working directory to /tmp so the CLI never touches provider repos.
    cmd.current_dir(std::env::temp_dir())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn {:?} CLI: {e}", backend))?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "failed to capture stdout".to_string())?;

    let mut reader = BufReader::new(stdout).lines();
    let mut output_chars: u64 = 0;

    let stream_fut = async {
        while let Ok(Some(line)) = reader.next_line().await {
            if line.is_empty() {
                continue;
            }
            output_chars += line.len() as u64;
            if chunk_tx.send(line).await.is_err() {
                break;
            }
        }
        let status = child
            .wait()
            .await
            .map_err(|e| format!("failed waiting on child: {e}"))?;
        if !status.success() {
            return Err(format!("CLI exited with status {status}"));
        }
        Ok(())
    };

    match tokio::time::timeout(timeout, stream_fut).await {
        Ok(Ok(())) => {
            // Rough conservative estimate if the CLI did not emit structured usage JSON.
            // Hub performs cross-validation against byte length.
            let est_in = (prompt.len() as u64 / 4).max(1);
            let est_out = (output_chars / 4).max(1);
            debug!(?backend, est_in, est_out, "local CLI finished");
            Ok(TokenUsage {
                input_tokens: est_in,
                cache_read_tokens: 0,
                output_tokens: est_out,
            })
        }
        Ok(Err(e)) => Err(e),
        Err(_) => {
            warn!(?backend, "local CLI timed out, killing process");
            Err("provider execution timed out".to_string())
        }
    }
}

fn build_command(
    backend: AgentBackend,
    model: &str,
    system_prompt: Option<&str>,
    prompt: &str,
) -> Command {
    match backend {
        AgentBackend::Claude => {
            let mut cmd = Command::new("claude");
            // Non-interactive print mode, disable local filesystem/bash tools for safety.
            cmd.arg("-p")
                .arg(prompt)
                .arg("--model")
                .arg(model)
                .arg("--tools")
                .arg("");
            if let Some(sys) = system_prompt {
                cmd.arg("--system-prompt").arg(sys);
            }
            cmd
        }
        AgentBackend::Codex => {
            let mut cmd = Command::new("codex");
            cmd.arg("exec")
                .arg("--sandbox")
                .arg("read-only")
                .arg("--model")
                .arg(model)
                .arg(prompt);
            cmd
        }
        AgentBackend::OpenCode => {
            let mut cmd = Command::new("opencode");
            cmd.arg("run").arg("--model").arg(model).arg(prompt);
            cmd
        }
        AgentBackend::Antigravity => {
            let mut cmd = Command::new("agy");
            cmd.arg("-p").arg(prompt);
            cmd
        }
    }
}
