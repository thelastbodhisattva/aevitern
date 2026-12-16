use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::header::{AUTHORIZATION, CONTENT_TYPE, HeaderName, HeaderValue, USER_AGENT};
use http::{Method, Request};
use http_body_util::{BodyExt, Full, Limited};
use hyper_rustls::HttpsConnectorBuilder;
use hyper_util::client::legacy::{Client, connect::HttpConnector};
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

type HttpsClient = Client<hyper_rustls::HttpsConnector<HttpConnector>, Full<Bytes>>;
type DlRx = Option<tokio::sync::watch::Receiver<bool>>;

macro_rules! decl_transport_types {
    () => {
        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
        pub struct ChatMessage { pub role: String, pub content: String }
        #[derive(Debug, Clone)]
        pub struct LlmRequest { pub messages: Vec<ChatMessage>, pub tools: Option<Value>, pub prompt_cache_key: Option<String>, pub max_tokens: usize, pub temperature: Option<f64>, pub top_p: Option<f64>, pub stream: bool, pub prior_reasoning: Vec<ReasoningBlock>, pub retry_bump: bool }
        impl LlmRequest { pub fn simple(messages: Vec<ChatMessage>, max_tokens: usize, stream: bool) -> Self { Self { messages, tools: None, prompt_cache_key: None, max_tokens, temperature: None, top_p: None, stream, prior_reasoning: Vec::new(), retry_bump: false } } }
        #[derive(Debug, Clone, Serialize, Deserialize)]
        pub struct LlmResponse { pub text: String, pub reasoning: Vec<ReasoningBlock>, pub usage: TurnUsage, pub throughput: ThroughputMetrics, pub finish_reason: Option<String>, pub raw_status: u16 }
        #[derive(Debug, Default)]
        pub struct SseCursorFramer { buf: Vec<u8> }
        #[derive(Debug, Clone)]
        pub struct LlmTransport { client: HttpsClient, affinity_clients: Arc<tokio::sync::RwLock<BTreeMap<String, (u64, HttpsClient)>>>, affinity_seq: Arc<std::sync::atomic::AtomicU64>, scrubber: SecretScrubber }
        fn jstr<'a>(v: &'a Value, k: &str) -> Option<&'a str> { v.get(k).and_then(Value::as_str) }
        fn ju64(v: &Value, k: &str) -> u64 { v.get(k).and_then(Value::as_u64).unwrap_or(0) }
        fn non_empty_tools(tl: &Option<Value>) -> Option<&Value> { tl.as_ref().filter(|v| !v.is_null() && v.as_array().is_none_or(|a| !a.is_empty())) }
        fn parse_oai_usage(u: &Value) -> (TurnUsage, u64) {
            let c = u.get("prompt_tokens_details").map_or(0, |d| ju64(d, "cached_tokens")).max(ju64(u, "cached_tokens"));
            (TurnUsage { prompt_tokens: ju64(u, "prompt_tokens"), cached_tokens: c, output_tokens: ju64(u, "completion_tokens") }, u.get("completion_tokens_details").map_or(0, |d| ju64(d, "reasoning_tokens")))
        }
        fn parse_anth_usage(u: &Value) -> (u64, u64, u64) { let (i, cr, cc) = (ju64(u, "input_tokens"), ju64(u, "cache_read_input_tokens"), ju64(u, "cache_creation_input_tokens")); (i + cr + cc, cr, ju64(u, "output_tokens")) }
        #[expect(clippy::too_many_arguments, reason = "packs LlmResponse fields")]
        fn finalize_resp(text: String, rtxt: String, sig: Option<String>, usage: TurnUsage, throughput: ThroughputMetrics, finish_reason: Option<String>, role: &RoleBinding, raw_status: u16) -> LlmResponse {
            let reasoning = if !rtxt.is_empty() || sig.is_some() { vec![ReasoningBlock { provider: role.provider.clone(), model: role.model.clone(), plaintext: (!rtxt.is_empty()).then_some(rtxt), opaque_signature: sig, redacted: false }] } else { Vec::new() };
            LlmResponse { text, reasoning, usage, throughput, finish_reason, raw_status }
        }
        pub fn parse_systemone_response(raw: &str) -> Result<(Value, TurnUsage)> {
            let v: Value = serde_json::from_str(raw)?;
            let ans = v.get("answers").cloned().unwrap_or_else(|| json!({}));
            let u = v.get("usage").map_or_else(TurnUsage::default, |u| {
                let oc = u.get("opencode").and_then(|o| o.get("tokens"));
                let mut prompt_tokens = ju64(u, "input_tokens");
                let mut cached_tokens = ju64(u, "cache_read").max(ju64(u, "cache_read_input_tokens")).max(ju64(u, "cached_tokens"));
                let mut output_tokens = ju64(u, "output_tokens");
                if let Some(t) = oc {
                    if prompt_tokens == 0 { prompt_tokens = ju64(t, "input"); }
                    if cached_tokens == 0 { cached_tokens = ju64(t, "cache_read"); }
                    if output_tokens == 0 { output_tokens = ju64(t, "output"); }
                }
                TurnUsage { prompt_tokens, cached_tokens, output_tokens }
            });
            Ok((ans, u))
        }
        fn scrub_json_value(s: &SecretScrubber, v: &Value) -> Value {
            match v { Value::String(t) => Value::String(s.scrub(t)), Value::Array(a) => Value::Array(a.iter().map(|x| scrub_json_value(s, x)).collect()), Value::Object(m) => Value::Object(m.iter().map(|(k, x)| (k.clone(), scrub_json_value(s, x))).collect()), other => other.clone() }
        }
        pub fn rescale_frame_tokens(frames: &mut [(f64, u64)], reported_visible: u64) {
            let est: u64 = frames.iter().fold(0, |a, &(_, t)| a.saturating_add(t));
            if est == 0 || frames.is_empty() { return; }
            let (mut prev, mut run, es, rep) = (0u64, 0u128, u128::from(est), u128::from(reported_visible));
            for (_, tok) in frames.iter_mut() { run += u128::from(*tok); let t = ((run * rep + es / 2) / es) as u64; *tok = t.saturating_sub(prev); prev = t; }
        }
        async fn wait_dl(dl_rx: &mut DlRx) { match dl_rx.as_mut() { Some(rx) => while !*rx.borrow() { if rx.changed().await.is_err() { std::future::pending::<()>().await; } }, None => std::future::pending::<()>().await } }
        async fn collect_body(body: hyper::body::Incoming, dl_rx: &mut DlRx) -> Result<Bytes> {
            tokio::select! { c = Limited::new(body, MAX_HTTP_BODY_BYTES).collect() => Ok(c.map_err(|e| EviternError::Runtime(format!("read: {e}")))?.to_bytes()), () = wait_dl(dl_rx) => Err(EviternError::DeadlineExceeded("read timeout".into())) }
        }
        #[inline]
        fn trim_ws(mut s: &[u8]) -> &[u8] {
            while let Some((&b, r)) = s.split_first() { if b.is_ascii_whitespace() { s = r; } else { break; } }
            while let Some((&b, r)) = s.split_last() { if b.is_ascii_whitespace() { s = r; } else { break; } }
            s
        }
    };
}
decl_transport_types!();

