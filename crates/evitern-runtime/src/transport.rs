use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::header::{AUTHORIZATION, CONTENT_TYPE, HeaderName, HeaderValue, RETRY_AFTER, USER_AGENT};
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
    AuthMode, DEFAULT_ANTHROPIC_MIN_OUTPUT_TOKENS, EviternError, MaxOutputResolveCtx,
    ProtocolFormat, ProviderConfig, ProviderProtocolGuard, ReasoningBlock, Result, RoleBinding,
    SecretScrubber, ThroughputMetrics, TurnUsage, resolve_max_output_tokens,
};

use crate::process::DeadlineWatch;

type HttpsClient = Client<hyper_rustls::HttpsConnector<HttpConnector>, Full<Bytes>>;
type DlRx = Option<tokio::sync::watch::Receiver<bool>>;
pub type DeltaCallback = Arc<dyn Fn(&str) + Send + Sync>;

pub const MAX_HTTP_BODY_BYTES: usize = 64 * 1024 * 1024;
const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;
pub const MAX_SSE_LINE_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_STREAM_BYTES: usize = 64 * 1024 * 1024;
const MAX_AFFINITY_CLIENTS: usize = 32;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<WireToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<ReasoningBlock>,
    #[serde(default, skip_serializing)]
    pub scrubbed: bool,
}

impl ChatMessage {
    pub fn new(role: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: role.into(),
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            reasoning: None,
            scrubbed: false,
        }
    }

    pub fn assistant_tool_calls(content: impl Into<String>, tool_calls: Vec<WireToolCall>) -> Self {
        Self {
            tool_calls,
            ..Self::new("assistant", content)
        }
    }

    pub fn tool_result(call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            tool_call_id: Some(call_id.into()),
            ..Self::new("tool", content)
        }
    }

    pub fn with_reasoning(mut self, reasoning: Option<ReasoningBlock>) -> Self {
        if reasoning.is_some() {
            self.scrubbed = false;
        }
        self.reasoning = reasoning;
        self
    }

    pub fn assistant_with_reasoning(
        content: impl Into<String>,
        tool_calls: Vec<WireToolCall>,
        reasoning: Option<ReasoningBlock>,
    ) -> Self {
        Self::assistant_tool_calls(content, tool_calls).with_reasoning(reasoning)
    }

    pub fn scrub_in_place(&mut self, scrubber: &SecretScrubber) {
        if self.scrubbed {
            return;
        }
        if let std::borrow::Cow::Owned(s) = scrubber.scrub_cow(&self.content) {
            self.content = s;
        }
        for tc in &mut self.tool_calls {
            if let std::borrow::Cow::Owned(s) = scrubber.scrub_cow(&tc.arguments) {
                tc.arguments = s;
            }
        }
        if let Some(rb) = &mut self.reasoning {
            rb.scrub_in_place(scrubber);
        }
        self.scrubbed = true;
    }
}

#[derive(Debug, Clone, Default)]
pub struct LlmRequest {
    pub messages: Vec<ChatMessage>,
    pub tools: Option<Value>,
    pub prompt_cache_key: Option<String>,
    pub affinity_slot: Option<u32>,
    pub max_tokens: Option<usize>,
    pub session_sticky_floor: Option<usize>,
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub stream: bool,
    pub prior_reasoning: Vec<ReasoningBlock>,
    pub retry_bump: bool,
    pub epoch_id: Option<u64>,
}

impl LlmRequest {
    pub fn auto(messages: Vec<ChatMessage>, stream: bool) -> Self {
        Self {
            messages,
            stream,
            ..Self::default()
        }
    }

    pub fn simple(messages: Vec<ChatMessage>, max_tokens: usize, stream: bool) -> Self {
        Self {
            max_tokens: Some(max_tokens),
            ..Self::auto(messages, stream)
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmResponse {
    pub text: String,
    pub reasoning: Vec<ReasoningBlock>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<WireToolCall>,
    pub usage: TurnUsage,
    pub throughput: ThroughputMetrics,
    pub finish_reason: Option<String>,
    pub raw_status: u16,
}

impl LlmResponse {
    pub fn primary_reasoning(&self, provider: &str, model: &str) -> Option<ReasoningBlock> {
        ReasoningBlock::merge_for_origin(&self.reasoning, provider, model)
    }
}

#[derive(Debug, Default)]
pub struct SseCursorFramer {
    buf: Vec<u8>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LearnedWireCaps {
    pub use_max_completion_tokens: bool,
    pub disable_gzip: bool,
    pub disable_wire_rc: bool,
    pub wire_rc_verified: bool,
    pub context_window: Option<usize>,
    pub max_output_tokens: Option<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WireLimitHint {
    pub switch_to_max_completion_tokens: bool,
    pub switch_to_max_tokens: bool,
    pub disable_wire_rc: bool,
    pub context_window: Option<usize>,
    pub max_output_tokens: Option<usize>,
    pub prompt_tokens: Option<usize>,
}

pub const DEFAULT_SSE_TTFT_TIMEOUT_MS: u64 = 90_000;
pub const DEFAULT_SSE_CHUNK_IDLE_TIMEOUT_MS: u64 = 45_000;
const PREWARM_THROTTLE_SECS: u64 = 30;

#[derive(Debug, Clone)]
pub struct LlmTransport {
    client: HttpsClient,
    affinity_clients: Arc<tokio::sync::RwLock<BTreeMap<String, (u64, HttpsClient)>>>,
    affinity_seq: Arc<AtomicU64>,
    learned_caps: Arc<tokio::sync::RwLock<BTreeMap<(String, String), LearnedWireCaps>>>,
    prewarm_last: Arc<std::sync::Mutex<BTreeMap<String, Instant>>>,
    tool_call_seq: Arc<AtomicU64>,
    tool_call_epoch: Arc<AtomicU64>,
    sse_ttft_timeout_ms: u64,
    sse_chunk_idle_timeout_ms: u64,
    scrubber: SecretScrubber,
}

#[derive(Default, Clone)]
pub struct StreamHooks {
    pub on_delta: Option<DeltaCallback>,
    pub on_reasoning: Option<DeltaCallback>,
    pub cancel_rx: Option<tokio::sync::watch::Receiver<bool>>,
}

impl std::fmt::Debug for StreamHooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamHooks")
            .field("has_on_delta", &self.on_delta.is_some())
            .field("has_on_reasoning", &self.on_reasoning.is_some())
            .field("has_cancel_rx", &self.cancel_rx.is_some())
            .finish()
    }
}

#[derive(Default)]
struct SseAcc {
    text: String,
    rtxt: String,
    sig: Option<String>,
    encrypted_content: Option<String>,
    thought_signature: Option<String>,
    rblocks: Vec<(Option<String>, Option<String>, bool)>,
    active_thinking: Option<(String, Option<String>)>,
    fr: Option<String>,
    usage: TurnUsage,
    ttft: Option<f64>,
    frames: Vec<(f64, u64)>,
    vis_est: u64,
    rtok: u64,
    overflow: bool,
    err: Option<String>,
    tool_calls: BTreeMap<usize, WireToolCall>,
    active_anth_tool: Option<usize>,
    anth_tool_seeded: BTreeSet<usize>,
}

fn first_num_after(s: &str, pat: &str) -> Option<usize> {
    let tail = s.get(s.find(pat)? + pat.len()..)?;
    let rest = &tail[tail.bytes().take(32).position(|b| b.is_ascii_digit())?..];
    rest[..rest
        .bytes()
        .position(|b| !b.is_ascii_digit())
        .unwrap_or(rest.len())]
        .parse()
        .ok()
}

fn last_num_before(s: &str, pat: &str) -> Option<usize> {
    let head = s
        .get(..s.find(pat)?)?
        .trim_end_matches(|c: char| !c.is_ascii_digit());
    head.get(
        head.rfind(|c: char| !c.is_ascii_digit())
            .map_or(0, |i| i + 1)..,
    )?
    .parse()
    .ok()
}

#[cold]
pub fn parse_wire_limit_error(body: &str) -> WireLimitHint {
    let (low, mut h) = (body.to_ascii_lowercase(), WireLimitHint::default());
    if low.contains("max_completion_tokens") {
        if [
            "use 'max_completion_tokens'",
            "use \"max_completion_tokens\"",
            "use `max_completion_tokens`",
            "use max_completion_tokens",
        ]
        .iter()
        .any(|p| low.contains(p))
        {
            h.switch_to_max_completion_tokens = true;
        } else if [
            "use 'max_tokens'",
            "use \"max_tokens\"",
            "unsupported",
            "not supported",
            "unknown",
            "unrecognized",
            "unexpected",
            "extra inputs are not permitted",
        ]
        .iter()
        .any(|p| low.contains(p))
        {
            h.switch_to_max_tokens = true;
        }
    }
    h.context_window = [
        "maximum context length is ",
        "context window is ",
        "max_model_len",
        "context_length",
        "limit of ",
    ]
    .iter()
    .find_map(|p| first_num_after(&low, p));
    h.prompt_tokens = [" in the messages", " prompt tokens"]
        .iter()
        .find_map(|p| last_num_before(&low, p));
    if let Some(pos) = low
        .find("max_completion_tokens")
        .or_else(|| low.find("max_tokens"))
    {
        let sub = &low[pos..];
        h.max_output_tokens = ["<=", "cannot exceed", "at most", "maximum"]
            .iter()
            .find_map(|&p| {
                (!(p == "maximum" && sub.contains("maximum context")))
                    .then(|| first_num_after(sub, p))
                    .flatten()
            });
    }
    h.disable_wire_rc = error_mentions_wire_rc_rejection(&low);
    h
}

fn append_user_blocks(conv: &mut Vec<Value>, blocks: Vec<Value>) {
    if let Some(prev) = conv.last_mut()
        && jstr(prev, "role") == Some("user")
    {
        if let Some(arr) = prev["content"].as_array_mut() {
            arr.extend(blocks);
        } else if let Some(s) = prev["content"].as_str().map(ToOwned::to_owned) {
            let mut arr = if s.is_empty() {
                Vec::new()
            } else {
                vec![json!({"type": "text", "text": s})]
            };
            arr.extend(blocks);
            prev["content"] = Value::Array(arr);
        }
    } else {
        conv.push(json!({"role": "user", "content": blocks}));
    }
}

fn apply_sampling(b: &mut Value, g: &ProviderProtocolGuard) {
    for (k, raw) in [("temperature", &g.temperature), ("top_p", &g.top_p)] {
        if let Some(v) = raw
            .as_deref()
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|v| v.is_finite())
        {
            b[k] = json!(v);
        }
    }
}

fn apply_wire_hint(
    caps: &mut LearnedWireCaps,
    hint_pt: &mut Option<usize>,
    h: &WireLimitHint,
) -> bool {
    let mut ch = false;
    if h.switch_to_max_completion_tokens && !caps.use_max_completion_tokens {
        (caps.use_max_completion_tokens, ch) = (true, true);
    } else if h.switch_to_max_tokens && caps.use_max_completion_tokens {
        (caps.use_max_completion_tokens, ch) = (false, true);
    }
    if h.disable_wire_rc && !caps.disable_wire_rc {
        (caps.disable_wire_rc, ch) = (true, true);
    }
    if let Some(cw) = h.context_window
        && caps.context_window.is_none_or(|c| cw < c)
    {
        (caps.context_window, ch) = (Some(cw), true);
    }
    if let Some(mo) = h.max_output_tokens
        && caps.max_output_tokens.is_none_or(|m| mo < m)
    {
        (caps.max_output_tokens, ch) = (Some(mo), true);
    }
    if let Some(pt) = h.prompt_tokens
        && hint_pt.is_none_or(|p| pt > p)
    {
        (*hint_pt, ch) = (Some(pt), true);
    }
    ch
}

fn handle_sse_chunk(
    data: &str,
    proto: ProtocolFormat,
    started: Instant,
    on_delta: &Option<DeltaCallback>,
    on_reasoning: &Option<DeltaCallback>,
    scrubber: &SecretScrubber,
    acc: &mut SseAcc,
) {
    if acc.overflow || acc.err.is_some() {
        return;
    }
    let Ok(v) = serde_json::from_str::<Value>(data) else {
        return;
    };
    if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
        acc.err = Some(scrubber.scrub(&err.to_string()));
        return;
    }
    let now_s = started.elapsed().as_secs_f64();
    let push_vis = |acc: &mut SseAcc, s: &str| {
        if !s.is_empty() {
            if let Some(cb) = on_delta {
                cb(s);
            }
            acc.ttft.get_or_insert(now_s * 1_000.0);
            acc.text.push_str(s);
            let est = (s.len().div_ceil(4) as u64).max(1);
            acc.vis_est = acc.vis_est.saturating_add(est);
            acc.frames.push((now_s, est));
        }
    };
    let push_reas = |acc: &mut SseAcc, s: &str| {
        if !s.is_empty()
            && let Some(cb) = on_reasoning
        {
            cb(s);
        }
        acc.rtxt.push_str(s);
    };
    let flush_thinking = |acc: &mut SseAcc| {
        if let Some((t, s)) = acc.active_thinking.take()
            && (!t.is_empty() || s.is_some())
        {
            acc.rblocks.push(((!t.is_empty()).then_some(t), s, false));
        }
    };
    if proto == ProtocolFormat::OpenAiResponses {
        match jstr(&v, "type") {
            Some("response.output_text.delta") => {
                if let Some(d) = jstr(&v, "delta") {
                    push_vis(acc, d);
                }
            }
            Some("response.reasoning_summary_text.delta") => {
                if let Some(d) = jstr(&v, "delta") {
                    push_reas(acc, d);
                }
            }
            Some("response.output_item.added") => {
                if let Some(item) = v.get("item")
                    && jstr(item, "type") == Some("function_call")
                {
                    let idx = v
                        .get("output_index")
                        .and_then(Value::as_u64)
                        .unwrap_or(acc.tool_calls.len() as u64)
                        as usize;
                    acc.tool_calls.insert(
                        idx,
                        WireToolCall {
                            id: jstr(item, "call_id").unwrap_or_default().into(),
                            name: jstr(item, "name").unwrap_or_default().into(),
                            arguments: jstr(item, "arguments").unwrap_or_default().into(),
                        },
                    );
                }
            }
            Some("response.function_call_arguments.delta") => {
                let idx = v
                    .get("output_index")
                    .and_then(Value::as_u64)
                    .unwrap_or(acc.tool_calls.len().saturating_sub(1) as u64)
                    as usize;
                if let Some(d) = jstr(&v, "delta") {
                    acc.tool_calls.entry(idx).or_default().arguments.push_str(d);
                }
            }
            Some("response.output_item.done") => {
                if let Some(item) = v.get("item")
                    && jstr(item, "type") == Some("reasoning")
                    && let Some(enc) = jstr(item, "encrypted_content")
                {
                    acc.encrypted_content = Some(enc.to_owned());
                }
            }
            Some("response.completed") => {
                acc.fr = Some("completed".into());
                if let Some(u) = v.pointer("/response/usage") {
                    acc.usage = TurnUsage {
                        prompt_tokens: u["input_tokens"].as_u64().unwrap_or(0),
                        cached_tokens: u["input_tokens_details"]["cached_tokens"]
                            .as_u64()
                            .unwrap_or(0),
                        output_tokens: u["output_tokens"].as_u64().unwrap_or(0),
                    };
                }
            }
            _ => {}
        }
    } else if proto == ProtocolFormat::Gemini {
        if let Some(cand) = v.get("candidates").and_then(|c| c.get(0)) {
            if let Some(f) = jstr(cand, "finishReason") {
                acc.fr = Some(f.into());
            }
            for part in cand
                .pointer("/content/parts")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if let Some(sig) = jstr(part, "thoughtSignature") {
                    acc.thought_signature = Some(sig.to_owned());
                }
                if part.get("thought").and_then(Value::as_bool) == Some(true) {
                    if let Some(t) = jstr(part, "text") {
                        push_reas(acc, t);
                    }
                } else if let Some(t) = jstr(part, "text") {
                    push_vis(acc, t);
                }
                if let Some(fc) = part.get("functionCall")
                    && let Some(name) = jstr(fc, "name")
                {
                    let idx = acc.tool_calls.len();
                    acc.tool_calls.insert(
                        idx,
                        WireToolCall {
                            id: String::new(),
                            name: name.into(),
                            arguments: fc.get("args").map_or_else(|| "{}".into(), Value::to_string),
                        },
                    );
                }
            }
        }
        if let Some(u) = v.get("usageMetadata") {
            acc.usage = TurnUsage {
                prompt_tokens: u["promptTokenCount"].as_u64().unwrap_or(0),
                cached_tokens: u["cachedContentTokenCount"].as_u64().unwrap_or(0),
                output_tokens: u["candidatesTokenCount"].as_u64().unwrap_or(0),
            };
        }
    } else if proto == ProtocolFormat::OpenAiCompatible {
        if let Some(ch) = v.get("choices").and_then(|c| c.get(0)) {
            if let Some(f) = jstr(ch, "finish_reason") {
                acc.fr = Some(f.into());
            }
            if let Some(d) = ch.get("delta") {
                if let Some(rc) = jstr(d, "reasoning_content").or_else(|| jstr(d, "reasoning")) {
                    push_reas(acc, rc);
                }
                if let Some(s) = jstr(d, "reasoning_signature") {
                    acc.sig = Some(s.into());
                }
                if let Some(c) = jstr(d, "content") {
                    push_vis(acc, c);
                }
                if let Some(tcs) = d.get("tool_calls").and_then(Value::as_array) {
                    for tc in tcs {
                        acc.ttft.get_or_insert(now_s * 1_000.0);
                        let idx = tc.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                        let entry = acc.tool_calls.entry(idx).or_default();
                        if let Some(id) = jstr(tc, "id").filter(|s| !s.is_empty()) {
                            entry.id = id.to_owned();
                        }
                        if let Some(sig) = tc
                            .pointer("/extra_content/google/thought_signature")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            acc.thought_signature = Some(sig.to_owned());
                        }
                        if let Some(func) = tc.get("function") {
                            if let Some(nm) = jstr(func, "name") {
                                entry.name.push_str(nm);
                            }
                            if let Some(ar) = jstr(func, "arguments") {
                                entry.arguments.push_str(ar);
                            }
                        }
                    }
                }
            }
        }
        if let Some(u) = v.get("usage").filter(|u| !u.is_null()) {
            (acc.usage, acc.rtok) = parse_oai_usage(u);
        }
    } else {
        if jstr(&v, "type") == Some("content_block_start")
            && let Some(cb) = v.get("content_block")
        {
            match jstr(cb, "type") {
                Some("tool_use") => {
                    acc.ttft.get_or_insert(now_s * 1_000.0);
                    let idx = v
                        .get("index")
                        .and_then(Value::as_u64)
                        .unwrap_or(acc.tool_calls.len() as u64)
                        as usize;
                    acc.active_anth_tool = Some(idx);
                    let seeded = cb
                        .get("input")
                        .and_then(Value::as_object)
                        .filter(|m| !m.is_empty())
                        .map(|_| cb["input"].to_string());
                    let arguments = if let Some(s) = seeded {
                        acc.anth_tool_seeded.insert(idx);
                        s
                    } else {
                        String::new()
                    };
                    acc.tool_calls.insert(
                        idx,
                        WireToolCall {
                            id: jstr(cb, "id").unwrap_or("").to_owned(),
                            name: jstr(cb, "name").unwrap_or("").to_owned(),
                            arguments,
                        },
                    );
                }
                Some("thinking") => {
                    flush_thinking(acc);
                    acc.active_thinking = Some((
                        jstr(cb, "thinking").unwrap_or("").to_owned(),
                        jstr(cb, "signature").map(ToOwned::to_owned),
                    ));
                }
                Some("redacted_thinking") => {
                    acc.rblocks
                        .push((None, jstr(cb, "data").map(ToOwned::to_owned), true));
                }
                _ => {}
            }
        }
        if jstr(&v, "type") == Some("content_block_stop") {
            acc.active_anth_tool = None;
            flush_thinking(acc);
        }
        if let Some(d) = v.get("delta") {
            if let Some(t) = jstr(d, "text") {
                push_vis(acc, t);
            }
            if let Some(th) = jstr(d, "thinking") {
                if !th.is_empty()
                    && let Some(cb) = on_reasoning
                {
                    cb(th);
                }
                if let Some((t, _)) = acc.active_thinking.as_mut() {
                    t.push_str(th);
                } else {
                    acc.rtxt.push_str(th);
                }
            }
            if let Some(s) = jstr(d, "signature") {
                if let Some((_, sig)) = acc.active_thinking.as_mut() {
                    *sig = Some(s.into());
                } else {
                    acc.sig = Some(s.into());
                }
            }
            if let Some(sr) = jstr(d, "stop_reason") {
                acc.fr = Some(sr.into());
            }
            if jstr(d, "type") == Some("input_json_delta")
                && let Some(pj) = jstr(d, "partial_json")
            {
                acc.ttft.get_or_insert(now_s * 1_000.0);
                let idx = v
                    .get("index")
                    .and_then(Value::as_u64)
                    .map(|x| x as usize)
                    .or(acc.active_anth_tool)
                    .unwrap_or(0);
                if let Some(entry) = acc.tool_calls.get_mut(&idx) {
                    if acc.anth_tool_seeded.remove(&idx) {
                        entry.arguments.clear();
                    }
                    entry.arguments.push_str(pj);
                }
            }
        }
        if let Some(u) = v
            .get("usage")
            .or_else(|| v.get("message").and_then(|m| m.get("usage")))
        {
            let (p, c, o) = parse_anth_usage(u);
            if p > 0 {
                acc.usage.prompt_tokens = p;
            }
            if c > 0 {
                acc.usage.cached_tokens = c;
            }
            if o > 0 {
                acc.usage.output_tokens = o;
            }
        }
    }
    let tc_bytes: usize = acc.tool_calls.values().map(|t| t.arguments.len()).sum();
    let act_bytes: usize = acc.active_thinking.as_ref().map_or(0, |(t, s)| {
        t.len().saturating_add(s.as_ref().map_or(0, String::len))
    });
    let rb_bytes: usize = acc
        .rblocks
        .iter()
        .map(|(t, s, _)| {
            t.as_ref()
                .map_or(0, String::len)
                .saturating_add(s.as_ref().map_or(0, String::len))
        })
        .sum();
    if acc
        .text
        .len()
        .saturating_add(acc.rtxt.len())
        .saturating_add(tc_bytes)
        .saturating_add(act_bytes)
        .saturating_add(rb_bytes)
        > MAX_STREAM_BYTES
    {
        acc.overflow = true;
    }
}

