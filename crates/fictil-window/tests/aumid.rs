use fictil_window::{app_aumid, get_process_aumid, set_process_aumid, WebRunnerConfig, WindowError};
use std::path::PathBuf;

#[test]
fn sets_and_reads_explicit_process_app_user_model_id() {
    let expected = app_aumid("a1b2c3d4");
    assert_eq!(expected, "Fictil.App.a1b2c3d4");
    set_process_aumid("a1b2c3d4").unwrap();
    assert_eq!(get_process_aumid().unwrap(), expected);
}

#[test]
fn rejects_invalid_app_ids_consistently() {
    let too_long = "a".repeat(65);
    for bad in ["", "..", "a..b", "a b", "-lead", "_lead", "a/b", too_long.as_str()] {
        assert!(
            matches!(set_process_aumid(bad), Err(WindowError::InvalidAppId(_))),
            "expected set_process_aumid({bad:?}) to reject"
        );
        let cfg = WebRunnerConfig::new(
            bad,
            "Title",
            "http://demo.fictil.local/",
            PathBuf::from(r"D:\Fictil\sandboxes\demo\webview2"),
            "http://127.0.0.1:9999/pac.js",
        );
        assert!(
            matches!(cfg.validate(), Err(WindowError::InvalidAppId(_))),
            "expected WebRunnerConfig::validate({bad:?}) to reject"
        );
    }

    let max_ok = "a".repeat(64);
    let ok_cfg = WebRunnerConfig::new(
        max_ok,
        "Title",
        "http://demo.fictil.local/",
        PathBuf::from(r"D:\Fictil\sandboxes\demo\webview2"),
        "http://127.0.0.1:9999/pac.js",
    );
    assert!(ok_cfg.validate().is_ok());
}
