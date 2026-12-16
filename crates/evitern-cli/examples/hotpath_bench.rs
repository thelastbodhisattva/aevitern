use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::BTreeMap;
use std::hint::black_box;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use evitern_core::{
    Config, DurableStepLedger, McpRegistry, McpToolDef, OptChatEngine, PrefixBlock, PromptEnvelope,
    ReplayPolicy, SecretScrubber, ToolEffectState, TranscriptKind,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

struct CountingAlloc;

static ALLOC_COUNT: AtomicU64 = AtomicU64::new(0);
static ALLOC_BYTES: AtomicU64 = AtomicU64::new(0);

#[expect(
    unsafe_code,
    reason = "Benchmark-only counting global allocator delegating to System"
)]
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        ALLOC_BYTES.fetch_add(layout.size() as u64, Ordering::Relaxed);
        // SAFETY: delegates directly to System allocator with identical layout.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: delegates directly to System allocator with matching ptr/layout.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        ALLOC_BYTES.fetch_add(new_size as u64, Ordering::Relaxed);
        // SAFETY: delegates directly to System allocator.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

fn reset_alloc() {
    ALLOC_COUNT.store(0, Ordering::Relaxed);
    ALLOC_BYTES.store(0, Ordering::Relaxed);
}

fn snap_alloc() -> (u64, u64) {
    (
        ALLOC_COUNT.load(Ordering::Relaxed),
        ALLOC_BYTES.load(Ordering::Relaxed),
    )
}

#[derive(serde::Serialize)]
struct BenchRow {
    name: String,
    iters: usize,
    median_ns: u64,
    p95_ns: u64,
    allocs_per_op: f64,
    bytes_per_op: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<serde_json::Value>,
}

