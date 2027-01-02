use axum::{
    body::Body,
    extract::Path as AxumPath,
    http::{header, HeaderMap, StatusCode},
    response::Response,
    routing::get,
    Router,
};
use fictil_core::{FictilRoot, MirrorConfig, MirrorPreset, Settings, UpdateChannel};
use fictil_host::{
    build_installer_download_urls, check_github_releases, download_and_verify_installer,
    load_verified_cached_installer, parse_sha256sums_for_asset, updates_root_dir,
    verify_downloaded_installer_on_disk, AppSemVer, ChecksumStatus, DownloadedUpdateRecord,
    InstallerAssetInfo, ReleaseCandidate, UpdateDownloadProgress, UpdateSourceConfig,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::fs;
use std::process::Command;
use std::str::FromStr;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn synthetic_pe_bytes(total_len: usize, seed: u8) -> Vec<u8> {
    assert!(total_len >= 2);
    let mut bytes = vec![seed; total_len];
    bytes[0] = b'M';
    bytes[1] = b'Z';
    bytes
}

async fn spawn_server(app: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), handle)
}

fn loopback_settings(preset: MirrorPreset, proxy_prefix: Option<&str>) -> Settings {
    let mut settings = Settings::default();
    settings.inherit_system_proxy = false;
    settings.mirror_preset = preset;
    settings.mirror_config = MirrorConfig {
        github_proxy_prefix: proxy_prefix.map(str::to_string),
        ..MirrorConfig::default()
    };
    settings
}

#[test]
fn semver_parses_and_orders_prerelease_and_build_metadata() {
    let v_stable = AppSemVer::from_str("v0.2.0").unwrap();
    let v_stable_upper = AppSemVer::from_str("V0.2.0+build.42").unwrap();
    let v_rc1 = AppSemVer::from_str("0.2.0-rc.1").unwrap();
    let v_rc1_build = AppSemVer::from_str("0.2.0-rc.1+sha.abcdef").unwrap();
    let v_beta10 = AppSemVer::from_str("0.2.0-beta.10").unwrap();
    let v_beta2 = AppSemVer::from_str("0.2.0-beta.2").unwrap();
    let v_alpha_num = AppSemVer::from_str("0.2.0-1").unwrap();
    let v_alpha_str = AppSemVer::from_str("0.2.0-alpha").unwrap();
    let v_alpha_1 = AppSemVer::from_str("0.2.0-alpha.1").unwrap();
    let v_next = AppSemVer::from_str("0.2.1-alpha.1").unwrap();

    assert_eq!(v_stable, v_stable_upper);
    assert_eq!(v_rc1, v_rc1_build);
    assert_eq!(v_stable.to_string(), "0.2.0");
    assert_eq!(v_beta10.to_string(), "0.2.0-beta.10");

    assert!(v_alpha_num < v_alpha_str);
    assert!(v_alpha_str < v_alpha_1);
    assert!(v_alpha_1 < v_beta2);
    assert!(v_beta2 < v_beta10);
    assert!(v_beta10 < v_rc1);
    assert!(v_rc1 < v_stable);
    assert!(v_stable < v_next);

    for invalid in [
        "",
        "0.2",
        "0.2.0.1",
        "01.2.3",
        "1.02.3",
        "vv1.0.0",
        "1.0.0-",
        "1.0.0+",
        "1.0.0-alpha..1",
        "1.0.0-01",
        "1.0.0-alpha_1",
        "not-a-version",
    ] {
        assert!(
            AppSemVer::from_str(invalid).is_err(),
            "expected '{invalid}' to fail SemVer parsing"
        );
    }
}

