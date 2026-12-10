use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{EviternError, Result};
use crate::kv_cache::canonical_json_string;

pub const MCP_DEFER_TOOL_COUNT_THRESHOLD: usize = 64;
pub const MCP_DEFER_MAX_SCHEMA_TOKENS: usize = 27_500;
pub const MCP_CATALOG_MAX_TOKENS: usize = 2_000;
pub const SKILL_CATALOG_MAX_TOKENS: usize = 5_000;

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
    pub fn decayed_score(&self) -> f64 {
        // 30-day exponential usage decay (MiniMax Section 3.4)
        self.uses_last_30d * (-self.age_days / 30.0).exp()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSearchHit {
    pub server: String,
    pub name: String,
    pub ts_signature: String,
    pub score: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpCatalogNotice {
    pub epoch_id: u64,
    pub message: String,
}

/// Window-frozen MCP Tool Search + Skill Catalog registry (MiniMax Sections 3.2 & 3.4).
/// Guarantees 100% byte-identical `[tools][system][catalog]` prefix across a compaction window:
/// mid-window tool/skill/role mutations are buffered strictly as trailing user-message notices
/// and only folded into the canonical prefix on `unfreeze_for_next_epoch()`.
/// Zero legacy argument-coercion shims (`mcp_invoke` validates strictly without mutating arg types).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpRegistry {
    pub context_window_tokens: usize,
    pub epoch_id: u64,
    live_tools: BTreeMap<String, McpToolDef>,
    live_skills: BTreeMap<String, SkillEntry>,
    frozen_prefix_tools_json: String,
    frozen_catalog_text: String,
    frozen_skills_text: String,
    frozen_prefix_sha256: String,
    frozen_deferred_mode: bool,
    pending_trailing_notices: Vec<McpCatalogNotice>,
}

impl McpRegistry {
    pub fn new(context_window_tokens: usize) -> Result<Self> {
        let mut reg = Self {
            context_window_tokens,
            epoch_id: 1,
            live_tools: BTreeMap::new(),
            live_skills: BTreeMap::new(),
            frozen_prefix_tools_json: String::new(),
            frozen_catalog_text: String::new(),
            frozen_skills_text: String::new(),
            frozen_prefix_sha256: String::new(),
            frozen_deferred_mode: false,
            pending_trailing_notices: Vec::new(),
        };
        reg.freeze_current_window()?;
        Ok(reg)
    }

    pub fn should_defer_mcp_schemas(&self) -> bool {
        let count = self.live_tools.len();
        let total_tokens: usize = self.live_tools.values().map(|t| t.est_schema_tokens).sum();
        let token_limit =
            MCP_DEFER_MAX_SCHEMA_TOKENS.min((self.context_window_tokens as f64 * 0.15) as usize);
        count > MCP_DEFER_TOOL_COUNT_THRESHOLD || total_tokens > token_limit
    }

    /// Freezes `[tools][catalog][skills]` bytes for the current epoch.
    pub fn freeze_current_window(&mut self) -> Result<()> {
        self.frozen_deferred_mode = self.should_defer_mcp_schemas();
        let tools_val = if self.frozen_deferred_mode {
            serde_json::json!([
                {"name": "codemode", "description": "Execute async JS over tools.* with no-throw structured results"},
                {"name": "tool_search", "description": "BM25 search over deferred MCP tools returning compact TS signatures"},
                {"name": "mcp_invoke", "description": "Invoke a host-permitted MCP tool with strict schema validation"}
            ])
        } else {
            let mut list = vec![serde_json::json!({
                "name": "codemode",
                "description": "Execute async JS over tools.* with no-throw structured results"
            })];
            for tool in self.live_tools.values() {
                list.push(serde_json::json!({
                    "name": tool.name,
                    "server": tool.server,
                    "description": tool.description,
                    "input_schema": tool.input_schema
                }));
            }
            serde_json::Value::Array(list)
        };
        self.frozen_prefix_tools_json = canonical_json_string(&tools_val)?;
        self.frozen_catalog_text = self.render_server_catalog();
        self.frozen_skills_text = self.render_skill_catalog();

        let mut hasher = Sha256::new();
        hasher.update(self.frozen_prefix_tools_json.as_bytes());
        hasher.update(b"\0");
        hasher.update(self.frozen_catalog_text.as_bytes());
        hasher.update(b"\0");
        hasher.update(self.frozen_skills_text.as_bytes());
        let bytes = hasher.finalize();
        let mut hex = String::with_capacity(64);
        for b in bytes {
            use std::fmt::Write as _;
            let _ = write!(&mut hex, "{b:02x}");
        }
        self.frozen_prefix_sha256 = hex;
        self.pending_trailing_notices.clear();
        Ok(())
    }

    /// Mid-window registration: updates live invocation table and queues a trailing notice,
    /// NEVER mutating the frozen prefix bytes until the next compaction epoch!
    pub fn register_tool_mid_window(&mut self, tool: McpToolDef) {
        let name = tool.name.clone();
        let server = tool.server.clone();
        self.live_tools.insert(name.clone(), tool);
        self.pending_trailing_notices.push(McpCatalogNotice {
            epoch_id: self.epoch_id,
            message: format!(
                "[window-notice] MCP tool added: {server}/{name} (discoverable via tool_search)"
            ),
        });
    }

    pub fn remove_tool_mid_window(&mut self, tool_name: &str) {
        self.live_tools.remove(tool_name);
        self.pending_trailing_notices.push(McpCatalogNotice {
            epoch_id: self.epoch_id,
            message: format!(
                "[window-notice] MCP tool removed: {tool_name} (unavailable in this window)"
            ),
        });
    }

    pub fn upsert_skill_mid_window(&mut self, skill: SkillEntry) {
        let name = skill.name.clone();
        self.live_skills.insert(name.clone(), skill);
        self.pending_trailing_notices.push(McpCatalogNotice {
            epoch_id: self.epoch_id,
            message: format!("[window-notice] skill updated: {name}"),
        });
    }

    pub fn record_role_change_mid_window(&mut self, notice: &str) {
        self.pending_trailing_notices.push(McpCatalogNotice {
            epoch_id: self.epoch_id,
            message: format!("[window-notice] role change: {notice}"),
        });
    }

    pub fn drain_trailing_notices(&mut self) -> Vec<McpCatalogNotice> {
        std::mem::take(&mut self.pending_trailing_notices)
    }

    pub fn unfreeze_for_next_epoch(&mut self, next_epoch: u64) -> Result<()> {
        self.epoch_id = next_epoch;
        self.freeze_current_window()
    }

    pub fn frozen_prefix_sha256(&self) -> &str {
        &self.frozen_prefix_sha256
    }

    pub fn frozen_tools_json(&self) -> &str {
        &self.frozen_prefix_tools_json
    }

    pub fn frozen_catalog_text(&self) -> &str {
        &self.frozen_catalog_text
    }

    pub fn frozen_skills_text(&self) -> &str {
        &self.frozen_skills_text
    }

    pub fn is_deferred_mode(&self) -> bool {
        self.frozen_deferred_mode
    }

    /// Strict lookup with zero argument-coercion shims: rejects removed/unknown tools cleanly.
    pub fn validate_invoke(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> Result<&McpToolDef> {
        let tool = self
            .live_tools
            .get(tool_name)
            .ok_or_else(|| EviternError::ToolUnavailable(tool_name.to_owned()))?;
        if !args.is_object() {
            return Err(EviternError::Config(format!(
                "mcp_invoke('{tool_name}') requires a JSON object argument (no coercion shim)"
            )));
        }
        Ok(tool)
    }

    /// Client-side BM25 search over MCP tool names, servers, and descriptions.
    pub fn tool_search(&self, query: &str, limit: usize) -> Vec<ToolSearchHit> {
        let q_terms = tokenize(query);
        if q_terms.is_empty() || self.live_tools.is_empty() {
            return Vec::new();
        }
        let docs: Vec<(&McpToolDef, Vec<String>)> = self
            .live_tools
            .values()
            .map(|t| {
                let text = format!(
                    "{} {} {} {}",
                    t.server, t.name, t.description, t.ts_signature
                );
                (t, tokenize(&text))
            })
            .collect();
        let n = docs.len() as f64;
        let avg_dl = docs.iter().map(|(_, toks)| toks.len() as f64).sum::<f64>() / n.max(1.0);
        let k1 = 1.5;
        let b = 0.75;

        let mut df: BTreeMap<&str, usize> = BTreeMap::new();
        for (_, toks) in &docs {
            let unique: BTreeSet<&str> = toks.iter().map(String::as_str).collect();
            for term in unique {
                *df.entry(term).or_insert(0) += 1;
            }
        }

        let mut hits = Vec::new();
        for (tool, toks) in &docs {
            let dl = toks.len() as f64;
            let mut score = 0.0;
            for qt in &q_terms {
                let tf = toks.iter().filter(|t| *t == qt).count() as f64;
                if tf == 0.0 {
                    continue;
                }
                let doc_freq = *df.get(qt.as_str()).unwrap_or(&0) as f64;
                let idf = ((n - doc_freq + 0.5) / (doc_freq + 0.5) + 1.0).ln();
                score += idf * (tf * (k1 + 1.0)) / (tf + k1 * (1.0 - b + b * dl / avg_dl.max(1.0)));
            }
            if score > 0.0 {
                hits.push(ToolSearchHit {
                    server: tool.server.clone(),
                    name: tool.name.clone(),
                    ts_signature: tool.ts_signature.clone(),
                    score,
                });
            }
        }
        hits.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.name.cmp(&b.name))
        });
        hits.truncate(limit);
        hits
    }

    /// Server-grouped catalog hard-capped at `<= 2,000` tokens (~8,000 bytes).
    fn render_server_catalog(&self) -> String {
        if self.live_tools.is_empty() {
            return String::new();
        }
        let mut by_server: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for t in self.live_tools.values() {
            by_server.entry(&t.server).or_default().push(&t.name);
        }
        let max_bytes = MCP_CATALOG_MAX_TOKENS * 4;
        let mut out = String::from("<mcp_catalog>\n");
        for (server, names) in by_server {
            let line = format!("{server}: {}\n", names.join(", "));
            if out.len() + line.len() + 16 > max_bytes {
                out.push_str("...[truncated to 2000-token cap]\n");
                break;
            }
            out.push_str(&line);
        }
        out.push_str("</mcp_catalog>");
        out
    }

    /// Skill descriptions capped at `min(2% window, 5,000)` tokens ranked by 30-day usage decay.
    fn render_skill_catalog(&self) -> String {
        if self.live_skills.is_empty() {
            return String::new();
        }
        let budget_tokens = SKILL_CATALOG_MAX_TOKENS
            .min(((self.context_window_tokens as f64) * 0.02) as usize)
            .max(128);
        let max_bytes = budget_tokens * 4;
        let mut ranked: Vec<&SkillEntry> = self.live_skills.values().collect();
        ranked.sort_by(|a, b| {
            b.decayed_score()
                .total_cmp(&a.decayed_score())
                .then_with(|| a.name.cmp(&b.name))
        });
        let mut out = String::from("<available_skills>\n");
        for s in ranked {
            let full_line = format!("- {}: {}\n", s.name, s.description);
            if out.len() + full_line.len() + 24 <= max_bytes {
                out.push_str(&full_line);
            } else {
                // Extra skills cost only their name
                let name_only = format!("- {}\n", s.name);
                if out.len() + name_only.len() + 24 <= max_bytes {
                    out.push_str(&name_only);
                }
            }
        }
        out.push_str("</available_skills>");
        out
    }
}