fn run_bench<F: FnMut()>(name: &str, warmup: usize, iters: usize, mut f: F) -> BenchRow {
    for _ in 0..warmup {
        f();
    }
    let mut times = Vec::with_capacity(iters);
    let mut total_allocs = 0u64;
    let mut total_bytes = 0u64;
    for _ in 0..iters {
        reset_alloc();
        let t0 = Instant::now();
        f();
        let dt = t0.elapsed().as_nanos() as u64;
        let (ac, ab) = snap_alloc();
        times.push(dt);
        total_allocs = total_allocs.saturating_add(ac);
        total_bytes = total_bytes.saturating_add(ab);
    }
    times.sort_unstable();
    let median_ns = times[times.len() / 2];
    let p95_ns = times[(times.len() * 95) / 100];
    BenchRow {
        name: name.to_owned(),
        iters,
        median_ns,
        p95_ns,
        allocs_per_op: total_allocs as f64 / iters as f64,
        bytes_per_op: total_bytes as f64 / iters as f64,
        detail: None,
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut rows = Vec::new();

    // 1. SecretScrubber (clean 64 KiB + secret-bearing 64 KiB)
    let scrubber = SecretScrubber::new()?;
    let clean_line = "sha256=e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 status=ok elapsed_ms=14\n";
    let clean_64k = clean_line.repeat(700);
    let synth_key = concat!("sk-", "proj-", "AbCdEf1234567890GhIjKlMnOpQrStUv");
    let dirty_64k = format!("{clean_64k}api_key={synth_key}\n");
    rows.push(run_bench("scrubber_clean_64k", 5, 50, || {
        let out = scrubber.scrub(black_box(&clean_64k));
        black_box(out);
    }));
    rows.push(run_bench("scrubber_clean_64k_cow", 5, 50, || {
        let out = scrubber.scrub_cow(black_box(&clean_64k));
        black_box(out);
    }));
    rows.push(run_bench("scrubber_dirty_64k", 5, 50, || {
        let out = scrubber.scrub(black_box(&dirty_64k));
        black_box(out);
    }));

    // 2. BM25 deferred tool_search over 256-tool catalog
    let mut mcp = McpRegistry::new(128_000)?;
    for i in 0..256usize {
        mcp.register_tool_mid_window(McpToolDef {
            server: format!("srv_{}", i % 8),
            name: format!("tool_search_metric_{i}"),
            description: format!(
                "Query telemetry database table {i} for latency p95 throughput and cache hit ratio"
            ),
            input_schema: serde_json::json!({"type": "object", "properties": {"id": {"type": "string"}}}),
            ts_signature: format!("tool_search_metric_{i}(id: string): Promise<Result>"),
            est_schema_tokens: 280,
        });
    }
    mcp.unfreeze_at_epoch(2)?;
    rows.push(run_bench("mcp_bm25_search_256", 10, 200, || {
        let hits = mcp.tool_search(black_box("telemetry cache hit latency p95"), 8);
        black_box(hits);
    }));
    rows.push(run_bench("mcp_bm25_search_refs_256", 10, 200, || {
        let hits = mcp.tool_search_refs(black_box("telemetry cache hit latency p95"), 8);
        black_box(hits);
    }));
    let mut refs_out = Vec::with_capacity(16);
    rows.push(run_bench("mcp_bm25_search_refs_into_256", 10, 200, || {
        mcp.tool_search_refs_into(
            black_box("telemetry cache hit latency p95"),
            8,
            &mut refs_out,
        );
        black_box(refs_out.len());
    }));

    // 3. PrefixTracker SHA-256 hashing over 16 KiB envelope
    let env = PromptEnvelope {
        session_id: "bench-sess".to_owned(),
        epoch_id: 1,
        tools_json: "{\"tools\":[\"codemode\",\"tool_search\"]}".repeat(60),
        system_prompt: "Deterministic coding agent system prompt. ".repeat(120),
        frozen_memory_view: "Pinned constraint: preserve KV cache prefix.\n".repeat(180),
        sealed_optchat_blocks: (0..16)
            .map(|i| PrefixBlock {
                label: format!("blk-{i}"),
                content: format!("Sealed summary block {i}: ").repeat(8),
            })
            .collect(),
        raw_followup: vec![PrefixBlock {
            label: "user".to_owned(),
            content: "Fix the bug cleanly.".to_owned(),
        }],
    };
    rows.push(run_bench("prefix_sha256_16k", 20, 500, || {
        let h = black_box(&env).prefix_sha256();
        black_box(h);
    }));
    let inc_hasher = env.incremental_hasher();
    let tail_block = [PrefixBlock {
        label: "blk-16".to_owned(),
        content: "Sealed summary block 16: incremental update.".to_owned(),
    }];
    rows.push(run_bench("prefix_sha256_16k_incremental", 20, 500, || {
        let h = black_box(&inc_hasher).digest_with_tail(black_box(&tail_block));
        black_box(h);
    }));
    rows.push(run_bench(
        "prefix_sha256_16k_incremental_buf",
        20,
        500,
        || {
            let h = black_box(&inc_hasher).digest_hex_buf();
            black_box(h);
        },
    ));

    // 4. OptChat push 200 messages + sawtooth merge + zoom
    rows.push(run_bench("optchat_push_200_msgs", 3, 25, || {
        let mut eng = OptChatEngine::new(128_000, 0.6).with_sawtooth_bounds(4_096, 8_192);
        for i in 0..200u64 {
            eng.push_message(
                i,
                "assistant",
                "Completed unit test verification and updated patch cleanly.",
            );
            if i % 32 == 31 {
                let _ = eng.maybe_sawtooth_merge();
            }
        }
        black_box(eng.view_bytes());
    }));

    // 5. DurableStepLedger in-memory SQLite WAL tool-effect commit + recovery
    let mut mem_ledger = DurableStepLedger::open_in_memory()?;
    mem_ledger.admit_session("bench-s1", "req-1", "deadbeef")?;
    let mut call_idx = 0u64;
    rows.push(run_bench("ledger_effect_inmem", 20, 300, || {
        call_idx += 1;
        let cid = format!("call-{call_idx}");
        let _ =
            mem_ledger.begin_tool_effect("bench-s1", &cid, "read_file", "{}", ReplayPolicy::Safe);
        let _ = mem_ledger.settle_tool_effect(
            &cid,
            ToolEffectState::Succeeded,
            Some("{\"ok\":true}"),
            None,
            None,
        );
    }));

    // 6. DurableStepLedger on-disk SQLite WAL synchronous=FULL (physical fsync floor benchmark)
    let disk_dir =
        std::env::temp_dir().join(format!("evitern_bench_wal_{}", evitern_core::unique_id()));
    std::fs::create_dir_all(&disk_dir)?;
    let mut disk_ledger = DurableStepLedger::open(&disk_dir.join("ledger.sqlite"))?;
    disk_ledger.admit_session("disk-s1", "req-1", "deadbeef")?;
    let mut disk_idx = 0u64;
    rows.push(run_bench("ledger_effect_disk_full_fsync", 2, 15, || {
        disk_idx += 1;
        let cid = format!("dcall-{disk_idx}");
        let _ = disk_ledger.begin_tool_effect(
            "disk-s1",
            &cid,
            "write_file",
            "{}",
            ReplayPolicy::Unsafe,
        );
        let _ = disk_ledger.settle_tool_effect(
            &cid,
            ToolEffectState::Succeeded,
            Some("{\"ok\":true}"),
            None,
            None,
        );
    }));

    // 7. BLAKE3 CAS commit (32 files x 4 KiB = 128 KiB) + write_paths confinement check
    let mut cas_ledger = DurableStepLedger::open_in_memory()?;
    let mut files = BTreeMap::new();
    let mut reads = std::collections::BTreeSet::new();
    for i in 0..32usize {
        let p = format!("src/mod_{i:02}.rs");
        reads.insert(p.clone());
        files.insert(p, vec![(i as u8).wrapping_add(b'a'); 4096]);
    }
    let patch = evitern_core::LayerFsPatch {
        session_id: "bench".to_owned(),
        worker_id: "w".to_owned(),
        write_paths: vec!["src".to_owned()],
        read_set: reads,
        writes: files,
        conflict_policy: evitern_core::ConflictPolicy::LastWriterWins,
    };
    let empty_bases = BTreeMap::new();
    rows.push(run_bench("cas_commit_32x4k_inmem", 5, 50, || {
        if let Ok(c) = cas_ledger.commit_layerfs_patch(&patch, &empty_bases) {
            black_box(c);
        }
    }));
    rows.push(run_bench("cas_storage_32x4k_ratio", 3, 25, || {
        if let Ok(mut fresh) = DurableStepLedger::open_in_memory()
            && let Ok(c) = fresh.commit_layerfs_patch(&patch, &empty_bases)
        {
            black_box(c);
        }
    }));

    // 8. SSE byte-buffer line framing (zero-copy SseCursorFramer: 1,000 SSE events split across 64-byte chunks)
    let sse_event = "data: {\"choices\":[{\"delta\":{\"content\":\"token\"}}]}\n\n";
    let sse_payload = sse_event.repeat(1_000);
    rows.push(run_bench(
        "sse_frame_1000_events_baseline_drain",
        3,
        25,
        || {
            let mut framer = evitern_runtime::SseCursorFramer::default();
            let mut count = 0usize;
            for chunk in sse_payload.as_bytes().chunks(64) {
                framer.push_chunk(chunk, |data| {
                    if !data.is_empty() {
                        count += 1;
                    }
                });
            }
            framer.finish(|data| {
                if !data.is_empty() {
                    count += 1;
                }
            });
            black_box(count);
        },
    ));

    // 9. Ratatui TestBackend 120x40 frame render + transcript append baseline
    let mut t_ledger = DurableStepLedger::open_in_memory()?;
    t_ledger.admit_session("tr-s1", "req-1", "deadbeef")?;
    let mut t_idx = 0u64;
    rows.push(run_bench("ledger_append_transcript_inmem", 20, 300, || {
        t_idx += 1;
        let _ = t_ledger.append_transcript(
            "tr-s1",
            TranscriptKind::Assistant,
            "Short assistant response.",
        );
    }));
    let cfg = Config::default();
    let backend = TestBackend::new(120, 40);
    let mut term = Terminal::new(backend)?;
    rows.push(run_bench("tui_frame_layout_120x40", 10, 200, || {
        let _ = term.draw(|f| {
            let area = f.area();
            let block = ratatui::widgets::Block::default()
                .title(format!("aevitern [{:?}]", cfg.orchestration.mode))
                .borders(ratatui::widgets::Borders::ALL);
            f.render_widget(block, area);
        });
    }));
    let dirty = false;
    rows.push(run_bench("tui_hud_dirty_skip_120x40", 10, 200, || {
        if black_box(dirty) {
            let _ = term.draw(|f| {
                let area = f.area();
                let block = ratatui::widgets::Block::default()
                    .title(format!("aevitern [{:?}]", cfg.orchestration.mode))
                    .borders(ratatui::widgets::Borders::ALL);
                f.render_widget(block, area);
            });
        }
    }));

    let _ = std::fs::remove_dir_all(&disk_dir);

    // 10. Real Rust source CAS storage benchmark (actual SQLite DB file size vs raw uncompressed bytes)
    let mut real_rust_files = BTreeMap::new();
    let mut real_reads = std::collections::BTreeSet::new();
    let mut raw_rust_bytes = 0usize;
    if let Ok(entries) = std::fs::read_dir("crates/evitern-core/src") {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|s| s.to_str()) == Some("rs")
                && let Ok(bytes) = std::fs::read(&p)
            {
                let rel = format!(
                    "src/{}",
                    p.file_name().and_then(|s| s.to_str()).unwrap_or("file.rs")
                );
                raw_rust_bytes += bytes.len();
                real_reads.insert(rel.clone());
                real_rust_files.insert(rel, bytes);
            }
        }
    }
    let cas_disk_dir =
        std::env::temp_dir().join(format!("evitern_cas_real_{}", evitern_core::unique_id()));
    std::fs::create_dir_all(&cas_disk_dir)?;
    let cas_db_path = cas_disk_dir.join("real_rust_cas.sqlite");
    let t_cas = Instant::now();
    let real_patch = evitern_core::LayerFsPatch {
        session_id: "bench-real".to_owned(),
        worker_id: "w".to_owned(),
        write_paths: vec!["src".to_owned()],
        read_set: real_reads,
        writes: real_rust_files,
        conflict_policy: evitern_core::ConflictPolicy::LastWriterWins,
    };
    {
        let mut real_ledger = DurableStepLedger::open(&cas_db_path)?;
        let _ = real_ledger.commit_layerfs_patch(&real_patch, &empty_bases)?;
    }
    let cas_ns = t_cas.elapsed().as_nanos() as u64;
    let sqlite_db_bytes = std::fs::metadata(&cas_db_path)?.len() as usize;
    let _ = std::fs::remove_dir_all(&cas_disk_dir);
    let storage_cut_pct = if raw_rust_bytes > 0 {
        ((1.0 - (sqlite_db_bytes as f64 / raw_rust_bytes as f64)) * 100.0 * 100.0).round() / 100.0
    } else {
        0.0
    };
    rows.push(BenchRow {
        name: "cas_storage_real_rust_bytes".to_owned(),
        iters: 1,
        median_ns: cas_ns,
        p95_ns: cas_ns,
        allocs_per_op: 0.0,
        bytes_per_op: sqlite_db_bytes as f64,
        detail: Some(serde_json::json!({
            "files_count": real_patch.writes.len(),
            "raw_rust_bytes": raw_rust_bytes,
            "sqlite_db_bytes": sqlite_db_bytes,
            "storage_reduction_pct": storage_cut_pct,
        })),
    });

    // 11. Wire bandwidth: 256 inline MCP tool schemas vs deferred tool_search JSON wire bytes
    let t_bw = Instant::now();
    let inline_tools: Vec<serde_json::Value> = (0..256usize)
        .map(|i| {
            serde_json::json!({
                "type": "function",
                "function": {
                    "name": format!("srv_{}__tool_search_metric_{i}", i % 8),
                    "description": format!("Query telemetry database table {i} for latency p95 throughput and cache hit ratio"),
                    "parameters": {"type": "object", "properties": {"id": {"type": "string"}}}
                }
            })
        })
        .collect();
    let inline_256_bytes = serde_json::to_vec(&inline_tools)?.len();
    let deferred_schema = serde_json::json!([{
        "type": "function",
        "function": {
            "name": "tool_search",
            "description": "BM25 search over deferred MCP tool catalog",
            "parameters": {"type": "object", "properties": {"query": {"type": "string"}, "limit": {"type": "integer"}}, "required": ["query"]}
        }
    }]);
    let deferred_bytes = serde_json::to_vec(&deferred_schema)?.len();
    let bw_ns = t_bw.elapsed().as_nanos() as u64;
    let bw_cut_pct = if inline_256_bytes > 0 {
        ((1.0 - (deferred_bytes as f64 / inline_256_bytes as f64)) * 100.0 * 100.0).round() / 100.0
    } else {
        0.0
    };
    rows.push(BenchRow {
        name: "bandwidth_deferred_vs_inline_bytes".to_owned(),
        iters: 1,
        median_ns: bw_ns,
        p95_ns: bw_ns,
        allocs_per_op: 0.0,
        bytes_per_op: deferred_bytes as f64,
        detail: Some(serde_json::json!({
            "inline_256_bytes": inline_256_bytes,
            "deferred_tool_search_bytes": deferred_bytes,
            "bandwidth_reduction_pct": bw_cut_pct,
        })),
    });

    println!("{}", serde_json::to_string_pretty(&rows)?);
    Ok(())
}
