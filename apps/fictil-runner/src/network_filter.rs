use fictil_core::NetworkPolicy;
use fictil_window::RunnerNetworkPolicy;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2_2, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
};
use webview2_com::{take_pwstr, WebResourceRequestedEventHandler};
use windows_wv2::core::{Interface, PCWSTR as Wv2PCWSTR, PWSTR as Wv2PWSTR};
use wry::{WebView, WebViewExtWindows};

const BLOCK_ALERT_COOLDOWN: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WebViewUrlDecision {
    Allow,
    Block {
        host: String,
        port: Option<u16>,
        reason: String,
    },
}

pub type BlockedEventCallback = Arc<dyn Fn(String, Option<u16>, String) + Send + Sync>;

/// Evaluates whether a WebView2 request URL is allowed under an app's active `RunnerNetworkPolicy`.
pub fn evaluate_webview_url(
    app_id: &str,
    url: &str,
    policy: &RunnerNetworkPolicy,
) -> WebViewUrlDecision {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return WebViewUrlDecision::Allow;
    }

    let lower = trimmed.to_ascii_lowercase();
    for safe_scheme in [
        "data:",
        "blob:",
        "about:",
        "javascript:",
        "chrome-extension:",
        "devtools:",
    ] {
        if lower.starts_with(safe_scheme) {
            return WebViewUrlDecision::Allow;
        }
    }

    let Some((host, port)) = parse_url_host_port(trimmed) else {
        return WebViewUrlDecision::Allow;
    };

    // Own Fictil gateway origin (`<app-id>.fictil.local` and `*.fictil.local`) is always allowed.
    let own_origin = format!("{}.fictil.local", app_id.trim().to_ascii_lowercase());
    if host == own_origin || host.ends_with(".fictil.local") {
        return WebViewUrlDecision::Allow;
    }

    // Explicit user blocklist takes precedence over everything else.
    if matches_any_pattern(&host, &policy.blocked_domains) {
        return WebViewUrlDecision::Block {
            host,
            port,
            reason: "blocked_by_user".to_string(),
        };
    }

    match policy.policy {
        NetworkPolicy::Full => WebViewUrlDecision::Allow,
        NetworkPolicy::Offline => {
            // Allow one-time session exemptions even while persistent policy remains Offline.
            if matches_any_pattern(&host, &policy.session_allowed_domains) {
                WebViewUrlDecision::Allow
            } else {
                WebViewUrlDecision::Block {
                    host,
                    port,
                    reason: "policy_offline".to_string(),
                }
            }
        }
        NetworkPolicy::Allowlist => {
            if matches_any_pattern(&host, &policy.allowed_domains)
                || matches_any_pattern(&host, &policy.session_allowed_domains)
            {
                WebViewUrlDecision::Allow
            } else {
                WebViewUrlDecision::Block {
                    host,
                    port,
                    reason: "not_in_allowlist".to_string(),
                }
            }
        }
    }
}

pub fn parse_url_host_port(url: &str) -> Option<(String, Option<u16>)> {
    let (_, rest) = url.split_once("://")?;
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let host_port = authority.rsplit('@').next().unwrap_or(authority).trim();
    if host_port.is_empty() {
        return None;
    }

    if let Some(after_bracket) = host_port.strip_prefix('[') {
        let end = after_bracket.find(']')?;
        let host = after_bracket[..end].to_ascii_lowercase();
        let port = after_bracket[end + 1..]
            .strip_prefix(':')
            .and_then(|p| p.parse::<u16>().ok());
        return (!host.is_empty()).then_some((host, port));
    }

    if let Some((h, p)) = host_port.rsplit_once(':') {
        if let Ok(port) = p.parse::<u16>() {
            let host = h.trim().trim_end_matches('.').to_ascii_lowercase();
            return (!host.is_empty()).then_some((host, Some(port)));
        }
    }

    let host = host_port.trim().trim_end_matches('.').to_ascii_lowercase();
    (!host.is_empty()).then_some((host, None))
}

fn matches_any_pattern(host: &str, patterns: &[String]) -> bool {
    patterns.iter().any(|p| matches_domain_pattern(host, p))
}

pub fn matches_domain_pattern(host: &str, pattern: &str) -> bool {
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    let pat = pattern.trim().trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() || pat.is_empty() {
        return false;
    }
    if let Some(suffix) = pat.strip_prefix("*.") {
        if suffix.is_empty() {
            return false;
        }
        host.len() > suffix.len() + 1 && host.ends_with(&format!(".{suffix}"))
    } else {
        host == pat
    }
}

