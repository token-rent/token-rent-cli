use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::billing::TokenUsage;

/// Supported local coding agent CLIs that a provider can host.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum AgentBackend {
    Claude,
    Codex,
    OpenCode,
    Antigravity,
}

/// Capabilities advertised by a provider when connecting to the Hub.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderCapabilities {
    pub provider_id: String,
    pub backends: Vec<AgentBackend>,
    pub models: Vec<String>,
    pub max_concurrency: u32,
}

/// Messages sent from Provider CLI -> Cloudflare Hub over WebSocket.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ProviderToHub {
    Register {
        api_key: String,
        capabilities: ProviderCapabilities,
    },
    Heartbeat {
        active_tasks: u32,
    },
    Chunk {
        request_id: Uuid,
        delta: String,
    },
    Done {
        request_id: Uuid,
        usage: TokenUsage,
        finish_reason: String,
    },
    Error {
        request_id: Uuid,
        code: String,
        message: String,
    },
}

/// Messages sent from Cloudflare Hub -> Provider CLI over WebSocket.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HubToProvider {
    Registered {
        node_id: String,
    },
    HeartbeatAck,
    Invoke {
        request_id: Uuid,
        backend: AgentBackend,
        model: String,
        system_prompt: Option<String>,
        prompt: String,
        max_tokens: Option<u32>,
    },
    Cancel {
        request_id: Uuid,
    },
}
