//! `/usage`: subscription limits for Claude (the Claude Code login) and Codex (Feather's login).
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::Value;
use std::{
    env, fs,
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const CLAUDE_URL: &str = "https://api.anthropic.com/api/oauth/usage";

/// One subscription: its plan name and how much of each rate-limit window is used.
pub struct Plan {
    pub name: Option<String>,
    pub limits: Vec<Limit>,
}

pub struct Limit {
    pub label: String,
    pub percent: f64,
    /// Seconds until the window resets.
    pub resets_in: Option<i64>,
}

/// Both providers, fetched in parallel.
pub fn report() -> [(&'static str, Result<Plan>); 2] {
    std::thread::scope(|s| {
        let claude = s.spawn(claude);
        let codex = codex();
        let claude = claude
            .join()
            .unwrap_or_else(|_| Err(anyhow!("usage lookup panicked")));
        [("Claude", claude), ("Codex", codex)]
    })
}

fn claude() -> Result<Plan> {
    let dir = env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".claude")))
        .context("no HOME")?;
    let not_signed_in = "not signed in (run claude and /login)";
    let text = fs::read_to_string(dir.join(".credentials.json")).context(not_signed_in)?;
    let cred: Value = serde_json::from_str(&text).context("invalid .credentials.json")?;
    let oauth = &cred["claudeAiOauth"];
    let token = oauth["accessToken"].as_str().context(not_signed_in)?;
    if oauth["expiresAt"]
        .as_i64()
        .is_some_and(|ms| ms / 1000 < now())
    {
        bail!("login expired; run claude once to refresh it");
    }
    let data = get(
        CLAUDE_URL,
        &[
            ("Authorization", &format!("Bearer {token}")),
            ("anthropic-beta", "oauth-2025-04-20"),
        ],
    )?;
    Ok(Plan {
        name: oauth["subscriptionType"].as_str().map(str::to_owned),
        limits: claude_limits(&data, now()),
    })
}

fn claude_limits(data: &Value, now: i64) -> Vec<Limit> {
    let limit = |label: String, percent: &Value, reset: &Value| {
        Some(Limit {
            label,
            percent: percent.as_f64()?,
            resets_in: reset.as_str().and_then(parse_time).map(|t| t - now),
        })
    };
    let mut limits: Vec<Limit> = [
        ("five_hour", "5-hour"),
        ("seven_day", "Weekly"),
        ("seven_day_opus", "Weekly Opus"),
        ("seven_day_sonnet", "Weekly Sonnet"),
    ]
    .into_iter()
    .filter_map(|(key, label)| {
        let w = &data[key];
        limit(label.into(), &w["utilization"], &w["resets_at"])
    })
    .collect();
    // Model-scoped weekly limits appear only in the `limits` list.
    let scoped = data["limits"].as_array().into_iter().flatten();
    for w in scoped.filter(|w| w["kind"] == "weekly_scoped") {
        let Some(name) = w["scope"]["model"]["display_name"].as_str() else {
            continue;
        };
        let label = format!("Weekly {name}");
        if limits.iter().all(|l| l.label != label) {
            limits.extend(limit(label, &w["percent_precise"], &w["resets_at"]));
        }
    }
    limits
}

fn codex() -> Result<Plan> {
    ensure!(crate::codex::signed_in(), "not signed in (/login)");
    let (access, account) = crate::codex::credentials()?;
    let url = format!("{}/wham/usage", crate::codex::BASE_URL);
    let data = get(
        &url,
        &[
            ("Authorization", &format!("Bearer {access}")),
            ("chatgpt-account-id", &account),
        ],
    )?;
    Ok(codex_plan(&data))
}

fn codex_plan(data: &Value) -> Plan {
    let limits = ["primary_window", "secondary_window"]
        .into_iter()
        .filter_map(|key| {
            let w = &data["rate_limit"][key];
            Some(Limit {
                label: window(w["limit_window_seconds"].as_u64()?),
                percent: w["used_percent"].as_f64()?,
                resets_in: w["reset_after_seconds"].as_i64(),
            })
        })
        .collect();
    Plan {
        name: data["plan_type"].as_str().map(str::to_owned),
        limits,
    }
}

