//! Built-in driver for a local language model served by Ollama.
//!
//! The MCP server works with any MCP client, but most people do not have one
//! wired to a local model. These functions let the same binary talk to Ollama
//! directly (`swo-mcp report`, `swo-mcp ask`), using the very same tool
//! functions and writing rules the MCP interface exposes.
//!
//! The only network traffic is HTTP to the Ollama endpoint, which defaults to
//! this machine. Nothing is sent anywhere else: redirects are never followed,
//! and a loopback endpoint is reached directly even when a proxy is configured
//! in the environment (see [`Ollama::with_host`]).

use crate::{SwoServer, prompts, reports};
use serde_json::{Value, json};
use std::time::Duration;

const DEFAULT_HOST: &str = "http://127.0.0.1:11434";
/// Used when installed and no model is named: the one the docs and installers set up.
const DEFAULT_MODEL: &str = "qwen3:8b";
/// Families tried next, in order; all handle tool calling.
const PREFERRED: &[&str] = &[
    "qwen3", "qwen2.5", "llama3.1", "llama3.2", "mistral", "gemma",
];
/// Tool-calling rounds allowed per question before giving up.
const MAX_TOOL_ROUNDS: usize = 6;

#[derive(Debug, Clone)]
pub struct Ollama {
    host: String,
    model: Option<String>,
    http: reqwest::Client,
}

/// Upper bound on any reply body. A chat reply is a few kilobytes of text; this
/// keeps a misconfigured or hostile `OLLAMA_HOST` from filling memory.
const MAX_REPLY_BYTES: usize = 8 * 1024 * 1024;

/// Reads a JSON body while enforcing `limit`, instead of buffering an unbounded body.
async fn read_json_capped(resp: reqwest::Response, limit: usize) -> Result<Value, String> {
    if let Some(len) = resp.content_length()
        && len > limit as u64
    {
        return Err(format!(
            "Ollama reply too large ({len} bytes; limit {limit})"
        ));
    }
    let mut body: Vec<u8> = Vec::new();
    let mut resp = resp;
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("unexpected reply from Ollama: {e}"))?
    {
        if body.len() + chunk.len() > limit {
            return Err(format!("Ollama reply too large (over {limit} bytes)"));
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|e| format!("unexpected reply from Ollama: {e}"))
}

/// Whether an endpoint URL names this machine: `localhost`, 127.0.0.0/8 or `::1`.
/// Anything that does not parse counts as not loopback.
pub fn is_loopback_endpoint(endpoint: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(endpoint) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    // An IPv6 host is written in brackets inside a URL.
    let host = host.trim_start_matches('[').trim_end_matches(']');
    match host.parse::<std::net::IpAddr>() {
        Ok(ip) => ip.is_loopback(),
        Err(_) => host.trim_end_matches('.').eq_ignore_ascii_case("localhost"),
    }
}

impl Ollama {
    /// `model`: explicit choice, else `SWO_MODEL`, else picked from what is installed.
    /// Endpoint: `OLLAMA_HOST`, else this machine.
    pub fn new(model: Option<String>) -> Result<Self, String> {
        let host = std::env::var("OLLAMA_HOST").unwrap_or_else(|_| DEFAULT_HOST.into());
        Self::with_host(
            &host,
            model
                .or_else(|| std::env::var("SWO_MODEL").ok())
                .filter(|m| !m.is_empty()),
        )
    }

    /// A driver for the Ollama endpoint at `host` (scheme optional).
    ///
    /// The dashboard goes to that endpoint and nowhere else, so the client is
    /// built to stay there: it follows no redirects (a redirect could name any
    /// host), and for a loopback endpoint it ignores `HTTP_PROXY`/`ALL_PROXY`,
    /// which would otherwise route even 127.0.0.1 through the proxy. A remote
    /// endpoint the user chose keeps the environment's proxy settings, since
    /// that may be the only route to it.
    pub fn with_host(host: &str, model: Option<String>) -> Result<Self, String> {
        let host = if host.contains("://") {
            host.to_string()
        } else {
            format!("http://{host}")
        };
        let host = host.trim_end_matches('/').to_string();
        let mut builder = reqwest::Client::builder()
            // Local models can take minutes on a laptop, especially on first load.
            .timeout(Duration::from_secs(900))
            .redirect(reqwest::redirect::Policy::none());
        if is_loopback_endpoint(&host) {
            builder = builder.no_proxy();
        }
        let http = builder.build().map_err(|e| e.to_string())?;
        Ok(Self { host, model, http })
    }

