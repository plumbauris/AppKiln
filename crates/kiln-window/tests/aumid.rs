use kiln_window::{app_aumid, get_process_aumid, set_process_aumid};

#[test]
fn sets_and_reads_explicit_process_app_user_model_id() {
    let expected = app_aumid("a1b2c3d4");
    assert_eq!(expected, "AppKiln.App.a1b2c3d4");
    set_process_aumid("a1b2c3d4").unwrap();
    assert_eq!(get_process_aumid().unwrap(), expected);
}
