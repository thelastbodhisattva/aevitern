use std::io::Write;
use std::time::{Duration, Instant};

use flate2::Compression;
use flate2::write::GzEncoder;
use reqwest::header::{
    AUTHORIZATION, CONTENT_ENCODING, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue,
};
use serde::{Deserialize, Serialize};

use evitern_core::{
    EviternError, ProtocolFormat, ProviderConfig, ProviderProtocolGuard, ReasoningBlock,
    ReasoningEffort, Result, RoleBinding, SecretScrubber, ThroughputMetrics, TurnUsage,
    thinking::filter_reasoning_for_wire,
};

use crate::process::DeadlineWatch;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LlmRequest {
    pub messages: Vec<ChatMessage>,
    pub tools: Option<serde_json::Value>,
    pub prompt_cache_key: Option<String>,
    pub max_tokens: usize,
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub stream: bool,
    pub prior_reasoning: Vec<ReasoningBlock>,
    pub retry_bump: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LlmResponse {
    pub text: String,
    pub reasoning_blocks: Vec<ReasoningBlock>,
    pub usage: TurnUsage,
    pub throughput: ThroughputMetrics,
    pub finish_reason: Option<String>,
    pub raw_status: u16,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageQuota {
    pub raw: serde_json::Value,
    pub remaining_usd: Option<f64>,
}

/// Wire transport with HTTP/2 keep-alive (`10s` interval, `keep_alive_while_idle(true)`, `tcp_keepalive`),
/// optional gzip request compression, strict protocol guards, and deadline cancellation.
#[derive(Debug, Clone)]
pub struct LlmTransport {
    client: reqwest::Client,
    scrubber: SecretScrubber,
}

impl LlmTransport {
    pub fn new() -> Result<Self> {
        let client = reqwest::Client::builder()
            .http2_keep_alive_interval(Some(Duration::from_secs(10)))
            .http2_keep_alive_while_idle(true)
            .http2_keep_alive_timeout(Duration::from_secs(20))
            .tcp_keepalive(Some(Duration::from_secs(15)))
            .pool_idle_timeout(Duration::from_secs(180))
            .connect_timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| EviternError::Runtime(format!("http client init failed: {e}")))?;
        Ok(Self {
            client,
            scrubber: SecretScrubber::new()?,
        })
    }

    pub async fn send(
        &self,
        provider: &ProviderConfig,
        role: &RoleBinding,
        api_key: Option<&str>,
        req: &LlmRequest,
        deadline: Option<&DeadlineWatch>,
    ) -> Result<LlmResponse> {
        let guard = ProviderProtocolGuard::build(
            role,
            req.temperature,
            req.top_p,
            req.max_tokens,
            req.retry_bump,
        )?;
        let (url, payload) = match provider.protocol {
            ProtocolFormat::OpenAiCompatible => {
                self.build_openai_payload(provider, role, &guard, req)?
            }
            ProtocolFormat::AnthropicCompatible => {
                self.build_anthropic_payload(provider, role, &guard, req)?
            }
        };
        ProviderProtocolGuard::validate_wire_payload(role, &payload)?;

        let headers = build_headers(provider, api_key)?;
        let json_bytes = serde_json::to_vec(&payload)?;
        let mut builder = self.client.post(&url).headers(headers);
        if provider.gzip_requests && json_bytes.len() >= 1_024 {
            let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
            encoder.write_all(&json_bytes)?;
            let gz = encoder.finish()?;
            builder = builder
                .header(CONTENT_ENCODING, "gzip")
                .header(CONTENT_TYPE, "application/json")
                .body(gz);
        } else {
            builder = builder
                .header(CONTENT_TYPE, "application/json")
                .body(json_bytes);
        }

        let started = Instant::now();
        let mut dl_rx = deadline.map(DeadlineWatch::subscribe);
        let resp = tokio::select! {
            r = builder.send() => r.map_err(|e| EviternError::Runtime(format!("http send failed: {e}")))?,
            () = wait_deadline(&mut dl_rx) => {
                return Err(EviternError::DeadlineExceeded("deadline expired during HTTP connect".to_owned()));
            }
        };
        let status = resp.status().as_u16();
        if !resp.status().is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(EviternError::Runtime(format!(
                "provider HTTP {status} from {url}: {}",
                self.scrubber
                    .scrub(&body.chars().take(600).collect::<String>())
            )));
        }

        if req.stream {
            self.read_sse_stream(resp, provider.protocol, role, started, &mut dl_rx, status)
                .await
        } else {
            let body_text = tokio::select! {
                t = resp.text() => t.map_err(|e| EviternError::Runtime(format!("http read failed: {e}")))?,
                () = wait_deadline(&mut dl_rx) => {
                    return Err(EviternError::DeadlineExceeded("deadline expired reading response".to_owned()));
                }
            };
            let wall_s = started.elapsed().as_secs_f64();
            parse_non_stream_json(&body_text, provider.protocol, role, wall_s, status)
        }
    }

    pub async fn poll_usage_quota(
        &self,
        provider: &ProviderConfig,
        api_key: Option<&str>,
    ) -> Result<Option<UsageQuota>> {
        let Some(ref endpoint) = provider.usage_endpoint else {
            return Ok(None);
        };
        let url = if endpoint.starts_with("http://") || endpoint.starts_with("https://") {
            endpoint.clone()
        } else {
            format!(
                "{}/{}",
                provider.base_url.trim_end_matches('/'),
                endpoint.trim_start_matches('/')
            )
        };
        let headers = build_headers(provider, api_key)?;
        let resp = self
            .client
            .get(&url)
            .headers(headers)
            .send()
            .await
            .map_err(|e| EviternError::Runtime(format!("usage poll failed: {e}")))?;
        if !resp.status().is_success() {
            return Ok(None);
        }
        let raw: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| EviternError::Runtime(format!("usage JSON parse failed: {e}")))?;
        let remaining_usd = raw
            .get("remaining_usd")
            .or_else(|| raw.get("remaining"))
            .and_then(serde_json::Value::as_f64);
        Ok(Some(UsageQuota { raw, remaining_usd }))
    }

    fn build_openai_payload(
        &self,
        provider: &ProviderConfig,
        role: &RoleBinding,
        guard: &ProviderProtocolGuard,
        req: &LlmRequest,
    ) -> Result<(String, serde_json::Value)> {
        let base = provider.base_url.trim_end_matches('/');
        let url = if base.ends_with("/chat/completions") || base.ends_with("/systemone") {
            base.to_owned()
        } else {
            format!("{base}/chat/completions")
        };
        let msgs: Vec<serde_json::Value> = req
            .messages
            .iter()
            .map(|m| {
                serde_json::json!({
                    "role": m.role,
                    "content": self.scrubber.scrub(&m.content),
                })
            })
            .collect();
        let kept_reasoning =
            filter_reasoning_for_wire(&req.prior_reasoning, &role.provider, &role.model);
        let mut body = serde_json::Map::new();
        body.insert(
            "model".to_owned(),
            serde_json::Value::String(role.model.clone()),
        );
        body.insert("messages".to_owned(), serde_json::Value::Array(msgs));
        if !kept_reasoning.is_empty() {
            let sigs: Vec<serde_json::Value> = kept_reasoning
                .iter()
                .filter_map(|b| {
                    b.opaque_signature
                        .as_ref()
                        .map(|s| serde_json::json!({"signature": s, "redacted": b.redacted}))
                })
                .collect();
            if !sigs.is_empty() {
                body.insert(
                    "reasoning_passthrough".to_owned(),
                    serde_json::Value::Array(sigs),
                );
            }
        }
        body.insert(
            "max_tokens".to_owned(),
            serde_json::Value::Number(serde_json::Number::from(guard.max_completion_tokens)),
        );
        body.insert("stream".to_owned(), serde_json::Value::Bool(req.stream));
        if req.stream {
            body.insert(
                "stream_options".to_owned(),
                serde_json::json!({"include_usage": true}),
            );
        }
        if let Some(t) = guard.temperature {
            body.insert("temperature".to_owned(), serde_json::json!(t));
        }
        if let Some(tp) = guard.top_p {
            body.insert("top_p".to_owned(), serde_json::json!(tp));
        }
        if let Some(eff) = guard.reasoning_effort {
            body.insert(
                "reasoning_effort".to_owned(),
                serde_json::Value::String(eff.as_wire_str().to_owned()),
            );
        }
        if let Some(ref key) = req.prompt_cache_key {
            body.insert(
                "prompt_cache_key".to_owned(),
                serde_json::Value::String(key.clone()),
            );
        }
        if let Some(ref tools) = req.tools {
            body.insert("tools".to_owned(), tools.clone());
        }
        Ok((url, serde_json::Value::Object(body)))
    }

    fn build_anthropic_payload(
        &self,
        provider: &ProviderConfig,
        role: &RoleBinding,
        guard: &ProviderProtocolGuard,
        req: &LlmRequest,
    ) -> Result<(String, serde_json::Value)> {
        let base = provider.base_url.trim_end_matches('/');
        let url = if base.ends_with("/messages") {
            base.to_owned()
        } else {
            format!("{base}/messages")
        };
        let kept_reasoning =
            filter_reasoning_for_wire(&req.prior_reasoning, &role.provider, &role.model);
        let mut system_blocks = Vec::new();
        let mut conv_msgs = Vec::new();
        for m in &req.messages {
            let clean = self.scrubber.scrub(&m.content);
            if m.role == "system" {
                system_blocks.push(serde_json::json!({
                    "type": "text",
                    "text": clean,
                    "cache_control": { "type": "ephemeral" }
                }));
            } else if m.role == "assistant" && !kept_reasoning.is_empty() {
                let mut content_blocks = Vec::new();
                for rb in &kept_reasoning {
                    if rb.redacted {
                        if let Some(ref sig) = rb.opaque_signature {
                            content_blocks.push(
                                serde_json::json!({"type": "redacted_thinking", "data": sig}),
                            );
                        }
                    } else if let Some(ref txt) = rb.plaintext {
                        let mut blk = serde_json::json!({"type": "thinking", "thinking": txt});
                        if let Some(ref sig) = rb.opaque_signature {
                            blk["signature"] = serde_json::Value::String(sig.clone());
                        }
                        content_blocks.push(blk);
                    }
                }
                content_blocks.push(serde_json::json!({"type": "text", "text": clean}));
                conv_msgs.push(serde_json::json!({
                    "role": m.role,
                    "content": content_blocks
                }));
            } else {
                conv_msgs.push(serde_json::json!({
                    "role": m.role,
                    "content": clean
                }));
            }
        }
        let mut body = serde_json::Map::new();
        body.insert(
            "model".to_owned(),
            serde_json::Value::String(role.model.clone()),
        );
        body.insert(
            "max_tokens".to_owned(),
            serde_json::Value::Number(serde_json::Number::from(guard.max_completion_tokens)),
        );
        if !system_blocks.is_empty() {
            body.insert("system".to_owned(), serde_json::Value::Array(system_blocks));
        }
        body.insert("messages".to_owned(), serde_json::Value::Array(conv_msgs));
        body.insert("stream".to_owned(), serde_json::Value::Bool(req.stream));
        if let Some(t) = guard.temperature {
            body.insert("temperature".to_owned(), serde_json::json!(t));
        }
        if let Some(tp) = guard.top_p {
            body.insert("top_p".to_owned(), serde_json::json!(tp));
        }
        if let Some(ref tools) = req.tools {
            body.insert("tools".to_owned(), tools.clone());
        }
        if let Some(eff) = guard.reasoning_effort {
            let budget = match eff {
                ReasoningEffort::Low => 1_024,
                ReasoningEffort::Medium => 4_096,
                ReasoningEffort::High => 8_192,
                ReasoningEffort::XHigh => 16_384,
                ReasoningEffort::Max => 32_768,
            }
            .min(guard.max_completion_tokens.saturating_sub(256).max(1_024));
            body.insert(
                "thinking".to_owned(),
                serde_json::json!({"type": "enabled", "budget_tokens": budget}),
            );
        }
        Ok((url, serde_json::Value::Object(body)))
    }

    async fn read_sse_stream(
        &self,
        mut resp: reqwest::Response,
        protocol: ProtocolFormat,
        role: &RoleBinding,
        started: Instant,
        dl_rx: &mut Option<tokio::sync::watch::Receiver<bool>>,
        status: u16,
    ) -> Result<LlmResponse> {
        let mut text = String::new();
        let mut reasoning_text = String::new();
        let mut opaque_sig: Option<String> = None;
        let mut finish_reason: Option<String> = None;
        let mut usage = TurnUsage {
            prompt_tokens: 0,
            cached_tokens: 0,
            output_tokens: 0,
        };
        let mut ttft_ms: Option<f64> = None;
        let mut frame_tokens: Vec<(f64, u64)> = Vec::new();
        let mut visible_tokens_est: u64 = 0;
        let mut reasoning_tokens_reported: u64 = 0;
        let mut byte_buf: Vec<u8> = Vec::new();

        loop {
            let chunk_opt = tokio::select! {
                c = resp.chunk() => c.map_err(|e| EviternError::Runtime(format!("sse chunk error: {e}")))?,
                () = wait_deadline(dl_rx) => {
                    return Err(EviternError::DeadlineExceeded("deadline expired mid-SSE stream".to_owned()));
                }
            };
            let Some(chunk) = chunk_opt else {
                break;
            };
            byte_buf.extend_from_slice(&chunk);
            while let Some(nl) = byte_buf.iter().position(|&b| b == b'\n') {
                let raw_bytes: Vec<u8> = byte_buf.drain(..=nl).collect();
                let raw_line = String::from_utf8_lossy(&raw_bytes).trim().to_owned();
                let Some(data) = raw_line.strip_prefix("data:") else {
                    continue;
                };
                let data = data.trim();
                if data.is_empty() || data == "[DONE]" {
                    continue;
                }
                let Ok(val) = serde_json::from_str::<serde_json::Value>(data) else {
                    continue;
                };
                let elapsed_s = started.elapsed().as_secs_f64();
                match protocol {
                    ProtocolFormat::OpenAiCompatible => {
                        if let Some(choice) = val.get("choices").and_then(|c| c.get(0)) {
                            if let Some(fr) = choice.get("finish_reason").and_then(|v| v.as_str()) {
                                finish_reason = Some(fr.to_owned());
                            }
                            if let Some(delta) = choice.get("delta") {
                                if let Some(tok) = delta.get("content").and_then(|v| v.as_str())
                                    && !tok.is_empty()
                                {
                                    if ttft_ms.is_none() {
                                        ttft_ms = Some(elapsed_s * 1_000.0);
                                    }
                                    text.push_str(tok);
                                    let est = (tok.len().div_ceil(4) as u64).max(1);
                                    visible_tokens_est = visible_tokens_est.saturating_add(est);
                                    frame_tokens.push((elapsed_s, est));
                                }
                                if let Some(rt) = delta
                                    .get("reasoning_content")
                                    .or_else(|| delta.get("reasoning"))
                                    .and_then(|v| v.as_str())
                                {
                                    reasoning_text.push_str(rt);
                                }
                                if let Some(sig) =
                                    delta.get("reasoning_signature").and_then(|v| v.as_str())
                                {
                                    opaque_sig = Some(sig.to_owned());
                                }
                            }
                        }
                        if let Some(u) = val.get("usage")
                            && u.is_object()
                        {
                            extract_usage_into(u, &mut usage, &mut reasoning_tokens_reported);
                        }
                    }
                    ProtocolFormat::AnthropicCompatible => {
                        if let Some(delta) = val.get("delta") {
                            if let Some(tok) = delta.get("text").and_then(|v| v.as_str())
                                && !tok.is_empty()
                            {
                                if ttft_ms.is_none() {
                                    ttft_ms = Some(elapsed_s * 1_000.0);
                                }
                                text.push_str(tok);
                                let est = (tok.len().div_ceil(4) as u64).max(1);
                                visible_tokens_est = visible_tokens_est.saturating_add(est);
                                frame_tokens.push((elapsed_s, est));
                            }
                            if let Some(rt) = delta.get("thinking").and_then(|v| v.as_str()) {
                                reasoning_text.push_str(rt);
                            }
                            if let Some(sig) = delta.get("signature").and_then(|v| v.as_str()) {
                                opaque_sig = Some(sig.to_owned());
                            }
                        }
                        if let Some(u) = val
                            .get("usage")
                            .or_else(|| val.get("message").and_then(|m| m.get("usage")))
                        {
                            extract_usage_into(u, &mut usage, &mut reasoning_tokens_reported);
                        }
                    }
                }
            }
        }

        let wall_s = started.elapsed().as_secs_f64();
        // Strictly visible output tokens: exclude hidden reasoning tokens (H-7).
        let reported_visible = if usage.output_tokens > 0 {
            if reasoning_tokens_reported > 0 {
                usage
                    .output_tokens
                    .saturating_sub(reasoning_tokens_reported)
            } else if !reasoning_text.is_empty() {
                visible_tokens_est.min(usage.output_tokens)
            } else {
                usage.output_tokens
            }
        } else {
            visible_tokens_est
        };
        // Proportionally rescale frame_tokens when provider reported visible count differs from estimate.
        if visible_tokens_est > 0 && reported_visible != visible_tokens_est {
            let scale = reported_visible as f64 / visible_tokens_est as f64;
            for (_, tok) in &mut frame_tokens {
                *tok = ((*tok as f64) * scale).round().max(1.0) as u64;
            }
        }
        let throughput = ThroughputMetrics::from_sse_frames(
            ttft_ms.unwrap_or(wall_s * 1_000.0),
            wall_s,
            &frame_tokens,
            reported_visible,
        );
        let mut reasoning_blocks = Vec::new();
        if !reasoning_text.is_empty() || opaque_sig.is_some() {
            reasoning_blocks.push(ReasoningBlock {
                provider: role.provider.clone(),
                model: role.model.clone(),
                plaintext: if reasoning_text.is_empty() {
                    None
                } else {
                    Some(reasoning_text)
                },
                opaque_signature: opaque_sig,
                redacted: false,
            });
        }
        Ok(LlmResponse {
            text,
            reasoning_blocks,
            usage,
            throughput,
            finish_reason,
            raw_status: status,
        })
    }
}