#[inline]
fn find_nl_swar(bytes: &[u8]) -> Option<usize> {
    let (chunks, rem) = bytes.as_chunks::<8>();
    for (idx, c) in chunks.iter().enumerate() {
        let x = u64::from_ne_bytes(*c) ^ 0x0a0a_0a0a_0a0a_0a0a;
        let m = x.wrapping_sub(0x0101_0101_0101_0101) & !x & 0x8080_8080_8080_8080;
        if m != 0 {
            let off = if cfg!(target_endian = "little") {
                m.trailing_zeros()
            } else {
                m.leading_zeros()
            } / 8;
            return Some(idx * 8 + off as usize);
        }
    }
    rem.iter()
        .position(|&b| b == b'\n')
        .map(|p| chunks.len() * 8 + p)
}

pub const MAX_HTTP_BODY_BYTES: usize = 16 * 1024 * 1024;
const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;
pub const MAX_SSE_LINE_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_STREAM_BYTES: usize = 16 * 1024 * 1024;

impl SseCursorFramer {
    pub fn push_chunk(&mut self, chunk: &[u8], on_data: impl FnMut(&str)) {
        let _ = self.try_push_chunk(chunk, on_data);
    }

    pub fn try_push_chunk(
        &mut self,
        mut chunk: &[u8],
        mut on_data: impl FnMut(&str),
    ) -> Result<()> {
        if !self.buf.is_empty() {
            let Some(nl) = find_nl_swar(chunk) else {
                if self.buf.len().saturating_add(chunk.len()) > MAX_SSE_LINE_BYTES {
                    self.buf.clear();
                    return Err(EviternError::Runtime("SSE line exceeded 4 MiB".into()));
                }
                self.buf.extend_from_slice(chunk);
                return Ok(());
            };
            if self.buf.len().saturating_add(nl) > MAX_SSE_LINE_BYTES {
                self.buf.clear();
                return Err(EviternError::Runtime("SSE line exceeded 4 MiB".into()));
            }
            self.buf.extend_from_slice(&chunk[..nl]);
            if self.buf.len() >= 5 {
                emit_sse(&self.buf, &mut on_data);
            }
            self.buf.clear();
            chunk = &chunk[nl + 1..];
        }
        let mut line_start = 0usize;
        let (chunks, rem) = chunk.as_chunks::<8>();
        for (idx, c) in chunks.iter().enumerate() {
            let x = u64::from_ne_bytes(*c) ^ 0x0a0a_0a0a_0a0a_0a0a;
            let mut m = x.wrapping_sub(0x0101_0101_0101_0101) & !x & 0x8080_8080_8080_8080;
            while m != 0 {
                let off = if cfg!(target_endian = "little") {
                    let tz = m.trailing_zeros();
                    m &= m - 1;
                    tz / 8
                } else {
                    let lz = m.leading_zeros();
                    m &= !(0x8000_0000_0000_0000 >> lz);
                    lz / 8
                };
                let nl = idx * 8 + off as usize;
                let len = nl.saturating_sub(line_start);
                if len > MAX_SSE_LINE_BYTES {
                    return Err(EviternError::Runtime("SSE line exceeded 4 MiB".into()));
                }
                if len >= 5 {
                    emit_sse(&chunk[line_start..nl], &mut on_data);
                }
                line_start = nl + 1;
            }
        }
        let base = chunks.len() * 8;
        for (i, &b) in rem.iter().enumerate() {
            if b == b'\n' {
                let nl = base + i;
                let len = nl.saturating_sub(line_start);
                if len > MAX_SSE_LINE_BYTES {
                    return Err(EviternError::Runtime("SSE line exceeded 4 MiB".into()));
                }
                if len >= 5 {
                    emit_sse(&chunk[line_start..nl], &mut on_data);
                }
                line_start = nl + 1;
            }
        }
        if line_start < chunk.len() {
            let rem_len = chunk.len() - line_start;
            if rem_len > MAX_SSE_LINE_BYTES {
                return Err(EviternError::Runtime("SSE line exceeded 4 MiB".into()));
            }
            self.buf.extend_from_slice(&chunk[line_start..]);
        }
        Ok(())
    }
    pub fn finish(&mut self, mut on_data: impl FnMut(&str)) {
        if self.buf.len() >= 5 {
            emit_sse(&self.buf, &mut on_data);
        }
        self.buf.clear();
    }
}

