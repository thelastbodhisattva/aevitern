use evitern_core::{EviternError, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::HashSet, path::Path};

const BASE32: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
type PatchRes<T> = std::result::Result<T, (&'static str, String)>;
type BlockOut = (String, &'static str, usize, usize);

fn strip_cr(s: &str) -> &str {
    s.strip_suffix('\r').unwrap_or(s)
}

fn strip_eol(s: &str) -> &str {
    s.strip_suffix('\n').map_or(s, strip_cr)
}

/// Computes a CRLF-normalized, content-only (unsalted) 2-char lowercase base32 BLAKE3 anchor hash.
/// Unsalted hashing allows ±64-line unique relocation across multi-hunk edits.
pub fn line_anchor_hash(_line_no: usize, raw_line: &str) -> String {
    let mut h = blake3::Hasher::new();
    h.update(strip_cr(strip_eol(raw_line)).as_bytes());
    let b = *h.finalize().as_bytes();
    let top = ((b[0] as usize) << 2) | ((b[1] as usize) >> 6);
    let (c0, c1) = (BASE32[(top >> 5) & 31] as char, BASE32[top & 31] as char);
    format!("{c0}{c1}")
}

fn fmt_lines(lines: &[&str], base: usize) -> String {
    let mut out = String::new();
    for (i, raw) in lines.iter().enumerate() {
        let (n, l) = (base + i, strip_cr(raw));
        let h = line_anchor_hash(n, l);
        out.push_str(&format!("{}{n}#{h}| {l}", if i > 0 { "\n" } else { "" }));
    }
    out
}

/// Formats lines starting at `start_line_1based` as `{line_no}#{2ch}| {line}`.
pub fn format_anchored_lines(content: &str, start_line_1based: usize) -> String {
    let lines: Vec<&str> = content.lines().collect();
    fmt_lines(&lines, start_line_1based.max(1))
}

/// Formats an anchored `±radius`-line window around `[start_1based, end_1based]`.
pub fn format_anchor_window(content: &str, s: usize, e: usize, radius: usize) -> String {
    let lines: Vec<&str> = content.lines().collect();
    let (n, st) = (lines.len(), s.max(1).min(lines.len()));
    let lo = st.saturating_sub(radius).max(1);
    let hi = e.max(st).min(n).saturating_add(radius).min(n);
    fmt_lines(&lines[lo - 1..hi], lo)
}

fn min_common_indent(text: &str) -> &str {
    let mut best: Option<&str> = None;
    for l in text.lines() {
        if l.trim().is_empty() {
            continue;
        }
        let ind = &l[..l.bytes().take_while(|&b| b == b' ' || b == b'\t').count()];
        best = Some(match best {
            None => ind,
            Some(prev) => {
                let k = prev
                    .bytes()
                    .zip(ind.bytes())
                    .take_while(|(a, b)| a == b)
                    .count();
                &prev[..k]
            }
        });
    }
    best.unwrap_or("")
}

/// Rebases leading indentation of `replacement` to match `existing_slice`, normalizing EOLs.
pub fn rebase_replacement_indent(slice: &str, repl: &str, use_crlf: bool) -> String {
    let eol = if use_crlf { "\r\n" } else { "\n" };
    let (src, rep) = (min_common_indent(slice), min_common_indent(repl));
    let mut out = String::with_capacity(repl.len() + 32);
    for (idx, raw) in repl.split('\n').enumerate() {
        out.push_str(if idx > 0 { eol } else { "" });
        let line = strip_cr(raw);
        if line.trim().is_empty() {
            continue;
        }
        if src == rep {
            out.push_str(line);
        } else if let Some(rest) = line.strip_prefix(rep) {
            out.push_str(&format!("{src}{rest}"));
        } else if let Some(delta) = src.strip_prefix(rep) {
            out.push_str(&format!("{delta}{line}"));
        } else if let Some(rest) = rep.strip_prefix(src).and_then(|d| line.strip_prefix(d)) {
            out.push_str(rest);
        } else {
            let z = line.bytes().zip(rep.bytes());
            let k = z.take_while(|(a, b)| a == b).count();
            out.push_str(&format!("{src}{}", &line[k..]));
        }
    }
    out
}

/// Zero-crate Python indentation guardrail for `.py` files.
pub fn check_python_indent_guard(path: &str, text: &str) -> std::result::Result<(), String> {
    let ext = Path::new(path).extension();
    if !ext.is_some_and(|e| e.eq_ignore_ascii_case("py")) {
        return Ok(());
    }
    let err = |l: usize, m: &str| Err(format!("python indent error at line {l}: {m}"));
    let mut stack = vec![0usize];
    let (mut tq, mut paren, mut cont, mut hdr) = (None::<u8>, 0usize, false, None::<usize>);
    for (idx, raw) in text.split('\n').enumerate() {
        let (lno, line) = (idx + 1, strip_cr(raw));
        let b = line.as_bytes();
        if tq.is_none() && paren == 0 && !cont {
            let n = b.iter().take_while(|&&c| c == b' ' || c == b'\t').count();
            let (lead, rest) = (&b[..n], &line[n..]);
            if !rest.is_empty() && !rest.starts_with('#') {
                if lead.contains(&b' ') && lead.contains(&b'\t') {
                    return err(lno, "mixed tabs and spaces");
                }
                let ind: usize = lead.iter().map(|&c| if c == b'\t' { 8 } else { 1 }).sum();
                let top = stack.last().copied().unwrap_or(0);
                if let Some(h) = hdr.take() {
                    if ind <= top {
                        return err(lno, &format!("expected indented block after line {h}"));
                    }
                    stack.push(ind);
                } else if ind > top {
                    return err(lno, "unexpected indent");
                } else {
                    stack.retain(|&v| v <= ind);
                    if stack.last().copied() != Some(ind) {
                        return err(lno, "dedent does not match any outer level");
                    }
                }
            }
        }
        let (mut i, mut last, mut bs) = (0, None::<u8>, false);
        while i < b.len() {
            if let Some(q) = tq {
                if b.get(i..i + 3) == Some(&[q, q, q]) {
                    (tq, last, i) = (None, Some(q), i + 3);
                } else {
                    i += 1 + usize::from(b[i] == b'\\' && i + 1 < b.len());
                }
                continue;
            }
            let c = b[i];
            match c {
                b'#' => break,
                b'"' | b'\'' if b.get(i..i + 3) == Some(&[c, c, c]) => {
                    (tq, last, i) = (Some(c), Some(c), i + 3);
                    continue;
                }
                b'"' | b'\'' => {
                    (last, i) = (Some(c), i + 1);
                    while i < b.len() && b[i] != c {
                        bs = b[i] == b'\\' && i + 1 >= b.len();
                        i += 1 + usize::from(b[i] == b'\\' && i + 1 < b.len());
                    }
                    i = (i + 1).min(b.len());
                    continue;
                }
                b'(' | b'[' | b'{' => paren += 1,
                b')' | b']' | b'}' => paren = paren.saturating_sub(1),
                _ => {}
            }
            last = (!c.is_ascii_whitespace()).then_some(c).or(last);
            i += 1;
        }
        cont = bs || (tq.is_none() && last == Some(b'\\'));
        if tq.is_none() && paren == 0 && !cont && last == Some(b':') {
            hdr = Some(lno);
        }
    }
    hdr.map_or(Ok(()), |h| err(h, "expected indented block"))
}

/// Parses an anchor token `"<line_1based>#<2ch_base32>"`.
pub fn parse_anchor(anchor: &str) -> PatchRes<(usize, String)> {
    let t = anchor.trim();
    let inv = || ("invalid_anchor", format!("malformed anchor '{t}'"));
    let (l, h) = t.split_once('#').ok_or_else(inv)?;
    let n: usize = l.trim().parse().map_err(|_| inv())?;
    let hash = h.trim().to_ascii_lowercase();
    let ok = n > 0 && hash.len() == 2 && hash.bytes().all(|b| BASE32.contains(&b));
    ok.then_some((n, hash)).ok_or_else(inv)
}

fn line_spans(text: &str) -> Vec<(usize, usize, usize, &str)> {
    let (mut spans, mut off) = (Vec::new(), 0);
    for seg in text.split_inclusive('\n') {
        let body = strip_eol(seg);
        spans.push((off, off + body.len(), off + seg.len(), body));
        off += seg.len();
    }
    spans
}

fn splice(s: &str, start: usize, end: usize, rep: &str) -> String {
    format!("{}{rep}{}", &s[..start], &s[end..])
}

type AnchorOut = (String, usize, usize);

fn relocate_anchor_pair(
    spans: &[(usize, usize, usize, &str)],
    sl: usize,
    sh: &str,
    el: usize,
    eh: &str,
) -> Option<(usize, usize)> {
    const WINDOW: usize = 64;
    let delta = el.saturating_sub(sl);
    let lo = sl.saturating_sub(WINDOW).max(1);
    let hi = sl.saturating_add(WINDOW).min(spans.len());
    let mut hits = Vec::new();
    for cand_sl in lo..=hi {
        let cand_el = cand_sl + delta;
        if cand_el > spans.len() {
            break;
        }
        if line_anchor_hash(cand_sl, spans[cand_sl - 1].3) == sh
            && line_anchor_hash(cand_el, spans[cand_el - 1].3) == eh
        {
            hits.push((cand_sl, cand_el));
        }
    }
    (hits.len() == 1).then(|| hits[0])
}

/// Applies a hash-anchored line-range edit, validating both endpoints (with ±64-line unique
/// relocation) and rebasing indentation.
pub fn apply_anchored_edit(s: &str, sa: &str, ea: &str, r: &str) -> PatchRes<AnchorOut> {
    let ((mut sl, sh), (mut el, eh)) = (parse_anchor(sa)?, parse_anchor(ea)?);
    let spans = line_spans(s);
    if sl > el || spans.is_empty() {
        let msg = format!("range {sl}..={el} out of 1..={}", spans.len());
        return Err(("invalid_anchor", msg));
    }
    let exact_ok = el <= spans.len()
        && line_anchor_hash(sl, spans[sl - 1].3) == sh
        && line_anchor_hash(el, spans[el - 1].3) == eh;
    if !exact_ok {
        if let Some((nsl, nel)) = relocate_anchor_pair(&spans, sl, &sh, el, &eh) {
            (sl, el) = (nsl, nel);
        } else if el > spans.len() {
            let msg = format!("range {sl}..={el} out of 1..={}", spans.len());
            return Err(("invalid_anchor", msg));
        } else {
            let act_s = line_anchor_hash(sl, spans[sl - 1].3);
            let act_e = line_anchor_hash(el, spans[el - 1].3);
            let msg = if act_s != sh {
                format!("start {sl}#{sh} drifted; current is {sl}#{act_s}")
            } else {
                format!("end {el}#{eh} drifted; current is {el}#{act_e}")
            };
            return Err(("anchor_mismatch", msg));
        }
    }
    if r.is_empty() {
        let (mut ds, de) = (spans[sl - 1].0, spans[el - 1].2);
        if de == s.len() && sl > 1 && !s.ends_with('\n') {
            ds = spans[sl - 2].1;
        }
        return Ok((splice(s, ds, de, ""), sl, sl));
    }
    let (start, body_end, crlf) = (spans[sl - 1].0, spans[el - 1].1, s.contains("\r\n"));
    let reb = rebase_replacement_indent(&s[start..body_end], strip_eol(r), crlf);
    let new_end = sl + reb.split('\n').count().saturating_sub(1);
    Ok((splice(s, start, body_end, &reb), sl, new_end))
}

/// Applies an exact (CRLF-normalized) or trimmed-line search/replace edit with relative-indentation rebasing.
pub fn apply_block_edit(s: &str, q: &str, r: &str) -> PatchRes<BlockOut> {
    if q.is_empty() {
        return Err(("invalid_arg", "search must be non-empty".into()));
    }
    let use_crlf = s.contains("\r\n");
    let norm_s: std::borrow::Cow<'_, str> = if use_crlf {
        std::borrow::Cow::Owned(s.replace("\r\n", "\n"))
    } else {
        std::borrow::Cow::Borrowed(s)
    };
    let norm_q: std::borrow::Cow<'_, str> = if q.contains("\r\n") {
        std::borrow::Cow::Owned(q.replace("\r\n", "\n"))
    } else {
        std::borrow::Cow::Borrowed(q)
    };
    let exact: Vec<(usize, &str)> = norm_s.match_indices(norm_q.as_ref()).collect();
    if exact.len() == 1 {
        let pos = exact[0].0;
        let sl = norm_s[..pos].bytes().filter(|&b| b == b'\n').count() + 1;
        let norm_r = r.replace("\r\n", "\n");
        let el = sl + norm_r.lines().count().saturating_sub(1);
        let spliced = splice(&norm_s, pos, pos + norm_q.len(), &norm_r);
        let out = if use_crlf {
            spliced.replace('\n', "\r\n")
        } else {
            spliced
        };
        return Ok((out, "exact", sl, el));
    }
    if exact.len() > 1 {
        let msg = format!("search matched {} locations", exact.len());
        return Err(("ambiguous_match", msg));
    }
    let (s_lines, spans): (Vec<&str>, _) = (norm_q.lines().map(str::trim).collect(), line_spans(s));
    let n = s_lines.len();
    let lim = spans.len().saturating_add(1).saturating_sub(n);
    let hits: Vec<_> = (0..lim)
        .filter(|&i| n > 0 && (0..n).all(|k| spans[i + k].3.trim() == s_lines[k]))
        .collect();
    if hits.is_empty() {
        return Err(("no_match", "search block not found".into()));
    }
    if hits.len() > 1 {
        let msg = format!("trimmed search matched {} locations", hits.len());
        return Err(("ambiguous_match", msg));
    }
    let (start, end) = (spans[hits[0]].0, spans[hits[0] + n - 1].1);
    let body = if norm_q.ends_with('\n') {
        strip_eol(r)
    } else {
        r
    };
    let reb = rebase_replacement_indent(&s[start..end], body, use_crlf);
    let sl = hits[0] + 1;
    let el = sl + reb.split('\n').count().saturating_sub(1);
    Ok((splice(s, start, end, &reb), "trimmed_lines", sl, el))
}