fn build_req_inner(
    method: Method,
    url: &str,
    prov: &ProviderConfig,
    api_key: Option<&str>,
    cache_key: Option<&str>,
    payload: Option<&Value>,
    _allow_gzip: bool,
) -> Result<(Request<Full<Bytes>>, bool)> {
    evitern_core::validate_provider_url(url, prov.auth_mode)?;
    let mut rb = Request::builder().method(method).uri(url).header(
        USER_AGENT,
        HeaderValue::from_static(concat!("evitern/", env!("CARGO_PKG_VERSION"))),
    );
    if payload.is_some() {
        rb = rb.header(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    }
    if prov.protocol == ProtocolFormat::AnthropicCompatible {
        rb = rb.header("anthropic-version", "2023-06-01");
    }
    if let Some(k) = api_key
        && prov.auth_mode != AuthMode::None
    {
        rb = match (prov.protocol, prov.auth_mode) {
            (ProtocolFormat::AnthropicCompatible, AuthMode::ApiKey) => rb.header("x-api-key", k),
            (ProtocolFormat::Gemini, AuthMode::ApiKey) => rb.header("x-goog-api-key", k),
            _ => rb.header(AUTHORIZATION, format!("Bearer {k}")),
        };
    }
    let add_hdr =
        |rb: http::request::Builder, k: &str, v: &str| -> Result<http::request::Builder> {
            evitern_core::validate_custom_header(k, Some(v))?;
            let hn = HeaderName::from_bytes(k.as_bytes())
                .map_err(|e| EviternError::Config(e.to_string()))?;
            let hv = HeaderValue::from_str(v).map_err(|e| EviternError::Config(e.to_string()))?;
            Ok(rb.header(hn, hv))
        };
    if let (Some(h), Some(k)) = (
        prov.session_header.as_deref().filter(|s| !s.is_empty()),
        cache_key.filter(|s| !s.is_empty()),
    ) {
        rb = add_hdr(rb, h, k)?;
    }
    for (k, v) in &prov.headers {
        rb = add_hdr(rb, k, v)?;
    }
    let body = match payload {
        Some(p) => Bytes::from(serde_json::to_vec(p)?),
        None => Bytes::new(),
    };
    Ok((
        rb.body(Full::new(body))
            .map_err(|e| EviternError::Config(e.to_string()))?,
        false,
    ))
}

async fn wait_watch(rx: &mut DlRx) {
    if let Some(r) = rx.as_mut() {
        while !*r.borrow() {
            if r.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    } else {
        std::future::pending::<()>().await;
    }
}

fn jstr<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}

fn ju64(v: &Value, k: &str) -> u64 {
    v.get(k).and_then(Value::as_u64).unwrap_or(0)
}

fn non_empty_tools(tl: &Option<Value>) -> Option<&Value> {
    tl.as_ref()
        .filter(|v| !v.is_null() && v.as_array().is_none_or(|a| !a.is_empty()))
}

fn parse_oai_usage(u: &Value) -> (TurnUsage, u64) {
    let cached_tokens = u
        .get("prompt_tokens_details")
        .map_or(0, |d| ju64(d, "cached_tokens"))
        .max(ju64(u, "cached_tokens"));
    let rtok = u
        .get("completion_tokens_details")
        .map_or(0, |d| ju64(d, "reasoning_tokens"));
    (
        TurnUsage {
            prompt_tokens: ju64(u, "prompt_tokens"),
            cached_tokens,
            output_tokens: ju64(u, "completion_tokens"),
        },
        rtok,
    )
}

fn parse_anth_usage(u: &Value) -> (u64, u64, u64) {
    let (i, cr, cc) = (
        ju64(u, "input_tokens"),
        ju64(u, "cache_read_input_tokens"),
        ju64(u, "cache_creation_input_tokens"),
    );
    (
        i.saturating_add(cr).saturating_add(cc),
        cr,
        ju64(u, "output_tokens"),
    )
}

fn finalize_resp(
    text: String,
    reasoning: Vec<ReasoningBlock>,
    tool_calls: Vec<WireToolCall>,
    usage: TurnUsage,
    throughput: ThroughputMetrics,
    finish_reason: Option<String>,
    raw_status: u16,
) -> LlmResponse {
    LlmResponse {
        text,
        reasoning,
        tool_calls,
        usage,
        throughput,
        finish_reason,
        raw_status,
    }
}

pub(crate) fn scrub_json_value(s: &SecretScrubber, v: &Value) -> Value {
    match v {
        Value::String(t) => Value::String(s.scrub_cow(t).into_owned()),
        Value::Array(a) => Value::Array(a.iter().map(|x| scrub_json_value(s, x)).collect()),
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, x)| (k.clone(), scrub_json_value(s, x)))
                .collect(),
        ),
        other => other.clone(),
    }
}

pub fn rescale_frame_tokens(frames: &mut [(f64, u64)], reported_visible: u64) {
    let est: u64 = frames.iter().fold(0, |a, &(_, t)| a.saturating_add(t));
    if est == 0 || frames.is_empty() {
        return;
    }
    let (mut prev, mut run, es, rep) = (0u64, 0u128, u128::from(est), u128::from(reported_visible));
    for (_, tok) in frames.iter_mut() {
        run += u128::from(*tok);
        let t = ((run * rep + es / 2) / es) as u64;
        *tok = t.saturating_sub(prev);
        prev = t;
    }
}

