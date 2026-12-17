//! Review diagnostics in the local rotating log. Construct events lazily and select
//! individual metadata fields. Prompts, tool arguments, responses and errors can contain code.
use crate::forge::Pr;
use crate::util;
use serde_json::{json, Value};

pub(crate) fn emit(pr: &Pr, event: &'static str, data: impl FnOnce() -> Value) {
    if util::debug_enabled() {
        // Sample the worker at event boundaries only, including concurrent reviews.
        #[cfg(windows)]
        let private_bytes = crate::diagnostics::process_memory().map(|m| m.PrivateUsage);
        #[cfg(not(windows))]
        let private_bytes: Option<usize> = None;
        crate::debug!(
            "{}",
            json!({
                "event": event,
                "pr": pr.key(),
                "head": pr.head,
                "pid": std::process::id(),
                "process_private_bytes": private_bytes,
                "time_ms": chrono::Utc::now().timestamp_millis(),
                "data": data()
            })
        );
    }
}

pub(crate) fn verdict(v: &super::Verdict) -> Value {
    let counts = super::SEVERITIES.map(|level| {
        let n = v.findings.iter().filter(|f| f.severity == level).count();
        (level, n)
    });
    json!({
        "engine": v.meta.engine, "model": v.meta.model,
        "duration_s": v.meta.duration_s, "turns": v.meta.turns,
        "input_tokens": v.meta.input_tokens, "output_tokens": v.meta.output_tokens,
        "cached_tokens": v.meta.cached_tokens, "partial_usage": v.meta.partial_usage,
        "severity": std::collections::BTreeMap::from(counts),
        "introduced": v.findings.iter().filter(|f| f.introduced_by_pr).count(),
        "resolved": v.resolved.len(), "unseen": v.meta.unseen.len(),
        "unseen_minor": v.meta.unseen_minor.len(),
        "approve_recommended": v.approve_recommended,
        "unable": !v.unable_reason.is_empty()
    })
}

pub(crate) fn reason_codes(reasons: &[String]) -> Vec<&str> {
    reasons
        .iter()
        .map(|r| r.split(':').next().unwrap_or_default())
        .collect()
}

pub(crate) fn tool(
    pr: &Pr,
    request: u64,
    name: &str,
    status: &str,
    bytes: usize,
    elapsed: std::time::Duration,
) {
    emit(pr, "api.tool", || {
        let tool = match name {
            "get_diff" | "read_file" | "search" | "list_dir" => name,
            _ => "unknown",
        };
        json!({"request": request, "tool": tool, "status": status,
            "result_bytes": bytes, "elapsed_us": elapsed.as_micros()})
    });
}