#[inline]
fn emit_sse(raw: &[u8], on_data: &mut impl FnMut(&str)) {
    let raw = if raw.last() == Some(&b'\r') {
        &raw[..raw.len() - 1]
    } else {
        raw
    };
    let p = if let Some(rest) = raw.strip_prefix(b"data: ") {
        rest
    } else {
        let Some(rest) = trim_ws(raw).strip_prefix(b"data:") else {
            return;
        };
        trim_ws(rest)
    };
    if !p.is_empty() && p != b"[DONE]" {
        match std::str::from_utf8(p) {
            Ok(s) => on_data(s),
            Err(_) => on_data(&String::from_utf8_lossy(p)),
        }
    }
}

const MAX_AFFINITY_CLIENTS: usize = 16;

fn build_https_client(idle_timeout_s: u64, max_idle_per_host: usize) -> HttpsClient {
    let mut http = HttpConnector::new();
    http.enforce_http(false);
    http.set_nodelay(true);
    http.set_keepalive(Some(Duration::from_secs(30)));
    let https = HttpsConnectorBuilder::new()
        .with_webpki_roots()
        .https_or_http()
        .enable_http1()
        .wrap_connector(http);
    Client::builder(TokioExecutor::new())
        .pool_idle_timeout(Duration::from_secs(idle_timeout_s))
        .pool_max_idle_per_host(max_idle_per_host)
        .build(https)
}