fn tokenize(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_ascii_lowercase())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_freeze_keeps_prefix_100_percent_byte_identical_across_mid_window_mutations()
    -> Result<()> {
        let mut reg = McpRegistry::new(200_000)?;
        let initial_hash = reg.frozen_prefix_sha256().to_owned();
        let initial_tools = reg.frozen_tools_json().to_owned();

        // Register 70 MCP tools + skill + role change mid-window
        for i in 0..70 {
            reg.register_tool_mid_window(McpToolDef {
                server: format!("srv{}", i % 4),
                name: format!("tool_{i}"),
                description: format!("Search database table {i}"),
                input_schema: serde_json::json!({"type": "object"}),
                ts_signature: format!("tool_{i}(q: string): Result"),
                est_schema_tokens: 300,
            });
        }
        reg.upsert_skill_mid_window(SkillEntry {
            name: "rust-anything".to_owned(),
            description: "Strict Rust verification".to_owned(),
            uses_last_30d: 10.0,
            age_days: 1.0,
        });
        reg.record_role_change_mid_window("worker -> flash-v2");

        // Prefix MUST remain 100% byte-identical during the window!
        assert_eq!(reg.frozen_prefix_sha256(), initial_hash);
        assert_eq!(reg.frozen_tools_json(), initial_tools);
        let notices = reg.drain_trailing_notices();
        assert_eq!(notices.len(), 72);

        // BM25 search finds live tools immediately
        let hits = reg.tool_search("database table 42", 5);
        assert!(!hits.is_empty());
        assert_eq!(hits[0].name, "tool_42");

        // After epoch boundary, >64 tools auto-defer into Tool Search mode
        reg.unfreeze_for_next_epoch(2)?;
        assert!(reg.is_deferred_mode());
        assert!(reg.frozen_catalog_text().len() <= MCP_CATALOG_MAX_TOKENS * 4 + 64);
        Ok(())
    }
}