fn build_headers(provider: &ProviderConfig, api_key: Option<&str>) -> Result<HeaderMap> {
    let mut headers = HeaderMap::new();
    if let Some(key) = api_key {
        match provider.protocol {
            ProtocolFormat::OpenAiCompatible => {
                let hv = HeaderValue::from_str(&format!("Bearer {key}"))
                    .map_err(|e| EviternError::Config(format!("invalid bearer token: {e}")))?;
                headers.insert(AUTHORIZATION, hv);
            }
            ProtocolFormat::AnthropicCompatible => {
                let hv = HeaderValue::from_str(key)
                    .map_err(|e| EviternError::Config(format!("invalid api key: {e}")))?;
                headers.insert(HeaderName::from_static("x-api-key"), hv);
                headers.insert(
                    HeaderName::from_static("anthropic-version"),
                    HeaderValue::from_static("2023-06-01"),
                );
            }
        }
    }
    for (k, v) in &provider.headers {
        let name = HeaderName::from_bytes(k.as_bytes())
            .map_err(|e| EviternError::Config(format!("invalid header name '{k}': {e}")))?;
        let val = HeaderValue::from_str(v)
            .map_err(|e| EviternError::Config(format!("invalid header value for '{k}': {e}")))?;
        headers.insert(name, val);
    }
    Ok(headers)
}