impl LlmTransport {
    pub fn new() -> Result<Self> {
        let client = build_https_client(90, 8);
        Ok(Self {
            client,
            affinity_clients: Arc::new(tokio::sync::RwLock::new(BTreeMap::new())),
            affinity_seq: Arc::new(std::sync::atomic::AtomicU64::new(1)),
            scrubber: SecretScrubber::new()?,
        })
    }

    async fn client_for_session(&self, key: Option<&str>) -> HttpsClient {
        let Some(k) = key.filter(|s| !s.is_empty()) else {
            return self.client.clone();
        };
        let seq = self
            .affinity_seq
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut map = self.affinity_clients.write().await;
        if let Some((last_used, c)) = map.get_mut(k) {
            *last_used = seq;
            return c.clone();
        }
        if map.len() >= MAX_AFFINITY_CLIENTS
            && let Some(lru_key) = map
                .iter()
                .min_by_key(|(_, (used, _))| *used)
                .map(|(k, _)| k.clone())
        {
            map.remove(&lru_key);
        }
        let dedicated = build_https_client(300, 1);
        map.insert(k.to_owned(), (seq, dedicated.clone()));
        dedicated
    }

    async fn exec_http(
        &self,
        url: &str,
        prov: &ProviderConfig,
        api_key: Option<&str>,
        key: Option<&str>,
        payload: &Value,
        dl_rx: &mut DlRx,
    ) -> Result<(u16, hyper::body::Incoming)> {
        let req = build_http_req(url, prov, api_key, key, payload)?;
        let client = self.client_for_session(key).await;
        let resp = tokio::select! {
            r = client.request(req) => r.map_err(|e| EviternError::Runtime(format!("http: {e}")))?,
            () = wait_dl(dl_rx) => return Err(EviternError::DeadlineExceeded("connect timeout".into())),
        };
        let (status, body) = (resp.status().as_u16(), resp.into_body());
        if !(200..300).contains(&status) {
            let raw = tokio::select! {
                c = Limited::new(body, MAX_ERROR_BODY_BYTES).collect() => c.map(|b| b.to_bytes()).unwrap_or_default(),
                () = wait_dl(dl_rx) => Bytes::new(),
                () = tokio::time::sleep(Duration::from_secs(5)) => Bytes::new(),
            };
            let snip: String = String::from_utf8_lossy(&raw).chars().take(600).collect();
            return Err(EviternError::Runtime(format!(
                "HTTP {status} {}: {}",
                self.scrubber.scrub(url),
                self.scrubber.scrub(&snip)
            )));
        }
        Ok((status, body))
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
        let g = ProviderProtocolGuard::build(
            role,
            req.temperature,
            req.top_p,
            req.max_tokens,
            req.retry_bump,
        )?;
        let (url, payload) = match prov.protocol {
            ProtocolFormat::OpenAiCompatible => self.build_openai_payload(prov, role, &g, req)?,
            ProtocolFormat::AnthropicCompatible => {
                self.build_anthropic_payload(prov, role, &g, req)?
            }
            ProtocolFormat::SystemOne => {
                let msgs: Vec<Value> = req
                    .messages
                    .iter()
                    .map(|m| json!({"role": m.role, "content": m.content}))
                    .collect();
                let q = json!({"response": {"type": "noul", "instructions": "Evaluate the conversation state.", "criteria": {"0": "negative", "1": "positive"}}});
                self.build_systemone_payload(prov, role, &json!({"messages": msgs}), &q)?
            }
        };
        ProviderProtocolGuard::validate_wire_payload(role, &payload)?;
        let (started, mut dl_rx) = (Instant::now(), dl.map(DeadlineWatch::subscribe));
        let (status, body) = self
            .exec_http(
                &url,
                prov,
                api_key,
                req.prompt_cache_key.as_deref(),
                &payload,
                &mut dl_rx,
            )
            .await?;
        if !req.stream || prov.protocol == ProtocolFormat::SystemOne {
            let raw = collect_body(body, &mut dl_rx).await?;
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
        if let Some(t) = g
            .temperature
            .as_deref()
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|v| v.is_finite())
        {
            b["temperature"] = json!(t);
        }
        if let Some(tp) = g
            .top_p
            .as_deref()
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|v| v.is_finite())
        {
            b["top_p"] = json!(tp);
        }
        if let Some(e) = g.reasoning_effort {
            b["reasoning_effort"] = json!(e.as_wire_str());
        }
        if let Some(k) = req.prompt_cache_key.as_deref().filter(|s| !s.is_empty()) {
            b["prompt_cache_key"] = json!(k);
        }
        if let Some(tl) = non_empty_tools(&req.tools) {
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
                sys.push(json!({"type": "text", "text": cl}));
            } else if Some(i) == last_asst && !kept.is_empty() {
                let mut blks: Vec<_> = kept.iter().filter_map(|rb| if rb.redacted { Some(json!({"type": "redacted_thinking", "data": rb.opaque_signature.clone().unwrap_or_default()})) } else { rb.plaintext.as_ref().map(|t| { let mut o = json!({"type": "thinking", "thinking": self.scrubber.scrub(t)}); if let Some(s) = &rb.opaque_signature { o["signature"] = json!(s); } o }) }).collect();
                blks.push(json!({"type": "text", "text": cl}));
                conv.push(json!({"role": m.role, "content": blks}));
            } else {
                conv.push(json!({"role": m.role, "content": cl}));
            }
        }
        if let Some(last_sys) = sys.last_mut() {
            last_sys["cache_control"] = json!({"type": "ephemeral"});
        }
        if let Some(arr) = conv
            .iter_mut()
            .rev()
            .skip(1)
            .find_map(|m| m["content"].as_array_mut())
            && let Some(last) = arr.last_mut()
        {
            last["cache_control"] = json!({"type": "ephemeral"});
        }
        let mut b = json!({"model": role.model, "max_tokens": g.max_completion_tokens, "messages": conv, "stream": req.stream});
        if !sys.is_empty() {
            b["system"] = Value::Array(sys);
        }
        if let Some(t) = g
            .temperature
            .as_deref()
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|v| v.is_finite())
        {
            b["temperature"] = json!(t);
        }
        if let Some(tp) = g
            .top_p
            .as_deref()
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|v| v.is_finite())
        {
            b["top_p"] = json!(tp);
        }
        if let Some(tl) = non_empty_tools(&req.tools) {
            let mut tools = tl.clone();
            if let Some(arr) = tools.as_array_mut()
                && let Some(last) = arr.last_mut()
            {
                last["cache_control"] = json!({"type": "ephemeral"});
            }
            b["tools"] = tools;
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
            b["thinking"] = json!({"type": "enabled", "budget_tokens": des.min(g.max_completion_tokens.saturating_sub(256).max(1_024)).min(g.max_completion_tokens - 1)});
        }
        Ok((url, b))
    }

    pub fn build_systemone_payload(
        &self,
        prov: &ProviderConfig,
        role: &RoleBinding,
        state: &Value,
        questions: &Value,
    ) -> Result<(String, Value)> {
        Ok((
            prov.base_url.trim_end_matches('/').to_owned(),
            json!({"model": role.model, "state": scrub_json_value(&self.scrubber, state), "questions": scrub_json_value(&self.scrubber, questions)}),
        ))
    }

    #[expect(clippy::too_many_arguments, reason = "explicit systemone wire args")]
    pub async fn send_systemone(
        &self,
        prov: &ProviderConfig,
        role: &RoleBinding,
        api_key: Option<&str>,
        state: &Value,
        questions: &Value,
        session_key: Option<&str>,
        dl: Option<&DeadlineWatch>,
    ) -> Result<(Value, TurnUsage)> {
        if dl.is_some_and(DeadlineWatch::is_expired) {
            return Err(EviternError::DeadlineExceeded("expired before send".into()));
        }
        let (url, payload) = self.build_systemone_payload(prov, role, state, questions)?;
        let mut dl_rx = dl.map(DeadlineWatch::subscribe);
        let (_, body) = self
            .exec_http(&url, prov, api_key, session_key, &payload, &mut dl_rx)
            .await?;
        parse_systemone_response(&String::from_utf8_lossy(
            &collect_body(body, &mut dl_rx).await?,
        ))
    }

    pub async fn send_kv_keepalive(
        &self,
        prov: &ProviderConfig,
        role: &RoleBinding,
        api_key: Option<&str>,
        frozen_messages: Vec<ChatMessage>,
        prompt_cache_key: String,
        dl: Option<&DeadlineWatch>,
    ) -> Result<TurnUsage> {
        let mut req = LlmRequest::simple(frozen_messages, 1, false);
        req.prompt_cache_key = Some(prompt_cache_key);
        req.temperature = Some(0.0);
        let resp = self.send(prov, role, api_key, &req, dl).await?;
        Ok(resp.usage)
    }
}

