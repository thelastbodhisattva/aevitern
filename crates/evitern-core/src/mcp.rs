use crate::error::{EviternError, Result};
use crate::hex_lower;
use crate::kv_cache::canonical_json_string;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub const MCP_DEFER_TOOL_THRESHOLD: usize = 64;
pub const MCP_DEFER_TOKEN_CAP: usize = 27_500;
pub const MCP_DEFER_WINDOW_RATIO: f64 = 0.15;
pub const SKILL_CATALOG_BYTE_CAP: usize = 8 * 1024;
pub const SKILL_DESC_CHAR_CAP: usize = 160;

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
pub struct SkillEntry {
    pub name: String,
    pub description: String,
    pub uses_last_30d: f64,
    pub age_days: f64,
}

impl SkillEntry {
    pub fn recency_frecency_score(&self) -> f64 {
        (self.uses_last_30d + 1.0) / (self.age_days.max(0.0) + 1.0).sqrt()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSearchHit {
    pub server: String,
    pub name: String,
    pub ts_signature: String,
    pub score: f64,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrailingNotice {
    pub kind: String,
    pub message: String,
}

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
    doc_lens: Vec<f64>,
    avg_dl: f64,
    postings: Vec<(u64, Vec<(u32, u32)>)>,
}

impl McpRegistry {
    pub fn new(context_window_tokens: usize) -> Result<Self> {
        let mut r = Self {
            context_window_tokens,
            epoch_id: 1,
            tools: BTreeMap::new(),
            skills: BTreeMap::new(),
            frozen_tools_json: "[]".into(),
            frozen_tools_sha256: String::new(),
            pending_notices: Vec::new(),
            docs: Vec::new(),
            doc_lens: Vec::new(),
            avg_dl: 1.0,
            postings: Vec::new(),
        };
        r.rebuild_frozen_prefix()?;
        Ok(r)
    }

    pub fn should_defer(&self) -> bool {
        let tok: usize = self.tools.values().map(|t| t.est_schema_tokens).sum();
        let cap = MCP_DEFER_TOKEN_CAP
            .min((self.context_window_tokens as f64 * MCP_DEFER_WINDOW_RATIO) as usize);
        self.tools.len() > MCP_DEFER_TOOL_THRESHOLD || tok > cap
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
    pub fn drain_trailing_notices(&mut self) -> Vec<TrailingNotice> {
        std::mem::take(&mut self.pending_notices)
    }

    fn notice(&mut self, kind: &str, msg: String) {
        self.pending_notices.push(TrailingNotice {
            kind: kind.into(),
            message: msg,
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

    pub fn upsert_skill_mid_window(&mut self, skill: SkillEntry) {
        self.notice(
            "skill_updated",
            format!("[notice] Skill '{}' updated.", skill.name),
        );
        self.skills.insert(skill.name.clone(), skill);
    }

    pub fn record_role_change_mid_window(&mut self, summary: &str) {
        self.notice(
            "role_changed",
            format!("[notice] Role config changed: {summary}"),
        );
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

    pub fn validate_invoke(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> Result<&McpToolDef> {
        let matches: Vec<&McpToolDef> = match tool_name.split_once(':') {
            Some((s, n)) => self.tools.get(&(s.into(), n.into())).into_iter().collect(),
            None => self
                .tools
                .values()
                .filter(|t| t.name == tool_name)
                .collect(),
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

    /// O(query_terms * postings) BM25 with O(1) dense score table + sparse touched list (zero string allocs).
    pub fn tool_search(&self, query: &str, limit: usize) -> Vec<ToolSearchHit> {
        let n = self.docs.len();
        if n == 0 || limit == 0 {
            return Vec::new();
        }
        let mut scores = vec![0.0f64; n];
        let mut touched: Vec<usize> = Vec::new();
        let n_f = n as f64;
        for_each_token_hash(query.as_bytes(), |h| {
            let Ok(pi) = self.postings.binary_search_by_key(&h, |&(k, _)| k) else {
                return;
            };
            let plist = &self.postings[pi].1;
            let df = plist.len() as f64;
            let idf = ((n_f - df + 0.5) / (df + 0.5) + 1.0).ln();
            for &(doc_id, tf) in plist {
                let i = doc_id as usize;
                let tf_f = f64::from(tf);
                let add = idf * (tf_f * 2.5)
                    / (tf_f + 1.5 * (0.25 + 0.75 * self.doc_lens[i] / self.avg_dl));
                if scores[i] == 0.0 {
                    touched.push(i);
                }
                scores[i] += add;
            }
        });
        let cmp = |&a: &usize, &b: &usize| {
            scores[b]
                .total_cmp(&scores[a])
                .then_with(|| self.docs[a].name.cmp(&self.docs[b].name))
        };
        if touched.len() > limit {
            touched.select_nth_unstable_by(limit, cmp);
            touched.truncate(limit);
        }
        touched.sort_by(cmp);
        touched
            .into_iter()
            .map(|i| {
                let d = &self.docs[i];
                ToolSearchHit {
                    server: d.server.clone(),
                    name: d.name.clone(),
                    ts_signature: d.ts_signature.clone(),
                    score: scores[i],
                    description: d.description.clone(),
                }
            })
            .collect()
    }

    pub fn render_skill_catalog(&self) -> String {
        let mut xs: Vec<&SkillEntry> = self.skills.values().collect();
        xs.sort_by(|a, b| {
            b.recency_frecency_score()
                .total_cmp(&a.recency_frecency_score())
                .then_with(|| a.name.cmp(&b.name))
        });
        let (mut out, mut shown) = (String::from("<skills_catalog>\n"), 0usize);
        for s in &xs {
            let line = format!(
                "- {}: {}\n",
                s.name,
                s.description
                    .chars()
                    .take(SKILL_DESC_CHAR_CAP)
                    .collect::<String>()
            );
            if out.len() + line.len() + 81 > SKILL_CATALOG_BYTE_CAP {
                break;
            }
            out.push_str(&line);
            shown += 1;
        }
        if xs.len() > shown {
            out.push_str(&format!(
                "[{} additional skills truncated]\n",
                xs.len() - shown
            ));
        }
        out.push_str("</skills_catalog>");
        out
    }

    fn rebuild_bm25(&mut self) {
        self.docs = self.tools.values().cloned().collect();
        self.doc_lens.clear();
        let (mut map, mut tot): (BTreeMap<u64, Vec<(u32, u32)>>, usize) = (BTreeMap::new(), 0);
        for (id, d) in self.docs.iter().enumerate() {
            let (mut tfs, mut dl) = (BTreeMap::new(), 0usize);
            for src in [&d.server, &d.name, &d.description] {
                for_each_token_hash(src.as_bytes(), |h| {
                    dl += 1;
                    *tfs.entry(h).or_insert(0) += 1;
                });
            }
            tot += dl;
            self.doc_lens.push(dl.max(1) as f64);
            for (h, tf) in tfs {
                map.entry(h).or_default().push((id as u32, tf));
            }
        }
        self.postings = map.into_iter().collect();
        self.avg_dl = (tot as f64 / self.docs.len().max(1) as f64).max(1.0);
    }

    fn rebuild_frozen_prefix(&mut self) -> Result<()> {
        let mut defs = vec![
            serde_json::json!({"type":"function","function":{"name":"codemode","parameters":{"type":"object","properties":{"code":{"type":"string"}},"required":["code"]}}}),
        ];
        if self.should_defer() {
            defs.push(serde_json::json!({"type":"function","function":{"name":"tool_search","parameters":{"type":"object","properties":{"query":{"type":"string"},"limit":{"type":"integer"}},"required":["query"]}}}));
        } else {
            for t in self.tools.values() {
                defs.push(serde_json::json!({"type":"function","function":{"name":format!("{}:{}",t.server,t.name),"description":t.description,"parameters":t.input_schema}}));
            }
        }
        self.frozen_tools_json = canonical_json_string(&serde_json::Value::Array(defs))?;
        let mut h = Sha256::new();
        h.update(self.frozen_tools_json.as_bytes());
        self.frozen_tools_sha256 = hex_lower(&h.finalize());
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
        for i in 0..70 {
            r.register_tool_mid_window(McpToolDef {
                server: "gh".into(), name: format!("issue_{i}"), description: format!("Search issue {i}"),
                input_schema: serde_json::json!({"type": "object", "required": ["q"], "properties": {"q": {"type": "string"}}}),
                ts_signature: format!("issue_{i}(args): Res<void>"), est_schema_tokens: 500,
            });
        }
        assert_eq!(r.frozen_tools_sha256(), h0);
        assert!(!r.tool_search("issue 42", 5).is_empty());
        assert!(
            r.validate_invoke("gh:issue_0", &serde_json::json!({}))
                .is_err()
        );
        assert!(r.unfreeze_at_epoch(1).is_err());
        assert_ne!(r.unfreeze_at_epoch(2)?, h0);
        Ok(())
    }
}
