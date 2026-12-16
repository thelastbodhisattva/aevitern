use crate::{error::{EviternError, Result}, hex_lower, kv_cache::canonical_json_string};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub const MCP_DEFER_TOOL_THRESHOLD: usize = 64;
pub const MCP_DEFER_TOKEN_CAP: usize = 27_500;
pub const MCP_DEFER_WINDOW_RATIO: f64 = 0.15;
pub const SKILL_CATALOG_BYTE_CAP: usize = 8 * 1024;
pub const SKILL_DESC_CHAR_CAP: usize = 160;
const STACK_DOCS: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpToolDef {
    pub server: String, pub name: String, pub description: String,
    pub input_schema: serde_json::Value, pub ts_signature: String, pub est_schema_tokens: usize,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillEntry { pub name: String, pub description: String, pub uses_last_30d: f64, pub age_days: f64 }
impl SkillEntry {
    pub fn recency_frecency_score(&self) -> f64 { (self.uses_last_30d + 1.0) / (self.age_days.max(0.0) + 1.0).sqrt() }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSearchHit {
    pub server: String, pub name: String, pub ts_signature: String, pub score: f64, pub description: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrailingNotice { pub kind: String, pub message: String }

#[derive(Debug, Clone)]
pub struct McpRegistry {
    context_window_tokens: usize,
    epoch_id: u64,
    tools: BTreeMap<(String, String), McpToolDef>,
    skills: BTreeMap<String, SkillEntry>,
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
            context_window_tokens, epoch_id: 1, tools: BTreeMap::new(), skills: BTreeMap::new(),
            frozen_tools_json: "[]".into(), frozen_tools_sha256: String::new(),
            pending_notices: Vec::new(), docs: Vec::new(), posting_data: Vec::new(), term_table: Vec::new(),
        };
        r.rebuild_frozen_prefix()?;
        Ok(r)
    }
    pub fn should_defer(&self) -> bool {
        let tok: usize = self.tools.values().map(|t| t.est_schema_tokens).sum();
        let cap = MCP_DEFER_TOKEN_CAP.min((self.context_window_tokens as f64 * MCP_DEFER_WINDOW_RATIO) as usize);
        self.tools.len() > MCP_DEFER_TOOL_THRESHOLD || tok > cap
    }
    pub fn frozen_tools_json(&self) -> &str { &self.frozen_tools_json }
    pub fn frozen_tools_sha256(&self) -> &str { &self.frozen_tools_sha256 }
    pub fn epoch_id(&self) -> u64 { self.epoch_id }
    pub fn drain_trailing_notices(&mut self) -> Vec<TrailingNotice> { std::mem::take(&mut self.pending_notices) }
    fn notice(&mut self, kind: &str, message: String) {
        self.pending_notices.push(TrailingNotice { kind: kind.into(), message });
    }
    pub fn register_tool_mid_window(&mut self, def: McpToolDef) {
        self.notice("mcp_tool_added", format!("[notice] MCP tool '{}:{}' available.", def.server, def.name));
        self.tools.insert((def.server.clone(), def.name.clone()), def);
        self.rebuild_bm25();
    }
    pub fn remove_tool_mid_window(&mut self, name: &str) -> bool {
        let keys: Vec<_> = self.tools.keys().filter(|(s, n)| n == name || format!("{s}:{n}") == name).cloned().collect();
        if keys.is_empty() { return false; }
        for k in keys { self.tools.remove(&k); }
        self.rebuild_bm25();
        self.notice("mcp_tool_removed", format!("[notice] MCP tool '{name}' removed."));
        true
    }
    pub fn upsert_skill_mid_window(&mut self, skill: SkillEntry) {
        self.notice("skill_updated", format!("[notice] Skill '{}' updated.", skill.name));
        self.skills.insert(skill.name.clone(), skill);
    }
    pub fn record_role_change_mid_window(&mut self, summary: &str) {
        self.notice("role_changed", format!("[notice] Role config changed: {summary}"));
    }
    pub fn unfreeze_at_epoch(&mut self, next_epoch: u64) -> Result<String> {
        if next_epoch <= self.epoch_id {
            return Err(EviternError::transition(self.epoch_id.to_string(), next_epoch.to_string()));
        }
        self.epoch_id = next_epoch;
        self.pending_notices.clear();
        self.rebuild_frozen_prefix()?;
        Ok(self.frozen_tools_sha256.clone())
    }
    pub fn validate_invoke(&self, tool_name: &str, args: &serde_json::Value) -> Result<&McpToolDef> {
        let matches: Vec<&McpToolDef> = match tool_name.split_once(':') {
            Some((s, n)) => self.tools.get(&(s.into(), n.into())).into_iter().collect(),
            None => self.tools.values().filter(|t| t.name == tool_name).collect(),
        };
        let def = match matches.as_slice() {
            [] => return Err(EviternError::ProtocolGuard(format!("unknown MCP tool '{tool_name}'"))),
            [one] => *one,
            _ => return Err(EviternError::ProtocolGuard(format!("ambiguous MCP tool '{tool_name}'; use server:tool"))),
        };
        let Some(obj) = def.input_schema.as_object() else { return Ok(def); };
        if let Some(req) = obj.get("required").and_then(serde_json::Value::as_array) {
            let aobj = args.as_object().ok_or_else(|| EviternError::ProtocolGuard(format!("'{tool_name}' expects object")))?;
            for k in req.iter().filter_map(serde_json::Value::as_str) {
                if !aobj.contains_key(k) { return Err(EviternError::ProtocolGuard(format!("'{tool_name}' missing '{k}'"))); }
            }
        }
        if let (Some(props), Some(aobj)) = (obj.get("properties").and_then(serde_json::Value::as_object), args.as_object()) {
            for (k, v) in aobj {
                if let Some(ty) = props.get(k).and_then(|p| p.get("type")).and_then(serde_json::Value::as_str) {
                    let ok = match ty {
                        "string" => v.is_string(), "integer" => v.is_i64() || v.is_u64(),
                        "number" => v.is_number(), "boolean" => v.is_boolean(),
                        "array" => v.is_array(), "object" => v.is_object(), _ => true,
                    };
                    if !ok { return Err(EviternError::ProtocolGuard(format!("'{tool_name}' arg '{k}' expects {ty}"))); }
                }
            }
        }
        Ok(def)
    }
    fn score_query(&self, query: &str, scores: &mut [f32], mut push: impl FnMut(u32)) {
        if self.term_table.is_empty() { return; }
        let mask = self.term_table.len() - 1;
        for_each_token_hash(query.as_bytes(), |h| {
            let mut idx = (h as usize) & mask;
            loop {
                let (k, start, len) = self.term_table[idx];
                if len == 0 { break; }
                if k == h {
                    for &(doc_id, w) in &self.posting_data[start as usize..(start + len) as usize] {
                        let i = doc_id as usize;
                        if scores[i] == 0.0 { push(doc_id); }
                        scores[i] += w;
                    }
                    break;
                }
                idx = (idx + 1) & mask;
            }
        });
    }
    /// Zero-alloc stack BM25 search into caller buffer (INV-10).
    pub fn tool_search_refs_into<'a>(&'a self, query: &str, limit: usize, out: &mut Vec<(&'a McpToolDef, f64)>) {
        out.clear();
        let n = self.docs.len();
        if n == 0 || limit == 0 || self.term_table.is_empty() { return; }
        let mask = self.term_table.len() - 1;
        let (mut terms, mut t_cnt, mut overflow) = ([(&[][..], 0.0f32); 16], 0usize, false);
        for_each_token_hash(query.as_bytes(), |h| {
            let mut idx = (h as usize) & mask;
            loop {
                let (k, start, len) = self.term_table[idx];
                if len == 0 { break; }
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
        if t_cnt == 0 { return; }
        if !overflow && t_cnt == 1 {
            let sl = terms[0].0;
            for &(id, sc) in &sl[..limit.min(sl.len())] {
                out.push((&self.docs[id as usize], f64::from(sc)));
            }
            return;
        }
        if !overflow && n <= STACK_DOCS {
            terms[..t_cnt].sort_unstable_by_key(|(sl, _)| sl.len());
            let mut rem_max = [0.0f32; 16];
            for i in (0..t_cnt.saturating_sub(1)).rev() { rem_max[i] = rem_max[i + 1] + terms[i + 1].1; }
            let (mut scores, mut touched, mut tlen) = ([0.0f32; STACK_DOCS], [0u32; STACK_DOCS], 0usize);
            let mut min_top = 0.0f32;
            for ti in 0..t_cnt {
                let (sl, rem) = (terms[ti].0, rem_max[ti]);
                for &(doc_id, w) in sl {
                    let i = doc_id as usize;
                    if scores[i] == 0.0 {
                        if min_top > 0.0 && w + rem < min_top { continue; }
                        touched[tlen] = doc_id;
                        tlen += 1;
                    }
                    scores[i] += w;
                }
                if ti + 1 < t_cnt && tlen >= limit && limit <= 16 && terms[ti + 1].0.len() > limit {
                    let (mut top, mut k) = ([0.0f32; 16], 0usize);
                    for &id in &touched[..tlen] {
                        let sc = scores[id as usize];
                        if k == limit && sc <= top[k - 1] { continue; }
                        let mut pos = if k < limit { k += 1; k - 1 } else { k - 1 };
                        while pos > 0 && sc > top[pos - 1] { top[pos] = top[pos - 1]; pos -= 1; }
                        top[pos] = sc;
                    }
                    min_top = top[k - 1];
                }
            }
            self.finish_top_k_into(&mut touched[..tlen], &scores, limit, out);
            return;
        }
        if n <= STACK_DOCS {
            let (mut scores, mut touched, mut tlen) = ([0.0f32; STACK_DOCS], [0u32; STACK_DOCS], 0usize);
            self.score_query(query, &mut scores, |i| { touched[tlen] = i; tlen += 1; });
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
        self.tool_search_refs(query, limit).into_iter().map(|(d, score)| ToolSearchHit {
            server: d.server.clone(), name: d.name.clone(), ts_signature: d.ts_signature.clone(),
            score, description: d.description.clone(),
        }).collect()
    }
    fn finish_top_k_into<'a>(&'a self, touched: &mut [u32], scores: &[f32], limit: usize, out: &mut Vec<(&'a McpToolDef, f64)>) {
        if limit <= 16 && touched.len() > limit {
            let (mut top, mut k) = ([(0u32, 0.0f32); 16], 0usize);
            for &id in touched.iter() {
                let sc = scores[id as usize];
                if k == limit && (sc < top[k - 1].1 || (sc == top[k - 1].1 && id > top[k - 1].0)) { continue; }
                let mut pos = if k < limit { k += 1; k - 1 } else { k - 1 };
                while pos > 0 && (sc > top[pos - 1].1 || (sc == top[pos - 1].1 && id < top[pos - 1].0)) {
                    top[pos] = top[pos - 1];
                    pos -= 1;
                }
                top[pos] = (id, sc);
            }
            for &(id, sc) in &top[..k] { out.push((&self.docs[id as usize], f64::from(sc))); }
            return;
        }
        let cmp = |&a: &u32, &b: &u32| scores[b as usize].total_cmp(&scores[a as usize]).then_with(|| a.cmp(&b));
        let take = touched.len().min(limit);
        if touched.len() > limit { touched.select_nth_unstable_by(limit, cmp); }
        let top = &mut touched[..take];
        top.sort_by(cmp);
        for &i in top.iter() { out.push((&self.docs[i as usize], f64::from(scores[i as usize]))); }
    }
    pub fn render_skill_catalog(&self) -> String {
        let mut xs: Vec<&SkillEntry> = self.skills.values().collect();
        xs.sort_by(|a, b| b.recency_frecency_score().total_cmp(&a.recency_frecency_score()).then_with(|| a.name.cmp(&b.name)));
        let (mut out, mut shown) = (String::from("<skills_catalog>\n"), 0usize);
        for s in &xs {
            let line = format!("- {}: {}\n", s.name, s.description.chars().take(SKILL_DESC_CHAR_CAP).collect::<String>());
            if out.len() + line.len() + 81 > SKILL_CATALOG_BYTE_CAP { break; }
            out.push_str(&line);
            shown += 1;
        }
        if xs.len() > shown { out.push_str(&format!("[{} additional skills truncated]\n", xs.len() - shown)); }
        out.push_str("</skills_catalog>");
        out
    }
    fn rebuild_bm25(&mut self) {
        self.docs = self.tools.values().cloned().collect();
        self.docs.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.server.cmp(&b.server)));
        let (mut doc_lens, mut map, mut tot) = (Vec::with_capacity(self.docs.len()), BTreeMap::<u64, Vec<(u32, u32)>>::new(), 0usize);
        for (id, d) in self.docs.iter().enumerate() {
            let (mut tfs, mut dl) = (BTreeMap::new(), 0usize);
            for src in [&d.server, &d.name, &d.description] {
                for_each_token_hash(src.as_bytes(), |h| { dl += 1; *tfs.entry(h).or_insert(0) += 1; });
            }
            tot += dl;
            doc_lens.push(dl.max(1) as f64);
            for (h, tf) in tfs { map.entry(h).or_default().push((id as u32, tf)); }
        }
        let (n_f, avg_dl) = (self.docs.len() as f64, (tot as f64 / self.docs.len().max(1) as f64).max(1.0));
        self.posting_data.clear();
        let cap = (map.len() * 2).max(16).next_power_of_two();
        self.term_table = vec![(0, 0, 0); cap];
        let mask = cap - 1;
        for (h, plist) in map {
            let (df, start) = (plist.len() as f64, self.posting_data.len() as u32);
            let idf = ((n_f - df + 0.5) / (df + 0.5) + 1.0).ln();
            for (id, tf) in plist {
                let tf_f = f64::from(tf);
                let w = (idf * (tf_f * 2.5) / (tf_f + 1.5 * (0.25 + 0.75 * doc_lens[id as usize] / avg_dl))) as f32;
                self.posting_data.push((id, w));
            }
            let len = self.posting_data.len() as u32 - start;
            self.posting_data[start as usize..].sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            let mut idx = (h as usize) & mask;
            while self.term_table[idx].2 != 0 { idx = (idx + 1) & mask; }
            self.term_table[idx] = (h, start, len);
        }
    }
    fn rebuild_frozen_prefix(&mut self) -> Result<()> {
        let mut defs = vec![serde_json::json!({"type":"function","function":{"name":"codemode","parameters":{"type":"object","properties":{"code":{"type":"string"}},"required":["code"]}}})];
        if self.should_defer() {
            defs.push(serde_json::json!({"type":"function","function":{"name":"tool_search","parameters":{"type":"object","properties":{"query":{"type":"string"},"limit":{"type":"integer"}},"required":["query"]}}}));
        } else {
            for t in self.tools.values() {
                defs.push(serde_json::json!({"type":"function","function":{"name":format!("{}:{}",t.server,t.name),"description":t.description,"parameters":t.input_schema}}));
            }
        }
        self.frozen_tools_json = canonical_json_string(&serde_json::Value::Array(defs))?;
        self.frozen_tools_sha256 = hex_lower(&Sha256::digest(self.frozen_tools_json.as_bytes()));
        Ok(())
    }
}

#[inline]
fn for_each_token_hash(bytes: &[u8], mut f: impl FnMut(u64)) {
    let (mut h, mut in_tok) = (0xcbf2_9ce4_8422_2325u64, false);
    for &b in bytes {
        if b.is_ascii_alphanumeric() {
            h = (h ^ u64::from(b.to_ascii_lowercase())).wrapping_mul(0x0000_0100_0000_01b3);
            in_tok = true;
        } else if in_tok { f(h); h = 0xcbf2_9ce4_8422_2325; in_tok = false; }
    }
    if in_tok { f(h); }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn window_freeze_keeps_prefix_100_percent_byte_identical_across_mid_window_mutations() -> Result<()> {
        let mut r = McpRegistry::new(200_000)?;
        let h0 = r.frozen_tools_sha256().to_owned();
        for i in 0..70 {
            r.register_tool_mid_window(McpToolDef {
                server: "gh".into(), name: format!("issue_{i}"), description: format!("Search issue {i}"),
                input_schema: serde_json::json!({"type": "object", "required": ["q"], "properties": {"q": {"type": "string"}}}),
                ts_signature: format!("issue_{i}(args): Res<void>"), est_schema_tokens: 500,
            });
        }
        assert_eq!(r.frozen_tools_sha256(), h0);
        assert!(!r.tool_search("issue 42", 5).is_empty());
        let mut buf = Vec::with_capacity(8);
        r.tool_search_refs_into("issue 42", 5, &mut buf);
        assert!(!buf.is_empty());
        assert!(r.validate_invoke("gh:issue_0", &serde_json::json!({})).is_err());
        assert!(r.unfreeze_at_epoch(1).is_err());
        assert_ne!(r.unfreeze_at_epoch(2)?, h0);
        Ok(())
    }
}
