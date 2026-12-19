use std::time::Duration;

use serde_json::json;
use strimserver_cli::llm::preflight::{QuotaWindow, UsageSnapshot};
use strimserver_cli::llm::{OpenCodeUsage, StreamMetadata, UsageMetadata};
use strimserver_cli::stats::{
    SessionStats, format_assistant_step, format_session_summary, format_tool_step,
    format_wall_clock,
};

fn usage_snapshot() -> UsageSnapshot {
    UsageSnapshot {
        rolling: QuotaWindow {
            status: "ok".to_owned(),
            percent: 12.5,
            resets_at: "2026-12-19T12:00:00Z".to_owned(),
        },
        weekly: QuotaWindow {
            status: "warning".to_owned(),
            percent: 80.0,
            resets_at: "2026-12-25T00:00:00Z".to_owned(),
        },
        monthly: QuotaWindow {
            status: "ok".to_owned(),
            percent: 45.25,
            resets_at: "2027-01-01T00:00:00Z".to_owned(),
        },
    }
}

#[test]
fn assistant_step_formats_missing_fields() {
    let metadata = StreamMetadata::default();
    let block = format_assistant_step(1, Duration::from_millis(1234), None, &metadata);
    let expected = concat!(
        "── assistant step 1 · 1.23s ──\n",
        "   tokens  in 0 (cached 0, uncached 0)  out 0 (reasoning 0)  total 0\n",
        "   finish  -   cost $0 (unknown, allowance n/a)   log -   req -",
    );
    assert_eq!(block, expected);
}

#[test]
fn assistant_step_formats_all_optional_fields() {
    let metadata = StreamMetadata {
        http_status: 200,
        log_id: Some("log-abc".to_owned()),
        response_id: Some("resp-xyz".to_owned()),
        model: Some("test-model".to_owned()),
        finish_reason: Some("tool_calls".to_owned()),
        usage: UsageMetadata {
            prompt_tokens: 100,
            completion_tokens: 20,
            total_tokens: 120,
            cached_tokens: 40,
            cache_write_tokens: 7,
            reasoning_tokens: 5,
            cost: Some(0.0012),
            opencode: Some(OpenCodeUsage {
                billing_source: Some("subscription".to_owned()),
                list_cost: Some(0.002),
                estimated: Some(false),
                allowance: Some(json!(12.5)),
                tokens: Some(strimserver_cli::llm::OpenCodeTokens {
                    input: 100,
                    output: 20,
                    reasoning: 5,
                    cache_read: 40,
                    cache_write_5m: 7,
                    cache_write_1h: 0,
                }),
            }),
        },
        rate_limit_headers: vec![("x-ratelimit-remaining".to_owned(), "3".to_owned())],
        retry_after: Some("4".to_owned()),
        retry_after_ms: None,
    };
    let block = format_assistant_step(
        3,
        Duration::from_millis(2050),
        Some(Duration::from_millis(250)),
        &metadata,
    );
    let expected = concat!(
        "── assistant step 3 · 2.05s ──\n",
        "   tokens  in 100 (cached 40, uncached 60)  out 20 (reasoning 5)  total 120  cache-write 7  ttft 0.25s\n",
        "   finish  tool_calls   cost $0.0012 (subscription, allowance $12.5)   log log-abc   req resp-xyz   http 200   retry=4   x-ratelimit-remaining=3\n",
        "   opencode  input 100  output 20  reasoning 5  cache-read 40  cache-write-5m 7  cache-write-1h 0  estimated false",
    );
    assert_eq!(block, expected);
}

#[test]
fn tool_step_formats_ok_and_error() {
    assert_eq!(
        format_tool_step(2, "current_time", Duration::from_millis(12), true),
        "── tool step 2 · current_time · 0.01s · ok ──"
    );
    assert_eq!(
        format_tool_step(5, "strimserver_status", Duration::from_millis(1040), false),
        "── tool step 5 · strimserver_status · 1.04s · error ──"
    );
}

#[test]
fn wall_clock_formats_hours_minutes_seconds() {
    assert_eq!(format_wall_clock(Duration::from_secs(0)), "00:00:00");
    assert_eq!(format_wall_clock(Duration::from_secs(3723)), "01:02:03");
    assert_eq!(format_wall_clock(Duration::from_secs(90061)), "25:01:01");
}

#[test]
fn summary_formats_zero_stats_and_quota() {
    let stats = SessionStats::new();
    let summary = format_session_summary(
        &stats,
        Duration::from_secs(0),
        &Ok(usage_snapshot()),
    );
    let expected = concat!(
        "── session summary · wall 00:00:00 ──\n",
        "   turns 0   assistant steps 0   tool calls 0\n",
        "   tokens  in 0 (cached 0, uncached 0)  out 0 (reasoning 0)  total 0\n",
        "   cost    $0 (unknown, allowance n/a)\n",
        "   usage   rolling 12.5% ok (resets 2026-12-19T12:00:00Z)  weekly 80% warning (resets 2026-12-25T00:00:00Z)  monthly 45.25% ok (resets 2027-01-01T00:00:00Z)\n",
        "   tools   none",
    );
    assert_eq!(summary, expected);
}

#[test]
fn summary_accumulates_tools_and_reports_usage_unavailable() {
    let mut stats = SessionStats::new();
    stats.record_turn();
    stats.record_turn();
    let metadata = StreamMetadata {
        usage: UsageMetadata {
            prompt_tokens: 10,
            completion_tokens: 4,
            total_tokens: 14,
            cached_tokens: 2,
            reasoning_tokens: 1,
            cost: Some(0.0003),
            opencode: Some(OpenCodeUsage {
                billing_source: Some("allowance".to_owned()),
                list_cost: None,
                estimated: None,
                allowance: Some(json!(5)),
                tokens: None,
            }),
            ..UsageMetadata::default()
        },
        ..StreamMetadata::default()
    };
    stats.record_assistant(&metadata);
    stats.record_assistant(&metadata);
    stats.record_tool("current_time", Duration::from_millis(120), true);
    stats.record_tool("strimserver_status", Duration::from_millis(500), true);
    stats.record_tool("current_time", Duration::from_millis(20), false);
    let summary = format_session_summary(
        &stats,
        Duration::from_secs(3723),
        &Err("connection refused".to_owned()),
    );
    assert!(summary.contains("── session summary · wall 01:02:03 ──"));
    assert!(summary.contains("   turns 2   assistant steps 2   tool calls 3"));
    assert!(summary.contains(
        "   tokens  in 20 (cached 4, uncached 16)  out 8 (reasoning 2)  total 28"
    ));
    assert!(summary.contains("   cost    $0.0006 (allowance, allowance $5)"));
    assert!(summary.contains("   usage unavailable (connection refused)"));
    assert!(summary.contains(
        "   tools   current_time x2 0.14s · strimserver_status x1 0.50s"
    ));
}

#[test]
fn stats_step_counter_is_monotonic_and_shared() {
    let mut stats = SessionStats::new();
    assert_eq!(stats.begin_step(), 1);
    stats.record_tool("current_time", Duration::from_millis(1), true);
    assert_eq!(stats.begin_step(), 2);
    stats.record_assistant(&StreamMetadata::default());
    assert_eq!(stats.begin_step(), 3);
    assert_eq!(stats.step_counter, 3);
    assert_eq!(stats.assistant_steps, 1);
    assert_eq!(stats.tool_calls, 1);
}