async fn wait_deadline(dl_rx: &mut Option<tokio::sync::watch::Receiver<bool>>) {
    match dl_rx.as_mut() {
        Some(rx) => {
            while !*rx.borrow() {
                if rx.changed().await.is_err() {
                    std::future::pending::<()>().await;
                }
            }
        }
        None => std::future::pending::<()>().await,
    }
}

fn extract_usage_into(u: &serde_json::Value, out: &mut TurnUsage, reasoning_tokens: &mut u64) {
    if let Some(p) = u
        .get("prompt_tokens")
        .or_else(|| u.get("input_tokens"))
        .and_then(serde_json::Value::as_u64)
    {
        out.prompt_tokens = p;
    }
    let cached = u
        .get("prompt_tokens_details")
        .and_then(|d| d.get("cached_tokens"))
        .and_then(serde_json::Value::as_u64)
        .or_else(|| {
            u.get("cache_read_input_tokens")
                .and_then(serde_json::Value::as_u64)
        })
        .or_else(|| u.get("cached_tokens").and_then(serde_json::Value::as_u64));
    if let Some(c) = cached {
        out.cached_tokens = c;
    }
    if let Some(o) = u
        .get("completion_tokens")
        .or_else(|| u.get("output_tokens"))
        .and_then(serde_json::Value::as_u64)
    {
        out.output_tokens = o;
    }
    if let Some(rt) = u
        .get("completion_tokens_details")
        .and_then(|d| d.get("reasoning_tokens"))
        .and_then(serde_json::Value::as_u64)
    {
        *reasoning_tokens = rt;
    }
}