type SpanEdit = (usize, usize, String, &'static str, usize, usize);

/// Resolves a single edit against pre-image `c` into a byte span `(start, end, repl, mode, sl, el)`
/// so multiple non-overlapping hunks on the same file can be validated and spliced bottom-to-top.
pub(crate) fn resolve_edit_span(c: &str, e: &Value, h: Option<bool>) -> PatchRes<SpanEdit> {
    let get = |k: &str| e.get(k).and_then(Value::as_str);
    let repl = get("replace")
        .or_else(|| get("new_str"))
        .ok_or(("missing_arg", "replace required".into()))?;
    if let Some(sym) = get("symbol") {
        let path = get("path").unwrap_or("file.rs");
        let sel = sym.trim();
        let (want_scope, want_name) = match sel.rsplit_once("::") {
            Some((sc, nm)) => (Some(sc.trim()), nm.trim()),
            None => (None, sel),
        };
        let (syms, _) = crate::repo_map::extract_indexed_graph(path, c);
        let hits: Vec<_> = syms
            .iter()
            .filter(|s| {
                s.name == want_name
                    && want_scope.is_none_or(|ws| {
                        let sc = s.scope.as_str();
                        !sc.is_empty()
                            && (sc == ws || sc.ends_with(&format!("::{ws}")) || sc.contains(ws))
                    })
            })
            .collect();
        if hits.is_empty() {
            return Err(("no_match", format!("symbol '{sym}' not found in {path}")));
        }
        if hits.len() > 1 {
            return Err((
                "ambiguous_match",
                format!(
                    "symbol '{sym}' matched {} definitions in {path}",
                    hits.len()
                ),
            ));
        }
        let spans = line_spans(c);
        let sl = hits[0].start_line.clamp(1, spans.len().max(1));
        let el = hits[0].end_line.clamp(sl, spans.len().max(1));
        let (start, body_end, crlf) = (spans[sl - 1].0, spans[el - 1].1, c.contains("\r\n"));
        let reb = rebase_replacement_indent(&c[start..body_end], strip_eol(repl), crlf);
        let new_end = sl + reb.split('\n').count().saturating_sub(1);
        return Ok((start, body_end, reb, "symbol", sl, new_end));
    }
    let anchor = h.unwrap_or_else(|| get("start").or_else(|| get("start_anchor")).is_some());
    if anchor {
        let sa = get("start")
            .or_else(|| get("start_anchor"))
            .ok_or(("missing_arg", "start required".into()))?;
        let ea = get("end").or_else(|| get("end_anchor")).unwrap_or(sa);
        let ((mut sl, sh), (mut el, eh)) = (parse_anchor(sa)?, parse_anchor(ea)?);
        let spans = line_spans(c);
        if sl > el || spans.is_empty() {
            return Err((
                "invalid_anchor",
                format!("range {sl}..={el} out of 1..={}", spans.len()),
            ));
        }
        let exact_ok = el <= spans.len()
            && line_anchor_hash(sl, spans[sl - 1].3) == sh
            && line_anchor_hash(el, spans[el - 1].3) == eh;
        if !exact_ok {
            if let Some((nsl, nel)) = relocate_anchor_pair(&spans, sl, &sh, el, &eh) {
                (sl, el) = (nsl, nel);
            } else if el > spans.len() {
                return Err((
                    "invalid_anchor",
                    format!("range {sl}..={el} out of 1..={}", spans.len()),
                ));
            } else {
                let act_s = line_anchor_hash(sl, spans[sl - 1].3);
                let act_e = line_anchor_hash(el, spans[el - 1].3);
                let msg = if act_s != sh {
                    format!("start {sl}#{sh} drifted; current is {sl}#{act_s}")
                } else {
                    format!("end {el}#{eh} drifted; current is {el}#{act_e}")
                };
                return Err(("anchor_mismatch", msg));
            }
        }
        if repl.is_empty() {
            let (mut ds, de) = (spans[sl - 1].0, spans[el - 1].2);
            if de == c.len() && sl > 1 && !c.ends_with('\n') {
                ds = spans[sl - 2].1;
            }
            return Ok((ds, de, String::new(), "anchored", sl, sl));
        }
        let (start, body_end, crlf) = (spans[sl - 1].0, spans[el - 1].1, c.contains("\r\n"));
        let reb = rebase_replacement_indent(&c[start..body_end], strip_eol(repl), crlf);
        let new_end = sl + reb.split('\n').count().saturating_sub(1);
        return Ok((start, body_end, reb, "anchored", sl, new_end));
    }
    if let Some(q) = get("search").or_else(|| get("old_str")) {
        if q.is_empty() {
            return Err(("invalid_arg", "search must be non-empty".into()));
        }
        let use_crlf = c.contains("\r\n");
        let q_disk = if use_crlf {
            q.replace("\r\n", "\n").replace('\n', "\r\n")
        } else {
            q.replace("\r\n", "\n")
        };
        let exact: Vec<(usize, &str)> = c.match_indices(&q_disk).collect();
        if exact.len() == 1 {
            let pos = exact[0].0;
            let sl = c[..pos].bytes().filter(|&b| b == b'\n').count() + 1;
            let r_disk = if use_crlf {
                repl.replace("\r\n", "\n").replace('\n', "\r\n")
            } else {
                repl.replace("\r\n", "\n")
            };
            let el = sl + r_disk.lines().count().saturating_sub(1);
            return Ok((pos, pos + q_disk.len(), r_disk, "exact", sl, el));
        }
        if exact.len() > 1 {
            return Err((
                "ambiguous_match",
                format!("search matched {} locations", exact.len()),
            ));
        }
        let (s_lines, spans): (Vec<&str>, _) = (q.lines().map(str::trim).collect(), line_spans(c));
        let n = s_lines.len();
        let lim = spans.len().saturating_add(1).saturating_sub(n);
        let hits: Vec<_> = (0..lim)
            .filter(|&i| n > 0 && (0..n).all(|k| spans[i + k].3.trim() == s_lines[k]))
            .collect();
        if hits.is_empty() {
            return Err(("no_match", "search block not found".into()));
        }
        if hits.len() > 1 {
            return Err((
                "ambiguous_match",
                format!("trimmed search matched {} locations", hits.len()),
            ));
        }
        let (start, end) = (spans[hits[0]].0, spans[hits[0] + n - 1].1);
        let body = if q.ends_with('\n') {
            strip_eol(repl)
        } else {
            repl
        };
        let reb = rebase_replacement_indent(&c[start..end], body, use_crlf);
        let sl = hits[0] + 1;
        let el = sl + reb.split('\n').count().saturating_sub(1);
        return Ok((start, end, reb, "trimmed_lines", sl, el));
    }
    let m = ["start or search required", "search required"][usize::from(h == Some(false))];
    Err(("missing_arg", m.into()))
}

#[cfg(test)]
pub(crate) fn apply_edit(c: &str, e: &Value, h: Option<bool>) -> PatchRes<BlockOut> {
    let (s, end, rep, mode, sl, el) = resolve_edit_span(c, e, h)?;
    Ok((splice(c, s, end, &rep), mode, sl, el))
}

/// Non-blocking post-edit diagnostic hints (never hard-rejects valid polyglot edits).
pub(crate) fn collect_edit_guard_hints(n: &str, o: &str, u: &str, skip: bool) -> Vec<String> {
    if skip {
        return Vec::new();
    }
    let mut hints = Vec::new();
    if check_python_indent_guard(n, o).is_ok()
        && let Err(m) = check_python_indent_guard(n, u)
    {
        hints.push(format!("{n}: {m}"));
    }
    hints
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShadowHunk {
    pub file: String,
    pub hunk_index: usize,
    pub header: String,
    pub lines: Vec<String>,
    pub old_start: usize,
    pub old_count: usize,
    pub new_start: usize,
    pub new_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShadowFileDiff {
    pub path: String,
    pub original: String,
    pub proposed: String,
    pub unified_diff: String,
    pub hunks: Vec<ShadowHunk>,
    #[serde(default)]
    pub deleted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShadowOverlay {
    pub files: Vec<ShadowFileDiff>,
    pub non_file_ops: Vec<String>,
}

type Span = (usize, usize, usize, usize);
type HunkGroup = (usize, usize, usize, usize, Vec<Span>);

fn logical_lines(s: &str) -> Vec<&str> {
    s.split_inclusive('\n').map(strip_eol).collect()
}

fn diff_hunk_groups(a: &[&str], b: &[&str]) -> Vec<HunkGroup> {
    let pre = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let (ar, br) = (a[pre..].iter().rev(), b[pre..].iter().rev());
    let suf = ar.zip(br).take_while(|(x, y)| x == y).count();
    let (am, bm) = (&a[pre..a.len() - suf], &b[pre..b.len() - suf]);
    let (na, nb, mut edits) = (am.len(), bm.len(), Vec::new());
    if na.saturating_mul(nb) <= 2_500_000 {
        let w = nb + 1;
        let mut dp = vec![0u32; (na + 1) * w];
        for i in (0..na).rev() {
            for j in (0..nb).rev() {
                let diag = dp[(i + 1) * w + j + 1] + 1;
                let best = dp[(i + 1) * w + j].max(dp[i * w + j + 1]);
                dp[i * w + j] = if am[i] == bm[j] { diag } else { best };
            }
        }
        let (mut i, mut j) = (0usize, 0usize);
        while i < na || j < nb {
            if i < na && j < nb && am[i] == bm[j] {
                (i, j) = (i + 1, j + 1);
            } else {
                let (oa, na0) = (pre + i, pre + j);
                while (i < na || j < nb) && !(i < na && j < nb && am[i] == bm[j]) {
                    let take_a = i < na && (j == nb || dp[(i + 1) * w + j] >= dp[i * w + j + 1]);
                    if take_a { i += 1 } else { j += 1 }
                }
                edits.push((oa, pre + i, na0, pre + j));
            }
        }
    } else {
        edits.push((pre, pre + na, pre, pre + nb));
    }
    let mut groups: Vec<HunkGroup> = Vec::new();
    for ed in edits {
        let (ol, oh) = (ed.0.saturating_sub(3), (ed.1 + 3).min(a.len()));
        let (nl, nh) = (ed.2.saturating_sub(3), (ed.3 + 3).min(b.len()));
        match groups.last_mut() {
            Some(g) if g.4.last().is_some_and(|p| ed.0 <= p.1 + 6) => {
                (g.1, g.3) = (oh, nh);
                g.4.push(ed);
            }
            _ => groups.push((ol, oh, nl, nh, vec![ed])),
        }
    }
    groups
}

/// Formats a compact single-hunk unified diff between `before` and `after`.
pub fn compact_unified_diff(before: &str, after: &str) -> String {
    let (a, b): (Vec<&str>, Vec<&str>) = (before.lines().collect(), after.lines().collect());
    let (mut pre, mut suf) = (0usize, 0usize);
    while pre < a.len() && pre < b.len() && a[pre] == b[pre] {
        pre += 1;
    }
    while suf < a.len() - pre && suf < b.len() - pre && a[a.len() - 1 - suf] == b[b.len() - 1 - suf]
    {
        suf += 1;
    }
    let mut out = format!(
        "@@ -{},{} +{},{} @@",
        pre + 1,
        a.len() - pre - suf,
        pre + 1,
        b.len() - pre - suf
    );
    for l in &a[pre..a.len() - suf] {
        out.push_str("\n-");
        out.push_str(l);
    }
    for l in &b[pre..b.len() - suf] {
        out.push_str("\n+");
        out.push_str(l);
    }
    out
}

/// Computes deterministic multi-hunk unified diff (`3`-line context) and `ShadowHunk` entries.
pub fn compute_file_hunks(path: &str, original: &str, proposed: &str) -> ShadowFileDiff {
    let (a, b) = (logical_lines(original), logical_lines(proposed));
    let groups = diff_hunk_groups(&a, &b);
    let mut unified_diff = String::new();
    if !groups.is_empty() {
        unified_diff = format!("--- a/{path}\n+++ b/{path}");
    }
    let mut hunks = Vec::with_capacity(groups.len());
    for (hunk_index, (ol, oh, nl, nh, eds)) in groups.into_iter().enumerate() {
        let (old_count, new_count) = (oh - ol, nh - nl);
        let (old_start, new_start) = (ol + usize::from(oh > ol), nl + usize::from(nh > nl));
        let header = format!("@@ -{old_start},{old_count} +{new_start},{new_count} @@");
        let (mut lines, mut cur) = (Vec::with_capacity(old_count + new_count), ol);
        let mut add = |p: char, sl: &[&str]| sl.iter().for_each(|l| lines.push(format!("{p}{l}")));
        for (oa, ob, na, nb) in eds {
            add(' ', &a[cur..oa]);
            add('-', &a[oa..ob]);
            add('+', &b[na..nb]);
            cur = ob;
        }
        add(' ', &a[cur..oh]);
        unified_diff.push_str(&format!("\n{header}\n{}", lines.join("\n")));
        let file = path.to_owned();
        hunks.push(ShadowHunk {
            file,
            hunk_index,
            header,
            lines,
            old_start,
            old_count,
            new_start,
            new_count,
        });
    }
    let (path, original, proposed) = (path.to_owned(), original.to_owned(), proposed.to_owned());
    ShadowFileDiff {
        path,
        original,
        proposed,
        unified_diff,
        hunks,
        deleted: false,
    }
}

/// Reconstructs a file applying ONLY `accepted` hunk indices, preserving `\r\n` vs `\n`.
pub fn apply_selected_hunks(orig: &str, prop: &str, accepted: &[usize]) -> Result<String> {
    let (a, b) = (logical_lines(orig), logical_lines(prop));
    let groups = diff_hunk_groups(&a, &b);
    if let Some(&bad) = accepted.iter().find(|&&i| i >= groups.len()) {
        return Err(EviternError::Config(format!("hunk {bad} out of range")));
    }
    let acc: HashSet<usize> = accepted.iter().copied().collect();
    if acc.is_empty() {
        return Ok(orig.to_owned());
    }
    let crlf = orig.contains("\r\n") || (orig.is_empty() && prop.contains("\r\n"));
    let eol = ["\n", "\r\n"][usize::from(crlf)];
    let (mut out, mut cur, mut end_acc) = (Vec::with_capacity(a.len().max(b.len())), 0, false);
    for (hi, &(ol, oh, nl, nh, _)) in groups.iter().enumerate() {
        out.extend_from_slice(&a[cur..ol]);
        let take = acc.contains(&hi);
        out.extend_from_slice(if take { &b[nl..nh] } else { &a[ol..oh] });
        end_acc |= take && oh == a.len();
        cur = oh;
    }
    out.extend_from_slice(&a[cur..]);
    let end_s = [orig, prop][usize::from(end_acc || orig.is_empty())];
    let tail = ["", eol][usize::from(end_s.ends_with('\n'))];
    let body = || format!("{}{tail}", out.join(eol));
    Ok(out.is_empty().then(String::new).unwrap_or_else(body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anchors_are_crlf_invariant_and_windowed() {
        let lf = "fn a() {\n    1\n}\n";
        let crlf = "fn a() {\r\n    1\r\n}\r\n";
        assert_eq!(line_anchor_hash(2, "    1"), line_anchor_hash(2, "    1\r"));
        assert_eq!(
            line_anchor_hash(2, "    1\n"),
            line_anchor_hash(2, "    1\r\n")
        );
        assert_eq!(format_anchored_lines(lf, 1), format_anchored_lines(crlf, 1));
        let anchored = format_anchored_lines(lf, 10);
        assert!(anchored.starts_with("10#") && anchored.contains("| fn a() {"));
        assert_eq!(format_anchor_window(lf, 2, 2, 1).lines().count(), 3);
    }

    #[test]
    fn rebase_indent_preserves_relative_nesting_and_crlf() {
        let src = "        if ok:\r\n            return 1";
        let rep = "if ok:\n    x = 2\n    return x";
        assert_eq!(
            rebase_replacement_indent(src, rep, true),
            "        if ok:\r\n            x = 2\r\n            return x"
        );
    }

    #[test]
    fn python_indent_guard_accepts_valid_and_rejects_corrupt_dedents() {
        let ok = "def f(\n    a,\n    b,\n):\n    \"\"\"\ncol0\n\"\"\"\n    if a:\n        return b\n    return 0\n";
        assert!(check_python_indent_guard("m.py", ok).is_ok());
        assert!(
            check_python_indent_guard(
                "m.py",
                "def f():\n    if True:\n        x = 1\n  return x\n"
            )
            .is_err()
        );
        assert!(check_python_indent_guard("m.py", "def f():\nreturn 1\n").is_err());
        assert!(check_python_indent_guard("m.py", "def f():\n\t    return 1\n").is_err());
    }

    #[test]
    fn anchored_edit_validates_hashes_and_rebases() -> std::result::Result<(), String> {
        let src = "def f():\n    x = 1\n    return x\n";
        let a2 = format!("2#{}", line_anchor_hash(2, "    x = 1"));
        let a3 = format!("3#{}", line_anchor_hash(3, "    return x"));
        let (u, s, e) =
            apply_anchored_edit(src, &a2, &a3, "x = 2\nreturn x + 1").map_err(|(_, m)| m)?;
        assert_eq!(u, "def f():\n    x = 2\n    return x + 1\n");
        assert_eq!((s, e), (2, 3));
        assert_eq!(
            apply_anchored_edit(&u, &a2, &a3, "x = 3")
                .err()
                .map(|(c, _)| c),
            Some("anchor_mismatch")
        );
        Ok(())
    }

    #[test]
    fn shadow_hunks_multi_hunk_selective_apply_and_crlf() -> Result<()> {
        let base_lines: Vec<String> = (1..=20).map(|i| format!("line_{i:02}")).collect();
        let mut mod_lines = base_lines.clone();
        mod_lines[1] = "line_02_hunk0".into();
        mod_lines[17] = "line_18_hunk1".into();

        let mut h0_only = base_lines.clone();
        h0_only[1] = "line_02_hunk0".into();
        let mut h1_only = base_lines.clone();
        h1_only[17] = "line_18_hunk1".into();

        for eol in ["\n", "\r\n"] {
            let orig = format!("{}{eol}", base_lines.join(eol));
            let prop = format!("{}{eol}", mod_lines.join(eol));
            let exp_h0 = format!("{}{eol}", h0_only.join(eol));
            let exp_h1 = format!("{}{eol}", h1_only.join(eol));

            let diff = compute_file_hunks("src/demo.rs", &orig, &prop);
            assert_eq!(diff.path, "src/demo.rs");
            assert_eq!(diff.hunks.len(), 2);
            assert_eq!(diff.hunks[0].hunk_index, 0);
            assert_eq!(diff.hunks[1].hunk_index, 1);
            assert_eq!(diff.hunks[0].file, "src/demo.rs");
            assert_eq!(diff.hunks[0].old_start, 1);
            assert_eq!(diff.hunks[0].old_count, 5);
            assert_eq!(diff.hunks[0].new_start, 1);
            assert_eq!(diff.hunks[0].new_count, 5);
            assert_eq!(diff.hunks[0].header, "@@ -1,5 +1,5 @@");
            assert_eq!(diff.hunks[1].old_start, 15);
            assert_eq!(diff.hunks[1].old_count, 6);
            assert_eq!(diff.hunks[1].new_start, 15);
            assert_eq!(diff.hunks[1].new_count, 6);
            assert_eq!(diff.hunks[1].header, "@@ -15,6 +15,6 @@");
            assert!(
                diff.unified_diff
                    .starts_with("--- a/src/demo.rs\n+++ b/src/demo.rs\n@@ -1,5 +1,5 @@")
            );
            assert!(diff.unified_diff.contains("@@ -15,6 +15,6 @@"));

            // Accept hunk 0 only, reject hunk 1 -> exact hybrid preserving EOL.
            assert_eq!(apply_selected_hunks(&orig, &prop, &[0])?, exp_h0);
            // Accept hunk 1 only, reject hunk 0 -> exact hybrid preserving EOL.
            assert_eq!(apply_selected_hunks(&orig, &prop, &[1])?, exp_h1);
            // Accept none -> identical to original.
            assert_eq!(apply_selected_hunks(&orig, &prop, &[])?, orig);
            // Accept all -> identical to proposed.
            assert_eq!(apply_selected_hunks(&orig, &prop, &[0, 1])?, prop);
            // Out-of-range hunk index rejected cleanly.
            assert!(apply_selected_hunks(&orig, &prop, &[2]).is_err());
        }

        // Original CRLF preserved even if proposed uses LF.
        let orig_crlf = format!("{}\r\n", base_lines.join("\r\n"));
        let prop_lf = format!("{}\n", mod_lines.join("\n"));
        let hybrid = apply_selected_hunks(&orig_crlf, &prop_lf, &[0])?;
        assert!(hybrid.contains("\r\n"));
        assert_eq!(hybrid, format!("{}\r\n", h0_only.join("\r\n")));

        // Brand-new file and full deletion round-trips.
        let created = compute_file_hunks("new.rs", "", "a\nb\n");
        assert_eq!(created.hunks.len(), 1);
        assert_eq!(created.hunks[0].header, "@@ -0,0 +1,2 @@");
        assert_eq!(apply_selected_hunks("", "a\nb\n", &[0])?, "a\nb\n");
        assert_eq!(apply_selected_hunks("", "a\nb\n", &[])?, "");

        let deleted = compute_file_hunks("old.rs", "a\nb\n", "");
        assert_eq!(deleted.hunks.len(), 1);
        assert_eq!(deleted.hunks[0].header, "@@ -1,2 +0,0 @@");
        assert_eq!(apply_selected_hunks("a\nb\n", "", &[0])?, "");
        assert_eq!(apply_selected_hunks("a\nb\n", "", &[])?, "a\nb\n");
        Ok(())
    }

    #[test]
    fn wave1_polyglot_edit_torture_crlf_relocation_decorators_and_symbol_selector() -> Result<()> {
        // 1. CRLF exact match preserves \r\n without falling back to trimmed_lines
        let crlf_src = "fn a() {\r\n    let x = 1;\r\n    let y = 2;\r\n}\r\n";
        let (out, mode, _, _) = apply_block_edit(
            crlf_src,
            "    let x = 1;\n    let y = 2;",
            "    let x = 10;\n    let y = 20;",
        )
        .map_err(|(c, m)| EviternError::Runtime(format!("{c}: {m}")))?;
        assert_eq!(mode, "exact");
        assert!(out.contains("let x = 10;\r\n    let y = 20;\r\n"));
        assert!(!out.contains("10;\n"));

        // 2. Unsalted ±64-line anchor relocation across 5-hunk same-file edits
        let mut lines: Vec<String> = (1..=30).map(|i| format!("let v{i} = {i};")).collect();
        let src = format!("{}\n", lines.join("\n"));
        let anchors: Vec<String> = [3usize, 8, 14, 20, 26]
            .iter()
            .map(|&n| format!("{n}#{}", line_anchor_hash(n, &lines[n - 1])))
            .collect();
        let mut cur = src;
        for (idx, a) in anchors.iter().enumerate() {
            let (next, _, _) = apply_anchored_edit(
                &cur,
                a,
                a,
                &format!("let extra_{idx} = 0;\nlet updated_{idx} = {idx};"),
            )
            .map_err(|(c, m)| EviternError::Runtime(format!("{c}: {m}")))?;
            cur = next;
        }
        for idx in 0..5 {
            assert!(cur.contains(&format!("let updated_{idx} = {idx};")));
        }

        // 3. Minimum-common-indent rebasing (decorator + body)
        let py_slice = "    @decorator\n    def f(x):\n        return x\n";
        let py_rep = "@decorator\ndef f(x):\n    return x + 1";
        let reb = rebase_replacement_indent(py_slice, py_rep, false);
        assert_eq!(reb, "    @decorator\n    def f(x):\n        return x + 1");

        // 4. Polyglot JSX apostrophe, TS nested template, C++ raw string, Java """ never rejected
        for (p, code) in [
            (
                "a.tsx",
                "export const C = () => <div>Users' settings {`${xs.map(x => `(${x})`)}`}</div>;\n",
            ),
            (
                "a.cpp",
                "#ifdef FOO\nvoid f() {\n#else\nvoid f() {\n#endif\n  auto s = R\"d((unbalanced)d\";\n}\n",
            ),
            (
                "A.java",
                "class A { String s = \"\"\"\n  hello \"world\"\n  \"\"\"; }\n",
            ),
            ("a.py", "def f(x):\n    return f\"{f'({x})'}\"\n"),
        ] {
            let hints = collect_edit_guard_hints(p, "", code, false);
            assert!(hints.is_empty(), "unexpected hint for {p}: {hints:?}");
        }

        // 5. Optional symbol selector DSL (disambiguates ImplA::beta vs ImplB::beta)
        let rs_src = "struct ImplA;\nimpl ImplA {\n    pub fn beta() -> i32 {\n        1\n    }\n}\nstruct ImplB;\nimpl ImplB {\n    pub fn beta() -> i32 {\n        2\n    }\n}\n";
        let ed = serde_json::json!({
            "path": "src/lib.rs",
            "symbol": "ImplB::beta",
            "replace": "pub fn beta() -> i32 {\n    42\n}"
        });
        let (sym_out, sym_mode, _, _) = apply_edit(rs_src, &ed, None)
            .map_err(|(c, m)| EviternError::Runtime(format!("{c}: {m}")))?;
        assert_eq!(sym_mode, "symbol");
        assert!(sym_out.contains("42") && sym_out.contains("1"));
        lines.clear();
        Ok(())
    }
}