async fn collect_body(
    body: hyper::body::Incoming,
    dl_rx: &mut DlRx,
    cancel_rx: &mut DlRx,
) -> Result<Bytes> {
    tokio::select! {
        biased;
        () = wait_watch(cancel_rx) => Err(EviternError::DeadlineExceeded("cancelled by steering".into())),
        () = wait_watch(dl_rx) => Err(EviternError::DeadlineExceeded("read timeout".into())),
        c = Limited::new(body, MAX_HTTP_BODY_BYTES).collect() => Ok(c.map_err(|e| EviternError::Runtime(format!("read: {e}")))?.to_bytes()),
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

impl SseCursorFramer {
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
        while let Some(nl) = find_nl_swar(chunk) {
            if nl > MAX_SSE_LINE_BYTES {
                return Err(EviternError::Runtime("SSE line exceeded 4 MiB".into()));
            }
            if nl >= 5 {
                emit_sse(&chunk[..nl], &mut on_data);
            }
            chunk = &chunk[nl + 1..];
        }
        if !chunk.is_empty() {
            if chunk.len() > MAX_SSE_LINE_BYTES {
                return Err(EviternError::Runtime("SSE line exceeded 4 MiB".into()));
            }
            self.buf.extend_from_slice(chunk);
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
    let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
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

fn shared_https_connector() -> Result<hyper_rustls::HttpsConnector<HttpConnector>> {
    static CONN: std::sync::OnceLock<
        std::result::Result<hyper_rustls::HttpsConnector<HttpConnector>, String>,
    > = std::sync::OnceLock::new();
    CONN.get_or_init(|| {
        let mut http = HttpConnector::new();
        http.enforce_http(false);
        http.set_nodelay(true);
        http.set_keepalive(Some(Duration::from_secs(30)));
        HttpsConnectorBuilder::new()
            .with_native_roots()
            .map_err(|e| format!("native TLS roots: {e}"))
            .map(|b| b.https_or_http().enable_http1().wrap_connector(http))
    })
    .clone()
    .map_err(EviternError::Runtime)
}

fn build_https_client(idle_timeout_s: u64, max_idle_per_host: usize) -> Result<HttpsClient> {
    Ok(Client::builder(TokioExecutor::new())
        .pool_idle_timeout(Duration::from_secs(idle_timeout_s))
        .pool_max_idle_per_host(max_idle_per_host)
        .build(shared_https_connector()?))
}

fn json_byte_len(v: &Value) -> usize {
    match v {
        Value::Null => 4,
        Value::Bool(b) => 5 - usize::from(*b),
        Value::Number(n) => n.to_string().len(),
        Value::String(s) => s.len().saturating_add(2),
        Value::Array(a) => a.iter().fold(2, |acc, x| acc + json_byte_len(x) + 1),
        Value::Object(m) => m
            .iter()
            .fold(2, |acc, (k, x)| acc + k.len() + json_byte_len(x) + 4),
    }
}

pub fn estimate_request_prompt_tokens(req: &LlmRequest) -> usize {
    let mut chars = req.messages.iter().fold(0usize, |a, m| {
        let tc_len: usize = m
            .tool_calls
            .iter()
            .map(|t| {
                t.name
                    .len()
                    .saturating_add(t.arguments.len())
                    .saturating_add(16)
            })
            .sum();
        let rc_len: usize = m
            .reasoning
            .as_ref()
            .and_then(|r| r.plaintext.as_ref())
            .map_or(0, String::len);
        a.saturating_add(m.role.len())
            .saturating_add(m.content.len())
            .saturating_add(tc_len)
            .saturating_add(rc_len)
            .saturating_add(16)
    });
    if let Some(tl) = non_empty_tools(&req.tools) {
        chars = chars.saturating_add(json_byte_len(tl));
    }
    for rb in &req.prior_reasoning {
        if let Some(p) = &rb.plaintext {
            chars = chars.saturating_add(p.len());
        }
        if let Some(s) = &rb.opaque_signature {
            chars = chars.saturating_add(s.len());
        }
    }
    chars.div_ceil(3)
}

impl LlmTransport {
    pub fn new() -> Result<Self> {
        Ok(Self {
            client: build_https_client(90, 8)?,
            affinity_clients: Arc::new(tokio::sync::RwLock::new(BTreeMap::new())),
            affinity_seq: Arc::new(AtomicU64::new(1)),
            learned_caps: Arc::new(tokio::sync::RwLock::new(BTreeMap::new())),
            prewarm_last: Arc::new(std::sync::Mutex::new(BTreeMap::new())),
            tool_call_seq: Arc::new(AtomicU64::new(0)),
            tool_call_epoch: Arc::new(AtomicU64::new(1)),
            sse_ttft_timeout_ms: DEFAULT_SSE_TTFT_TIMEOUT_MS,
            sse_chunk_idle_timeout_ms: DEFAULT_SSE_CHUNK_IDLE_TIMEOUT_MS,
            scrubber: SecretScrubber::new()?,
        })
    }

    pub fn with_sse_idle_timeouts(mut self, ttft_ms: u64, chunk_idle_ms: u64) -> Self {
        self.sse_ttft_timeout_ms = ttft_ms.max(1);
        self.sse_chunk_idle_timeout_ms = chunk_idle_ms.max(1);
        self
    }

    async fn client_for_session(&self, key: Option<&str>) -> HttpsClient {
        let Some(k) = key.filter(|s| !s.is_empty()) else {
            return self.client.clone();
        };
        let seq = self.affinity_seq.fetch_add(1, Ordering::Relaxed);
        let mut map = self.affinity_clients.write().await;
        if let Some((last_used, c)) = map.get_mut(k) {
            *last_used = seq;
            return c.clone();
        }
        if map.len() >= MAX_AFFINITY_CLIENTS
            && let Some(lru) = map
                .iter()
                .min_by_key(|(_, (u, _))| *u)
                .map(|(k, _)| k.clone())
        {
            map.remove(&lru);
        }
        let Ok(dedicated) = build_https_client(300, 1) else {
            return self.client.clone();
        };
        map.insert(k.to_owned(), (seq, dedicated.clone()));
        dedicated
    }

    async fn evict_session_client(&self, key: Option<&str>) {
        if let Some(k) = key.filter(|s| !s.is_empty()) {
            self.affinity_clients.write().await.remove(k);
        }
    }

    pub async fn affinity_pool_keys(&self) -> Vec<String> {
        self.affinity_clients.read().await.keys().cloned().collect()
    }

    fn claim_prewarm_slot(&self, base_url: &str) -> bool {
        let now = Instant::now();
        let Ok(mut map) = self.prewarm_last.lock() else {
            return false;
        };
        if map.get(base_url).is_some_and(|last| {
            now.saturating_duration_since(*last) < Duration::from_secs(PREWARM_THROTTLE_SECS)
        }) {
            return false;
        }
        if map.len() >= 64
            && let Some(oldest) = map.iter().min_by_key(|(_, ts)| *ts).map(|(k, _)| k.clone())
        {
            map.remove(&oldest);
        }
        map.insert(base_url.to_owned(), now);
        true
    }

    pub async fn prewarm_session(&self, prov: &ProviderConfig, cache_key: Option<&str>) {
        let base = prov.base_url.trim().trim_end_matches('/');
        if base.is_empty() {
            return;
        }
        let Ok((req, _)) = build_req_inner(Method::HEAD, base, prov, None, cache_key, None, false)
        else {
            return;
        };
        if !self.claim_prewarm_slot(base) {
            return;
        }
        let client = self.client_for_session(cache_key).await;
        let _ = tokio::time::timeout(Duration::from_secs(2), client.request(req)).await;
    }

    async fn get_json_2s(
        &self,
        url: &str,
        prov: &ProviderConfig,
        api_key: Option<&str>,
    ) -> Option<Value> {
        let (req, _) = build_req_inner(Method::GET, url, prov, api_key, None, None, false).ok()?;
        let body = tokio::time::timeout(Duration::from_secs(2), async {
            let resp = self.client.request(req).await.ok()?;
            if !resp.status().is_success() {
                return None;
            }
            Limited::new(resp.into_body(), MAX_HTTP_BODY_BYTES)
                .collect()
                .await
                .ok()
                .map(|c| c.to_bytes())
        })
        .await
        .ok()??;
        serde_json::from_slice(&body).ok()
    }

    #[expect(clippy::too_many_arguments, reason = "internal HTTP retry dispatch")]
    async fn exec_http(
        &self,
        url: &str,
        prov: &ProviderConfig,
        api_key: Option<&str>,
        key: Option<&str>,
        slot: Option<u32>,
        payload: &Value,
        dl: Option<&DeadlineWatch>,
        dl_rx: &mut DlRx,
        cancel_rx: &mut DlRx,
        allow_gzip: &mut bool,
        header_timeout: Option<Duration>,
    ) -> Result<(u16, hyper::body::Incoming)> {
        let (mut stale_retried, mut transient_attempt) = (false, 0usize);
        let mut jitter_seed = 0x9E37_79B9_7F4A_7C15u64
            ^ (self
                .affinity_seq
                .load(Ordering::Relaxed)
                .wrapping_mul(0x517c_c1b7_2722_0a95));
        let slot_key = key.filter(|s| !s.is_empty()).map(|k| match slot {
            Some(s) => format!("{k}#slot{s}"),
            None => k.to_owned(),
        });
        let pool_key = slot_key.as_deref();
        loop {
            let (req, used_gzip) = build_req_inner(
                Method::POST,
                url,
                prov,
                api_key,
                key,
                Some(payload),
                *allow_gzip,
            )?;
            let client = self.client_for_session(pool_key).await;
            let resp = match tokio::select! {
                biased;
                () = wait_watch(cancel_rx) => return Err(EviternError::DeadlineExceeded("cancelled by steering".into())),
                () = wait_watch(dl_rx) => return Err(EviternError::DeadlineExceeded("connect timeout".into())),
                () = async {
                    match header_timeout {
                        Some(d) => tokio::time::sleep(d).await,
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    return Err(EviternError::Runtime(format!(
                        "sse_idle_timeout: TTFT header idle exceeded {}ms",
                        header_timeout.map_or(0, |d| d.as_millis())
                    )));
                }
                r = client.request(req) => r,
            } {
                Ok(r) => r,
                Err(e) => {
                    let es = e.to_string().to_ascii_lowercase();
                    if !stale_retried
                        && (es.contains("closed")
                            || es.contains("incomplete")
                            || es.contains("reset")
                            || es.contains("broken pipe")
                            || es.contains("canceled")
                            || es.contains("sendrequest"))
                    {
                        stale_retried = true;
                        self.evict_session_client(pool_key).await;
                        continue;
                    }
                    if transient_attempt < 3
                        && (es.contains("connect")
                            || es.contains("timed out")
                            || es.contains("dns")
                            || es.contains("eof"))
                    {
                        jitter_seed ^= jitter_seed << 13;
                        jitter_seed ^= jitter_seed >> 7;
                        jitter_seed ^= jitter_seed << 17;
                        let wait_dur = Duration::from_millis(
                            250u64
                                .saturating_mul(1u64 << transient_attempt)
                                .saturating_add(jitter_seed % 150),
                        );
                        transient_attempt += 1;
                        self.evict_session_client(pool_key).await;
                        if let Some(d) = dl
                            && wait_dur > d.remaining()
                        {
                            return Err(EviternError::DeadlineExceeded(
                                "connect retry backoff exceeds deadline".into(),
                            ));
                        }
                        tokio::select! {
                            biased;
                            () = wait_watch(cancel_rx) => return Err(EviternError::DeadlineExceeded("cancelled by steering".into())),
                            () = wait_watch(dl_rx) => return Err(EviternError::DeadlineExceeded("connect retry timeout".into())),
                            () = tokio::time::sleep(wait_dur) => {}
                        }
                        continue;
                    }
                    return Err(EviternError::Runtime(format!("http: {e}")));
                }
            };
            let status = resp.status().as_u16();
            let retry_after_s = resp
                .headers()
                .get(RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.trim().parse::<u64>().ok());
            let body = resp.into_body();
            if (200..300).contains(&status) {
                return Ok((status, body));
            }
            if status == 415 && used_gzip && *allow_gzip {
                *allow_gzip = false;
                continue;
            }
            if matches!(status, 408 | 429 | 500 | 502 | 503 | 504 | 529) && transient_attempt < 3 {
                jitter_seed ^= jitter_seed << 13;
                jitter_seed ^= jitter_seed >> 7;
                jitter_seed ^= jitter_seed << 17;
                let backoff_ms = retry_after_s.map_or_else(
                    || {
                        250u64
                            .saturating_mul(1u64 << transient_attempt)
                            .saturating_add(jitter_seed % 150)
                    },
                    |ra| ra.min(30).saturating_mul(1_000),
                );
                transient_attempt += 1;
                let wait_dur = Duration::from_millis(backoff_ms);
                if let Some(d) = dl
                    && wait_dur > d.remaining()
                {
                    return Err(EviternError::DeadlineExceeded(
                        "retry backoff exceeds deadline".into(),
                    ));
                }
                if !wait_dur.is_zero() {
                    tokio::select! {
                        biased;
                        () = wait_watch(cancel_rx) => return Err(EviternError::DeadlineExceeded("cancelled by steering".into())),
                        () = wait_watch(dl_rx) => return Err(EviternError::DeadlineExceeded("retry backoff timeout".into())),
                        () = tokio::time::sleep(wait_dur) => {}
                    }
                }
                continue;
            }
            let raw = tokio::select! {
                c = Limited::new(body, MAX_ERROR_BODY_BYTES).collect() => c.map(|b| b.to_bytes()).unwrap_or_default(),
                () = wait_watch(cancel_rx) => Bytes::new(),
                () = wait_watch(dl_rx) => Bytes::new(),
                () = tokio::time::sleep(Duration::from_secs(5)) => Bytes::new(),
            };
            let snip: String = String::from_utf8_lossy(&raw).chars().take(600).collect();
            return Err(EviternError::Runtime(format!(
                "HTTP {status} {}: {}",
                self.scrubber.scrub_cow(url),
                self.scrubber.scrub_cow(&snip)
            )));
        }
    }

    pub async fn send(
        &self,
        prov: &ProviderConfig,
        role: &RoleBinding,
        api_key: Option<&str>,
        req: &LlmRequest,
        dl: Option<&DeadlineWatch>,
    ) -> Result<LlmResponse> {
        self.send_steerable(prov, role, api_key, req, dl, StreamHooks::default())
            .await
    }

    async fn save_learned_cap(&self, cap_key: &(String, String), caps: &LearnedWireCaps) {
        let mut m = self.learned_caps.write().await;
        if m.len() >= 128
            && !m.contains_key(cap_key)
            && let Some(k) = m.keys().next().cloned()
        {
            m.remove(&k);
        }
        let mut merged = caps.clone();
        if m.get(cap_key).is_some_and(|ex| ex.wire_rc_verified) {
            (merged.wire_rc_verified, merged.disable_wire_rc) = (true, false);
        }
        m.insert(cap_key.clone(), merged);
    }

    pub async fn send_steerable(
        &self,
        prov: &ProviderConfig,
        role: &RoleBinding,
        api_key: Option<&str>,
        req: &LlmRequest,
        dl: Option<&DeadlineWatch>,
        hooks: StreamHooks,
    ) -> Result<LlmResponse> {
        if dl.is_some_and(DeadlineWatch::is_expired) {
            return Err(EviternError::DeadlineExceeded("expired before send".into()));
        }
        let cap_key = (prov.base_url.clone(), role.model.clone());
        let mut caps = self
            .learned_caps
            .read()
            .await
            .get(&cap_key)
            .cloned()
            .unwrap_or_default();
        let (est_pt, mut hint_pt) = (estimate_request_prompt_tokens(req), None);
        let (mut wire_attempts, mut idle_retries) = (0usize, 0usize);
        let stream_mode = req.stream;
        loop {
            let mut eff = role.clone();
            if let Some(cw) = caps.context_window {
                eff.context_window = Some(eff.context_window.map_or(cw, |c| c.min(cw)));
            }
            if let Some(mo) = caps.max_output_tokens {
                eff.max_output_tokens = Some(eff.max_output_tokens.map_or(mo, |m| m.min(mo)));
            }
            let g = ProviderProtocolGuard::build_with_ctx(
                &eff,
                req.temperature,
                req.top_p,
                MaxOutputResolveCtx {
                    protocol: prov.protocol,
                    request_max_tokens: req.max_tokens,
                    session_sticky_floor: req.session_sticky_floor,
                    est_prompt_tokens: hint_pt.unwrap_or(est_pt),
                    thinking_budget_tokens: None,
                    retry_bump: req.retry_bump,
                },
            )?;
            let (url, payload) = match prov.protocol {
                ProtocolFormat::OpenAiCompatible => {
                    self.build_openai_payload_with_caps(prov, &eff, &g, req, &caps)?
                }
                ProtocolFormat::OpenAiResponses => {
                    self.build_openai_responses_payload(prov, &eff, &g, req)?
                }
                ProtocolFormat::AnthropicCompatible => {
                    self.build_anthropic_payload(prov, &eff, &g, req)?
                }
                ProtocolFormat::Gemini => self.build_gemini_payload(prov, &eff, &g, req)?,
            };
            ProviderProtocolGuard::validate_wire_payload(&eff, &payload)?;
            let rc_count = if prov.protocol == ProtocolFormat::OpenAiCompatible {
                payload_wire_rc_count(&payload)
            } else {
                0
            };
            let tc_epoch = req
                .epoch_id
                .unwrap_or_else(|| self.tool_call_epoch.load(Ordering::Relaxed))
                .max(1);
            let (started, mut dl_rx, mut cancel_rx, mut allow_gzip) = (
                Instant::now(),
                dl.map(DeadlineWatch::subscribe),
                hooks.cancel_rx.clone(),
                !caps.disable_gzip,
            );
            let hdr_tmo = stream_mode.then(|| Duration::from_millis(self.sse_ttft_timeout_ms));
            let res = match self
                .exec_http(
                    &url,
                    prov,
                    api_key,
                    req.prompt_cache_key.as_deref(),
                    req.affinity_slot,
                    &payload,
                    dl,
                    &mut dl_rx,
                    &mut cancel_rx,
                    &mut allow_gzip,
                    hdr_tmo,
                )
                .await
            {
                Ok((status, body)) if !stream_mode => {
                    let raw = collect_body(body, &mut dl_rx, &mut cancel_rx).await?;
                    parse_non_stream(
                        &String::from_utf8_lossy(&raw),
                        prov.protocol,
                        &eff,
                        started.elapsed().as_secs_f64(),
                        status,
                        &self.scrubber,
                        tc_epoch,
                        &self.tool_call_seq,
                    )
                }
                Ok((status, body)) => {
                    stream_response(
                        body,
                        prov.protocol,
                        &eff,
                        started,
                        &mut dl_rx,
                        status,
                        hooks.clone(),
                        &self.scrubber,
                        tc_epoch,
                        &self.tool_call_seq,
                        (self.sse_ttft_timeout_ms, self.sse_chunk_idle_timeout_ms),
                    )
                    .await
                }
                Err(e) => Err(e),
            };
            if !allow_gzip && !caps.disable_gzip {
                caps.disable_gzip = true;
                self.save_learned_cap(&cap_key, &caps).await;
            }
            match res {
                Ok(resp) => {
                    if rc_count > 0 && !caps.disable_wire_rc && !caps.wire_rc_verified {
                        caps.wire_rc_verified = true;
                        self.save_learned_cap(&cap_key, &caps).await;
                    }
                    return Ok(resp);
                }
                Err(EviternError::Runtime(msg))
                    if msg.starts_with("sse_idle_timeout:")
                        && idle_retries < 1
                        && !dl.is_some_and(DeadlineWatch::is_expired)
                        && !hooks.cancel_rx.as_ref().is_some_and(|r| *r.borrow()) =>
                {
                    idle_retries += 1;
                    continue;
                }
                Err(EviternError::Runtime(msg)) if wire_attempts < 2 => {
                    wire_attempts += 1;
                    let mut hint = parse_wire_limit_error(&msg);
                    let rc_verified = caps.wire_rc_verified
                        || self
                            .learned_caps_snapshot(&prov.base_url, &role.model)
                            .is_some_and(|c| c.wire_rc_verified);
                    if rc_verified {
                        hint.disable_wire_rc = false;
                    } else if !hint.disable_wire_rc
                        && !hint.switch_to_max_completion_tokens
                        && !hint.switch_to_max_tokens
                        && rc_count == 1
                        && !caps.disable_wire_rc
                        && is_wire_rc_fallback_http_error(&msg)
                    {
                        hint.disable_wire_rc = true;
                    }
                    if !apply_wire_hint(&mut caps, &mut hint_pt, &hint) {
                        return Err(EviternError::Runtime(msg));
                    }
                    self.save_learned_cap(&cap_key, &caps).await;
                }
                Err(e) => return Err(e),
            }
        }
    }

    pub async fn discover_model_limits(
        &self,
        prov: &ProviderConfig,
        api_key: Option<&str>,
        model_id: &str,
    ) -> Option<(Option<usize>, Option<usize>)> {
        let mut base = prov.base_url.trim_end_matches('/');
        for suf in ["/chat/completions", "/messages"] {
            if let Some(b) = base.strip_suffix(suf) {
                base = b.trim_end_matches('/');
            }
        }
        let v = self
            .get_json_2s(&format!("{base}/models"), prov, api_key)
            .await?;
        let m = v
            .get("data")
            .and_then(Value::as_array)
            .or_else(|| v.as_array())?
            .iter()
            .find(|x| {
                jstr(x, "id") == Some(model_id) || jstr(x, "canonical_id") == Some(model_id)
            })?;
        let pick = |ptrs: &[&str]| {
            ptrs.iter()
                .find_map(|p| m.pointer(p).and_then(Value::as_u64))
                .and_then(|n| usize::try_from(n).ok())
        };
        Some(evitern_core::sanitize_discovered_limits(
            pick(&[
                "/limit/context",
                "/context_length",
                "/max_model_len",
                "/inputTokenLimit",
                "/max_input_tokens",
            ]),
            pick(&[
                "/limit/output",
                "/max_completion_tokens",
                "/top_provider/max_completion_tokens",
                "/outputTokenLimit",
                "/max_output_tokens",
            ]),
        ))
    }

    pub fn build_openai_payload_with_key(
        &self,
        prov: &ProviderConfig,
        role: &RoleBinding,
        g: &ProviderProtocolGuard,
        req: &LlmRequest,
        use_max_completion_tokens: bool,
    ) -> Result<(String, Value)> {
        let caps = LearnedWireCaps {
            use_max_completion_tokens,
            disable_wire_rc: self
                .learned_caps_snapshot(&prov.base_url, &role.model)
                .is_some_and(|c| c.disable_wire_rc),
            ..Default::default()
        };
        self.build_openai_payload_with_caps(prov, role, g, req, &caps)
    }

    pub fn build_openai_payload_with_caps(
        &self,
        prov: &ProviderConfig,
        role: &RoleBinding,
        g: &ProviderProtocolGuard,
        req: &LlmRequest,
        caps: &LearnedWireCaps,
    ) -> Result<(String, Value)> {
        let base = prov.base_url.trim_end_matches('/');
        let url = if base.ends_with("/chat/completions") {
            base.to_owned()
        } else {
            format!("{base}/chat/completions")
        };
        let mut msgs = Vec::with_capacity(req.messages.len());
        for m in &req.messages {
            let content_val: std::borrow::Cow<'_, str> = if m.scrubbed {
                std::borrow::Cow::Borrowed(&m.content)
            } else {
                self.scrubber.scrub_cow(&m.content)
            };
            let mut obj = json!({"role": m.role, "content": content_val});
            if m.role == "assistant"
                && !caps.disable_wire_rc
                && let Some(rc) = m
                    .reasoning
                    .as_ref()
                    .and_then(|rb| rb.wire_plaintext_for(&role.provider, &role.model))
            {
                let rc_val = self.scrubber.scrub_cow(rc);
                if !rc_val.is_empty() {
                    obj["reasoning_content"] = json!(rc_val);
                }
            }
            if m.role == "assistant" && !m.tool_calls.is_empty() {
                let gsig = m
                    .reasoning
                    .as_ref()
                    .filter(|rb| rb.matches_origin(&role.provider, &role.model))
                    .and_then(|rb| rb.thought_signature.as_deref());
                obj["tool_calls"] = Value::Array(
                    m.tool_calls
                        .iter()
                        .enumerate()
                        .map(|(idx, tc)| {
                            let args: std::borrow::Cow<'_, str> = if m.scrubbed {
                                std::borrow::Cow::Borrowed(&tc.arguments)
                            } else {
                                self.scrubber.scrub_cow(&tc.arguments)
                            };
                            let mut item = json!({"id": tc.id, "type": "function", "function": {"name": tc.name, "arguments": args}});
                            if idx == 0
                                && let Some(s) = gsig
                            {
                                item["extra_content"] = json!({"google": {"thought_signature": s}});
                            }
                            item
                        })
                        .collect(),
                );
            }
            if m.role == "tool"
                && let Some(id) = &m.tool_call_id
            {
                obj["tool_call_id"] = json!(id);
            }
            msgs.push(obj);
        }
        let mut b = json!({"model": role.model, "messages": msgs, "stream": req.stream});
        if let Some(mt) = g.max_completion_tokens {
            let k = if caps.use_max_completion_tokens {
                "max_completion_tokens"
            } else {
                "max_tokens"
            };
            b[k] = json!(mt);
        }
        if req.stream {
            b["stream_options"] = json!({"include_usage": true});
        }
        apply_sampling(&mut b, g);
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
            base.to_owned()
        } else {
            format!("{base}/messages")
        };
        let kept = if req.prior_reasoning.is_empty() {
            Vec::new()
        } else {
            filter_reasoning_for_wire(&req.prior_reasoning, &role.provider, &role.model)
        };
        let last_asst = req.messages.iter().rposition(|m| m.role == "assistant");
        let (mut sys, mut conv, mut i): (Vec<Value>, Vec<Value>, usize) =
            (Vec::new(), Vec::with_capacity(req.messages.len()), 0);
        while i < req.messages.len() {
            let m = &req.messages[i];
            let cl: std::borrow::Cow<'_, str> = if m.scrubbed {
                std::borrow::Cow::Borrowed(&m.content)
            } else {
                self.scrubber.scrub_cow(&m.content)
            };
            if m.role == "system" {
                sys.push(json!({"type": "text", "text": cl}));
                i += 1;
            } else if m.role == "tool" {
                let mut tr_blocks = Vec::new();
                while i < req.messages.len() && req.messages[i].role == "tool" {
                    let tm = &req.messages[i];
                    let tcl: std::borrow::Cow<'_, str> = if tm.scrubbed {
                        std::borrow::Cow::Borrowed(&tm.content)
                    } else {
                        self.scrubber.scrub_cow(&tm.content)
                    };
                    tr_blocks.push(json!({"type": "tool_result", "tool_use_id": tm.tool_call_id.as_deref().unwrap_or(""), "content": tcl}));
                    i += 1;
                }
                append_user_blocks(&mut conv, tr_blocks);
            } else if m.role == "assistant" {
                let msg_rb = m.reasoning.as_ref().filter(|rb| {
                    rb.matches_origin(&role.provider, &role.model)
                        && (rb.redacted || rb.opaque_signature.is_some())
                });
                let use_fallback_kept =
                    msg_rb.is_none() && Some(i) == last_asst && !kept.is_empty();
                let has_reasoning = msg_rb.is_some() || use_fallback_kept;
                if !m.tool_calls.is_empty() || has_reasoning {
                    let mut blks: Vec<Value> = Vec::new();
                    let push_rb = |blks: &mut Vec<Value>, rb: &evitern_core::ReasoningBlock| {
                        if rb.redacted {
                            blks.push(json!({
                                "type": "redacted_thinking",
                                "data": rb.opaque_signature.clone().unwrap_or_default()
                            }));
                        } else if let Some(t) = &rb.plaintext {
                            let mut o =
                                json!({"type": "thinking", "thinking": self.scrubber.scrub_cow(t)});
                            if let Some(s) = &rb.opaque_signature {
                                o["signature"] = json!(s);
                            }
                            blks.push(o);
                        }
                    };
                    if let Some(rb) = msg_rb {
                        push_rb(&mut blks, rb);
                    } else if use_fallback_kept {
                        for rb in &kept {
                            push_rb(&mut blks, rb);
                        }
                    }
                    if !cl.is_empty() {
                        blks.push(json!({"type": "text", "text": cl}));
                    }
                    for tc in &m.tool_calls {
                        let args: std::borrow::Cow<'_, str> = if m.scrubbed {
                            std::borrow::Cow::Borrowed(&tc.arguments)
                        } else {
                            self.scrubber.scrub_cow(&tc.arguments)
                        };
                        blks.push(json!({"type": "tool_use", "id": tc.id, "name": tc.name, "input": serde_json::from_str::<Value>(&args).unwrap_or_else(|_| json!({}))}));
                    }
                    conv.push(json!({"role": "assistant", "content": blks}));
                } else {
                    conv.push(json!({"role": "assistant", "content": cl}));
                }
                i += 1;
            } else if m.role == "user"
                && conv.last().is_some_and(|p| jstr(p, "role") == Some("user"))
            {
                if !cl.is_empty() {
                    append_user_blocks(&mut conv, vec![json!({"type": "text", "text": cl})]);
                }
                i += 1;
            } else {
                conv.push(json!({"role": m.role, "content": cl}));
                i += 1;
            }
        }
        if let Some(last_sys) = sys.last_mut()
            && jstr(last_sys, "text").is_some_and(|s| !s.is_empty())
        {
            last_sys["cache_control"] = json!({"type": "ephemeral"});
        }
        let cc = if prov.cache_ttl_1h {
            json!({"type": "ephemeral", "ttl": "1h"})
        } else {
            json!({"type": "ephemeral"})
        };
        if let Some(last_sys) = sys.last_mut() {
            last_sys["cache_control"] = cc.clone();
        }
        // Mark latest tool_result user turn (slot 4) if present
        if let Some(last_tr) = conv.iter_mut().rev().find(|m| {
            jstr(m, "role") == Some("user")
                && m.get("content")
                    .and_then(Value::as_array)
                    .is_some_and(|a| a.iter().any(|b| jstr(b, "type") == Some("tool_result")))
        }) && let Some(arr) = last_tr.get_mut("content").and_then(Value::as_array_mut)
            && let Some(last_blk) = arr.last_mut()
        {
            last_blk["cache_control"] = cc.clone();
        }
        if let Some(pen) = conv.iter_mut().rev().nth(1) {
            if let Some(arr) = pen["content"].as_array_mut() {
                if let Some(last) = arr.iter_mut().rev().find(|b| {
                    !matches!(jstr(b, "type"), Some("thinking" | "redacted_thinking"))
                        && (jstr(b, "type") != Some("text")
                            || jstr(b, "text").is_some_and(|t| !t.is_empty()))
                }) {
                    last["cache_control"] = cc.clone();
                }
            } else if let Some(s) = pen["content"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
            {
                pen["content"] = json!([{"type": "text", "text": s, "cache_control": cc.clone()}]);
            }
        }
        let max_tok = g
            .max_completion_tokens
            .or_else(|| {
                resolve_max_output_tokens(
                    role,
                    MaxOutputResolveCtx {
                        protocol: ProtocolFormat::AnthropicCompatible,
                        request_max_tokens: req.max_tokens,
                        session_sticky_floor: req.session_sticky_floor,
                        est_prompt_tokens: estimate_request_prompt_tokens(req),
                        thinking_budget_tokens: None,
                        retry_bump: req.retry_bump,
                    },
                )
            })
            .unwrap_or(DEFAULT_ANTHROPIC_MIN_OUTPUT_TOKENS);
        let mut b = json!({"model": role.model, "max_tokens": max_tok, "messages": conv, "stream": req.stream});
        if !sys.is_empty() {
            b["system"] = Value::Array(sys);
        }
        apply_sampling(&mut b, g);
        if let Some(tl) = non_empty_tools(&req.tools) {
            let mut tools = tl.as_array().map_or_else(
                || tl.clone(),
                |arr| {
                    Value::Array(
                        arr.iter()
                            .map(|t| {
                                if jstr(t, "type") == Some("function")
                                    && let Some(func) = t.get("function")
                                {
                                    json!({
                                        "name": jstr(func, "name").unwrap_or(""),
                                        "description": jstr(func, "description").unwrap_or(""),
                                        "input_schema": func.get("parameters").cloned().unwrap_or_else(|| json!({"type": "object"}))
                                    })
                                } else {
                                    t.clone()
                                }
                            })
                            .collect(),
                    )
                },
            );
            if let Some(arr) = tools.as_array_mut()
                && let Some(last) = arr.last_mut()
            {
                last["cache_control"] = cc;
            }
            b["tools"] = tools;
        }
        if let Some(eff) = g.reasoning_effort
            && max_tok > 1_024
        {
            let budget = eff
                .default_thinking_budget_tokens()
                .min(max_tok.saturating_sub(256).max(1_024))
                .min(max_tok - 1);
            let mode = if role.model.contains("4-6") || role.model.contains("4.6") {
                evitern_core::AnthropicThinkingMode::Adaptive
            } else {
                evitern_core::AnthropicThinkingMode::Budget
            };
            b["thinking"] = mode.wire_json(budget);
            if let Some(m) = b.as_object_mut() {
                m.remove("temperature");
                m.remove("top_p");
            }
        }
        Ok((url, b))
    }

    /// Builds an OpenAI `/v1/responses` payload with `reasoning.encrypted_content` round-trip
    /// and `prompt_cache_key`.
    pub fn build_openai_responses_payload(
        &self,
        prov: &ProviderConfig,
        role: &RoleBinding,
        g: &ProviderProtocolGuard,
        req: &LlmRequest,
    ) -> Result<(String, Value)> {
        let base = prov.base_url.trim_end_matches('/');
        let url = if base.ends_with("/responses") {
            base.to_owned()
        } else {
            format!("{base}/responses")
        };
        let mut input = Vec::with_capacity(req.messages.len());
        for m in &req.messages {
            let cl = if m.scrubbed {
                std::borrow::Cow::Borrowed(m.content.as_str())
            } else {
                self.scrubber.scrub_cow(&m.content)
            };
            if m.role == "tool" {
                input.push(json!({
                    "type": "function_call_output",
                    "call_id": m.tool_call_id.as_deref().unwrap_or(""),
                    "output": cl,
                }));
            } else if m.role == "assistant" {
                if let Some(rb) = &m.reasoning
                    && rb.matches_origin(&role.provider, &role.model)
                    && let Some(enc) = &rb.encrypted_content
                {
                    input.push(json!({
                        "type": "reasoning",
                        "encrypted_content": enc,
                    }));
                }
                if !cl.is_empty() {
                    input.push(json!({"role": "assistant", "content": cl}));
                }
                for tc in &m.tool_calls {
                    input.push(json!({
                        "type": "function_call",
                        "call_id": tc.id,
                        "name": tc.name,
                        "arguments": tc.arguments,
                    }));
                }
            } else {
                input.push(json!({"role": m.role, "content": cl}));
            }
        }
        let mut b = json!({
            "model": role.model,
            "input": input,
            "stream": req.stream,
            "include": ["reasoning.encrypted_content"],
        });
        if let Some(max_tok) = g.max_completion_tokens {
            b["max_output_tokens"] = json!(max_tok);
        }
        if let Some(eff) = g.reasoning_effort {
            b["reasoning"] = json!({"effort": eff.as_wire_str()});
        }
        if let Some(k) = req.prompt_cache_key.as_deref().filter(|s| !s.is_empty()) {
            b["prompt_cache_key"] = json!(k);
        }
        if let Some(tl) = non_empty_tools(&req.tools) {
            let flat = tl.as_array().map_or_else(
                || tl.clone(),
                |arr| {
                    Value::Array(
                        arr.iter()
                            .map(|t| {
                                if jstr(t, "type") == Some("function")
                                    && let Some(f) = t.get("function")
                                {
                                    json!({
                                        "type": "function",
                                        "name": jstr(f, "name").unwrap_or(""),
                                        "description": jstr(f, "description").unwrap_or(""),
                                        "parameters": f.get("parameters").cloned().unwrap_or_else(|| json!({"type": "object"})),
                                    })
                                } else {
                                    t.clone()
                                }
                            })
                            .collect(),
                    )
                },
            );
            b["tools"] = flat;
        }
        Ok((url, b))
    }

    /// Builds a native Gemini `streamGenerateContent?alt=sse` (or `:generateContent`) payload
    /// with `systemInstruction`, `cachedContent`, and lossless `thoughtSignature` round-trip.
    pub fn build_gemini_payload(
        &self,
        prov: &ProviderConfig,
        role: &RoleBinding,
        g: &ProviderProtocolGuard,
        req: &LlmRequest,
    ) -> Result<(String, Value)> {
        let base = prov.base_url.trim_end_matches('/');
        let action = if req.stream {
            "streamGenerateContent?alt=sse"
        } else {
            "generateContent"
        };
        let url = format!("{base}/models/{}:{action}", role.model);
        let mut sys_parts = Vec::new();
        let mut contents: Vec<Value> = Vec::new();
        let mut call_names: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        let mut i = 0usize;
        while i < req.messages.len() {
            let m = &req.messages[i];
            let cl = if m.scrubbed {
                std::borrow::Cow::Borrowed(m.content.as_str())
            } else {
                self.scrubber.scrub_cow(&m.content)
            };
            if m.role == "system" {
                if !cl.is_empty() {
                    sys_parts.push(json!({"text": cl}));
                }
                i += 1;
            } else if m.role == "tool" {
                let mut parts = Vec::new();
                while i < req.messages.len() && req.messages[i].role == "tool" {
                    let tm = &req.messages[i];
                    let tcl = if tm.scrubbed {
                        std::borrow::Cow::Borrowed(tm.content.as_str())
                    } else {
                        self.scrubber.scrub_cow(&tm.content)
                    };
                    let id = tm.tool_call_id.as_deref().unwrap_or("");
                    let fname = call_names
                        .get(id)
                        .map(String::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("tool");
                    parts.push(json!({
                        "functionResponse": {
                            "name": fname,
                            "response": {"output": tcl},
                        }
                    }));
                    i += 1;
                }
                contents.push(json!({"role": "user", "parts": parts}));
            } else if m.role == "assistant" {
                let mut parts = Vec::new();
                let rb = m
                    .reasoning
                    .as_ref()
                    .filter(|r| r.matches_origin(&role.provider, &role.model));
                let sig = rb.and_then(|r| r.thought_signature.as_deref());
                if let Some(pt) = rb
                    .and_then(|r| r.plaintext.as_deref())
                    .filter(|s| !s.is_empty())
                {
                    let c = if m.scrubbed {
                        std::borrow::Cow::Borrowed(pt)
                    } else {
                        self.scrubber.scrub_cow(pt)
                    };
                    parts.push(json!({"thought": true, "text": c}));
                }
                if !cl.is_empty() {
                    let mut p = json!({"text": cl});
                    if let Some(s) = sig
                        && m.tool_calls.is_empty()
                    {
                        p["thoughtSignature"] = json!(s);
                    }
                    parts.push(p);
                }
                for (idx, tc) in m.tool_calls.iter().enumerate() {
                    if !tc.id.is_empty() {
                        call_names.insert(tc.id.clone(), tc.name.clone());
                    }
                    let ca = if m.scrubbed {
                        std::borrow::Cow::Borrowed(tc.arguments.as_str())
                    } else {
                        self.scrubber.scrub_cow(&tc.arguments)
                    };
                    let args: Value = serde_json::from_str(&ca).unwrap_or_else(|_| json!({}));
                    let mut p = json!({"functionCall": {"name": tc.name, "args": args}});
                    if idx == 0
                        && let Some(s) = sig
                    {
                        p["thoughtSignature"] = json!(s);
                    }
                    parts.push(p);
                }
                if !parts.is_empty() {
                    contents.push(json!({"role": "model", "parts": parts}));
                }
                i += 1;
            } else {
                contents.push(json!({"role": "user", "parts": [{"text": cl}]}));
                i += 1;
            }
        }
        let mut b = json!({"contents": contents});
        if !sys_parts.is_empty() {
            b["systemInstruction"] = json!({"parts": sys_parts});
        }
        if let Some(k) = req
            .prompt_cache_key
            .as_deref()
            .filter(|s| s.starts_with("cachedContents/"))
        {
            b["cachedContent"] = json!(k);
        }
        if let Some(max_tok) = g.max_completion_tokens {
            b["generationConfig"] = json!({"maxOutputTokens": max_tok});
        }
        if let Some(tl) = non_empty_tools(&req.tools)
            && let Some(arr) = tl.as_array()
        {
            let decls: Vec<Value> = arr
                .iter()
                .filter_map(|t| {
                    let f = t.get("function")?;
                    Some(json!({
                        "name": jstr(f, "name").unwrap_or(""),
                        "description": jstr(f, "description").unwrap_or(""),
                        "parameters": f.get("parameters").cloned().unwrap_or_else(|| json!({"type": "object"})),
                    }))
                })
                .collect();
            if !decls.is_empty() {
                b["tools"] = json!([{"functionDeclarations": decls}]);
            }
        }
        Ok((url, b))
    }

    pub async fn fetch_usage_allowance(
        &self,
        prov: &ProviderConfig,
        api_key: Option<&str>,
    ) -> Option<f64> {
        let url = prov
            .usage_endpoint
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        let v = self.get_json_2s(url, prov, api_key).await?;
        [
            "/remaining_usd",
            "/allowance_usd",
            "/balance_usd",
            "/remaining",
            "/balance",
            "/data/limit_remaining",
            "/data/remaining",
            "/credits/remaining",
        ]
        .iter()
        .find_map(|p| v.pointer(p).and_then(Value::as_f64))
        .filter(|x| x.is_finite() && *x >= 0.0)
    }

    #[expect(clippy::too_many_arguments, reason = "explicit keepalive wire args")]
    pub async fn send_kv_keepalive_with_tools(
        &self,
        prov: &ProviderConfig,
        role: &RoleBinding,
        api_key: Option<&str>,
        frozen_messages: Vec<ChatMessage>,
        tools: Option<Value>,
        prompt_cache_key: String,
        dl: Option<&DeadlineWatch>,
    ) -> Result<TurnUsage> {
        let is_anthropic_thinking = prov.protocol == ProtocolFormat::AnthropicCompatible
            && role.effective_reasoning_effort().is_some();
        let mut req = if is_anthropic_thinking {
            LlmRequest::auto(frozen_messages, false)
        } else {
            LlmRequest::simple(frozen_messages, 1, false)
        };
        req.tools = tools;
        req.prompt_cache_key = Some(prompt_cache_key);
        req.affinity_slot = Some(0);
        if is_anthropic_thinking {
            req.temperature = None;
        } else {
            req.temperature = Some(0.0);
        }
        Ok(self.send(prov, role, api_key, &req, dl).await?.usage)
    }

    pub fn learned_caps_snapshot(&self, base_url: &str, model: &str) -> Option<LearnedWireCaps> {
        let map = self.learned_caps.try_read().ok()?;
        map.get(&(base_url.to_owned(), model.to_owned())).cloned()
    }

    pub fn set_tool_call_epoch(&self, epoch: u64) {
        self.tool_call_epoch.store(epoch.max(1), Ordering::Relaxed);
    }

    pub fn tool_call_epoch(&self) -> u64 {
        self.tool_call_epoch.load(Ordering::Relaxed)
    }

    pub fn tool_call_seq(&self) -> u64 {
        self.tool_call_seq.load(Ordering::Relaxed)
    }

    pub fn seed_tool_call_seq(&self, min_seq: u64) {
        self.tool_call_seq.fetch_max(min_seq, Ordering::Relaxed);
    }

    pub fn seed_tool_call_seq_from_messages(&self, epoch: u64, messages: &[ChatMessage]) {
        self.set_tool_call_epoch(epoch);
        let (mut count, mut max_next) = (0u64, 0u64);
        for m in messages {
            count = count.saturating_add(m.tool_calls.len() as u64);
            for id in m
                .tool_calls
                .iter()
                .map(|tc| tc.id.as_str())
                .chain(m.tool_call_id.as_deref())
            {
                if let Some(seq) = parse_tc_id_seq(id) {
                    max_next = max_next.max(seq.saturating_add(1));
                }
            }
        }
        self.seed_tool_call_seq(count.max(max_next));
    }

    pub fn next_tool_call_id(&self, epoch_override: Option<u64>) -> String {
        let ep = epoch_override
            .unwrap_or_else(|| self.tool_call_epoch())
            .max(1);
        format!(
            "tc_{ep}_{}",
            self.tool_call_seq.fetch_add(1, Ordering::Relaxed)
        )
    }

    pub fn assign_fallback_tool_call_ids(
        &self,
        epoch_override: Option<u64>,
        calls: &mut [WireToolCall],
    ) {
        let ep = epoch_override
            .unwrap_or_else(|| self.tool_call_epoch())
            .max(1);
        normalize_fallback_tool_call_ids(ep, &self.tool_call_seq, calls);
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "streaming SSE response parser with per-chunk idle watchdog"
)]
async fn stream_response(
    mut body: hyper::body::Incoming,
    proto: ProtocolFormat,
    role: &RoleBinding,
    started: Instant,
    dl_rx: &mut DlRx,
    status: u16,
    hooks: StreamHooks,
    scrubber: &SecretScrubber,
    tc_epoch: u64,
    tc_seq: &AtomicU64,
    (ttft_ms, chunk_idle_ms): (u64, u64),
) -> Result<LlmResponse> {
    let (mut acc, mut framer, mut cancel_rx, mut cancelled, mut got_first_byte) = (
        SseAcc::default(),
        SseCursorFramer::default(),
        hooks.cancel_rx,
        false,
        false,
    );
    loop {
        if cancel_rx.as_ref().is_some_and(|r| *r.borrow()) {
            cancelled = true;
            break;
        }
        let idle_dur = Duration::from_millis(if got_first_byte {
            chunk_idle_ms
        } else {
            ttft_ms
        });
        let next = tokio::select! {
            biased;
            () = wait_watch(&mut cancel_rx) => { cancelled = true; break; }
            () = wait_watch(dl_rx) => return Err(EviternError::DeadlineExceeded("SSE timeout".into())),
            () = tokio::time::sleep(idle_dur) => {
                let phase = if got_first_byte { "inter-chunk" } else { "TTFT" };
                return Err(EviternError::Runtime(format!(
                    "sse_idle_timeout: {phase} idle exceeded {}ms",
                    idle_dur.as_millis()
                )));
            }
            f = body.frame() => f,
        };
        let Some(frame) = next else { break };
        if let Ok(data) = frame
            .map_err(|e| EviternError::Runtime(format!("sse: {e}")))?
            .into_data()
        {
            if !data.is_empty() {
                got_first_byte = true;
            }
            framer.try_push_chunk(&data, |chunk| {
                handle_sse_chunk(
                    chunk,
                    proto,
                    started,
                    &hooks.on_delta,
                    &hooks.on_reasoning,
                    scrubber,
                    &mut acc,
                );
            })?;
            if let Some(err) = acc.err.take() {
                return Err(EviternError::Runtime(format!("SSE error: {err}")));
            }
            if acc.overflow {
                return Err(EviternError::Runtime("SSE stream exceeded 64 MiB".into()));
            }
        }
    }
    if cancelled {
        acc.fr = Some("cancelled_by_steering".into());
    } else {
        framer.finish(|chunk| {
            handle_sse_chunk(
                chunk,
                proto,
                started,
                &hooks.on_delta,
                &hooks.on_reasoning,
                scrubber,
                &mut acc,
            );
        });
    }
    if let Some(err) = acc.err.take() {
        return Err(EviternError::Runtime(format!("SSE error: {err}")));
    }
    if acc.overflow {
        return Err(EviternError::Runtime("SSE stream exceeded 64 MiB".into()));
    }
    let wall_s = started.elapsed().as_secs_f64();
    let rep_vis = if acc.usage.output_tokens > 0 {
        acc.usage.output_tokens.saturating_sub(acc.rtok)
    } else {
        acc.vis_est
    };
    if rep_vis > 0 && acc.vis_est > 0 {
        rescale_frame_tokens(&mut acc.frames, rep_vis);
    }
    let mut tool_calls: Vec<WireToolCall> = acc
        .tool_calls
        .into_values()
        .map(|mut tc| {
            if tc.arguments.trim().is_empty() {
                tc.arguments = "{}".to_owned();
            }
            tc
        })
        .collect();
    apply_inline_tool_fallback_with_seq(proto, &mut acc.text, &mut tool_calls, tc_epoch, tc_seq);
    normalize_fallback_tool_call_ids(tc_epoch, tc_seq, &mut tool_calls);
    if let Some((t, s)) = acc.active_thinking.take()
        && (!t.is_empty() || s.is_some())
    {
        acc.rblocks.push(((!t.is_empty()).then_some(t), s, false));
    }
    let mut reasoning: Vec<ReasoningBlock> = acc
        .rblocks
        .into_iter()
        .map(|(plaintext, opaque_signature, redacted)| ReasoningBlock {
            provider: role.provider.clone(),
            model: role.model.clone(),
            plaintext,
            opaque_signature,
            encrypted_content: None,
            thought_signature: None,
            redacted,
        })
        .collect();
    if !acc.rtxt.is_empty()
        || acc.sig.is_some()
        || acc.encrypted_content.is_some()
        || acc.thought_signature.is_some()
    {
        let is_redacted = acc.rtxt.is_empty() && acc.encrypted_content.is_some();
        reasoning.push(ReasoningBlock {
            provider: role.provider.clone(),
            model: role.model.clone(),
            plaintext: (!acc.rtxt.is_empty()).then_some(acc.rtxt),
            opaque_signature: acc.sig,
            encrypted_content: acc.encrypted_content,
            thought_signature: acc.thought_signature,
            redacted: is_redacted,
        });
    }
    Ok(finalize_resp(
        acc.text,
        reasoning,
        tool_calls,
        acc.usage,
        compute_throughput(
            acc.ttft.unwrap_or(wall_s * 1_000.0),
            wall_s,
            rep_vis,
            &acc.frames,
        ),
        acc.fr,
        status,
    ))
}

#[expect(
    clippy::too_many_arguments,
    reason = "non-stream response parsing with monotonic tool call sequence"
)]
fn parse_non_stream(
    raw: &str,
    proto: ProtocolFormat,
    role: &RoleBinding,
    wall_s: f64,
    status: u16,
    scrubber: &SecretScrubber,
    tc_epoch: u64,
    tc_seq: &AtomicU64,
) -> Result<LlmResponse> {
    let v: Value = serde_json::from_str(raw)?;
    if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
        return Err(EviternError::Runtime(format!(
            "API error: {}",
            scrubber.scrub_cow(&err.to_string())
        )));
    }
    let (mut text, mut reasoning, mut fr, mut usage, mut rtok, mut tool_calls) = (
        String::new(),
        Vec::new(),
        None,
        TurnUsage::default(),
        0u64,
        Vec::new(),
    );
    if proto == ProtocolFormat::OpenAiResponses {
        fr = jstr(&v, "status").map(Into::into);
        for item in v
            .get("output")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            match jstr(item, "type") {
                Some("reasoning") => {
                    if let Some(enc) = jstr(item, "encrypted_content") {
                        reasoning.push(ReasoningBlock::openai_encrypted(
                            role.provider.clone(),
                            role.model.clone(),
                            enc.to_owned(),
                        ));
                    }
                }
                Some("message") => {
                    for p in item
                        .get("content")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                    {
                        if let Some(t) = jstr(p, "text") {
                            text.push_str(t);
                        }
                    }
                }
                Some("function_call") => {
                    if let Some(name) = jstr(item, "name") {
                        tool_calls.push(WireToolCall {
                            id: jstr(item, "call_id").unwrap_or_default().into(),
                            name: name.into(),
                            arguments: jstr(item, "arguments").unwrap_or("{}").into(),
                        });
                    }
                }
                _ => {}
            }
        }
        if let Some(u) = v.get("usage") {
            usage = TurnUsage {
                prompt_tokens: u["input_tokens"].as_u64().unwrap_or(0),
                cached_tokens: u["input_tokens_details"]["cached_tokens"]
                    .as_u64()
                    .unwrap_or(0),
                output_tokens: u["output_tokens"].as_u64().unwrap_or(0),
            };
        }
    } else if proto == ProtocolFormat::Gemini {
        if let Some(cand) = v.get("candidates").and_then(|c| c.get(0)) {
            fr = jstr(cand, "finishReason").map(Into::into);
            for part in cand
                .pointer("/content/parts")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if let Some(sig) = jstr(part, "thoughtSignature") {
                    reasoning.push(ReasoningBlock::gemini_thought(
                        role.provider.clone(),
                        role.model.clone(),
                        jstr(part, "text").map(str::to_owned),
                        sig.to_owned(),
                    ));
                }
                if let Some(t) = jstr(part, "text")
                    && part.get("thought").and_then(Value::as_bool) != Some(true)
                {
                    text.push_str(t);
                }
                if let Some(fc) = part.get("functionCall")
                    && let Some(name) = jstr(fc, "name")
                {
                    tool_calls.push(WireToolCall {
                        id: String::new(),
                        name: name.into(),
                        arguments: fc.get("args").map_or_else(|| "{}".into(), Value::to_string),
                    });
                }
            }
        }
        if let Some(u) = v.get("usageMetadata") {
            usage = TurnUsage {
                prompt_tokens: u["promptTokenCount"].as_u64().unwrap_or(0),
                cached_tokens: u["cachedContentTokenCount"].as_u64().unwrap_or(0),
                output_tokens: u["candidatesTokenCount"].as_u64().unwrap_or(0),
            };
        }
    } else if proto == ProtocolFormat::OpenAiCompatible {
        if let Some(ch) = v.get("choices").and_then(|c| c.get(0)) {
            fr = jstr(ch, "finish_reason").map(Into::into);
            if let Some(m) = ch.get("message") {
                if let Some(c) = jstr(m, "content") {
                    text = c.into();
                }
                if let Some(rc) = jstr(m, "reasoning_content").or_else(|| jstr(m, "reasoning"))
                    && !rc.is_empty()
                {
                    reasoning.push(ReasoningBlock {
                        provider: role.provider.clone(),
                        model: role.model.clone(),
                        plaintext: Some(rc.into()),
                        opaque_signature: None,
                        encrypted_content: None,
                        thought_signature: None,
                        redacted: false,
                    });
                }
                for tc in m
                    .get("tool_calls")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let Some(f) = tc.get("function") else {
                        continue;
                    };
                    let Some(name) = jstr(f, "name") else {
                        continue;
                    };
                    let arguments = jstr(f, "arguments").map_or_else(
                        || {
                            f.get("arguments")
                                .map_or_else(|| "{}".into(), Value::to_string)
                        },
                        Into::into,
                    );
                    tool_calls.push(WireToolCall {
                        id: jstr(tc, "id").unwrap_or_default().into(),
                        name: name.into(),
                        arguments,
                    });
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
                        reasoning.push(ReasoningBlock {
                            provider: role.provider.clone(),
                            model: role.model.clone(),
                            plaintext: Some(t.into()),
                            opaque_signature: jstr(blk, "signature").map(Into::into),
                            encrypted_content: None,
                            thought_signature: None,
                            redacted: false,
                        });
                    }
                }
                Some("redacted_thinking") => {
                    if let Some(d) = jstr(blk, "data") {
                        reasoning.push(ReasoningBlock {
                            provider: role.provider.clone(),
                            model: role.model.clone(),
                            plaintext: None,
                            opaque_signature: Some(d.into()),
                            encrypted_content: None,
                            thought_signature: None,
                            redacted: true,
                        });
                    }
                }
                Some("tool_use") => {
                    if let Some(name) = jstr(blk, "name") {
                        tool_calls.push(WireToolCall {
                            id: jstr(blk, "id").unwrap_or_default().into(),
                            name: name.into(),
                            arguments: blk
                                .get("input")
                                .map_or_else(|| "{}".into(), Value::to_string),
                        });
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
    apply_inline_tool_fallback_with_seq(proto, &mut text, &mut tool_calls, tc_epoch, tc_seq);
    normalize_fallback_tool_call_ids(tc_epoch, tc_seq, &mut tool_calls);
    Ok(finalize_resp(
        text,
        reasoning,
        tool_calls,
        usage,
        compute_throughput(
            wall_s * 1_000.0,
            wall_s,
            usage.output_tokens.saturating_sub(rtok),
            &[],
        ),
        fr,
        status,
    ))
}

static FALLBACK_TOOL_CALL_SEQ: AtomicU64 = AtomicU64::new(0);
const ASSISTANT_TRANSCRIPT_TAG: &str = "__evitern_assistant_v1";

pub fn encode_assistant_transcript_body(
    content: &str,
    reasoning: Option<&ReasoningBlock>,
) -> String {
    if reasoning.is_none()
        && !(content.starts_with('{') && content.contains(ASSISTANT_TRANSCRIPT_TAG))
    {
        return content.to_owned();
    }
    json!({ ASSISTANT_TRANSCRIPT_TAG: true, "content": content, "reasoning": reasoning })
        .to_string()
}

pub fn decode_assistant_transcript_body(body: &str) -> (String, Option<ReasoningBlock>) {
    if body.starts_with('{')
        && body.contains(ASSISTANT_TRANSCRIPT_TAG)
        && let Ok(v) = serde_json::from_str::<Value>(body)
        && v.get(ASSISTANT_TRANSCRIPT_TAG).and_then(Value::as_bool) == Some(true)
        && let Some(content) = v.get("content").and_then(Value::as_str)
    {
        let rc = v
            .get("reasoning")
            .filter(|r| !r.is_null())
            .and_then(|r| serde_json::from_value::<ReasoningBlock>(r.clone()).ok());
        return (content.to_owned(), rc);
    }
    (body.to_owned(), None)
}

fn parse_tc_id_seq(id: &str) -> Option<u64> {
    id.strip_prefix("tc_")?.split_once('_')?.1.parse().ok()
}

fn payload_wire_rc_count(payload: &Value) -> usize {
    payload["messages"].as_array().map_or(0, |arr| {
        arr.iter()
            .filter(|m| m.get("reasoning_content").and_then(Value::as_str).is_some())
            .count()
    })
}

fn error_mentions_wire_rc_rejection(low: &str) -> bool {
    const REJECT_PATS: &str = "unsupported|not supported|unknown|unrecognized|unexpected|invalid|extra|additional|not permitted|not allowed|disallowed|forbidden|schema|http 400|http 422";
    low.contains("reasoning_content") && REJECT_PATS.split('|').any(|p| low.contains(p))
}

fn is_wire_rc_fallback_http_error(msg: &str) -> bool {
    const FIELD_PATS: &str = "unknown field|unknown parameter|unrecognized|unsupported|not supported|extra inputs are not permitted|extra_forbidden|additional properties|unexpected field|unexpected keyword|invalid field|invalid parameter|not permitted|not allowed";
    if !msg.starts_with("HTTP 400 ") && !msg.starts_with("HTTP 422 ") {
        return false;
    }
    let low = msg.to_ascii_lowercase();
    FIELD_PATS.split('|').any(|p| low.contains(p))
}

fn normalize_fallback_tool_call_ids(epoch: u64, seq: &AtomicU64, calls: &mut [WireToolCall]) {
    let ep = epoch.max(1);
    for tc in calls {
        if tc.id.is_empty() {
            tc.id = format!("tc_{ep}_{}", seq.fetch_add(1, Ordering::Relaxed));
        }
    }
}

fn apply_inline_tool_fallback_with_seq(
    p: ProtocolFormat,
    txt: &mut String,
    out: &mut Vec<WireToolCall>,
    epoch: u64,
    seq: &AtomicU64,
) {
    let _ = p;
    if out.is_empty() && txt.contains('<') {
        let (cleaned, parsed) = parse_inline_tool_calls_with_seq(txt, epoch, seq);
        if !parsed.is_empty() {
            (*txt, *out) = (cleaned, parsed);
        }
    }
}

fn push_json_tc(v: &Value, out: &mut Vec<WireToolCall>) -> usize {
    if let Some(arr) = v.as_array() {
        return arr.iter().map(|x| push_json_tc(x, out)).sum();
    }
    let Some(name) = v.get("name").and_then(Value::as_str) else {
        return 0;
    };
    let args = v
        .get("arguments")
        .or_else(|| v.get("input"))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let arguments = match args {
        Value::String(s) => s,
        other => other.to_string(),
    };
    out.push(WireToolCall {
        id: String::new(),
        name: name.to_owned(),
        arguments,
    });
    1
}

fn parse_tool_call_block(s: &str, out: &mut Vec<WireToolCall>) -> Option<(usize, usize)> {
    let ok = s.get(..10)?.eq_ignore_ascii_case("<tool_call");
    let open = match (ok, s.as_bytes().get(10)?) {
        (true, b'>') => 11,
        (true, c) if c.is_ascii_whitespace() => 11 + s[10..].find('>')?,
        _ => return None,
    };
    let (tail, mut off) = (&s[open..], 0);
    while let Some(rel) = tail[off..].find("</") {
        let p = off + rel;
        let t = tail[p + 2..].trim_start();
        if let Some(h) = t.get(..9)
            && h.eq_ignore_ascii_case("tool_call")
            && let Some(gt) = t[9..].trim_start().strip_prefix('>')
        {
            let j = evitern_core::strip_markdown_fence(&tail[..p]);
            let n = serde_json::from_str::<Value>(j.trim()).map_or(0, |v| push_json_tc(&v, out));
            return Some((n, open + p + tail[p..].len().saturating_sub(gt.len())));
        }
        off = p + 2;
    }
    Some((0, open))
}

/// Parses inline `<tool_call>` fallback blocks out of assistant prose,
/// assigning session-monotonic `tc_{epoch}_{seq}` tool-call IDs.
pub fn parse_inline_tool_calls_with_seq(
    text: &str,
    epoch: u64,
    seq: &AtomicU64,
) -> (String, Vec<WireToolCall>) {
    let b = text.as_bytes();
    if !b.windows(10).any(|w| w.eq_ignore_ascii_case(b"<tool_call")) {
        return (text.to_owned(), Vec::new());
    }
    let push_seg = |acc: &mut String, p: &str| {
        let crlf = acc.ends_with("\r\n") && p.starts_with("\r\n");
        let lf = acc.ends_with('\n') && p.starts_with('\n');
        acc.push_str(&p[if crlf { 2 } else { usize::from(lf) }..]);
    };
    let (mut calls, mut prose, mut seg, mut pos) = (Vec::new(), String::new(), 0, 0);
    while let Some(rel) = text[pos..].find('<') {
        let lt = pos + rel;
        let step = parse_tool_call_block(&text[lt..], &mut calls).map(|(n, e)| (lt + e, n > 0));
        if let Some((end, true)) = step {
            push_seg(&mut prose, &text[seg..lt]);
            (seg, pos) = (end, end);
        } else {
            pos = step.map_or(lt + 1, |(end, _)| end);
        }
    }
    if calls.is_empty() {
        return (text.to_owned(), calls);
    }
    normalize_fallback_tool_call_ids(epoch, seq, &mut calls);
    push_seg(&mut prose, &text[seg..]);
    (prose.trim().to_owned(), calls)
}

/// Parses inline `<tool_call>` fallback blocks out of assistant prose
/// using a process-monotonic fallback counter.
pub fn parse_inline_tool_calls(text: &str) -> (String, Vec<WireToolCall>) {
    parse_inline_tool_calls_with_seq(text, 1, &FALLBACK_TOOL_CALL_SEQ)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_inline_malformed_and_utf8_edge_cases_never_panic() {
        for bad in [
            "",
            "plain prose 🚀 café",
            "<｜DSML｜ calls><｜DSML｜ invoke name=\"read_file\"><｜DSML｜ parameter name=\"path\">pkg/é",
            "<|DSML| calls><|DSML| invoke name=\"\">x</|DSML| invoke></|DSML| calls>",
            "<tool_call>{not valid json</tool_call>",
            "<tool_call>{\"arguments\": {}}</tool_call>",
            "<｜DSML｜ invoke name=\"unclosed_quote>",
            "<｜DSML｜",
            "<tool_call>",
            "</｜DSML｜ calls>",
        ] {
            let (prose, calls) = parse_inline_tool_calls(bad);
            assert!(calls.is_empty(), "unexpected calls for {bad:?}: {calls:?}");
            assert_eq!(prose, bad);
        }
    }

    #[test]
    fn chat_message_reasoning_scrub_wire_continuity_and_cross_model_stripping() -> Result<()> {
        let scrubber = SecretScrubber::new()?;
        let tr = LlmTransport::new()?;
        let prov = ProviderConfig {
            protocol: ProtocolFormat::OpenAiCompatible,
            base_url: "https://example.invalid/v1".into(),
            auth_mode: AuthMode::None,
            ..ProviderConfig::default()
        };
        let role_a = RoleBinding::new("prov_a".into(), "model_a".into(), None);
        let role_b = RoleBinding::new("prov_b".into(), "model_b".into(), None);
        let guard_a = ProviderProtocolGuard::build(&role_a, None, None, 1024, false)?;
        let guard_b = ProviderProtocolGuard::build(&role_b, None, None, 1024, false)?;

        let mut asst = ChatMessage::assistant_tool_calls(
            "",
            vec![WireToolCall {
                id: "tc_1_0".into(),
                name: "codemode".into(),
                arguments: "{}".into(),
            }],
        )
        .with_reasoning(Some(ReasoningBlock {
            provider: "prov_a".into(),
            model: "model_a".into(),
            plaintext: Some("check key sk-ant-api03-1234567890abcdef1234567890".into()),
            opaque_signature: Some("sig-opaque-1234".into()),
            encrypted_content: None,
            thought_signature: None,
            redacted: false,
        }));
        asst.scrub_in_place(&scrubber);
        let pt = asst
            .reasoning
            .as_ref()
            .and_then(|r| r.plaintext.as_deref())
            .unwrap_or("");
        assert!(
            !pt.contains("sk-ant-api03"),
            "secret leaked in reasoning: {pt}"
        );
        assert_eq!(
            asst.reasoning
                .as_ref()
                .and_then(|r| r.opaque_signature.as_deref()),
            Some("sig-opaque-1234")
        );

        let msgs_t1 = vec![ChatMessage::new("user", "u1"), asst.clone()];
        let msgs_t2 = vec![
            ChatMessage::new("user", "u1"),
            asst.clone(),
            ChatMessage::tool_result("tc_1_0", "ok"),
        ];
        let (_, p1) = tr.build_openai_payload_with_key(
            &prov,
            &role_a,
            &guard_a,
            &LlmRequest::auto(msgs_t1, false),
            false,
        )?;
        let (_, p2) = tr.build_openai_payload_with_key(
            &prov,
            &role_a,
            &guard_a,
            &LlmRequest::auto(msgs_t2.clone(), false),
            false,
        )?;
        assert_eq!(p1["messages"][1]["reasoning_content"], json!(pt));
        assert_eq!(
            serde_json::to_vec(&p1["messages"].as_array().map(|a| &a[0..2]))?,
            serde_json::to_vec(&p2["messages"].as_array().map(|a| &a[0..2]))?
        );

        let (_, p_cross) = tr.build_openai_payload_with_key(
            &prov,
            &role_b,
            &guard_b,
            &LlmRequest::auto(msgs_t2.clone(), false),
            false,
        )?;
        assert!(p_cross["messages"][1].get("reasoning_content").is_none());

        let disabled = LearnedWireCaps {
            disable_wire_rc: true,
            ..Default::default()
        };
        let (_, p_dis) = tr.build_openai_payload_with_caps(
            &prov,
            &role_a,
            &guard_a,
            &LlmRequest::auto(msgs_t2.clone(), false),
            &disabled,
        )?;
        assert!(p_dis["messages"][1].get("reasoning_content").is_none());

        let anth_prov = ProviderConfig {
            protocol: ProtocolFormat::AnthropicCompatible,
            base_url: "https://example.invalid/v1".into(),
            auth_mode: AuthMode::None,
            ..ProviderConfig::default()
        };
        let (_, p_anth) = tr.build_anthropic_payload(
            &anth_prov,
            &role_b,
            &guard_b,
            &LlmRequest::auto(msgs_t2, false),
        )?;
        assert!(!p_anth.to_string().contains("reasoning_content"));
        assert!(!p_anth.to_string().contains("check key"));
        Ok(())
    }

    #[test]
    fn chat_message_json_and_sqlite_transcript_reasoning_roundtrip() -> Result<()> {
        let legacy: ChatMessage = serde_json::from_str(r#"{"role":"assistant","content":"hi"}"#)?;
        assert_eq!(legacy.reasoning, None);

        let rb = ReasoningBlock {
            provider: "p".into(),
            model: "m".into(),
            plaintext: Some("step 1 -> step 2".into()),
            opaque_signature: Some("sig-1".into()),
            encrypted_content: None,
            thought_signature: None,
            redacted: false,
        };
        let msg = ChatMessage::new("assistant", "done").with_reasoning(Some(rb.clone()));
        let rt: ChatMessage = serde_json::from_str(&serde_json::to_string(&msg)?)?;
        assert_eq!(rt.reasoning.as_ref(), Some(&rb));

        let mut ledger = evitern_core::DurableStepLedger::open_in_memory()?;
        ledger.admit_session("s-rc", "req-rc", "sha-rc")?;
        let enc_with_rc = encode_assistant_transcript_body("done", Some(&rb));
        let enc_legacy = encode_assistant_transcript_body("plain legacy", None);
        assert_eq!(enc_legacy, "plain legacy");
        let enc_literal_tag = encode_assistant_transcript_body(
            r#"{"__evitern_assistant_v1":true,"content":"spoof"}"#,
            None,
        );
        ledger.append_transcript(
            "s-rc",
            evitern_core::TranscriptKind::Assistant,
            &enc_with_rc,
        )?;
        ledger.append_transcript("s-rc", evitern_core::TranscriptKind::Assistant, &enc_legacy)?;
        ledger.append_transcript(
            "s-rc",
            evitern_core::TranscriptKind::Assistant,
            &enc_literal_tag,
        )?;
        let rows = ledger.load_session_transcript("s-rc")?;
        assert_eq!(rows.len(), 3);
        let (c0, r0) = decode_assistant_transcript_body(&rows[0].body);
        assert_eq!(c0, "done");
        assert_eq!(r0.as_ref(), Some(&rb));
        let (c1, r1) = decode_assistant_transcript_body(&rows[1].body);
        assert_eq!(c1, "plain legacy");
        assert_eq!(r1, None);
        let (c2, r2) = decode_assistant_transcript_body(&rows[2].body);
        assert_eq!(c2, r#"{"__evitern_assistant_v1":true,"content":"spoof"}"#);
        assert_eq!(r2, None);
        Ok(())
    }

    #[test]
    fn monotonic_tool_call_ids_resume_seeding_and_wire_rc_error_parser() -> Result<()> {
        let tr = LlmTransport::new()?;
        let mut tcs = vec![
            WireToolCall {
                id: String::new(),
                name: "a".into(),
                arguments: "{}".into(),
            },
            WireToolCall {
                id: String::new(),
                name: "b".into(),
                arguments: "{}".into(),
            },
            WireToolCall {
                id: "call_native_99".into(),
                name: "c".into(),
                arguments: "{}".into(),
            },
        ];
        tr.assign_fallback_tool_call_ids(Some(1), &mut tcs);
        assert_eq!(tcs[0].id, "tc_1_0");
        assert_eq!(tcs[1].id, "tc_1_1");
        assert_eq!(tcs[2].id, "call_native_99");

        let resumed = LlmTransport::new()?;
        let transcript_msgs = vec![ChatMessage::assistant_tool_calls(
            "",
            vec![
                WireToolCall {
                    id: "tc_1_0".into(),
                    name: "a".into(),
                    arguments: "{}".into(),
                },
                WireToolCall {
                    id: "tc_1_4".into(),
                    name: "b".into(),
                    arguments: "{}".into(),
                },
            ],
        )];
        resumed.seed_tool_call_seq_from_messages(2, &transcript_msgs);
        assert_eq!(resumed.next_tool_call_id(None), "tc_2_5");
        assert_eq!(resumed.next_tool_call_id(None), "tc_2_6");

        let h1 = parse_wire_limit_error(
            r#"HTTP 400 https://x/v1/chat/completions: {"error":{"message":"Unknown parameter: 'messages[1].reasoning_content'"}}"#,
        );
        assert!(h1.disable_wire_rc);
        let h2 = parse_wire_limit_error(
            r#"HTTP 400 https://x/v1/chat/completions: {"error":{"message":"model not found"}}"#,
        );
        assert!(!h2.disable_wire_rc);
        assert!(!is_wire_rc_fallback_http_error(
            r#"HTTP 400 https://x/v1/chat/completions: {"error":{"message":"model not found"}}"#
        ));
        assert!(is_wire_rc_fallback_http_error(
            r#"HTTP 400 https://x/v1/chat/completions: {"error":{"message":"Extra inputs are not permitted"}}"#
        ));
        Ok(())
    }

    #[tokio::test]
    async fn sse_idle_watchdog_retries_stalled_stream_on_same_slot_and_effort() -> Result<()> {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let attempts = Arc::new(AtomicU64::new(0));
        let seen = Arc::new(tokio::sync::Mutex::new(Vec::<Value>::new()));
        let (att_s, seen_s) = (Arc::clone(&attempts), Arc::clone(&seen));
        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let (a, sc) = (Arc::clone(&att_s), Arc::clone(&seen_s));
                tokio::spawn(async move {
                    let mut raw = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let (mut hdr_end, mut want) = (None, 0usize);
                    while let Ok(n) = sock.read(&mut tmp).await {
                        if n == 0 {
                            break;
                        }
                        raw.extend_from_slice(&tmp[..n]);
                        if hdr_end.is_none()
                            && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                        {
                            let h = String::from_utf8_lossy(&raw[..pos]).to_ascii_lowercase();
                            want = h
                                .lines()
                                .find_map(|l| l.strip_prefix("content-length:"))
                                .and_then(|v| v.trim().parse().ok())
                                .unwrap_or(0);
                            hdr_end = Some(pos + 4);
                        }
                        if let Some(he) = hdr_end
                            && raw.len() >= he + want
                        {
                            break;
                        }
                    }
                    if let Some(he) = hdr_end
                        && let Ok(v) = serde_json::from_slice::<Value>(&raw[he..])
                    {
                        sc.lock().await.push(v);
                    }
                    let n = a.fetch_add(1, Ordering::Relaxed);
                    let hdr = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    if n == 0 {
                        let c1 = "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"part\"}}]}\n\n";
                        let chunk = format!("{:x}\r\n{c1}\r\n", c1.len());
                        let _ = sock.write_all(chunk.as_bytes()).await;
                        let _ = sock.flush().await;
                        tokio::time::sleep(Duration::from_secs(5)).await;
                    } else {
                        let body = "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"recovered\"}}]}\n\ndata: {\"choices\":[{\"finish_reason\":\"stop\",\"delta\":{}}],\"usage\":{\"prompt_tokens\":32,\"completion_tokens\":4}}\n\ndata: [DONE]\n\n";
                        let chunk = format!("{:x}\r\n{body}\r\n0\r\n\r\n", body.len());
                        let _ = sock.write_all(chunk.as_bytes()).await;
                    }
                });
            }
        });
        let prov = ProviderConfig {
            base_url: format!("http://{addr}/v1"),
            auth_mode: AuthMode::None,
            ..ProviderConfig::default()
        };
        let mut role = RoleBinding::new("local".into(), "test-model".into(), None);
        role.effort = Some(evitern_core::ReasoningEffort::Medium);
        assert_eq!(DEFAULT_SSE_TTFT_TIMEOUT_MS, 90_000);
        assert_eq!(DEFAULT_SSE_CHUNK_IDLE_TIMEOUT_MS, 45_000);
        let tr = LlmTransport::new()?.with_sse_idle_timeouts(120, 100);
        let mut req = LlmRequest::auto(vec![ChatMessage::new("user", "hello")], true);
        req.prompt_cache_key = Some("sticky-k".into());
        req.affinity_slot = Some(2);
        let t0 = Instant::now();
        let resp = tr
            .send_steerable(&prov, &role, None, &req, None, StreamHooks::default())
            .await?;
        assert_eq!(resp.text, "recovered");
        assert!(t0.elapsed() < Duration::from_secs(2));
        assert_eq!(attempts.load(Ordering::Relaxed), 2);
        let logged = seen.lock().await;
        assert_eq!(logged.len(), 2);
        assert_eq!(logged[0]["prompt_cache_key"], "sticky-k");
        assert_eq!(logged[1]["prompt_cache_key"], "sticky-k");
        assert_eq!(logged[0]["reasoning_effort"], "medium");
        assert_eq!(logged[1]["reasoning_effort"], "medium");
        assert!(
            tr.affinity_pool_keys()
                .await
                .contains(&"sticky-k#slot2".to_owned())
        );
        srv.abort();
        Ok(())
    }

    #[tokio::test]
    async fn prewarm_session_throttles_per_base_url_across_clones() -> Result<()> {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let spawn_head_srv = || async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let addr = listener.local_addr()?;
            let hits = Arc::new(AtomicU64::new(0));
            let hs = Arc::clone(&hits);
            let task = tokio::spawn(async move {
                loop {
                    let Ok((mut sock, _)) = listener.accept().await else {
                        break;
                    };
                    let hc = Arc::clone(&hs);
                    tokio::spawn(async move {
                        let mut buf = [0u8; 1024];
                        let _ = sock.read(&mut buf).await;
                        hc.fetch_add(1, Ordering::Relaxed);
                        let _ = sock
                            .write_all(
                                b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            )
                            .await;
                    });
                }
            });
            Ok::<_, EviternError>((addr, hits, task))
        };
        let (addr1, hits1, srv1) = spawn_head_srv().await?;
        let (addr2, hits2, srv2) = spawn_head_srv().await?;
        let p1 = ProviderConfig {
            base_url: format!("http://{addr1}/v1/"),
            auth_mode: AuthMode::None,
            ..ProviderConfig::default()
        };
        let p1_no_slash = ProviderConfig {
            base_url: format!("http://{addr1}/v1"),
            auth_mode: AuthMode::None,
            ..ProviderConfig::default()
        };
        let p2 = ProviderConfig {
            base_url: format!("http://{addr2}/v1"),
            auth_mode: AuthMode::None,
            ..ProviderConfig::default()
        };
        let tr = LlmTransport::new()?;
        let tr_clone = tr.clone();
        tr.prewarm_session(&p1, Some("sess-a")).await;
        tr.prewarm_session(&p1, Some("sess-b")).await;
        tr_clone.prewarm_session(&p1_no_slash, Some("sess-c")).await;
        tr_clone.prewarm_session(&p2, Some("sess-a")).await;
        assert_eq!(hits1.load(Ordering::Relaxed), 1);
        assert_eq!(hits2.load(Ordering::Relaxed), 1);
        srv1.abort();
        srv2.abort();
        Ok(())
    }

    #[test]
    fn anthropic_multiturn_preserves_all_prior_thinking_blocks_and_keepalive_matches_thinking()
    -> Result<()> {
        let tr = LlmTransport::new()?;
        let prov = ProviderConfig {
            protocol: ProtocolFormat::AnthropicCompatible,
            base_url: "https://api.anthropic.com/v1".into(),
            auth_mode: AuthMode::ApiKey,
            ..ProviderConfig::default()
        };
        let mut role = RoleBinding::new("anthropic".into(), "claude-sonnet-4".into(), None);
        role.effort = Some(evitern_core::ReasoningEffort::Medium);
        let guard = evitern_core::ProviderProtocolGuard::build(&role, None, None, 4_096, false)?;

        let mut a1 = ChatMessage::new("assistant", "step 1");
        a1.reasoning = Some(evitern_core::ReasoningBlock {
            provider: "anthropic".into(),
            model: "claude-sonnet-4".into(),
            plaintext: Some("thought turn 1".into()),
            opaque_signature: Some("sig_turn_1".into()),
            encrypted_content: None,
            thought_signature: None,
            redacted: false,
        });
        let mut a2 = ChatMessage::new("assistant", "step 2");
        a2.reasoning = Some(evitern_core::ReasoningBlock {
            provider: "anthropic".into(),
            model: "claude-sonnet-4".into(),
            plaintext: Some("thought turn 2".into()),
            opaque_signature: Some("sig_turn_2".into()),
            encrypted_content: None,
            thought_signature: None,
            redacted: false,
        });
        let msgs = vec![
            ChatMessage::new("user", "task"),
            a1,
            ChatMessage::new("user", "continue"),
            a2,
            ChatMessage::new("user", "finish"),
        ];
        let req = LlmRequest::auto(msgs.clone(), false);
        let (_, payload) = tr.build_anthropic_payload(&prov, &role, &guard, &req)?;
        let raw = payload.to_string();
        assert!(
            raw.contains("sig_turn_1") && raw.contains("thought turn 1"),
            "prior assistant turn 1 thinking block was stripped: {raw}"
        );
        assert!(
            raw.contains("sig_turn_2") && raw.contains("thought turn 2"),
            "prior assistant turn 2 thinking block was stripped: {raw}"
        );
        assert!(
            payload.get("thinking").is_some(),
            "keepalive/auto request with reasoning effort must emit thinking block"
        );
        assert!(
            payload.get("temperature").is_none(),
            "anthropic thinking payload must omit temperature"
        );
        Ok(())
    }

    #[test]
    fn wave2_tri_provider_anthropic_1h_adaptive_openai_responses_and_gemini_roundtrip() -> Result<()>
    {
        let tr = LlmTransport::new()?;
        let seq = AtomicU64::new(0);
        let sc = SecretScrubber::new()?;

        // 1. Anthropic 4-slot cache_control + ttl:"1h" + adaptive thinking
        let anth_prov = ProviderConfig {
            protocol: ProtocolFormat::AnthropicCompatible,
            base_url: "https://api.anthropic.com/v1".into(),
            cache_ttl_1h: true,
            ..ProviderConfig::default()
        };
        let mut anth_role = RoleBinding::new("anth".into(), "claude-4-6-test".into(), None);
        anth_role.effort = Some(evitern_core::ReasoningEffort::High);
        let anth_g =
            evitern_core::ProviderProtocolGuard::build(&anth_role, None, None, 8_192, false)?;
        let mut req = LlmRequest::auto(
            vec![
                ChatMessage::new("system", "sys"),
                ChatMessage::new("user", "u1"),
                ChatMessage::new("tool", "t1"),
                ChatMessage::new("user", "u2"),
            ],
            false,
        );
        req.tools =
            Some(json!([{"type": "function", "function": {"name": "glob", "parameters": {}}}]));
        let (_, anth_body) = tr.build_anthropic_payload(&anth_prov, &anth_role, &anth_g, &req)?;
        assert_eq!(anth_body["thinking"]["type"], "adaptive");
        assert_eq!(anth_body["system"][0]["cache_control"]["ttl"], "1h");
        assert_eq!(anth_body["tools"][0]["cache_control"]["ttl"], "1h");

        // 2. OpenAI /v1/responses encrypted_content round-trip
        let oai_prov = ProviderConfig {
            protocol: ProtocolFormat::OpenAiResponses,
            base_url: "https://api.openai.com/v1".into(),
            ..ProviderConfig::default()
        };
        let oai_role = RoleBinding::new("oai".into(), "oai-resp-model".into(), None);
        let oai_g =
            evitern_core::ProviderProtocolGuard::build(&oai_role, None, None, 4_096, false)?;
        let raw_resp = json!({
            "status": "completed",
            "output": [
                {"type": "reasoning", "encrypted_content": "enc_blob_123"},
                {"type": "message", "content": [{"type": "output_text", "text": "hello"}]}
            ],
            "usage": {"input_tokens": 100, "output_tokens": 20, "input_tokens_details": {"cached_tokens": 80}}
        })
        .to_string();
        let parsed_oai = parse_non_stream(
            &raw_resp,
            ProtocolFormat::OpenAiResponses,
            &oai_role,
            0.1,
            200,
            &sc,
            1,
            &seq,
        )?;
        assert_eq!(parsed_oai.text, "hello");
        assert_eq!(parsed_oai.usage.cached_tokens, 80);
        let mut m_asst = ChatMessage::new("assistant", parsed_oai.text);
        m_asst.reasoning = parsed_oai.reasoning.first().cloned();
        let mut req2 = LlmRequest::auto(vec![ChatMessage::new("user", "hi"), m_asst], false);
        req2.prompt_cache_key = Some("k1".into());
        let (oai_url, oai_body) =
            tr.build_openai_responses_payload(&oai_prov, &oai_role, &oai_g, &req2)?;
        assert!(oai_url.ends_with("/responses"));
        assert!(oai_body.to_string().contains("enc_blob_123"));
        assert_eq!(oai_body["prompt_cache_key"], "k1");

        // 3. Native Gemini streamGenerateContent + cachedContents + thoughtSignature round-trip
        let gem_prov = ProviderConfig {
            protocol: ProtocolFormat::Gemini,
            base_url: "https://generativelanguage.googleapis.com/v1beta".into(),
            ..ProviderConfig::default()
        };
        let gem_role = RoleBinding::new("gem".into(), "gem-test-model".into(), None);
        let gem_g =
            evitern_core::ProviderProtocolGuard::build(&gem_role, None, None, 4_096, false)?;
        let raw_gem = json!({
            "candidates": [{
                "finishReason": "STOP",
                "content": {"parts": [{"text": "done", "thoughtSignature": "gem_sig_xyz"}]}
            }],
            "usageMetadata": {"promptTokenCount": 50, "cachedContentTokenCount": 40, "candidatesTokenCount": 10}
        })
        .to_string();
        let parsed_gem = parse_non_stream(
            &raw_gem,
            ProtocolFormat::Gemini,
            &gem_role,
            0.1,
            200,
            &sc,
            1,
            &seq,
        )?;
        assert_eq!(parsed_gem.text, "done");
        assert_eq!(parsed_gem.usage.cached_tokens, 40);
        let mut g_asst = ChatMessage::new("assistant", parsed_gem.text);
        g_asst.reasoning = parsed_gem.reasoning.first().cloned();
        let mut greq = LlmRequest::auto(
            vec![
                ChatMessage::new("system", "sys"),
                ChatMessage::new("user", "u"),
                g_asst,
            ],
            true,
        );
        greq.prompt_cache_key = Some("cachedContents/abc".into());
        let (gem_url, gem_body) = tr.build_gemini_payload(&gem_prov, &gem_role, &gem_g, &greq)?;
        assert!(gem_url.contains(":streamGenerateContent?alt=sse"));
        assert_eq!(gem_body["cachedContent"], "cachedContents/abc");
        assert!(gem_body.to_string().contains("gem_sig_xyz"));

        // 4. INV-07 exact cumulative token scaling conservation
        let mut frames = vec![(0.1, 3u64), (0.2, 5), (0.3, 7)];
        rescale_frame_tokens(&mut frames, 100);
        assert_eq!(frames.iter().map(|(_, t)| *t).sum::<u64>(), 100);
        Ok(())
    }

    #[tokio::test]
    async fn wave2_streaming_sse_openai_responses_and_gemini_roundtrip() -> Result<()> {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let tr = LlmTransport::new()?;

        // 1. OpenAI /v1/responses streaming SSE -> primary_reasoning -> Turn 2 payload
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let srv = tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await;
                let sse = concat!(
                    "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hi \"}\n\n",
                    "data: {\"type\":\"response.output_text.delta\",\"delta\":\"there\"}\n\n",
                    "data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"reasoning\",\"encrypted_content\":\"enc_stream_99\"}}\n\n",
                    "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":40,\"output_tokens\":10,\"input_tokens_details\":{\"cached_tokens\":30}}}}\n\n",
                    "data: [DONE]\n\n"
                );
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                    sse.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });
        let prov = ProviderConfig {
            protocol: ProtocolFormat::OpenAiResponses,
            base_url: format!("http://{addr}/v1"),
            auth_mode: AuthMode::None,
            ..ProviderConfig::default()
        };
        let role = RoleBinding::new("oai".into(), "oai-stream-model".into(), None);
        let req = LlmRequest::auto(vec![ChatMessage::new("user", "ping")], true);
        let r = tr
            .send_steerable(&prov, &role, None, &req, None, StreamHooks::default())
            .await?;
        srv.await.ok();
        assert_eq!(r.text, "hi there");
        assert_eq!(r.usage.cached_tokens, 30);
        let prim = r.primary_reasoning(&role.provider, &role.model);
        assert_eq!(
            prim.as_ref().and_then(|b| b.encrypted_content.as_deref()),
            Some("enc_stream_99")
        );
        let mut a1 = ChatMessage::new("assistant", r.text);
        a1.reasoning = prim;
        let g = evitern_core::ProviderProtocolGuard::build(&role, None, None, 4_096, false)?;
        let mut req2 = LlmRequest::auto(vec![ChatMessage::new("user", "ping"), a1], true);
        req2.tools =
            Some(json!([{"type": "function", "function": {"name": "glob", "parameters": {}}}]));
        let (_, body2) = tr.build_openai_responses_payload(&prov, &role, &g, &req2)?;
        assert!(body2.to_string().contains("enc_stream_99"));
        assert_eq!(body2["tools"][0]["name"], "glob");

        // 2. Native Gemini streaming SSE -> primary_reasoning -> Turn 2 payload (with tool_call_id -> name + coalescing)
        let listener2 = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr2 = listener2.local_addr()?;
        let srv2 = tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener2.accept().await {
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await;
                let sse = concat!(
                    "data: {\"candidates\":[{\"content\":{\"parts\":[{\"thought\":true,\"text\":\"plan\"},{\"text\":\"ok\",\"thoughtSignature\":\"gem_stream_sig\"}]}}]}\n\n",
                    "data: {\"candidates\":[{\"finishReason\":\"STOP\",\"content\":{\"parts\":[]}}],\"usageMetadata\":{\"promptTokenCount\":20,\"cachedContentTokenCount\":15,\"candidatesTokenCount\":5}}\n\n"
                );
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                    sse.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });
        let gprov = ProviderConfig {
            protocol: ProtocolFormat::Gemini,
            base_url: format!("http://{addr2}/v1beta"),
            auth_mode: AuthMode::None,
            ..ProviderConfig::default()
        };
        let grole = RoleBinding::new("gem".into(), "gem-stream-model".into(), None);
        let greq = LlmRequest::auto(vec![ChatMessage::new("user", "ping")], true);
        let gr = tr
            .send_steerable(&gprov, &grole, None, &greq, None, StreamHooks::default())
            .await?;
        srv2.await.ok();
        assert_eq!(gr.text, "ok");
        assert_eq!(gr.usage.cached_tokens, 15);
        let gprim = gr.primary_reasoning(&grole.provider, &grole.model);
        assert_eq!(
            gprim.as_ref().and_then(|b| b.thought_signature.as_deref()),
            Some("gem_stream_sig")
        );
        let mut ga1 = ChatMessage::new("assistant", "");
        ga1.reasoning = gprim;
        ga1.tool_calls = vec![WireToolCall {
            id: "tc_1_0".into(),
            name: "read_files".into(),
            arguments: r#"{"path":"a.rs"}"#.into(),
        }];
        let mut gt1 = ChatMessage::new("tool", "contents");
        gt1.tool_call_id = Some("tc_1_0".into());
        let gg = evitern_core::ProviderProtocolGuard::build(&grole, None, None, 4_096, false)?;
        let greq2 = LlmRequest::auto(vec![ChatMessage::new("user", "ping"), ga1, gt1], true);
        let (_, gbody2) = tr.build_gemini_payload(&gprov, &grole, &gg, &greq2)?;
        assert!(gbody2.to_string().contains("gem_stream_sig"));
        assert_eq!(
            gbody2["contents"][2]["parts"][0]["functionResponse"]["name"],
            "read_files"
        );
        Ok(())
    }

    #[test]
    fn wave2_chat_completions_nested_tools_vs_responses_flat_and_thought_signature() -> Result<()> {
        let tr = LlmTransport::new()?;
        let tools = Some(
            json!([{"type": "function", "function": {"name": "glob", "description": "list", "parameters": {"type": "object"}}}]),
        );
        let role = RoleBinding::new("oai".into(), "test-model".into(), None);
        let g = evitern_core::ProviderProtocolGuard::build(&role, None, None, 4_096, false)?;

        let mut asst = ChatMessage::new("assistant", "");
        asst.reasoning = Some(ReasoningBlock::gemini_thought(
            role.provider.clone(),
            role.model.clone(),
            None,
            "google_compat_sig_42".into(),
        ));
        asst.tool_calls = vec![WireToolCall {
            id: "tc_1".into(),
            name: "glob".into(),
            arguments: "{}".into(),
        }];
        let mut req = LlmRequest::auto(vec![ChatMessage::new("user", "u"), asst], false);
        req.tools = tools;

        let chat_prov = ProviderConfig {
            protocol: ProtocolFormat::OpenAiCompatible,
            base_url: "https://api.example.com/v1".into(),
            ..ProviderConfig::default()
        };
        let (_, chat_body) =
            tr.build_openai_payload_with_key(&chat_prov, &role, &g, &req, false)?;
        assert_eq!(chat_body["tools"][0]["function"]["name"], "glob");
        assert!(chat_body["tools"][0].get("name").is_none());
        assert_eq!(
            chat_body["messages"][1]["tool_calls"][0]["extra_content"]["google"]["thought_signature"],
            "google_compat_sig_42"
        );

        let resp_prov = ProviderConfig {
            protocol: ProtocolFormat::OpenAiResponses,
            base_url: "https://api.example.com/v1".into(),
            ..ProviderConfig::default()
        };
        let (_, resp_body) = tr.build_openai_responses_payload(&resp_prov, &role, &g, &req)?;
        assert_eq!(resp_body["tools"][0]["name"], "glob");
        assert!(resp_body["tools"][0].get("function").is_none());
        Ok(())
    }
}