fn parse_non_stream_json(
    body_text: &str,
    protocol: ProtocolFormat,
    role: &RoleBinding,
    wall_s: f64,
    status: u16,
) -> Result<LlmResponse> {
    let val: serde_json::Value = serde_json::from_str(body_text)?;
    let mut usage = TurnUsage {
        prompt_tokens: 0,
        cached_tokens: 0,
        output_tokens: 0,
    };
    let mut reasoning_tokens_reported: u64 = 0;
    if let Some(u) = val.get("usage") {
        extract_usage_into(u, &mut usage, &mut reasoning_tokens_reported);
    }
    let mut reasoning_blocks = Vec::new();
    let (text, finish_reason) = match protocol {
        ProtocolFormat::OpenAiCompatible => {
            let choice = val.get("choices").and_then(|c| c.get(0));
            let msg = choice.and_then(|c| c.get("message"));
            let txt = msg
                .and_then(|m| m.get("content"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_owned();
            if let Some(rt) = msg
                .and_then(|m| m.get("reasoning_content").or_else(|| m.get("reasoning")))
                .and_then(serde_json::Value::as_str)
                && !rt.is_empty()
            {
                reasoning_blocks.push(ReasoningBlock {
                    provider: role.provider.clone(),
                    model: role.model.clone(),
                    plaintext: Some(rt.to_owned()),
                    opaque_signature: None,
                    redacted: false,
                });
            }
            let fr = choice
                .and_then(|c| c.get("finish_reason"))
                .and_then(serde_json::Value::as_str)
                .map(ToOwned::to_owned);
            (txt, fr)
        }
        ProtocolFormat::AnthropicCompatible => {
            let mut txt = String::new();
            if let Some(arr) = val.get("content").and_then(serde_json::Value::as_array) {
                for item in arr {
                    match item.get("type").and_then(serde_json::Value::as_str) {
                        Some("text") => {
                            if let Some(t) = item.get("text").and_then(serde_json::Value::as_str) {
                                txt.push_str(t);
                            }
                        }
                        Some("thinking") => {
                            let t = item
                                .get("thinking")
                                .and_then(serde_json::Value::as_str)
                                .map(ToOwned::to_owned);
                            let sig = item
                                .get("signature")
                                .and_then(serde_json::Value::as_str)
                                .map(ToOwned::to_owned);
                            reasoning_blocks.push(ReasoningBlock {
                                provider: role.provider.clone(),
                                model: role.model.clone(),
                                plaintext: t,
                                opaque_signature: sig,
                                redacted: false,
                            });
                        }
                        Some("redacted_thinking") => {
                            let sig = item
                                .get("data")
                                .and_then(serde_json::Value::as_str)
                                .map(ToOwned::to_owned);
                            reasoning_blocks.push(ReasoningBlock {
                                provider: role.provider.clone(),
                                model: role.model.clone(),
                                plaintext: None,
                                opaque_signature: sig,
                                redacted: true,
                            });
                        }
                        _ => {}
                    }
                }
            }
            let fr = val
                .get("stop_reason")
                .and_then(serde_json::Value::as_str)
                .map(ToOwned::to_owned);
            (txt, fr)
        }
    };
    let vis = if usage.output_tokens > 0 {
        usage
            .output_tokens
            .saturating_sub(reasoning_tokens_reported)
    } else {
        text.len().div_ceil(4) as u64
    };
    let throughput = ThroughputMetrics::from_sse_frames(wall_s * 1_000.0, wall_s, &[], vis);
    Ok(LlmResponse {
        text,
        reasoning_blocks,
        usage,
        throughput,
        finish_reason,
        raw_status: status,
    })
}
