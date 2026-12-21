// AI-hint: The typed bodies of the agent directory (/v1/agents) and of the LoRA load request.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/schemas/wire.py, usr/lib/mios/agent-pipe/server.py
use axum::response::Response;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `POST /v1/inference/lora/load`. The handler rejects empty strings (400).
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct LoraLoadRequest {
    pub lora_name: String,
    pub lora_path: String,
}

impl LoraLoadRequest {
    /// The checked body, or the 422 reply that names the wrong fields.
    pub fn from_body(body: &[u8]) -> Result<LoraLoadRequest, Response> {
        todo!("port")
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AgentDirectoryEntry {
    pub author: String,
    pub name: String,
    pub version: String,
    pub role: String,
    pub kind: String,
    pub capabilities: Vec<String>,
    pub card: String,
    pub a2a: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AgentDirectoryResponse {
    /// Always "list".
    pub object: &'static str,
    pub provider: Value,
    pub version: String,
    pub count: usize,
    pub card: String,
    pub data: Vec<AgentDirectoryEntry>,
}