fn window(secs: u64) -> String {
    match secs {
        604_800 => "Weekly".into(),
        s if s % 86_400 == 0 => format!("{}-day", s / 86_400),
        s => format!("{}-hour", s.div_ceil(3600)),
    }
}

fn get(url: &str, headers: &[(&str, &str)]) -> Result<Value> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(15)))
        .http_status_as_error(false)
        .build()
        .into();
    let mut request = agent.get(url).header("User-Agent", "feather");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let mut response = request.call()?;
    let code = response.status().as_u16();
    ensure!(code == 200, "usage request failed: HTTP {code}");
    let body = response.body_mut().read_to_string()?;
    serde_json::from_str(&body).context("invalid usage response")
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs().try_into().unwrap_or(i64::MAX))
}

/// Seconds since the epoch of an RFC 3339 time such as `2026-12-13T19:29:59.56+00:00`.
fn parse_time(s: &str) -> Option<i64> {
    let num = |at: usize, len: usize| s.get(at..at + len)?.parse::<i64>().ok();
    let (y, m, d) = (num(0, 4)?, num(5, 2)?, num(8, 2)?);
    // Days since the epoch, after Howard Hinnant's days_from_civil.
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    let tz = s
        .len()
        .checked_sub(6)
        .and_then(|at| Some((at, s.get(at..)?)));
    let offset = match tz {
        Some((at, tz)) if tz.starts_with(['+', '-']) => {
            let v = num(at + 1, 2)? * 3600 + num(at + 4, 2)? * 60;
            if tz.starts_with('-') { -v } else { v }
        }
        _ => 0,
    };
    Some(days * 86_400 + num(11, 2)? * 3600 + num(14, 2)? * 60 + num(17, 2)? - offset)
}

/// Time left, as `4h 3m` or `4d 10h`.
pub fn until(secs: i64) -> String {
    let s = secs.max(0);
    match s {
        0..3600 => format!("{}m", s / 60),
        3600..86_400 => format!("{}h {}m", s / 3600, s / 60 % 60),
        _ => format!("{}d {}h", s / 86_400, s / 3600 % 24),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn times() {
        assert_eq!(parse_time("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_time("2000-03-01T00:00:00+00:00"), Some(951_868_800));
        assert_eq!(
            parse_time("2026-12-13T20:29:59+01:00"),
            parse_time("2026-12-13T19:29:59.563123+00:00")
        );
        assert_eq!(parse_time("soon"), None);
        assert_eq!(until(-5), "0m");
        assert_eq!(until(14_700), "4h 5m");
        assert_eq!(until(509_435), "5d 21h");
    }

    #[test]
    fn reads_limits() {
        let claude = json!({
            "five_hour": {"utilization": 9.0, "resets_at": "1970-01-01T01:00:00+00:00"},
            "seven_day": {"utilization": 10.5, "resets_at": null},
            "seven_day_opus": null,
            "limits": [{"kind": "weekly_scoped", "percent_precise": 2.0,
                "resets_at": "1970-01-01T00:10:00Z", "scope": {"model": {"display_name": "Fable"}}}]
        });
        let l = claude_limits(&claude, 0);
        let rows: Vec<_> = l
            .iter()
            .map(|l| (l.label.as_str(), l.percent, l.resets_in))
            .collect();
        assert_eq!(
            rows,
            [
                ("5-hour", 9.0, Some(3600)),
                ("Weekly", 10.5, None),
                ("Weekly Fable", 2.0, Some(600))
            ]
        );
        let codex = codex_plan(&json!({"plan_type": "pro", "rate_limit": {
            "primary_window": {"used_percent": 33, "limit_window_seconds": 18_000, "reset_after_seconds": 60},
            "secondary_window": {"used_percent": 4, "limit_window_seconds": 604_800},
        }}));
        assert_eq!(codex.name.as_deref(), Some("pro"));
        let rows: Vec<_> = codex
            .limits
            .iter()
            .map(|l| (l.label.as_str(), l.percent, l.resets_in))
            .collect();
        assert_eq!(rows, [("5-hour", 33.0, Some(60)), ("Weekly", 4.0, None)]);
    }
}
