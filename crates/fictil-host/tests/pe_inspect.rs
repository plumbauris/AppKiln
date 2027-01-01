use fictil_core::FictilRoot;
use fictil_host::{
    ensure_app_icon, extract_pe_icon_to_ico, inspect_pe_file, inspect_storage_usage, IconSource,
    PeSignatureStatus, PeSubsystem,
};
use std::fs;
use std::path::Path;

#[test]
fn inspect_pe_classifies_real_windows_console_and_gui_binaries() {
    let cmd_exe = Path::new(r"C:\Windows\System32\cmd.exe");
    let cmd_meta = inspect_pe_file(cmd_exe).expect("inspect cmd.exe");
    assert_eq!(cmd_meta.subsystem, PeSubsystem::Console);
    assert!(cmd_meta.is_64bit);
    assert!(!cmd_meta.requires_admin);
    assert_eq!(cmd_meta.sha256.len(), 64);
    assert!(cmd_meta.file_size_bytes > 10_000);

    let notepad_exe = Path::new(r"C:\Windows\System32\notepad.exe");
    if notepad_exe.is_file() {
        let np_meta = inspect_pe_file(notepad_exe).expect("inspect notepad.exe");
        assert_eq!(np_meta.subsystem, PeSubsystem::Gui);
        assert!(np_meta.is_64bit);
        assert!(!np_meta.requires_admin);
        assert_eq!(np_meta.sha256.len(), 64);
    }
}

#[test]
fn inspect_pe_rejects_non_pe_files_and_detects_require_admin_marker() {
    let tmp = tempfile::tempdir().unwrap();
    let bad = tmp.path().join("not_an_exe.exe");
    fs::write(&bad, b"this is definitely not a windows PE executable file at all").unwrap();
    assert!(inspect_pe_file(&bad).is_err());

    // Build a minimal synthetic PE32+ GUI image embedding a UAC `requireAdministrator` manifest.
    let synthetic = tmp.path().join("admin_tool.exe");
    let mut bytes = vec![0u8; 512];
    bytes[0..2].copy_from_slice(b"MZ");
    bytes[60..64].copy_from_slice(&128u32.to_le_bytes()); // e_lfanew = 128
    bytes[128..132].copy_from_slice(b"PE\0\0");
    bytes[128 + 20..128 + 22].copy_from_slice(&240u16.to_le_bytes()); // SizeOfOptionalHeader
    let opt = 128 + 24;
    bytes[opt..opt + 2].copy_from_slice(&0x020bu16.to_le_bytes()); // PE32+
    bytes[opt + 68..opt + 70].copy_from_slice(&2u16.to_le_bytes()); // Windows GUI
    bytes[opt + 108..opt + 112].copy_from_slice(&16u32.to_le_bytes()); // NumberOfRvaAndSizes
    bytes.extend_from_slice(
        br#"<requestedExecutionLevel level="requireAdministrator" uiAccess="false"/>"#,
    );
    fs::write(&synthetic, &bytes).unwrap();

    let meta = inspect_pe_file(&synthetic).expect("inspect synthetic PE");
    assert!(meta.is_64bit);
    assert_eq!(meta.subsystem, PeSubsystem::Gui);
    assert!(meta.requires_admin);
    assert_eq!(meta.signature_status, PeSignatureStatus::Unsigned);
    assert!(!meta.has_authenticode_table);
}

#[test]
fn extract_pe_icon_and_ensure_app_icon_work_on_real_gui_exe() {
    let notepad = Path::new(r"C:\Windows\System32\notepad.exe");
    if !notepad.is_file() {
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let ico_out = tmp.path().join("notepad.ico");
    let extracted = extract_pe_icon_to_ico(notepad, &ico_out).expect("extract notepad icon");
    assert!(extracted, "notepad.exe should embed a Win32 icon");
    let ico_bytes = fs::read(&ico_out).unwrap();
    assert!(ico_bytes.len() > 100);
    assert_eq!(&ico_bytes[0..4], &[0, 0, 1, 0]);

    // Also verify `ensure_app_icon` picks up a portable `.exe` in workspace automatically.
    let sandbox_dir = tmp.path().join("sandbox-app");
    let ws = sandbox_dir.join("workspace");
    fs::create_dir_all(&ws).unwrap();
    fs::copy(notepad, ws.join("portable-notepad.exe")).unwrap();

    let icon_res = ensure_app_icon(&sandbox_dir, "demo-pe-app", "Notepad", None).unwrap();
    assert_eq!(icon_res.source, IconSource::ExtractedPe);
    assert!(icon_res.icon_path.is_file());
}

#[test]
fn storage_breakdown_counts_toolchain_caches() {
    let tmp = tempfile::tempdir().unwrap();
    let root = FictilRoot::new(tmp.path().join("FictilRoot")).unwrap();
    root.ensure_layout().unwrap();

    let go_mod = root.store_dir().join("go-mod");
    let cargo_cache = root.store_dir().join("cargo");
    let sccache = root.store_dir().join("sccache");
    fs::create_dir_all(&go_mod).unwrap();
    fs::create_dir_all(&cargo_cache).unwrap();
    fs::create_dir_all(&sccache).unwrap();
    fs::write(go_mod.join("mod.zip"), vec![1u8; 1024]).unwrap();
    fs::write(cargo_cache.join("crate.tar"), vec![2u8; 2048]).unwrap();
    fs::write(sccache.join("obj.bin"), vec![3u8; 512]).unwrap();

    let breakdown = inspect_storage_usage(&root).unwrap();
    assert_eq!(breakdown.toolchain_cache_bytes, 1024 + 2048 + 512);
}