fn build_http_req(
    url: &str,
    prov: &ProviderConfig,
    api_key: Option<&str>,
    cache_key: Option<&str>,
    payload: &Value,
) -> Result<Request<Full<Bytes>>> {
    evitern_core::validate_provider_url(url, prov.auth_mode)?;
    let mut rb = Request::builder()
        .method(Method::POST)
        .uri(url)
        .header(CONTENT_TYPE, HeaderValue::from_static("application/json"))
        .header(
            USER_AGENT,
            HeaderValue::from_static(concat!("evitern/", env!("CARGO_PKG_VERSION"))),
        );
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
    let cfg_err = |e: http::header::InvalidHeaderName| EviternError::Config(e.to_string());
    let val_err = |e: http::header::InvalidHeaderValue| EviternError::Config(e.to_string());
    if let (Some(h), Some(k)) = (
        prov.session_header.as_deref().filter(|s| !s.is_empty()),
        cache_key.filter(|s| !s.is_empty()),
    ) {
        evitern_core::validate_custom_header(h, Some(k))?;
        rb = rb.header(
            HeaderName::from_bytes(h.as_bytes()).map_err(cfg_err)?,
            HeaderValue::from_str(k).map_err(val_err)?,
        );
    }
    for (k, v) in &prov.headers {
        evitern_core::validate_custom_header(k, Some(v))?;
        rb = rb.header(
            HeaderName::from_bytes(k.as_bytes()).map_err(cfg_err)?,
            HeaderValue::from_str(v).map_err(val_err)?,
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
    dl_rx: &mut DlRx,
    status: u16,
) -> Result<LlmResponse> {
    let (mut text, mut rtxt, mut sig, mut fr) = (String::new(), String::new(), None, None);
    let (mut usage, mut ttft, mut frames, mut vis_est, mut rtok) =
        (TurnUsage::default(), None, Vec::new(), 0u64, 0u64);
    let mut framer = SseCursorFramer::default();
    let stream_overflow = std::sync::atomic::AtomicBool::new(false);
    let mut on_data = |data: &str| {
        if stream_overflow.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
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
                (usage, rtok) = parse_oai_usage(u);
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
        if text.len().saturating_add(rtxt.len()) > MAX_STREAM_BYTES {
            stream_overflow.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    };
    while let Some(frame) = tokio::select! { f = body.frame() => f, () = wait_dl(dl_rx) => return Err(EviternError::DeadlineExceeded("SSE timeout".into())) }
    {
        if let Ok(data) = frame
            .map_err(|e| EviternError::Runtime(format!("sse: {e}")))?
            .into_data()
        {
            framer.try_push_chunk(&data, &mut on_data)?;
            if stream_overflow.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(EviternError::Runtime("SSE stream exceeded 16 MiB".into()));
            }
        }
    }
    framer.finish(&mut on_data);
    if stream_overflow.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(EviternError::Runtime("SSE stream exceeded 16 MiB".into()));
    }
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
    if proto == ProtocolFormat::SystemOne {
        let (answers, u) = parse_systemone_response(raw)?;
        (text, fr, usage) = (answers.to_string(), Some("stop".into()), u);
    } else if proto == ProtocolFormat::OpenAiCompatible {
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
            (usage, rtok) = parse_oai_usage(u);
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