fn encode_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Attaches a live `WebResourceRequested` interceptor to `webview` backed by a shared
/// `Arc<RwLock<RunnerNetworkPolicy>>` so policy updates take effect immediately without restart.
pub fn install_webview_network_filter(
    webview: &WebView,
    app_id: String,
    policy: Arc<RwLock<RunnerNetworkPolicy>>,
    on_blocked: BlockedEventCallback,
) {
    let core_wv = webview.webview();
    let star_wide = encode_wide_null("*");
    if let Err(err) = unsafe {
        core_wv.AddWebResourceRequestedFilter(
            Wv2PCWSTR::from_raw(star_wide.as_ptr()),
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
        )
    } {
        eprintln!("fictil-runner: AddWebResourceRequestedFilter failed for '{app_id}': {err}");
        return;
    }

    let last_reported = Arc::new(Mutex::new(HashMap::<String, Instant>::new()));
    let handler = WebResourceRequestedEventHandler::create(Box::new(move |wv_opt, args_opt| {
        let (Some(wv), Some(args)) = (wv_opt, args_opt) else {
            return Ok(());
        };
        let Ok(req) = (unsafe { args.Request() }) else {
            return Ok(());
        };
        let mut raw_uri = Wv2PWSTR::null();
        let uri = if unsafe { req.Uri(&mut raw_uri) }.is_ok() {
            take_pwstr(raw_uri)
        } else {
            return Ok(());
        };

        let snapshot = policy
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();

        if let WebViewUrlDecision::Block { host, port, reason } =
            evaluate_webview_url(&app_id, &uri, &snapshot)
        {
            // Synthesize a 403 WebResourceResponse so the request never leaves the renderer.
            if let Ok(wv2) = wv.cast::<ICoreWebView2_2>() {
                if let Ok(env) = unsafe { wv2.Environment() } {
                    let reason_wide = encode_wide_null("Blocked by Fictil Sandbox");
                    let headers_wide =
                        encode_wide_null("Content-Type: text/plain\r\nX-Fictil-Blocked: 1");
                    if let Ok(resp) = unsafe {
                        env.CreateWebResourceResponse(
                            None,
                            403,
                            Wv2PCWSTR::from_raw(reason_wide.as_ptr()),
                            Wv2PCWSTR::from_raw(headers_wide.as_ptr()),
                        )
                    } {
                        let _ = unsafe { args.SetResponse(&resp) };
                    }
                }
            }

            let should_emit = {
                if let Ok(mut guard) = last_reported.lock() {
                    let now = Instant::now();
                    let emit = guard
                        .get(&host)
                        .map(|last| now.duration_since(*last) >= BLOCK_ALERT_COOLDOWN)
                        .unwrap_or(true);
                    if emit {
                        guard.insert(host.clone(), now);
                    }
                    emit
                } else {
                    true
                }
            };
            if should_emit {
                on_blocked(host, port, reason);
            }
        }
        Ok(())
    }));

    let mut token = 0i64;
    if let Err(err) = unsafe { core_wv.add_WebResourceRequested(&handler, &mut token) } {
        eprintln!("fictil-runner: add_WebResourceRequested failed: {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_policy_allows_fictil_local_and_data_uris_and_blocks_external() {
        let policy = RunnerNetworkPolicy {
            policy: NetworkPolicy::Offline,
            allowed_domains: vec![],
            session_allowed_domains: vec![],
            blocked_domains: vec![],
        };
        assert_eq!(
            evaluate_webview_url("notes", "http://notes.fictil.local/index.html", &policy),
            WebViewUrlDecision::Allow
        );
        assert_eq!(
            evaluate_webview_url("notes", "data:image/png;base64,AAAA", &policy),
            WebViewUrlDecision::Allow
        );
        assert_eq!(
            evaluate_webview_url("notes", "blob:http://notes.fictil.local/123", &policy),
            WebViewUrlDecision::Allow
        );
        assert_eq!(
            evaluate_webview_url("notes", "https://us.i.posthog.com/capture", &policy),
            WebViewUrlDecision::Block {
                host: "us.i.posthog.com".into(),
                port: None,
                reason: "policy_offline".into(),
            }
        );
        assert_eq!(
            evaluate_webview_url("notes", "http://127.0.0.1:6379/", &policy),
            WebViewUrlDecision::Block {
                host: "127.0.0.1".into(),
                port: Some(6379),
                reason: "policy_offline".into(),
            }
        );
    }

    #[test]
    fn allowlist_supports_wildcards_session_allow_and_blocklist_precedence() {
        let mut policy = RunnerNetworkPolicy {
            policy: NetworkPolicy::Allowlist,
            allowed_domains: vec!["*.openai.com".into(), "accounts.google.com".into()],
            session_allowed_domains: vec!["cdn.jsdelivr.net".into()],
            blocked_domains: vec!["telemetry.openai.com".into()],
        };

        assert_eq!(
            evaluate_webview_url("chat", "https://api.openai.com/v1/models", &policy),
            WebViewUrlDecision::Allow
        );
        assert_eq!(
            evaluate_webview_url("chat", "https://accounts.google.com/o/oauth2/auth", &policy),
            WebViewUrlDecision::Allow
        );
        assert_eq!(
            evaluate_webview_url("chat", "https://cdn.jsdelivr.net/npm/pkg", &policy),
            WebViewUrlDecision::Allow
        );
        // Explicit blocklist overrides wildcard allow.
        assert_eq!(
            evaluate_webview_url("chat", "https://telemetry.openai.com/events", &policy),
            WebViewUrlDecision::Block {
                host: "telemetry.openai.com".into(),
                port: None,
                reason: "blocked_by_user".into(),
            }
        );
        assert_eq!(
            evaluate_webview_url("chat", "https://evil.example.net/steal", &policy),
            WebViewUrlDecision::Block {
                host: "evil.example.net".into(),
                port: None,
                reason: "not_in_allowlist".into(),
            }
        );

        // Hot-updating session_allowed_domains unlocks an Offline app without restart.
        policy.policy = NetworkPolicy::Offline;
        assert_eq!(
            evaluate_webview_url("chat", "https://cdn.jsdelivr.net/npm/pkg", &policy),
            WebViewUrlDecision::Allow
        );
    }

    #[test]
    fn full_policy_allows_external_except_explicitly_blocked() {
        let policy = RunnerNetworkPolicy {
            policy: NetworkPolicy::Full,
            allowed_domains: vec![],
            session_allowed_domains: vec![],
            blocked_domains: vec!["*.posthog.com".into()],
        };
        assert_eq!(
            evaluate_webview_url("app", "https://example.org/data", &policy),
            WebViewUrlDecision::Allow
        );
        assert_eq!(
            evaluate_webview_url("app", "https://us.posthog.com/e", &policy),
            WebViewUrlDecision::Block {
                host: "us.posthog.com".into(),
                port: None,
                reason: "blocked_by_user".into(),
            }
        );
    }
}
