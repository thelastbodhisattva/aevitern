use crate::error::{EviternError, Result};
use crate::hex_lower;
use crate::kv_cache::canonical_json_string;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const MCP_DEFER_TOOL_THRESHOLD: usize = 64;
pub const MCP_DEFER_TOKEN_CAP: usize = 27_500;
pub const MCP_DEFER_WINDOW_RATIO: f64 = 0.15;
const STACK_DOCS: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpToolDef {
    pub server: String,
    pub name: String,
    pub description: String,
    pub input_schema: serde_json::Value,
    pub ts_signature: String,
    pub est_schema_tokens: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSearchHit {
    pub server: String,
    pub name: String,
    pub ts_signature: String,
    pub score: f64,
    pub description: String,
    pub input_schema: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrailingNotice {
    pub kind: String,
    pub message: String,
}

pub fn sanitize_wire_tool_name(server: &str, name: &str) -> String {
    let mut out = String::with_capacity(server.len() + name.len() + 2);
    let push_clean = |buf: &mut String, s: &str| {
        for b in s.bytes() {
            buf.push(if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-') {
                b as char
            } else {
                '_'
            });
        }
    };
    push_clean(&mut out, server);
    out.push_str("__");
    push_clean(&mut out, name);
    if out.is_empty() {
        return "tool".into();
    }
    if out.len() <= 64 {
        return out;
    }
    let hash = hex_lower(&blake3::hash(format!("{server}:{name}").as_bytes()).as_bytes()[..4]);
    format!("{}_{}", &out[..55], hash)
}

#[derive(Debug, Clone)]
pub struct McpRegistry {
    context_window_tokens: usize,
    epoch_id: u64,
    tools: BTreeMap<(String, String), McpToolDef>,
    frozen_tools_json: String,
    frozen_tools_sha256: String,
    pending_notices: Vec<TrailingNotice>,
    docs: Vec<McpToolDef>,
    posting_data: Vec<(u32, f32)>,
    term_table: Vec<(u64, u32, u32)>,
}

impl McpRegistry {
    pub fn new(context_window_tokens: usize) -> Result<Self> {
        let mut r = Self {
            context_window_tokens,
            epoch_id: 1,
            tools: BTreeMap::new(),
            frozen_tools_json: "[]".into(),
            frozen_tools_sha256: String::new(),
            pending_notices: Vec::new(),
            docs: Vec::new(),
            posting_data: Vec::new(),
            term_table: Vec::new(),
        };
        r.rebuild_frozen_prefix()?;
        Ok(r)
    }

    pub fn should_defer(&self) -> bool {
        let tok = self
            .tools
            .values()
            .fold(0usize, |a, t| a.saturating_add(t.est_schema_tokens));
        self.tools.len() > MCP_DEFER_TOOL_THRESHOLD
            || tok
                > MCP_DEFER_TOKEN_CAP
                    .min((self.context_window_tokens as f64 * MCP_DEFER_WINDOW_RATIO) as usize)
    }

    pub fn frozen_tools_json(&self) -> &str {
        &self.frozen_tools_json
    }

    pub fn frozen_tools_sha256(&self) -> &str {
        &self.frozen_tools_sha256
    }

    pub fn epoch_id(&self) -> u64 {
        self.epoch_id
    }

    pub fn seal_initial_catalog(&mut self) -> Result<()> {
        self.pending_notices.clear();
        self.rebuild_frozen_prefix()
    }

    pub fn drain_trailing_notices(&mut self) -> Vec<TrailingNotice> {
        std::mem::take(&mut self.pending_notices)
    }

    fn notice(&mut self, kind: &str, message: String) {
        self.pending_notices.push(TrailingNotice {
            kind: kind.into(),
            message,
        });
    }

    pub fn register_tool_mid_window(&mut self, def: McpToolDef) {
        self.notice(
            "mcp_tool_added",
            format!("[notice] MCP tool '{}:{}' available.", def.server, def.name),
        );
        self.tools
            .insert((def.server.clone(), def.name.clone()), def);
        self.rebuild_bm25();
    }

    pub fn remove_tool_mid_window(&mut self, name: &str) -> bool {
        let keys: Vec<_> = self
            .tools
            .keys()
            .filter(|(s, n)| n == name || format!("{s}:{n}") == name)
            .cloned()
            .collect();
        if keys.is_empty() {
            return false;
        }
        for k in keys {
            self.tools.remove(&k);
        }
        self.rebuild_bm25();
        self.notice(
            "mcp_tool_removed",
            format!("[notice] MCP tool '{name}' removed."),
        );
        true
    }

    pub fn unfreeze_at_epoch(&mut self, next_epoch: u64) -> Result<String> {
        if next_epoch <= self.epoch_id {
            return Err(EviternError::transition(
                self.epoch_id.to_string(),
                next_epoch.to_string(),
            ));
        }
        self.epoch_id = next_epoch;
        self.pending_notices.clear();
        self.rebuild_frozen_prefix()?;
        Ok(self.frozen_tools_sha256.clone())
    }

    fn disambiguated_wire_name(&self, t: &McpToolDef) -> String {
        let base = sanitize_wire_tool_name(&t.server, &t.name);
        let collides = self
            .tools
            .values()
            .filter(|o| sanitize_wire_tool_name(&o.server, &o.name) == base)
            .take(2)
            .count()
            > 1;
        if !collides {
            return base;
        }
        let hash =
            hex_lower(&blake3::hash(format!("{}:{}", t.server, t.name).as_bytes()).as_bytes()[..4]);
        let prefix = &base[..base.len().min(55)];
        format!("{prefix}_{hash}")
    }

    pub fn resolve_wire_mcp_name(&self, wire_name: &str) -> Option<(&str, &str)> {
        let exact: Vec<&McpToolDef> = self
            .tools
            .values()
            .filter(|t| self.disambiguated_wire_name(t) == wire_name)
            .collect();
        if exact.len() == 1 {
            return Some((exact[0].server.as_str(), exact[0].name.as_str()));
        }
        let raw: Vec<&McpToolDef> = self
            .tools
            .values()
            .filter(|t| sanitize_wire_tool_name(&t.server, &t.name) == wire_name)
            .collect();
        (raw.len() == 1).then(|| (raw[0].server.as_str(), raw[0].name.as_str()))
    }

    pub fn validate_invoke(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> Result<&McpToolDef> {
        let matches: Vec<&McpToolDef> = if let Some((s, n)) = tool_name.split_once(':') {
            self.tools.get(&(s.into(), n.into())).into_iter().collect()
        } else {
            let disambig: Vec<&McpToolDef> = self
                .tools
                .values()
                .filter(|t| self.disambiguated_wire_name(t) == tool_name)
                .collect();
            if !disambig.is_empty() {
                disambig
            } else {
                let wire: Vec<&McpToolDef> = self
                    .tools
                    .values()
                    .filter(|t| sanitize_wire_tool_name(&t.server, &t.name) == tool_name)
                    .collect();
                if !wire.is_empty() {
                    wire
                } else {
                    self.tools
                        .values()
                        .filter(|t| t.name == tool_name)
                        .collect()
                }
            }
        };
        let def = match matches.as_slice() {
            [] => {
                return Err(EviternError::ProtocolGuard(format!(
                    "unknown MCP tool '{tool_name}'"
                )));
            }
            [one] => *one,
            _ => {
                return Err(EviternError::ProtocolGuard(format!(
                    "ambiguous MCP tool '{tool_name}'; use server:tool"
                )));
            }
        };
        let Some(obj) = def.input_schema.as_object() else {
            return Ok(def);
        };
        if obj.get("type").and_then(serde_json::Value::as_str) == Some("object")
            && !args.is_object()
        {
            return Err(EviternError::ProtocolGuard(format!(
                "'{tool_name}' expects object"
            )));
        }
        if let Some(req) = obj.get("required").and_then(serde_json::Value::as_array) {
            let aobj = args.as_object().ok_or_else(|| {
                EviternError::ProtocolGuard(format!("'{tool_name}' expects object"))
            })?;
            for k in req.iter().filter_map(serde_json::Value::as_str) {
                if !aobj.contains_key(k) {
                    return Err(EviternError::ProtocolGuard(format!(
                        "'{tool_name}' missing '{k}'"
                    )));
                }
            }
        }
        if let (Some(props), Some(aobj)) = (
            obj.get("properties").and_then(serde_json::Value::as_object),
            args.as_object(),
        ) {
            for (k, v) in aobj {
                if let Some(ty) = props
                    .get(k)
                    .and_then(|p| p.get("type"))
                    .and_then(serde_json::Value::as_str)
                {
                    let ok = match ty {
                        "string" => v.is_string(),
                        "integer" => v.is_i64() || v.is_u64(),
                        "number" => v.is_number(),
                        "boolean" => v.is_boolean(),
                        "array" => v.is_array(),
                        "object" => v.is_object(),
                        _ => true,
                    };
                    if !ok {
                        return Err(EviternError::ProtocolGuard(format!(
                            "'{tool_name}' arg '{k}' expects {ty}"
                        )));
                    }
                }
            }
        }
        Ok(def)
    }

    fn score_query(&self, query: &str, scores: &mut [f32], mut push: impl FnMut(u32)) {
        if self.term_table.is_empty() {
            return;
        }
        let mask = self.term_table.len() - 1;
        for_each_token_hash(query.as_bytes(), |h| {
            let mut idx = (h as usize) & mask;
            loop {
                let (k, start, len) = self.term_table[idx];
                if len == 0 {
                    break;
                }
                if k == h {
                    for &(doc_id, w) in &self.posting_data[start as usize..(start + len) as usize] {
                        let i = doc_id as usize;
                        if scores[i] == 0.0 {
                            push(doc_id);
                        }
                        scores[i] += w;
                    }
                    break;
                }
                idx = (idx + 1) & mask;
            }
        });
    }

    pub fn tool_search_refs_into<'a>(
        &'a self,
        query: &str,
        limit: usize,
        out: &mut Vec<(&'a McpToolDef, f64)>,
    ) {
        out.clear();
        let n = self.docs.len();
        if n == 0 || limit == 0 || self.term_table.is_empty() {
            return;
        }
        let (mask, mut terms, mut t_cnt, mut overflow) = (
            self.term_table.len() - 1,
            [(&[][..], 0.0f32); 16],
            0usize,
            false,
        );
        for_each_token_hash(query.as_bytes(), |h| {
            let mut idx = (h as usize) & mask;
            loop {
                let (k, start, len) = self.term_table[idx];
                if len == 0 {
                    break;
                }
                if k == h {
                    if t_cnt < 16 {
                        let sl = &self.posting_data[start as usize..(start + len) as usize];
                        terms[t_cnt] = (sl, sl[0].1);
                        t_cnt += 1;
                    } else {
                        overflow = true;
                    }
                    break;
                }
                idx = (idx + 1) & mask;
            }
        });
        if t_cnt == 0 {
            return;
        }
        if !overflow && t_cnt == 1 {
            for &(id, sc) in &terms[0].0[..limit.min(terms[0].0.len())] {
                out.push((&self.docs[id as usize], f64::from(sc)));
            }
            return;
        }
        if !overflow && n <= STACK_DOCS {
            terms[..t_cnt].sort_unstable_by_key(|(sl, _)| sl.len());
            let mut rem_max = [0.0f32; 16];
            for i in (0..t_cnt.saturating_sub(1)).rev() {
                rem_max[i] = rem_max[i + 1] + terms[i + 1].1;
            }
            let (mut scores, mut touched, mut tlen, mut min_top) =
                ([0.0f32; STACK_DOCS], [0u32; STACK_DOCS], 0usize, 0.0f32);
            for ti in 0..t_cnt {
                let (sl, rem) = (terms[ti].0, rem_max[ti]);
                for &(doc_id, w) in sl {
                    let i = doc_id as usize;
                    if scores[i] == 0.0 {
                        if min_top > 0.0 && w + rem < min_top {
                            continue;
                        }
                        touched[tlen] = doc_id;
                        tlen += 1;
                    }
                    scores[i] += w;
                }
                if ti + 1 < t_cnt && tlen >= limit && limit <= 16 && terms[ti + 1].0.len() > limit {
                    let (mut top, mut k) = ([0.0f32; 16], 0usize);
                    for &id in &touched[..tlen] {
                        let sc = scores[id as usize];
                        if k == limit && sc <= top[k - 1] {
                            continue;
                        }
                        let mut pos = if k < limit {
                            k += 1;
                            k - 1
                        } else {
                            k - 1
                        };
                        while pos > 0 && sc > top[pos - 1] {
                            top[pos] = top[pos - 1];
                            pos -= 1;
                        }
                        top[pos] = sc;
                    }
                    min_top = top[k - 1];
                }
            }
            self.finish_top_k_into(&mut touched[..tlen], &scores, limit, out);
            return;
        }
        if n <= STACK_DOCS {
            let (mut scores, mut touched, mut tlen) =
                ([0.0f32; STACK_DOCS], [0u32; STACK_DOCS], 0usize);
            self.score_query(query, &mut scores, |i| {
                touched[tlen] = i;
                tlen += 1;
            });
            self.finish_top_k_into(&mut touched[..tlen], &scores, limit, out);
        } else {
            let (mut scores, mut touched) = (vec![0.0f32; n], Vec::new());
            self.score_query(query, &mut scores, |i| touched.push(i));
            self.finish_top_k_into(&mut touched, &scores, limit, out);
        }
    }

    pub fn tool_search_refs(&self, query: &str, limit: usize) -> Vec<(&McpToolDef, f64)> {
        let mut out = Vec::with_capacity(limit.min(self.docs.len()));
        self.tool_search_refs_into(query, limit, &mut out);
        out
    }

    pub fn tool_search(&self, query: &str, limit: usize) -> Vec<ToolSearchHit> {
        self.tool_search_refs(query, limit)
            .into_iter()
            .map(|(d, score)| ToolSearchHit {
                server: d.server.clone(),
                name: d.name.clone(),
                ts_signature: d.ts_signature.clone(),
                score,
                description: d.description.clone(),
                input_schema: d.input_schema.clone(),
            })
            .collect()
    }

    fn finish_top_k_into<'a>(
        &'a self,
        touched: &mut [u32],
        scores: &[f32],
        limit: usize,
        out: &mut Vec<(&'a McpToolDef, f64)>,
    ) {
        if limit <= 16 && touched.len() > limit {
            let (mut top, mut k) = ([(0u32, 0.0f32); 16], 0usize);
            for &id in touched.iter() {
                let sc = scores[id as usize];
                if k == limit && (sc < top[k - 1].1 || (sc == top[k - 1].1 && id > top[k - 1].0)) {
                    continue;
                }
                let mut pos = if k < limit {
                    k += 1;
                    k - 1
                } else {
                    k - 1
                };
                while pos > 0
                    && (sc > top[pos - 1].1 || (sc == top[pos - 1].1 && id < top[pos - 1].0))
                {
                    top[pos] = top[pos - 1];
                    pos -= 1;
                }
                top[pos] = (id, sc);
            }
            for &(id, sc) in &top[..k] {
                out.push((&self.docs[id as usize], f64::from(sc)));
            }
            return;
        }
        let cmp = |&a: &u32, &b: &u32| {
            scores[b as usize]
                .total_cmp(&scores[a as usize])
                .then_with(|| a.cmp(&b))
        };
        let take = touched.len().min(limit);
        if touched.len() > limit {
            touched.select_nth_unstable_by(limit, cmp);
        }
        let top = &mut touched[..take];
        top.sort_by(cmp);
        for &i in top.iter() {
            out.push((&self.docs[i as usize], f64::from(scores[i as usize])));
        }
    }

    fn rebuild_bm25(&mut self) {
        self.docs = self.tools.values().cloned().collect();
        self.docs
            .sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.server.cmp(&b.server)));
        let (mut doc_lens, mut map, mut tot) = (
            Vec::with_capacity(self.docs.len()),
            BTreeMap::<u64, Vec<(u32, u32)>>::new(),
            0usize,
        );
        for (id, d) in self.docs.iter().enumerate() {
            let (mut tfs, mut dl) = (BTreeMap::new(), 0usize);
            for src in [&d.server, &d.name, &d.description] {
                for_each_token_hash(src.as_bytes(), |h| {
                    dl += 1;
                    *tfs.entry(h).or_insert(0) += 1;
                });
            }
            tot += dl;
            doc_lens.push(dl.max(1) as f64);
            for (h, tf) in tfs {
                map.entry(h).or_default().push((id as u32, tf));
            }
        }
        let n_f = self.docs.len() as f64;
        let avg_dl = (tot as f64 / self.docs.len().max(1) as f64).max(1.0);
        let cap = (map.len() * 2).max(16).next_power_of_two();
        self.posting_data.clear();
        self.term_table = vec![(0, 0, 0); cap];
        let mask = cap - 1;
        for (h, plist) in map {
            let (df, start) = (plist.len() as f64, self.posting_data.len() as u32);
            let idf = ((n_f - df + 0.5) / (df + 0.5) + 1.0).ln();
            for (id, tf) in plist {
                let tf_f = f64::from(tf);
                let w = idf * (tf_f * 2.5)
                    / (tf_f + 1.5 * (0.25 + 0.75 * doc_lens[id as usize] / avg_dl));
                self.posting_data.push((id, w as f32));
            }
            let len = self.posting_data.len() as u32 - start;
            self.posting_data[start as usize..]
                .sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            let mut idx = (h as usize) & mask;
            while self.term_table[idx].2 != 0 {
                idx = (idx + 1) & mask;
            }
            self.term_table[idx] = (h, start, len);
        }
    }

    fn rebuild_frozen_prefix(&mut self) -> Result<()> {
        let stubs = crate::prompt::CODEMODE_TYPED_STUBS;
        let codemode_desc =
            format!("Execute batched JS against workspace tools in one turn.\n{stubs}");
        let mut defs = vec![
            serde_json::json!({"type":"function","function":{"name":"read_files","description":"Read one or more repository files (optionally with line ranges or anchored lines).","parameters":{"type":"object","properties":{"paths":{"type":"array","items":{"type":"string"}},"path":{"type":"string"},"start_line":{"type":"integer"},"end_line":{"type":"integer"},"anchored":{"type":"boolean"},"max_bytes_per_file":{"type":"integer"}}}}}),
            serde_json::json!({"type":"function","function":{"name":"grep","description":"Search repository files with regex or literal patterns.","parameters":{"type":"object","properties":{"pattern":{"type":"string"},"patterns":{"type":"array","items":{"type":"string"}},"query":{"type":"string"},"queries":{"type":"array","items":{"type":"string"}},"glob":{"type":"string"},"dir":{"type":"string"},"max_matches":{"type":"integer"},"context_lines":{"type":"integer"}}}}}),
            serde_json::json!({"type":"function","function":{"name":"glob","description":"List repository files matching a glob pattern.","parameters":{"type":"object","properties":{"dir":{"type":"string"},"pattern":{"type":"string"},"glob":{"type":"string"}}}}}),
            serde_json::json!({"type":"function","function":{"name":"tx_patch","description":"Apply atomic multi-file create/modify/delete/rename edits with line anchors, symbol selectors, or search/replace and CAS rollback.","parameters":{"type":"object","properties":{"edits":{"type":"array","items":{"type":"object","properties":{"op":{"type":"string","enum":["create","modify","delete","rename"]},"path":{"type":"string"},"from":{"type":"string"},"content":{"type":"string"},"symbol":{"type":"string"},"start":{"type":"string"},"end":{"type":"string"},"search":{"type":"string"},"replace":{"type":"string"}},"required":["path"]}},"verify":{"type":"boolean"},"skip_syntax_check":{"type":"boolean"}},"required":["edits"]}}}),
            serde_json::json!({"type":"function","function":{"name":"lsp","description":"Query Language Server Protocol definitions, references, hover types, or diagnostics.","parameters":{"type":"object","properties":{"action":{"type":"string","enum":["definition","references","hover_type","diagnostics"]},"path":{"type":"string"},"line":{"type":"integer"},"col":{"type":"integer"},"limit":{"type":"integer"}},"required":["action"]}}}),
            serde_json::json!({"type":"function","function":{"name":"repo_map","description":"Return a ranked structural map of repository files and symbols.","parameters":{"type":"object","properties":{"query":{"type":"string"},"limit":{"type":"integer"},"max_files":{"type":"integer"}}}}}),
            serde_json::json!({"type":"function","function":{"name":"recall_history","description":"Recall lossless archived session transcript entries by optional keyword query or transcript ID range.","parameters":{"type":"object","properties":{"query":{"type":"string"},"from_id":{"type":"integer"},"to_id":{"type":"integer"},"limit":{"type":"integer"}}}}}),
            serde_json::json!({"type":"function","function":{"name":"run_cmd","description":"Run a shell command in the workspace root.","parameters":{"type":"object","properties":{"cmd":{"type":"string"},"timeout_s":{"type":"integer"}},"required":["cmd"]}}}),
            serde_json::json!({"type":"function","function":{"name":"spawn_agent","description":"Spawn scoped read-only or write-disjoint subagents.","parameters":{"type":"object","properties":{"requests":{"type":"array","items":{"type":"object","properties":{"id":{"type":"string"},"role":{"type":"string","enum":["scout","builder","verifier"]},"goal":{"type":"string"},"write_paths":{"type":"array","items":{"type":"string"}},"max_turns":{"type":"integer"}},"required":["id","role","goal"]}}},"required":["requests"]}}}),
            serde_json::json!({"type":"function","function":{"name":"codemode","description":codemode_desc,"parameters":{"type":"object","properties":{"code":{"type":"string","description":"JavaScript code calling tools.*"}},"required":["code"]}}}),
        ];
        defs.push(serde_json::json!({"type":"function","function":{"name":"call_mcp","description":"Invoke an external MCP server tool by name.","parameters":{"type":"object","properties":{"tool":{"type":"string"},"args":{"type":"object"}},"required":["tool"]}}}));
        if self.should_defer() {
            defs.push(serde_json::json!({"type":"function","function":{"name":"tool_search","description":"Search deferred MCP tools by keyword and return matching signatures.","parameters":{"type":"object","properties":{"query":{"type":"string"},"limit":{"type":"integer"}},"required":["query"]}}}));
        } else {
            for t in self.tools.values() {
                defs.push(serde_json::json!({"type":"function","function":{"name":self.disambiguated_wire_name(t),"description":t.description,"parameters":t.input_schema}}));
            }
        }
        self.frozen_tools_json = canonical_json_string(&serde_json::Value::Array(defs))?;
        self.frozen_tools_sha256 = blake3::hash(self.frozen_tools_json.as_bytes())
            .to_hex()
            .to_string();
        Ok(())
    }

    pub fn discovered_tools(&self) -> Vec<McpToolDef> {
        self.tools.values().cloned().collect()
    }

    /// Updates the deferred `tool_search` index in-place (e.g. on `/mcp reload`)
    /// without mutating `frozen_tools_json` or `frozen_tools_sha256`.
    pub fn refresh_deferred_index_in_place(&mut self, tools: Vec<McpToolDef>) -> usize {
        self.tools.clear();
        for t in tools {
            self.tools.insert((t.server.clone(), t.name.clone()), t);
        }
        self.rebuild_bm25();
        self.tools.len()
    }
}