#[tokio::test]
async fn channel_filtering_etag_304_and_empty_or_404_releases() {
    let seen_ua = Arc::new(Mutex::new(None::<String>));
    let seen_accept = Arc::new(Mutex::new(None::<String>));
    let seen_if_none_match = Arc::new(Mutex::new(None::<String>));
    let mode = Arc::new(Mutex::new("normal"));

    let digest_hex = "a".repeat(64);
    let releases_json = json!([
        {
            "tag_name": "v0.3.0-draft.1",
            "name": "Draft",
            "body": "should be skipped",
            "draft": true,
            "prerelease": true,
            "html_url": "https://github.com/plumbauris/Fictil/releases/tag/v0.3.0-draft.1",
            "assets": []
        },
        {
            "tag_name": "v0.3.0-beta.2",
            "name": "Beta 2",
            "body": "beta 2 notes",
            "draft": false,
            "prerelease": true,
            "published_at": "2027-01-01T00:00:00Z",
            "html_url": "https://github.com/plumbauris/Fictil/releases/tag/v0.3.0-beta.2",
            "assets": [
                {
                    "name": "Fictil_0.3.0-beta.2_arm64-setup.exe",
                    "browser_download_url": "https://github.com/plumbauris/Fictil/releases/download/v0.3.0-beta.2/Fictil_0.3.0-beta.2_arm64-setup.exe",
                    "size": 1000
                },
                {
                    "name": "Fictil_0.3.0-beta.2_x86-setup.exe",
                    "browser_download_url": "https://github.com/plumbauris/Fictil/releases/download/v0.3.0-beta.2/Fictil_0.3.0-beta.2_x86-setup.exe",
                    "size": 1000
                },
                {
                    "name": "Fictil_0.3.0-beta.2_x86_64-setup.exe",
                    "browser_download_url": "https://github.com/plumbauris/Fictil/releases/download/v0.3.0-beta.2/Fictil_0.3.0-beta.2_x86_64-setup.exe",
                    "size": 2048,
                    "digest": format!("SHA256:{}", digest_hex.to_ascii_uppercase())
                },
                {
                    "name": "SHA256SUMS.txt",
                    "browser_download_url": "https://github.com/plumbauris/Fictil/releases/download/v0.3.0-beta.2/SHA256SUMS.txt",
                    "size": 120
                }
            ]
        },
        {
            "tag_name": "v0.3.0-beta.10",
            "name": "Beta 10",
            "body": "beta 10 notes",
            "draft": false,
            "prerelease": true,
            "html_url": "https://github.com/plumbauris/Fictil/releases/tag/v0.3.0-beta.10",
            "assets": [
                {
                    "name": "Fictil_0.3.0-beta.10_x64-setup.exe",
                    "browser_download_url": "https://github.com/plumbauris/Fictil/releases/download/v0.3.0-beta.10/Fictil_0.3.0-beta.10_x64-setup.exe",
                    "size": 4096
                }
            ]
        },
        {
            "tag_name": "v0.2.0-rc.1",
            "name": "Mislabeled RC",
            "body": "prerelease flag false but semver has suffix",
            "draft": false,
            "prerelease": false,
            "html_url": "https://github.com/plumbauris/Fictil/releases/tag/v0.2.0-rc.1",
            "assets": []
        },
        {
            "tag_name": "v0.1.5",
            "name": "Stable 0.1.5",
            "body": "stable notes",
            "draft": false,
            "prerelease": false,
            "html_url": "https://github.com/plumbauris/Fictil/releases/tag/v0.1.5",
            "assets": [
                {
                    "name": "Fictil_0.1.5_x64-setup.exe",
                    "browser_download_url": "https://github.com/plumbauris/Fictil/releases/download/v0.1.5/Fictil_0.1.5_x64-setup.exe",
                    "size": 3000,
                    "digest": format!("sha256:{digest_hex}")
                }
            ]
        },
        {
            "tag_name": "not-semver",
            "name": "Bad tag",
            "draft": false,
            "prerelease": false,
            "assets": []
        }
    ]);

    let app = Router::new().route(
        "/repos/plumbauris/Fictil/releases",
        get({
            let seen_ua = seen_ua.clone();
            let seen_accept = seen_accept.clone();
            let seen_if_none_match = seen_if_none_match.clone();
            let mode = mode.clone();
            let body = releases_json.to_string();
            move |headers: HeaderMap| {
                let seen_ua = seen_ua.clone();
                let seen_accept = seen_accept.clone();
                let seen_if_none_match = seen_if_none_match.clone();
                let mode = mode.clone();
                let body = body.clone();
                async move {
                    *seen_ua.lock().unwrap() = headers
                        .get(header::USER_AGENT)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    *seen_accept.lock().unwrap() = headers
                        .get(header::ACCEPT)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    let inm = headers
                        .get(header::IF_NONE_MATCH)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    *seen_if_none_match.lock().unwrap() = inm.clone();

                    match *mode.lock().unwrap() {
                        "not_found" => Response::builder()
                            .status(StatusCode::NOT_FOUND)
                            .body(Body::from(r#"{"message":"Not Found"}"#))
                            .unwrap(),
                        "empty" => Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "application/json")
                            .body(Body::from("\u{feff}[]"))
                            .unwrap(),
                        "only_prerelease" => Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "application/json")
                            .body(Body::from(
                                json!([{
                                    "tag_name": "v0.4.0-beta.1",
                                    "draft": false,
                                    "prerelease": true,
                                    "assets": []
                                }])
                                .to_string(),
                            ))
                            .unwrap(),
                        _ if inm.as_deref() == Some(r#""etag-1""#) => Response::builder()
                            .status(StatusCode::NOT_MODIFIED)
                            .header(header::ETAG, r#""etag-1""#)
                            .body(Body::empty())
                            .unwrap(),
                        _ => Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "application/json")
                            .header(header::ETAG, r#""etag-1""#)
                            .body(Body::from(format!("\u{feff}{body}")))
                            .unwrap(),
                    }
                }
            }
        }),
    );

    let (base_url, handle) = spawn_server(app).await;
    let source = UpdateSourceConfig {
        releases_api_url: format!("{base_url}/repos/plumbauris/Fictil/releases?per_page=20"),
        allow_loopback_http: true,
        min_installer_bytes: 128,
    };
    let settings = loopback_settings(MirrorPreset::Global, None);

    // Stable ignores drafts, prereleases, and prerelease-suffixed tags even if prerelease=false.
    let stable = check_github_releases("0.1.0", UpdateChannel::Stable, &settings, None, &source)
        .await
        .unwrap();
    assert_eq!(seen_ua.lock().unwrap().as_deref(), Some("Fictil/0.1.0"));
    assert_eq!(
        seen_accept.lock().unwrap().as_deref(),
        Some("application/vnd.github+json")
    );
    assert_eq!(stable.etag.as_deref(), Some(r#""etag-1""#));
    assert!(!stable.not_modified);
    assert!(!stable.no_releases_for_channel);
    let stable_cand = stable.candidate.unwrap();
    assert_eq!(stable_cand.version, "0.1.5");
    assert!(!stable_cand.is_prerelease);
    let stable_asset = stable_cand.installer_asset.unwrap();
    assert_eq!(stable_asset.name, "Fictil_0.1.5_x64-setup.exe");
    assert_eq!(stable_asset.api_sha256.as_deref(), Some(digest_hex.as_str()));
    assert!(stable_asset.has_checksum_anchor);

    // Preview selects v0.3.0-beta.10 > v0.3.0-beta.2.
    let preview = check_github_releases("0.1.0", UpdateChannel::Preview, &settings, None, &source)
        .await
        .unwrap();
    let preview_cand = preview.candidate.unwrap();
    assert_eq!(preview_cand.version, "0.3.0-beta.10");
    assert!(preview_cand.is_prerelease);
    assert!(!preview_cand.installer_asset.unwrap().has_checksum_anchor);

    // Up to date on Stable returns candidate=None, no_releases_for_channel=false.
    let up_to_date =
        check_github_releases("0.1.5", UpdateChannel::Stable, &settings, None, &source)
            .await
            .unwrap();
    assert!(up_to_date.candidate.is_none());
    assert!(!up_to_date.no_releases_for_channel);
    assert!(!up_to_date.not_modified);

    // 304 Not Modified with cached ETag.
    let not_mod = check_github_releases(
        "0.1.0",
        UpdateChannel::Stable,
        &settings,
        Some(r#""etag-1""#),
        &source,
    )
    .await
    .unwrap();
    assert_eq!(
        seen_if_none_match.lock().unwrap().as_deref(),
        Some(r#""etag-1""#)
    );
    assert!(not_mod.not_modified);
    assert!(not_mod.candidate.is_none());
    assert_eq!(not_mod.etag.as_deref(), Some(r#""etag-1""#));

    // Only prereleases available -> Stable reports no_releases_for_channel.
    *mode.lock().unwrap() = "only_prerelease";
    let no_stable =
        check_github_releases("0.1.0", UpdateChannel::Stable, &settings, None, &source)
            .await
            .unwrap();
    assert!(no_stable.candidate.is_none());
    assert!(no_stable.no_releases_for_channel);

    // Empty releases list -> no_releases_for_channel.
    *mode.lock().unwrap() = "empty";
    let empty = check_github_releases("0.1.0", UpdateChannel::Stable, &settings, None, &source)
        .await
        .unwrap();
    assert!(empty.candidate.is_none());
    assert!(empty.no_releases_for_channel);

    // 404 Not Found -> no_releases_for_channel.
    *mode.lock().unwrap() = "not_found";
    let missing = check_github_releases("0.1.0", UpdateChannel::Stable, &settings, None, &source)
        .await
        .unwrap();
    assert!(missing.candidate.is_none());
    assert!(missing.no_releases_for_channel);

    handle.abort();
}

#[test]
fn sha256sums_parser_handles_exact_space_to_dot_and_fails_closed_on_ambiguity() {
    let h1 = "1".repeat(64);
    let h2 = "2".repeat(64);

    let exact_content = format!(
        "\u{feff}# comment line\n{}  *Fictil_0.2.0_x64-setup.exe\n{}  other.exe\n",
        h1.to_ascii_uppercase(),
        h2
    );
    assert_eq!(
        parse_sha256sums_for_asset(&exact_content, "fictil_0.2.0_x64-setup.exe").unwrap(),
        Some(h1.clone())
    );
    assert_eq!(
        parse_sha256sums_for_asset(&exact_content, "missing.exe").unwrap(),
        None
    );

    // Conflicting exact entries must fail closed.
    let exact_conflict = format!(
        "{h1}  Fictil_0.2.0_x64-setup.exe\n{h2}  fictil_0.2.0_x64-setup.exe\n"
    );
    assert!(parse_sha256sums_for_asset(&exact_conflict, "Fictil_0.2.0_x64-setup.exe").is_err());

    // GitHub space-to-dot fallback matches single unambiguous entry.
    let space_to_dot = format!("{h1}  Fictil 0.2.0 x64-setup.exe\n");
    assert_eq!(
        parse_sha256sums_for_asset(&space_to_dot, "Fictil.0.2.0.x64-setup.exe").unwrap(),
        Some(h1.clone())
    );

    // Ambiguous multiple distinct entries normalizing to same dotted asset name must fail closed.
    let ambiguous_same_hash =
        format!("{h1}  Fictil 0.2.0.exe\n{h1}  Fictil.0.2.0.exe\n");
    assert_eq!(
        parse_sha256sums_for_asset(&ambiguous_same_hash, "Fictil.0.2.0.exe").unwrap(),
        Some(h1.clone())
    );
    let ambiguous_two_non_exact =
        format!("{h1}  Fictil 0.2.0 x64-setup.exe\n{h2}  Fictil 0.2.0.x64-setup.exe\n");
    assert!(
        parse_sha256sums_for_asset(&ambiguous_two_non_exact, "Fictil.0.2.0.x64-setup.exe")
            .is_err()
    );
    let ambiguous_two_non_exact_same_hash =
        format!("{h1}  Fictil 0.2.0 x64-setup.exe\n{h1}  Fictil 0.2.0.x64-setup.exe\n");
    assert!(parse_sha256sums_for_asset(
        &ambiguous_two_non_exact_same_hash,
        "Fictil.0.2.0.x64-setup.exe"
    )
    .is_err());

    // Malformed lines with multi-byte UTF-8 spanning byte index 64 must be skipped without panicking.
    let multibyte_malformed = format!(
        "{}  file.exe\n{h1}  Fictil_0.2.0_x64-setup.exe\n",
        "中".repeat(25)
    );
    assert_eq!(
        parse_sha256sums_for_asset(&multibyte_malformed, "Fictil_0.2.0_x64-setup.exe").unwrap(),
        Some(h1)
    );
}

#[test]
fn download_url_policy_gates_proxy_by_preset_and_checksum_anchor() {
    let direct = "https://github.com/plumbauris/Fictil/releases/download/v0.2.0/Fictil_0.2.0_x64-setup.exe";
    let anchored_asset = InstallerAssetInfo {
        name: "Fictil_0.2.0_x64-setup.exe".into(),
        download_url: direct.into(),
        size_bytes: 1024,
        api_sha256: Some("a".repeat(64)),
        checksum_asset_url: None,
        has_checksum_anchor: true,
    };
    let unanchored_asset = InstallerAssetInfo {
        api_sha256: None,
        checksum_asset_url: None,
        has_checksum_anchor: false,
        ..anchored_asset.clone()
    };
    let mirror = MirrorConfig {
        github_proxy_prefix: Some("https://mirror.example.com/gh/".into()),
        ..MirrorConfig::default()
    };

    // Global never uses proxy prefix.
    assert_eq!(
        build_installer_download_urls(&anchored_asset, MirrorPreset::Global, &mirror, false)
            .unwrap(),
        vec![direct.to_string()]
    );

    // China/Custom without checksum anchor never uses proxy prefix.
    assert_eq!(
        build_installer_download_urls(&unanchored_asset, MirrorPreset::China, &mirror, false)
            .unwrap(),
        vec![direct.to_string()]
    );
    assert_eq!(
        build_installer_download_urls(&unanchored_asset, MirrorPreset::Custom, &mirror, false)
            .unwrap(),
        vec![direct.to_string()]
    );

    // China/Custom with checksum anchor returns [proxied, direct].
    let expected_proxied = format!("https://mirror.example.com/gh/{direct}");
    assert_eq!(
        build_installer_download_urls(&anchored_asset, MirrorPreset::China, &mirror, false)
            .unwrap(),
        vec![expected_proxied.clone(), direct.to_string()]
    );
    assert_eq!(
        build_installer_download_urls(&anchored_asset, MirrorPreset::Custom, &mirror, false)
            .unwrap(),
        vec![expected_proxied, direct.to_string()]
    );

    // Rejects disallowed official hosts and insecure / credentialed / query proxy prefixes.
    let bad_host = InstallerAssetInfo {
        download_url: "https://evil.example.com/Fictil_0.2.0_x64-setup.exe".into(),
        ..anchored_asset.clone()
    };
    assert!(
        build_installer_download_urls(&bad_host, MirrorPreset::Global, &mirror, false).is_err()
    );

    for bad_prefix in [
        "http://insecure-mirror.example.com",
        "https://user:pass@mirror.example.com",
        "https://mirror.example.com?target=1",
        "https://mirror.example.com#frag",
        "http://127.0.0.1:8080",
    ] {
        let bad_mirror = MirrorConfig {
            github_proxy_prefix: Some(bad_prefix.into()),
            ..MirrorConfig::default()
        };
        assert!(
            build_installer_download_urls(
                &anchored_asset,
                MirrorPreset::Custom,
                &bad_mirror,
                false
            )
            .is_err(),
            "expected bad proxy prefix '{bad_prefix}' to be rejected"
        );
    }

    // Loopback HTTP disallowed unless allow_loopback_http=true.
    let loopback_asset = InstallerAssetInfo {
        download_url: "http://127.0.0.1:12345/Fictil_0.2.0_x64-setup.exe".into(),
        ..anchored_asset
    };
    assert!(
        build_installer_download_urls(&loopback_asset, MirrorPreset::Global, &mirror, false)
            .is_err()
    );
    let loopback_mirror = MirrorConfig {
        github_proxy_prefix: Some("http://127.0.0.1:12346/proxy".into()),
        ..MirrorConfig::default()
    };
    assert_eq!(
        build_installer_download_urls(
            &loopback_asset,
            MirrorPreset::Custom,
            &loopback_mirror,
            true
        )
        .unwrap(),
        vec![
            "http://127.0.0.1:12346/proxy/http://127.0.0.1:12345/Fictil_0.2.0_x64-setup.exe"
                .to_string(),
            "http://127.0.0.1:12345/Fictil_0.2.0_x64-setup.exe".to_string(),
        ]
    );
}

#[tokio::test]
async fn download_rejects_html_200_proxy_error_falls_back_to_direct_and_verifies_digest() {
    let payload = synthetic_pe_bytes(256, 0x5A);
    let expected_hash = sha256_hex(&payload);
    let proxy_hits = Arc::new(AtomicUsize::new(0));
    let proxy_checksum_hits = Arc::new(AtomicUsize::new(0));
    let direct_hits = Arc::new(AtomicUsize::new(0));
    let direct_checksum_hits = Arc::new(AtomicUsize::new(0));

    let proxy_app = Router::new().fallback({
        let proxy_hits = proxy_hits.clone();
        let proxy_checksum_hits = proxy_checksum_hits.clone();
        move |req: axum::http::Request<Body>| {
            let proxy_hits = proxy_hits.clone();
            let proxy_checksum_hits = proxy_checksum_hits.clone();
            async move {
                if req.uri().path().contains("SHA256SUMS") {
                    proxy_checksum_hits.fetch_add(1, Ordering::SeqCst);
                } else {
                    proxy_hits.fetch_add(1, Ordering::SeqCst);
                }
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
                    .body(Body::from("<html><body>Proxy blocked</body></html>".repeat(8)))
                    .unwrap()
            }
        }
    });
    let (proxy_base, proxy_handle) = spawn_server(proxy_app).await;

    let direct_app = Router::new()
        .route(
            "/releases/download/v0.2.0/Fictil_0.2.0_x64-setup.exe",
            get({
                let payload = payload.clone();
                let direct_hits = direct_hits.clone();
                move || {
                    let payload = payload.clone();
                    let direct_hits = direct_hits.clone();
                    async move {
                        direct_hits.fetch_add(1, Ordering::SeqCst);
                        Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "application/octet-stream")
                            .body(Body::from(payload))
                            .unwrap()
                    }
                }
            }),
        )
        .route(
            "/releases/download/v0.2.0/SHA256SUMS.txt",
            get({
                let hash = expected_hash.clone();
                let direct_checksum_hits = direct_checksum_hits.clone();
                move || {
                    let hash = hash.clone();
                    let direct_checksum_hits = direct_checksum_hits.clone();
                    async move {
                        direct_checksum_hits.fetch_add(1, Ordering::SeqCst);
                        Response::builder()
                            .status(StatusCode::OK)
                            .body(Body::from(format!(
                                "{hash}  *Fictil_0.2.0_x64-setup.exe\n"
                            )))
                            .unwrap()
                    }
                }
            }),
        );
    let (direct_base, direct_handle) = spawn_server(direct_app).await;

    let tmp = tempfile::tempdir().unwrap();
    let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
    root.ensure_layout().unwrap();

    let release = ReleaseCandidate {
        version: "0.2.0".into(),
        tag_name: "v0.2.0".into(),
        name: "0.2.0".into(),
        notes: "notes".into(),
        published_at: None,
        html_url: "https://github.com/plumbauris/Fictil/releases/tag/v0.2.0".into(),
        is_prerelease: false,
        installer_asset: Some(InstallerAssetInfo {
            name: "Fictil_0.2.0_x64-setup.exe".into(),
            download_url: format!(
                "{direct_base}/releases/download/v0.2.0/Fictil_0.2.0_x64-setup.exe"
            ),
            size_bytes: payload.len() as u64,
            api_sha256: Some(expected_hash.clone()),
            checksum_asset_url: Some(format!(
                "{direct_base}/releases/download/v0.2.0/SHA256SUMS.txt"
            )),
            has_checksum_anchor: true,
        }),
    };
    let settings = loopback_settings(MirrorPreset::Custom, Some(&format!("{proxy_base}/gh")));
    let source = UpdateSourceConfig {
        releases_api_url: format!("{direct_base}/releases"),
        allow_loopback_http: true,
        min_installer_bytes: 128,
    };
    let progress_events: Arc<Mutex<Vec<UpdateDownloadProgress>>> = Arc::new(Mutex::new(Vec::new()));
    let record = download_and_verify_installer(
        &root,
        UpdateChannel::Stable,
        &release,
        &settings,
        &source,
        CancellationToken::new(),
        {
            let progress_events = progress_events.clone();
            Arc::new(move |evt| progress_events.lock().unwrap().push(evt))
        },
    )
    .await
    .unwrap();

    // SHA256SUMS.txt must NEVER touch the proxy prefix.
    assert_eq!(proxy_checksum_hits.load(Ordering::SeqCst), 0);
    assert_eq!(direct_checksum_hits.load(Ordering::SeqCst), 1);
    assert_eq!(proxy_hits.load(Ordering::SeqCst), 1);
    assert_eq!(direct_hits.load(Ordering::SeqCst), 1);

    assert_eq!(record.version, "0.2.0");
    assert_eq!(record.channel, UpdateChannel::Stable);
    assert_eq!(record.sha256, expected_hash);
    assert_eq!(record.checksum_status, ChecksumStatus::Verified);
    assert_eq!(record.file_size_bytes, payload.len() as u64);
    assert!(!progress_events.lock().unwrap().is_empty());

    // Cached loader verifies sidecar and file, including when sidecar has a UTF-8 BOM.
    let cached =
        load_verified_cached_installer(&root, "0.2.0", UpdateChannel::Stable, 128).unwrap();
    assert_eq!(cached, record);
    let meta_path = updates_root_dir(&root)
        .join("0.2.0")
        .join("Fictil_0.2.0_x64-setup.exe.meta.json");
    let raw_meta = fs::read_to_string(&meta_path).unwrap();
    fs::write(&meta_path, format!("\u{feff}{raw_meta}")).unwrap();
    assert_eq!(
        load_verified_cached_installer(&root, "v0.2.0", UpdateChannel::Stable, 128).unwrap(),
        record
    );

    proxy_handle.abort();
    direct_handle.abort();
}

#[tokio::test]
async fn download_fails_closed_on_hash_mismatch_and_cleans_part_on_cancel() {
    let bad_payload = synthetic_pe_bytes(256, 0x33);
    let wrong_hash = "b".repeat(64);
    let good_payload = synthetic_pe_bytes(256, 0x77);
    let good_hash = sha256_hex(&good_payload);

    let slow_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let slow_addr = slow_listener.local_addr().unwrap();
    let slow_handle = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        if let Ok((mut socket, _)) = slow_listener.accept().await {
            let mut req_buf = [0u8; 1024];
            let _ = socket.read(&mut req_buf).await;
            let mut first_chunk = vec![0x41u8; 64];
            first_chunk[0] = b'M';
            first_chunk[1] = b'Z';
            let headers = "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 4096\r\nConnection: close\r\n\r\n";
            let _ = socket.write_all(headers.as_bytes()).await;
            let _ = socket.write_all(&first_chunk).await;
            let _ = socket.flush().await;
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        }
    });

    let app = Router::new()
        .route(
            "/bad/{name}",
            get(move |AxumPath(_name): AxumPath<String>| {
                let bad_payload = bad_payload.clone();
                async move {
                    Response::builder()
                        .status(StatusCode::OK)
                        .body(Body::from(bad_payload))
                        .unwrap()
                }
            }),
        )
        .route(
            "/sums.txt",
            get(move || {
                let good_hash = good_hash.clone();
                async move { format!("{good_hash}  Fictil_0.2.0_x64-setup.exe\n") }
            }),
        )
        .route(
            "/good/{name}",
            get(move |AxumPath(_name): AxumPath<String>| {
                let good_payload = good_payload.clone();
                async move {
                    Response::builder()
                        .status(StatusCode::OK)
                        .body(Body::from(good_payload))
                        .unwrap()
                }
            }),
        );
    let (base_url, handle) = spawn_server(app).await;

    let tmp = tempfile::tempdir().unwrap();
    let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
    root.ensure_layout().unwrap();
    let settings = loopback_settings(MirrorPreset::Global, None);
    let source = UpdateSourceConfig {
        releases_api_url: format!("{base_url}/releases"),
        allow_loopback_http: true,
        min_installer_bytes: 128,
    };

    // 1. Mismatched SHA-256 fails closed and leaves no .part or final .exe.
    let mismatch_release = ReleaseCandidate {
        version: "0.2.0".into(),
        tag_name: "v0.2.0".into(),
        name: "0.2.0".into(),
        notes: String::new(),
        published_at: None,
        html_url: "https://github.com/plumbauris/Fictil/releases/tag/v0.2.0".into(),
        is_prerelease: false,
        installer_asset: Some(InstallerAssetInfo {
            name: "Fictil_0.2.0_x64-setup.exe".into(),
            download_url: format!("{base_url}/bad/Fictil_0.2.0_x64-setup.exe"),
            size_bytes: 256,
            api_sha256: Some(wrong_hash.clone()),
            checksum_asset_url: None,
            has_checksum_anchor: true,
        }),
    };
    let err = download_and_verify_installer(
        &root,
        UpdateChannel::Stable,
        &mismatch_release,
        &settings,
        &source,
        CancellationToken::new(),
        Arc::new(|_| {}),
    )
    .await
    .unwrap_err();
    assert!(err.to_string().to_lowercase().contains("sha"));
    let version_dir = updates_root_dir(&root).join("0.2.0");
    assert!(!version_dir.join("Fictil_0.2.0_x64-setup.exe").exists());
    assert!(!version_dir.join("Fictil_0.2.0_x64-setup.exe.part").exists());

    // 2. Conflicting api_sha256 vs direct SHA256SUMS.txt fails closed.
    let conflict_release = ReleaseCandidate {
        installer_asset: Some(InstallerAssetInfo {
            name: "Fictil_0.2.0_x64-setup.exe".into(),
            download_url: format!("{base_url}/good/Fictil_0.2.0_x64-setup.exe"),
            size_bytes: 256,
            api_sha256: Some(wrong_hash),
            checksum_asset_url: Some(format!("{base_url}/sums.txt")),
            has_checksum_anchor: true,
        }),
        ..mismatch_release.clone()
    };
    assert!(download_and_verify_installer(
        &root,
        UpdateChannel::Stable,
        &conflict_release,
        &settings,
        &source,
        CancellationToken::new(),
        Arc::new(|_| {}),
    )
    .await
    .is_err());

    // 3. Cancellation aborts active stream and removes .part file.
    let cancel_release = ReleaseCandidate {
        version: "0.2.1".into(),
        tag_name: "v0.2.1".into(),
        installer_asset: Some(InstallerAssetInfo {
            name: "Fictil_0.2.1_x64-setup.exe".into(),
            download_url: format!("http://{slow_addr}/slow/Fictil_0.2.1_x64-setup.exe"),
            size_bytes: 4096,
            api_sha256: None,
            checksum_asset_url: None,
            has_checksum_anchor: false,
        }),
        ..mismatch_release
    };
    let token = CancellationToken::new();
    let cancel_trigger = token.clone();
    let download_task = tokio::spawn(async move {
        download_and_verify_installer(
            &root,
            UpdateChannel::Stable,
            &cancel_release,
            &settings,
            &source,
            token,
            Arc::new(move |_evt| {
                cancel_trigger.cancel();
            }),
        )
        .await
    });
    let cancel_res = download_task.await.unwrap();
    assert!(cancel_res.is_err());
    let cancel_dir = tmp.path().join("Fictil").join("temp").join("updates").join("0.2.1");
    assert!(!cancel_dir.join("Fictil_0.2.1_x64-setup.exe").exists());
    assert!(!cancel_dir.join("Fictil_0.2.1_x64-setup.exe.part").exists());

    slow_handle.abort();
    handle.abort();
}

#[test]
fn verify_downloaded_installer_on_disk_rejects_escape_and_tampered_file() {
    let tmp = tempfile::tempdir().unwrap();
    let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
    root.ensure_layout().unwrap();

    let payload = synthetic_pe_bytes(256, 0x22);
    let expected_hash = sha256_hex(&payload);
    let version_dir = updates_root_dir(&root).join("0.2.0");
    fs::create_dir_all(&version_dir).unwrap();
    let exe_path = version_dir.join("Fictil_0.2.0_x64-setup.exe");
    fs::write(&exe_path, &payload).unwrap();

    let record = DownloadedUpdateRecord {
        version: "0.2.0".into(),
        channel: UpdateChannel::Stable,
        asset_name: "Fictil_0.2.0_x64-setup.exe".into(),
        file_path: exe_path.to_string_lossy().into_owned(),
        file_size_bytes: payload.len() as u64,
        sha256: expected_hash.clone(),
        checksum_status: ChecksumStatus::Verified,
    };

    // Valid file passes.
    assert!(verify_downloaded_installer_on_disk(&root, &record, 128).is_ok());

    // Escape outside updates root is rejected.
    let outside = tmp.path().join("outside-setup.exe");
    fs::write(&outside, &payload).unwrap();
    let escaped_record = DownloadedUpdateRecord {
        file_path: outside.to_string_lossy().into_owned(),
        ..record.clone()
    };
    assert!(verify_downloaded_installer_on_disk(&root, &escaped_record, 128).is_err());

    // Traversal in version / asset_name is rejected.
    let traversal_record = DownloadedUpdateRecord {
        version: "../0.2.0".into(),
        ..record.clone()
    };
    assert!(verify_downloaded_installer_on_disk(&root, &traversal_record, 128).is_err());

    // NTFS junction replacing version directory must be rejected.
    let junction_target = tmp.path().join("junction-target");
    fs::create_dir_all(&junction_target).unwrap();
    fs::write(junction_target.join("Fictil_0.3.0_x64-setup.exe"), &payload).unwrap();
    let junction_dir = updates_root_dir(&root).join("0.3.0");
    let mklink_status = Command::new("cmd")
        .args([
            "/C",
            "mklink",
            "/J",
            &junction_dir.to_string_lossy(),
            &junction_target.to_string_lossy(),
        ])
        .status()
        .unwrap();
    assert!(mklink_status.success());
    let junction_record = DownloadedUpdateRecord {
        version: "0.3.0".into(),
        asset_name: "Fictil_0.3.0_x64-setup.exe".into(),
        file_path: junction_dir
            .join("Fictil_0.3.0_x64-setup.exe")
            .to_string_lossy()
            .into_owned(),
        ..record.clone()
    };
    assert!(verify_downloaded_installer_on_disk(&root, &junction_record, 128).is_err());

    // Tampered bytes fail SHA-256 verification.
    let mut tampered = payload.clone();
    tampered[20] ^= 0xFF;
    fs::write(&exe_path, &tampered).unwrap();
    assert!(verify_downloaded_installer_on_disk(&root, &record, 128).is_err());

    // Non-PE header fails verification even if record hash matches.
    let non_pe = vec![0x00u8; 256];
    fs::write(&exe_path, &non_pe).unwrap();
    let non_pe_record = DownloadedUpdateRecord {
        sha256: sha256_hex(&non_pe),
        ..record
    };
    assert!(verify_downloaded_installer_on_disk(&root, &non_pe_record, 128).is_err());
}

#[tokio::test]
async fn download_rejects_disallowed_redirect_and_missing_sha256sums_entry() {
    let payload = synthetic_pe_bytes(256, 0x44);
    let expected_hash = sha256_hex(&payload);
    let app = Router::new()
        .route(
            "/redirect-evil",
            get(|| async {
                Response::builder()
                    .status(StatusCode::FOUND)
                    .header(header::LOCATION, "https://evil.example.invalid/setup.exe")
                    .body(Body::empty())
                    .unwrap()
            }),
        )
        .route(
            "/empty-sums.txt",
            get(|| async { "0000000000000000000000000000000000000000000000000000000000000000  other.exe\n" }),
        )
        .route(
            "/good.exe",
            get(move || {
                let payload = payload.clone();
                async move {
                    Response::builder()
                        .status(StatusCode::OK)
                        .body(Body::from(payload))
                        .unwrap()
                }
            }),
        );
    let (base_url, handle) = spawn_server(app).await;

    let tmp = tempfile::tempdir().unwrap();
    let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
    root.ensure_layout().unwrap();
    let settings = loopback_settings(MirrorPreset::Global, None);
    let source = UpdateSourceConfig {
        releases_api_url: format!("{base_url}/releases"),
        allow_loopback_http: true,
        min_installer_bytes: 128,
    };

    // Redirect to disallowed external host must be rejected.
    let redirect_release = ReleaseCandidate {
        version: "0.2.2".into(),
        tag_name: "v0.2.2".into(),
        name: "0.2.2".into(),
        notes: String::new(),
        published_at: None,
        html_url: String::new(),
        is_prerelease: false,
        installer_asset: Some(InstallerAssetInfo {
            name: "Fictil_0.2.2_x64-setup.exe".into(),
            download_url: format!("{base_url}/redirect-evil"),
            size_bytes: 256,
            api_sha256: Some(expected_hash.clone()),
            checksum_asset_url: None,
            has_checksum_anchor: true,
        }),
    };
    let redirect_err = download_and_verify_installer(
        &root,
        UpdateChannel::Stable,
        &redirect_release,
        &settings,
        &source,
        CancellationToken::new(),
        Arc::new(|_| {}),
    )
    .await
    .unwrap_err();
    assert!(!redirect_err.to_string().is_empty());

    // Present SHA256SUMS.txt missing the target installer entry must fail closed.
    let missing_sums_release = ReleaseCandidate {
        version: "0.2.3".into(),
        tag_name: "v0.2.3".into(),
        installer_asset: Some(InstallerAssetInfo {
            name: "Fictil_0.2.3_x64-setup.exe".into(),
            download_url: format!("{base_url}/good.exe"),
            size_bytes: 256,
            api_sha256: Some(expected_hash),
            checksum_asset_url: Some(format!("{base_url}/empty-sums.txt")),
            has_checksum_anchor: true,
        }),
        ..redirect_release
    };
    assert!(download_and_verify_installer(
        &root,
        UpdateChannel::Stable,
        &missing_sums_release,
        &settings,
        &source,
        CancellationToken::new(),
        Arc::new(|_| {}),
    )
    .await
    .is_err());

    handle.abort();
}

#[test]
fn build_installer_command_line_uses_passive_update_and_preserves_install_dir() {
    let exe = std::path::Path::new(r"D:\Fictil\temp\updates\Fictil_0.4.1_x64-setup.exe");

    assert_eq!(
        fictil_host::build_installer_command_line(exe, None),
        r#""D:\Fictil\temp\updates\Fictil_0.4.1_x64-setup.exe" /P /UPDATE /R"#
    );

    // `/D=` must be the unquoted final parameter per NSIS spec, stripping any `\\?\` prefix.
    let existing = std::path::Path::new(r"\\?\C:\Users\Littoral\AppData\Local\Fictil Studio");
    assert_eq!(
        fictil_host::build_installer_command_line(exe, Some(existing)),
        r#""D:\Fictil\temp\updates\Fictil_0.4.1_x64-setup.exe" /P /UPDATE /R /D=C:\Users\Littoral\AppData\Local\Fictil Studio"#
    );

    // Relative or quoted paths must not be appended to `/D=`.
    assert_eq!(
        fictil_host::build_installer_command_line(
            exe,
            Some(std::path::Path::new(r#"C:\Bad"Dir"#))
        ),
        r#""D:\Fictil\temp\updates\Fictil_0.4.1_x64-setup.exe" /P /UPDATE /R"#
    );
}