    /// With redirects off, a 3xx arrives as the reply itself. Name it, rather
    /// than report its (usually empty) body as malformed JSON.
    fn refuse_redirect(&self, resp: &reqwest::Response) -> Result<(), String> {
        if !resp.status().is_redirection() {
            return Ok(());
        }
        let target = resp
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("an unnamed location");
        Err(format!(
            "Ollama at {} answered with a redirect to {target} (HTTP {}), which is not followed. \
             Set OLLAMA_HOST to the endpoint's final address.",
            self.host,
            resp.status().as_u16()
        ))
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    fn unreachable(&self, e: impl std::fmt::Display) -> String {
        format!(
            "cannot reach Ollama at {} ({e}). Is it running? Start it with `ollama serve`.",
            self.host
        )
    }

    /// The model to use, resolving and remembering a default on first call.
    pub async fn model(&mut self) -> Result<String, String> {
        if let Some(m) = &self.model {
            return Ok(m.clone());
        }
        let tags = self
            .http
            .get(format!("{}/api/tags", self.host))
            .send()
            .await
            .map_err(|e| self.unreachable(e))?;
        self.refuse_redirect(&tags)?;
        let tags: Value = read_json_capped(tags, MAX_REPLY_BYTES).await?;
        let names: Vec<&str> = tags["models"]
            .as_array()
            .map(|a| a.iter().filter_map(|m| m["name"].as_str()).collect())
            .unwrap_or_default();
        let pick = names
            .iter()
            .find(|n| **n == DEFAULT_MODEL)
            .or_else(|| {
                PREFERRED
                    .iter()
                    .find_map(|family| names.iter().find(|n| n.starts_with(family)))
            })
            .or(names.first())
            .ok_or("Ollama has no models installed. Try `ollama pull qwen3:8b`.")?
            .to_string();
        self.model = Some(pick.clone());
        Ok(pick)
    }

    /// One non-streaming chat turn. Returns the assistant message object.
    async fn chat(&mut self, messages: &[Value], tools: Option<&[Value]>) -> Result<Value, String> {
        let model = self.model().await?;
        let mut body = json!({
            "model": model,
            "messages": messages,
            "stream": false,
            // Reasoning models otherwise spend minutes "thinking" about a task
            // that is rewording supplied facts.
            "think": false,
            "options": { "temperature": 0.2, "num_ctx": 16384 },
        });
        if let Some(tools) = tools {
            body["tools"] = json!(tools);
        }
        match self.post_chat(&body).await? {
            // Models without a thinking mode reject the `think` flag; retry without it.
            Err(e) if e.contains("think") => {
                if let Some(o) = body.as_object_mut() {
                    o.remove("think");
                }
                self.post_chat(&body).await?
            }
            reply => reply,
        }
    }

    /// Outer error: transport. Inner error: Ollama refused the request.
    async fn post_chat(&self, body: &Value) -> Result<Result<Value, String>, String> {
        let resp = self
            .http
            .post(format!("{}/api/chat", self.host))
            .json(body)
            .send()
            .await
            .map_err(|e| self.unreachable(e))?;
        self.refuse_redirect(&resp)?;
        let ok = resp.status().is_success();
        let value: Value = read_json_capped(resp, MAX_REPLY_BYTES).await?;
        Ok(if ok {
            Ok(value["message"].clone())
        } else {
            Err(format!(
                "Ollama error: {}",
                value["error"].as_str().unwrap_or("unknown")
            ))
        })
    }
}

/// Drop any `<think>...</think>` block a reasoning model leaves in its answer.
///
/// Each closing tag is looked for *after* its opening tag, so a stray
/// `</think>` earlier in the text does not hide a real block. A block that is
/// never closed (a reply cut off mid-thought) is dropped to the end: unfinished
/// reasoning is not part of the answer.
pub fn strip_thinking(text: &str) -> String {
    const OPEN: &str = "<think>";
    const CLOSE: &str = "</think>";
    let mut out = text.to_string();
    while let Some(start) = out.find(OPEN) {
        let body = start + OPEN.len();
        match out[body..].find(CLOSE) {
            Some(end) => out.replace_range(start..body + end + CLOSE.len(), ""),
            None => out.truncate(start),
        }
    }
    out.trim().to_string()
}

fn strip_keys(value: &mut Value, keys: &[&str]) {
    match value {
        Value::Object(map) => {
            map.retain(|k, _| !keys.contains(&k.as_str()));
            map.values_mut().for_each(|v| strip_keys(v, keys));
        }
        Value::Array(items) => items.iter_mut().for_each(|v| strip_keys(v, keys)),
        _ => {}
    }
}

/// Have the local model write a report from the current dashboard, and save it.
pub async fn write_report(
    server: &SwoServer,
    llm: &mut Ollama,
) -> Result<(reports::StoredReport, std::path::PathBuf), String> {
    let dashboard = server.dashboard()?;
    // Provenance is added to the saved report by `reports::compose`; leaving the
    // URLs out of the prompt keeps a small model's attention on the readings.
    let mut value = serde_json::to_value(&dashboard).map_err(|e| e.to_string())?;
    strip_keys(&mut value, &["source", "sources", "data_fingerprint"]);
    let data = serde_json::to_string_pretty(&value).map_err(|e| e.to_string())?;
    let messages = [
        json!({ "role": "system", "content": prompts::REPORT_RULES }),
        json!({ "role": "user", "content": format!(
            "Current time: {}. Here is the dashboard data as JSON. All times are UTC.\n\n{data}\n\nWrite the report now.{}",
            dashboard.now,
            prompts::stale_addendum(dashboard.stale_data_warning.as_deref())
        )}),
    ];
    let reply = llm.chat(&messages, None).await?;
    let body = strip_thinking(reply["content"].as_str().unwrap_or_default());
    let model = llm.model().await?;
    server.store_report(&body, &model)
}

/// Write a new report only when the saved one is out of date. Returns the
/// reasons it was rewritten, or `None` when it was already current.
pub async fn refresh_report(
    server: &SwoServer,
    llm: &mut Ollama,
    force: bool,
) -> Result<Option<Vec<String>>, String> {
    let saved = server.report_store()?.latest()?;
    let fresh = reports::freshness(saved.as_ref(), &server.dashboard()?, server.now());
    if fresh.is_current && !force {
        return Ok(None);
    }
    write_report(server, llm).await?;
    Ok(Some(if fresh.reasons.is_empty() {
        vec!["forced".into()]
    } else {
        fresh.reasons
    }))
}

/// Answer a question, letting the model call the read-only tools it needs.
pub async fn ask(server: &SwoServer, llm: &mut Ollama, question: &str) -> Result<String, String> {
    let tools: Vec<Value> = server
        .chat_tools()
        .into_iter()
        .map(|t| {
            json!({ "type": "function", "function": {
                "name": t.name,
                "description": t.description.unwrap_or_default(),
                "parameters": Value::Object((*t.input_schema).clone()),
            }})
        })
        .collect();
    let system = format!(
        "You answer questions about the Space Weather Observatory dashboard using the tools provided. \
         Always call a tool before answering: explain_reading for what a reading means, get_dashboard for \
         current values. {}",
        prompts::EXPLAIN_RULES
    );
    // Stated up front so the answer carries it even if the model never opens the dashboard.
    let system = match server.dashboard()?.stale_data_warning {
        Some(warning) => format!(
            "{system} IMPORTANT: {warning} Tell the reader this whenever you quote a value."
        ),
        None => system,
    };
    let mut messages = vec![
        json!({ "role": "system", "content": system }),
        json!({ "role": "user", "content": question }),
    ];
    for _ in 0..MAX_TOOL_ROUNDS {
        let reply = llm.chat(&messages, Some(&tools)).await?;
        let calls = reply["tool_calls"].as_array().cloned().unwrap_or_default();
        messages.push(reply.clone());
        if calls.is_empty() {
            return Ok(strip_thinking(
                reply["content"].as_str().unwrap_or_default(),
            ));
        }
        for call in calls {
            let name = call["function"]["name"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            eprintln!(
                "swo-mcp: model called {name}({})",
                call["function"]["arguments"]
            );
            // A failed call goes back to the model as text so it can correct itself.
            let result = match server
                .call_tool_json(&name, call["function"]["arguments"].clone())
                .await
            {
                Ok(v) => v.to_string(),
                Err(e) => format!("error: {e}"),
            };
            messages.push(json!({ "role": "tool", "tool_name": name, "content": result }));
        }
    }
    Err(format!(
        "the model kept calling tools for {MAX_TOOL_ROUNDS} rounds without answering"
    ))
}
