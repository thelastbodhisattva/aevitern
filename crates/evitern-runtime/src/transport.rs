use std::time::{Duration, Instant};

use bytes::Bytes;
use http::header::{AUTHORIZATION, CONTENT_TYPE, HeaderName, HeaderValue, USER_AGENT};
use http::{Method, Request};
use http_body_util::{BodyExt, Full};
use hyper_rustls::HttpsConnectorBuilder;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use evitern_core::kv_cache::compute_throughput;
use evitern_core::thinking::filter_reasoning_for_wire;
use evitern_core::{
    AuthMode, EviternError, ProtocolFormat, ProviderConfig, ProviderProtocolGuard, ReasoningBlock,
    ReasoningEffort, Result, RoleBinding, SecretScrubber, ThroughputMetrics, TurnUsage,
};

use crate::process::DeadlineWatch;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

#[derive(Debug, Clone)]
pub struct LlmRequest {
    pub messages: Vec<ChatMessage>,
    pub tools: Option<Value>,
    pub prompt_cache_key: Option<String>,
    pub max_tokens: usize,
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub stream: bool,
    pub prior_reasoning: Vec<ReasoningBlock>,
    pub retry_bump: bool,
}

impl LlmRequest {
    pub fn simple(messages: Vec<ChatMessage>, max_tokens: usize, stream: bool) -> Self {
        Self {
            messages,
            tools: None,
            prompt_cache_key: None,
            max_tokens,
            temperature: None,
            top_p: None,
            stream,
            prior_reasoning: Vec::new(),
            retry_bump: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmResponse {
    pub text: String,
    pub reasoning: Vec<ReasoningBlock>,
    pub usage: TurnUsage,
    pub throughput: ThroughputMetrics,
    pub finish_reason: Option<String>,
    pub raw_status: u16,
}

#[derive(Debug, Default)]
pub struct SseCursorFramer {
    buf: Vec<u8>,
}

impl SseCursorFramer {
    pub fn push_chunk(&mut self, chunk: &[u8], mut on_data: impl FnMut(&str)) {
        self.buf.extend_from_slice(chunk);
        let mut pos = 0;
        while let Some(rel) = self.buf[pos..].iter().position(|&b| b == b'\n') {
            emit_sse(&self.buf[pos..pos + rel], &mut on_data);
            pos += rel + 1;
        }
        if pos == self.buf.len() {
            self.buf.clear();
        } else if pos > 0 {
            self.buf.copy_within(pos.., 0);
            self.buf.truncate(self.buf.len() - pos);
        }
    }
    pub fn finish(&mut self, mut on_data: impl FnMut(&str)) {
        if !self.buf.is_empty() {
            emit_sse(&self.buf, &mut on_data);
            self.buf.clear();
        }
    }
}

#[inline]
fn emit_sse(raw: &[u8], on_data: &mut impl FnMut(&str)) {
    if raw.len() <= 5 {
        return;
    }
    let Some(rest) = trim_ws(raw).strip_prefix(b"data:") else {
        return;
    };
    let p = trim_ws(rest);
    if !p.is_empty() && p != b"[DONE]" {
        match std::str::from_utf8(p) {
            Ok(s) => on_data(s),
            Err(_) => on_data(&String::from_utf8_lossy(p)),
        }
    }
}

#[inline]
fn trim_ws(mut s: &[u8]) -> &[u8] {
    while let Some((&b, r)) = s.split_first() {
        if b.is_ascii_whitespace() {
            s = r;
        } else {
            break;
        }
    }
    while let Some((&b, r)) = s.split_last() {
        if b.is_ascii_whitespace() {
            s = r;
        } else {
            break;
        }
    }
    s
}

pub fn rescale_frame_tokens(frames: &mut [(f64, u64)], reported_visible: u64) {
    let est: u64 = frames.iter().fold(0, |a, &(_, t)| a.saturating_add(t));
    if est == 0 || frames.is_empty() {
        return;
    }
    let (mut prev, mut run, es, rep) = (0u64, 0u128, u128::from(est), u128::from(reported_visible));
    for (_, tok) in frames.iter_mut() {
        run += u128::from(*tok);
        let target = ((run * rep + es / 2) / es) as u64;
        *tok = target.saturating_sub(prev);
        prev = target;
    }
}

fn jstr<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}
fn ju64(v: &Value, k: &str) -> u64 {
    v.get(k).and_then(Value::as_u64).unwrap_or(0)
}

type HttpsClient = Client<hyper_rustls::HttpsConnector<HttpConnector>, Full<Bytes>>;

#[derive(Debug, Clone)]
pub struct LlmTransport {
    client: HttpsClient,
    scrubber: SecretScrubber,
}

impl LlmTransport {
    pub fn new() -> Result<Self> {
        let https = HttpsConnectorBuilder::new()
            .with_webpki_roots()
            .https_or_http()
            .enable_http1()
            .build();
        let client = Client::builder(TokioExecutor::new())
            .pool_idle_timeout(Duration::from_secs(90))
            .build(https);
        Ok(Self {
            client,
            scrubber: SecretScrubber::new()?,
        })
    }

    pub async fn send(
        &self,
        prov: &ProviderConfig,
        role: &RoleBinding,
        api_key: Option<&str>,
        req: &LlmRequest,
        dl: Option<&DeadlineWatch>,
    ) -> Result<LlmResponse> {
        if dl.is_some_and(DeadlineWatch::is_expired) {
            return Err(EviternError::DeadlineExceeded("expired before send".into()));
        }
        let guard = ProviderProtocolGuard::build(
            role,
            req.temperature,
            req.top_p,
            req.max_tokens,
            req.retry_bump,
        )?;
        let (url, payload) = match prov.protocol {
            ProtocolFormat::OpenAiCompatible => {
                self.build_openai_payload(prov, role, &guard, req)?
            }
            ProtocolFormat::AnthropicCompatible => {
                self.build_anthropic_payload(prov, role, &guard, req)?
            }
        };
        ProviderProtocolGuard::validate_wire_payload(role, &payload)?;
        let http_req = build_http_req(&url, prov, api_key, &payload)?;
        let started = Instant::now();
        let mut dl_rx = dl.map(DeadlineWatch::subscribe);
        let resp = tokio::select! {
            r = self.client.request(http_req) => r.map_err(|e| EviternError::Runtime(format!("http: {e}")))?,
            () = wait_dl(&mut dl_rx) => return Err(EviternError::DeadlineExceeded("connect timeout".into())),
        };
        let status = resp.status().as_u16();
        let body = resp.into_body();
        if !(200..300).contains(&status) {
            let raw = body
                .collect()
                .await
                .map(|c| c.to_bytes())
                .unwrap_or_default();
            return Err(EviternError::Runtime(format!(
                "HTTP {status} {url}: {}",
                self.scrubber.scrub(
                    &String::from_utf8_lossy(&raw)
                        .chars()
                        .take(600)
                        .collect::<String>()
                )
            )));
        }
        if !req.stream {
            let raw = tokio::select! {
                c = body.collect() => c.map_err(|e| EviternError::Runtime(format!("read: {e}")))?.to_bytes(),
                () = wait_dl(&mut dl_rx) => return Err(EviternError::DeadlineExceeded("read timeout".into())),
            };
            return parse_non_stream(
                &String::from_utf8_lossy(&raw),
                prov.protocol,
                role,
                started.elapsed().as_secs_f64(),
                status,
            );
        }
        stream_response(body, prov.protocol, role, started, &mut dl_rx, status).await
    }

    pub fn build_openai_payload(
        &self,
        prov: &ProviderConfig,
        role: &RoleBinding,
        g: &ProviderProtocolGuard,
        req: &LlmRequest,
    ) -> Result<(String, Value)> {
        let base = prov.base_url.trim_end_matches('/');
        let url = if base.ends_with("/chat/completions") || base.ends_with("/systemone") {
            base.into()
        } else {
            format!("{base}/chat/completions")
        };
        let msgs: Vec<_> = req
            .messages
            .iter()
            .map(|m| json!({"role": m.role, "content": self.scrubber.scrub_cow(&m.content)}))
            .collect();
        let mut b = json!({"model": role.model, "messages": msgs, "max_tokens": g.max_completion_tokens, "stream": req.stream});
        if req.stream {
            b["stream_options"] = json!({"include_usage": true});
        }
        let sigs: Vec<_> =
            filter_reasoning_for_wire(&req.prior_reasoning, &role.provider, &role.model)
                .into_iter()
                .filter_map(|x| {
                    x.opaque_signature
                        .map(|s| json!({"signature": s, "redacted": x.redacted}))
                })
                .collect();
        if !sigs.is_empty() {
            b["reasoning_passthrough"] = Value::Array(sigs);
        }
        if let Some(t) = &g.temperature {
            b["temperature"] = json!(t);
        }
        if let Some(tp) = &g.top_p {
            b["top_p"] = json!(tp);
        }
        if let Some(e) = g.reasoning_effort {
            b["reasoning_effort"] = json!(e.as_wire_str());
        }
        if let Some(k) = &req.prompt_cache_key {
            b["prompt_cache_key"] = json!(k);
        }
        if let Some(tl) = &req.tools {
            b["tools"] = tl.clone();
        }
        Ok((url, b))
    }

    pub fn build_anthropic_payload(
        &self,
        prov: &ProviderConfig,
        role: &RoleBinding,
        g: &ProviderProtocolGuard,
        req: &LlmRequest,
    ) -> Result<(String, Value)> {
        let base = prov.base_url.trim_end_matches('/');
        let url = if base.ends_with("/messages") {
            base.into()
        } else {
            format!("{base}/messages")
        };
        let kept = filter_reasoning_for_wire(&req.prior_reasoning, &role.provider, &role.model);
        let last_asst = req.messages.iter().rposition(|m| m.role == "assistant");
        let (mut sys, mut conv) = (Vec::new(), Vec::new());
        for (i, m) in req.messages.iter().enumerate() {
            let cl = self.scrubber.scrub(&m.content);
            if m.role == "system" {
                sys.push(
                    json!({"type": "text", "text": cl, "cache_control": {"type": "ephemeral"}}),
                );
            } else if Some(i) == last_asst && !kept.is_empty() {
                let mut blks: Vec<_> = kept.iter().filter_map(|rb| {
                    if rb.redacted { Some(json!({"type": "redacted_thinking", "data": rb.opaque_signature.clone().unwrap_or_default()})) }
                    else { rb.plaintext.as_ref().map(|t| { let mut o = json!({"type": "thinking", "thinking": t}); if let Some(s) = &rb.opaque_signature { o["signature"] = json!(s); } o }) }
                }).collect();
                blks.push(json!({"type": "text", "text": cl}));
                conv.push(json!({"role": m.role, "content": blks}));
            } else {
                conv.push(json!({"role": m.role, "content": cl}));
            }
        }
        let mut b = json!({"model": role.model, "max_tokens": g.max_completion_tokens, "messages": conv, "stream": req.stream});
        if !sys.is_empty() {
            b["system"] = Value::Array(sys);
        }
        if let Some(t) = &g.temperature {
            b["temperature"] = json!(t);
        }
        if let Some(tp) = &g.top_p {
            b["top_p"] = json!(tp);
        }
        if let Some(tl) = &req.tools {
            b["tools"] = tl.clone();
        }
        if let Some(eff) = g.reasoning_effort
            && g.max_completion_tokens > 1_024
        {
            let des = match eff {
                ReasoningEffort::Low => 1_024,
                ReasoningEffort::Medium => 4_096,
                ReasoningEffort::High => 8_192,
                ReasoningEffort::XHigh => 16_384,
                ReasoningEffort::Max => 32_768,
            };
            let bud = des
                .min(g.max_completion_tokens.saturating_sub(256).max(1_024))
                .min(g.max_completion_tokens - 1);
            b["thinking"] = json!({"type": "enabled", "budget_tokens": bud});
        }
        Ok((url, b))
    }
}

fn build_http_req(
    url: &str,
    prov: &ProviderConfig,
    api_key: Option<&str>,
    payload: &Value,
) -> Result<Request<Full<Bytes>>> {
    let mut rb = Request::builder()
        .method(Method::POST)
        .uri(url)
        .header(CONTENT_TYPE, HeaderValue::from_static("application/json"))
        .header(USER_AGENT, HeaderValue::from_static("evitern/0.1.0"));
    if prov.protocol == ProtocolFormat::AnthropicCompatible {
        rb = rb.header("anthropic-version", "2023-06-01");
    }
    if let Some(k) = api_key
        && prov.auth_mode != AuthMode::None
    {
        rb = match (prov.protocol, prov.auth_mode) {
            (ProtocolFormat::AnthropicCompatible, AuthMode::ApiKey) => rb.header("x-api-key", k),
            _ => rb.header(AUTHORIZATION, format!("Bearer {k}")),
        };
    }
    for (k, v) in &prov.headers {
        rb = rb.header(
            HeaderName::from_bytes(k.as_bytes())
                .map_err(|e| EviternError::Config(e.to_string()))?,
            HeaderValue::from_str(v).map_err(|e| EviternError::Config(e.to_string()))?,
        );
    }
    rb.body(Full::new(Bytes::from(serde_json::to_vec(payload)?)))
        .map_err(|e| EviternError::Config(e.to_string()))
}

async fn stream_response(
    mut body: hyper::body::Incoming,
    proto: ProtocolFormat,
    role: &RoleBinding,
    started: Instant,
    dl_rx: &mut Option<tokio::sync::watch::Receiver<bool>>,
    status: u16,
) -> Result<LlmResponse> {
    let (mut text, mut rtxt, mut sig, mut fr) = (String::new(), String::new(), None, None);
    let (mut usage, mut ttft, mut frames, mut vis_est, mut rtok) =
        (TurnUsage::default(), None, Vec::new(), 0u64, 0u64);
    let mut framer = SseCursorFramer::default();
    let mut on_data = |data: &str| {
        let Ok(v) = serde_json::from_str::<Value>(data) else {
            return;
        };
        let now_s = started.elapsed().as_secs_f64();
        let mut push_vis = |s: &str| {
            if !s.is_empty() {
                ttft.get_or_insert(now_s * 1_000.0);
                text.push_str(s);
                let est = (s.len().div_ceil(4) as u64).max(1);
                vis_est = vis_est.saturating_add(est);
                frames.push((now_s, est));
            }
        };
        if proto == ProtocolFormat::OpenAiCompatible {
            if let Some(ch) = v.get("choices").and_then(|c| c.get(0)) {
                if let Some(f) = jstr(ch, "finish_reason") {
                    fr = Some(f.into());
                }
                if let Some(d) = ch.get("delta") {
                    if let Some(rc) = jstr(d, "reasoning_content").or_else(|| jstr(d, "reasoning"))
                    {
                        rtxt.push_str(rc);
                    }
                    if let Some(s) = jstr(d, "reasoning_signature") {
                        sig = Some(s.into());
                    }
                    if let Some(c) = jstr(d, "content") {
                        push_vis(c);
                    }
                }
            }
            if let Some(u) = v.get("usage").filter(|u| !u.is_null()) {
                let (tu, rt) = parse_oai_usage(u);
                usage = tu;
                rtok = rt;
            }
        } else {
            if let Some(d) = v.get("delta") {
                if let Some(t) = jstr(d, "text") {
                    push_vis(t);
                }
                if let Some(th) = jstr(d, "thinking") {
                    rtxt.push_str(th);
                }
                if let Some(s) = jstr(d, "signature") {
                    sig = Some(s.into());
                }
                if let Some(sr) = jstr(d, "stop_reason") {
                    fr = Some(sr.into());
                }
            }
            if let Some(u) = v
                .get("usage")
                .or_else(|| v.get("message").and_then(|m| m.get("usage")))
            {
                let (p, c, o) = parse_anth_usage(u);
                if p > 0 {
                    usage.prompt_tokens = p;
                }
                if c > 0 {
                    usage.cached_tokens = c;
                }
                if o > 0 {
                    usage.output_tokens = o;
                }
            }
        }
    };
    while let Some(frame) = tokio::select! { f = body.frame() => f, () = wait_dl(dl_rx) => return Err(EviternError::DeadlineExceeded("SSE timeout".into())) }
    {
        if let Ok(data) = frame
            .map_err(|e| EviternError::Runtime(format!("sse: {e}")))?
            .into_data()
        {
            framer.push_chunk(&data, &mut on_data);
        }
    }
    framer.finish(&mut on_data);
    let wall_s = started.elapsed().as_secs_f64();
    let rep_vis = if usage.output_tokens > 0 {
        usage.output_tokens.saturating_sub(rtok)
    } else {
        vis_est
    };
    if rep_vis > 0 && vis_est > 0 {
        rescale_frame_tokens(&mut frames, rep_vis);
    }
    Ok(finalize_resp(
        text,
        rtxt,
        sig,
        usage,
        compute_throughput(ttft.unwrap_or(wall_s * 1_000.0), wall_s, rep_vis, &frames),
        fr,
        role,
        status,
    ))
}

fn parse_non_stream(
    raw: &str,
    proto: ProtocolFormat,
    role: &RoleBinding,
    wall_s: f64,
    status: u16,
) -> Result<LlmResponse> {
    let v: Value = serde_json::from_str(raw)?;
    let (mut text, mut rtxt, mut fr, mut usage, mut rtok) = (
        String::new(),
        String::new(),
        None,
        TurnUsage::default(),
        0u64,
    );
    if proto == ProtocolFormat::OpenAiCompatible {
        if let Some(ch) = v.get("choices").and_then(|c| c.get(0)) {
            fr = jstr(ch, "finish_reason").map(Into::into);
            if let Some(m) = ch.get("message") {
                if let Some(c) = jstr(m, "content") {
                    text = c.into();
                }
                if let Some(rc) = jstr(m, "reasoning_content").or_else(|| jstr(m, "reasoning")) {
                    rtxt = rc.into();
                }
            }
        }
        if let Some(u) = v.get("usage") {
            let (tu, rt) = parse_oai_usage(u);
            usage = tu;
            rtok = rt;
        }
    } else {
        fr = jstr(&v, "stop_reason").map(Into::into);
        for blk in v
            .get("content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            match jstr(blk, "type") {
                Some("text") => {
                    if let Some(t) = jstr(blk, "text") {
                        text.push_str(t);
                    }
                }
                Some("thinking") => {
                    if let Some(t) = jstr(blk, "thinking") {
                        rtxt.push_str(t);
                    }
                }
                _ => {}
            }
        }
        if let Some(u) = v.get("usage") {
            let (p, c, o) = parse_anth_usage(u);
            usage = TurnUsage {
                prompt_tokens: p,
                cached_tokens: c,
                output_tokens: o,
            };
        }
    }
    Ok(finalize_resp(
        text,
        rtxt,
        None,
        usage,
        compute_throughput(
            wall_s * 1_000.0,
            wall_s,
            usage.output_tokens.saturating_sub(rtok),
            &[],
        ),
        fr,
        role,
        status,
    ))
}

#[expect(clippy::too_many_arguments, reason = "packs LlmResponse fields")]
fn finalize_resp(
    text: String,
    rtxt: String,
    sig: Option<String>,
    usage: TurnUsage,
    throughput: ThroughputMetrics,
    finish_reason: Option<String>,
    role: &RoleBinding,
    raw_status: u16,
) -> LlmResponse {
    let reasoning = if !rtxt.is_empty() || sig.is_some() {
        vec![ReasoningBlock {
            provider: role.provider.clone(),
            model: role.model.clone(),
            plaintext: (!rtxt.is_empty()).then_some(rtxt),
            opaque_signature: sig,
            redacted: false,
        }]
    } else {
        Vec::new()
    };
    LlmResponse {
        text,
        reasoning,
        usage,
        throughput,
        finish_reason,
        raw_status,
    }
}

fn parse_oai_usage(u: &Value) -> (TurnUsage, u64) {
    let c = u
        .get("prompt_tokens_details")
        .map_or(0, |d| ju64(d, "cached_tokens"))
        .max(ju64(u, "cached_tokens"));
    let r = u
        .get("completion_tokens_details")
        .map_or(0, |d| ju64(d, "reasoning_tokens"));
    (
        TurnUsage {
            prompt_tokens: ju64(u, "prompt_tokens"),
            cached_tokens: c,
            output_tokens: ju64(u, "completion_tokens"),
        },
        r,
    )
}

fn parse_anth_usage(u: &Value) -> (u64, u64, u64) {
    let (i, cr, cc) = (
        ju64(u, "input_tokens"),
        ju64(u, "cache_read_input_tokens"),
        ju64(u, "cache_creation_input_tokens"),
    );
    (i + cr + cc, cr, ju64(u, "output_tokens"))
}

async fn wait_dl(dl_rx: &mut Option<tokio::sync::watch::Receiver<bool>>) {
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
