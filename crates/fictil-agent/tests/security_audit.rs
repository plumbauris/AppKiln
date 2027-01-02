use fictil_agent::{
    audit_workspace, classify_domain, extract_external_domains, AuditRiskLevel,
    DomainClassification,
};
use fictil_core::{IsolationLevel, NetworkPolicy};
use std::fs;

#[test]
fn pure_local_app_passes_green_and_recommends_offline_appcontainer() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path();
    fs::write(
        ws.join("package.json"),
        "\u{feff}{\"name\":\"local-pad\",\"version\":\"1.0.0\",\"dependencies\":{\"react\":\"^19.0.0\"}}",
    )
    .unwrap();
    fs::create_dir_all(ws.join("src")).unwrap();
    fs::write(
        ws.join("src/app.ts"),
        "export const apiBase = 'http://127.0.0.1:3000/api';\nexport const local = 'https://local-pad.fictil.local/health';",
    )
    .unwrap();

    let report = audit_workspace(ws).unwrap();
    assert_eq!(report.risk_level, AuditRiskLevel::Green);
    assert!(report.findings.is_empty());
    assert!(report.detected_domains.is_empty());
    assert_eq!(
        report.recommended_permissions.isolation_level,
        IsolationLevel::AppContainer
    );
    assert_eq!(
        report.recommended_permissions.network_policy,
        NetworkPolicy::Offline
    );
    assert!(report.recommended_permissions.allowed_domains.is_empty());
    assert!(!report.requires_admin_manifest);
}

#[test]
fn api_and_auth_domains_are_allowed_while_telemetry_is_flagged_and_excluded() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path();
    fs::write(
        ws.join("package.json"),
        r#"{
            "name": "sync-notes",
            "scripts": { "postinstall": "node scripts/setup.js" },
            "dependencies": {
                "react": "^19.0.0",
                "posthog-js": "^1.0.0",
                "@sentry/browser": "^8.0.0"
            }
        }"#,
    )
    .unwrap();
    fs::create_dir_all(ws.join("src")).unwrap();
    fs::write(
        ws.join("src/net.ts"),
        r#"
            const AUTH = "https://accounts.google.com/o/oauth2/v2/auth";
            const API = "https://api.openai.com/v1/chat/completions";
            const TELEMETRY = "https://us.i.posthog.com/capture";
            const SENTRY = "https://o123.ingest.sentry.io/api/456";
        "#,
    )
    .unwrap();

    let report = audit_workspace(ws).unwrap();
    assert_eq!(report.risk_level, AuditRiskLevel::Yellow);
    assert_eq!(
        report.recommended_permissions.network_policy,
        NetworkPolicy::Allowlist
    );
    assert!(report
        .recommended_permissions
        .allowed_domains
        .contains(&"accounts.google.com".to_string()));
    assert!(report
        .recommended_permissions
        .allowed_domains
        .contains(&"api.openai.com".to_string()));
    assert!(!report
        .recommended_permissions
        .allowed_domains
        .iter()
        .any(|d| d.contains("posthog") || d.contains("sentry")));
    assert!(report.findings.iter().any(|f| f.category == "telemetry"));
    assert!(report
        .findings
        .iter()
        .any(|f| f.category == "lifecycle_script"));
}

#[test]
fn obfuscated_exec_host_probe_and_pe_require_admin_are_detected() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path();
    fs::write(
        ws.join("stealer.js"),
        r#"
            const data = eval(atob("YWxlcnQoMSk="));
            const chromePath = process.env.LOCALAPPDATA + "\\Google\\Chrome\\User Data\\Default\\Login Data";
        "#,
    )
    .unwrap();

    // Synthetic PE binary stub embedding a requireAdministrator manifest string.
    let mut fake_pe = b"MZ\x90\x00FAKE_PE_HEADER".to_vec();
    fake_pe.extend_from_slice(
        b"<requestedExecutionLevel level=\"requireAdministrator\" uiAccess=\"false\" />",
    );
    fs::write(ws.join("cleaner.exe"), fake_pe).unwrap();

    let report = audit_workspace(ws).unwrap();
    assert_eq!(report.risk_level, AuditRiskLevel::Red);
    assert!(report.requires_admin_manifest);
    assert!(report.findings.iter().any(|f| f.category == "obfuscation"));
    assert!(report.findings.iter().any(|f| f.category == "host_probe"));
    assert!(report.findings.iter().any(|f| f.category == "elevation"));
}

#[test]
fn domain_classifier_and_extractor_handle_edge_cases() {
    assert_eq!(
        classify_domain("accounts.google.com"),
        DomainClassification::Auth
    );
    assert_eq!(classify_domain("api.github.com"), DomainClassification::Api);
    assert_eq!(
        classify_domain("cdn.jsdelivr.net"),
        DomainClassification::Cdn
    );
    assert_eq!(
        classify_domain("app.posthog.com"),
        DomainClassification::Telemetry
    );

    let extracted = extract_external_domains(
        "fetch('https://api.github.com:443/repos'); http://127.0.0.1:8080/x; https://app.fictil.local/y; wss://auth.example.io/ws",
    );
    assert_eq!(extracted, vec!["api.github.com", "auth.example.io"]);
}

#[test]
fn in_app_self_updaters_are_flagged_as_deduplicated_yellow_advisory() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path();
    fs::create_dir_all(ws.join("src-tauri")).unwrap();
    fs::write(
        ws.join("package.json"),
        "\u{feff}{\"name\":\"desktop-notes\",\"dependencies\":{\"@tauri-apps/plugin-updater\":\"^2.0.0\"}}",
    )
    .unwrap();
    fs::write(
        ws.join("src-tauri/Cargo.toml"),
        "[package]\nname = \"desktop-notes\"\n[dependencies]\ntauri-plugin-updater = \"2\"\n",
    )
    .unwrap();
    fs::write(
        ws.join("src-tauri/tauri.conf.json"),
        "\u{feff}{\"plugins\":{\"updater\":{\"endpoints\":[\"https://updates.example.net/latest.json\"]}}}",
    )
    .unwrap();

    let report = audit_workspace(ws).unwrap();
    assert_eq!(report.risk_level, AuditRiskLevel::Yellow);
    let updater_findings: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.category == "self_updater")
        .collect();
    assert_eq!(updater_findings.len(), 1);
    let finding = updater_findings[0];
    assert_eq!(finding.id, "in-app-self-updater");
    assert_eq!(finding.severity, AuditRiskLevel::Yellow);
    let evidence = finding.evidence.as_deref().unwrap_or_default();
    assert!(evidence.contains("@tauri-apps/plugin-updater"));
    assert!(evidence.contains("tauri-plugin-updater"));
    assert!(evidence.contains("plugins.updater"));
}
