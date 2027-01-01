use fictil_gateway::{GatewayServer, UpstreamTarget};
use std::time::{Duration, Instant};
use tokio::process::Command;

#[tokio::test]
async fn webview2_preserves_local_storage_across_gateway_and_port_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let static_dir = tmp.path().join("site");
    let wv_data = tmp.path().join("webview2");
    std::fs::create_dir_all(&static_dir).unwrap();
    std::fs::write(static_dir.join("index.html"), "<!doctype html><html><body>ok</body></html>").unwrap();

    let runner_bin = env!("CARGO_BIN_EXE_fictil-runner");

    // Run 1 on Gateway #1 (random port A): write localStorage key on http://persist1.fictil.local/
    let gw1 = GatewayServer::start().await.unwrap();
    let port1 = gw1.port();
    gw1.set_route("persist1", UpstreamTarget::StaticDir { path: static_dir.clone() });
    let out1 = tmp.path().join("run1.txt");
    let st1 = Command::new(runner_bin)
        .args([
            "--mode", "web",
            "--app-id", "persist1",
            "--title", "Persist Test",
            "--url", &GatewayServer::app_origin("persist1"),
            "--user-data-dir", &wv_data.to_string_lossy(),
            "--pac-url", &gw1.pac_url(),
            "--smoke-script", "localStorage.setItem('fictil_k', 'clay-42'); setTimeout(function(){ window.ipc.postMessage(location.origin + '|' + localStorage.getItem('fictil_k')); }, 500);",
            "--smoke-output", &out1.to_string_lossy(),
        ])
        .status()
        .await
        .unwrap();
    assert!(st1.success());
    assert_eq!(std::fs::read_to_string(&out1).unwrap().trim(), "http://persist1.fictil.local|clay-42");
    gw1.shutdown().await;

    // Run 2 on Gateway #2 (different port B): verify localStorage survived!
    let gw2 = GatewayServer::start().await.unwrap();
    assert_ne!(port1, gw2.port());
    gw2.set_route("persist1", UpstreamTarget::StaticDir { path: static_dir });
    let out2 = tmp.path().join("run2.txt");
    let st2 = Command::new(runner_bin)
        .args([
            "--mode", "web",
            "--app-id", "persist1",
            "--title", "Persist Test",
            "--url", &GatewayServer::app_origin("persist1"),
            "--user-data-dir", &wv_data.to_string_lossy(),
            "--pac-url", &gw2.pac_url(),
            "--smoke-script", "window.ipc.postMessage(location.origin + '|' + localStorage.getItem('fictil_k'));",
            "--smoke-output", &out2.to_string_lossy(),
        ])
        .status()
        .await
        .unwrap();
    assert!(st2.success());
    assert_eq!(std::fs::read_to_string(&out2).unwrap().trim(), "http://persist1.fictil.local|clay-42");
    gw2.shutdown().await;
}

#[tokio::test]
async fn js_window_close_exits_runner_cleanly() {
    let tmp = tempfile::tempdir().unwrap();
    let static_dir = tmp.path().join("site");
    let wv_data = tmp.path().join("webview2");
    std::fs::create_dir_all(&static_dir).unwrap();
    std::fs::write(static_dir.join("index.html"), "<!doctype html><html><body>ok</body></html>").unwrap();

    let gw = GatewayServer::start().await.unwrap();
    gw.set_route("close1", UpstreamTarget::StaticDir { path: static_dir });
    let out = tmp.path().join("close.txt");
    let runner_bin = env!("CARGO_BIN_EXE_fictil-runner");

    let start = Instant::now();
    let status = Command::new(runner_bin)
        .args([
            "--mode", "web",
            "--app-id", "close1",
            "--title", "Close Test",
            "--url", &GatewayServer::app_origin("close1"),
            "--user-data-dir", &wv_data.to_string_lossy(),
            "--pac-url", &gw.pac_url(),
            "--smoke-script", "window.close();",
            "--smoke-output", &out.to_string_lossy(),
        ])
        .status()
        .await
        .unwrap();
    let elapsed = start.elapsed();
    gw.shutdown().await;

    assert!(status.success(), "expected exit 0 from window.close(), got {status:?} in {elapsed:?}");
    assert!(elapsed < Duration::from_secs(10), "window.close() took too long: {elapsed:?}");
    assert!(!out.exists(), "smoke output should not be written when window.close() exits without IPC");
}