#[inline]
fn for_each_token_hash(bytes: &[u8], mut f: impl FnMut(u64)) {
    let (mut h, mut in_tok) = (0xcbf2_9ce4_8422_2325u64, false);
    for &b in bytes {
        if b.is_ascii_alphanumeric() {
            h = (h ^ u64::from(b.to_ascii_lowercase())).wrapping_mul(0x0000_0100_0000_01b3);
            in_tok = true;
        } else if in_tok {
            f(h);
            h = 0xcbf2_9ce4_8422_2325;
            in_tok = false;
        }
    }
    if in_tok {
        f(h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_freeze_keeps_prefix_100_percent_byte_identical_across_mid_window_mutations()
    -> Result<()> {
        let mut r = McpRegistry::new(200_000)?;
        let h0 = r.frozen_tools_sha256().to_owned();
        assert_eq!(h0.len(), 64);
        for i in 0..70 {
            r.register_tool_mid_window(McpToolDef {
                server: "gh".into(),
                name: format!("issue_{i}"),
                description: format!("Search issue {i}"),
                input_schema: serde_json::json!({"type": "object", "required": ["q"], "properties": {"q": {"type": "string"}}}),
                ts_signature: format!("issue_{i}(args): Res<void>"),
                est_schema_tokens: 500,
            });
        }
        assert_eq!(r.frozen_tools_sha256(), h0);
        assert!(!r.tool_search("issue 42", 5).is_empty());
        let mut buf = Vec::with_capacity(8);
        r.tool_search_refs_into("issue 42", 5, &mut buf);
        assert!(!buf.is_empty());
        assert!(
            r.validate_invoke("gh:issue_0", &serde_json::json!({}))
                .is_err()
        );
        assert!(r.unfreeze_at_epoch(1).is_err());
        assert_ne!(r.unfreeze_at_epoch(2)?, h0);
        Ok(())
    }

    #[test]
    fn builtin_wire_tools_include_static_tx_patch_schema() -> Result<()> {
        let r = McpRegistry::new(200_000)?;
        let arr: Vec<serde_json::Value> = serde_json::from_str(r.frozen_tools_json())?;
        let names: Vec<&str> = arr
            .iter()
            .filter_map(|v| v["function"]["name"].as_str())
            .collect();
        assert_eq!(
            names,
            vec![
                "read_files",
                "grep",
                "glob",
                "tx_patch",
                "lsp",
                "repo_map",
                "recall_history",
                "run_cmd",
                "spawn_agent",
                "codemode",
                "call_mcp",
            ]
        );
        let tx = arr
            .iter()
            .find(|v| v["function"]["name"] == "tx_patch")
            .ok_or_else(|| EviternError::ProtocolGuard("missing tx_patch".into()))?;
        assert_eq!(
            tx["function"]["parameters"]["required"],
            serde_json::json!(["edits"])
        );
        let props = &tx["function"]["parameters"]["properties"];
        assert_eq!(props["verify"]["type"], "boolean");
        assert_eq!(props["skip_syntax_check"]["type"], "boolean");
        let item_props = &props["edits"]["items"]["properties"];
        for k in [
            "op", "path", "from", "content", "symbol", "start", "end", "search", "replace",
        ] {
            assert_eq!(item_props[k]["type"], "string");
        }
        let cm = arr
            .iter()
            .find(|v| v["function"]["name"] == "codemode")
            .ok_or_else(|| EviternError::ProtocolGuard("missing codemode".into()))?;
        assert!(
            cm["function"]["description"]
                .as_str()
                .is_some_and(|d| d.contains("edit_anchored(") && d.contains("tx_patch("))
        );
        Ok(())
    }

    #[test]
    fn deferred_refresh_in_place_preserves_frozen_prefix_hash_and_exposes_call_mcp() -> Result<()> {
        let mut r = McpRegistry::new(200_000)?;
        r.register_tool_mid_window(McpToolDef {
            server: "srv".into(),
            name: "alpha".into(),
            description: "alpha tool".into(),
            input_schema: serde_json::json!({"type":"object"}),
            ts_signature: "alpha(): unknown".into(),
            est_schema_tokens: 100,
        });
        r.seal_initial_catalog()?;
        assert!(r.frozen_tools_json().contains("\"call_mcp\""));
        let sha_before = r.frozen_tools_sha256().to_owned();
        let count = r.refresh_deferred_index_in_place(vec![McpToolDef {
            server: "srv".into(),
            name: "beta_query".into(),
            description: "beta search tool".into(),
            input_schema: serde_json::json!({"type":"object"}),
            ts_signature: "beta_query(): unknown".into(),
            est_schema_tokens: 100,
        }]);
        assert_eq!(count, 1);
        assert_eq!(r.frozen_tools_sha256(), sha_before);
        let hits = r.tool_search("beta", 5);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].name, "beta_query");
        Ok(())
    }
}
