; Fictil NSIS installer lifecycle hooks.
; Gracefully stops any running fictil-studio.exe (including tray/pill residents)
; and fictild.exe before upgrade/overwrite or uninstall so locked binaries can be
; replaced or removed cleanly without admin rights.

; Keep wizard header titles cleanly left-aligned with Fictil's 150x57 header bitmap on the right.
!define MUI_HEADERIMAGE_RIGHT

!macro NSIS_HOOK_PREINSTALL
  IfFileExists "$INSTDIR\fictil-launcher.exe" 0 fictil_preinstall_skip_shutdown
  DetailPrint "Stopping running Fictil processes..."
  nsExec::ExecToLog /TIMEOUT=30000 '"$INSTDIR\fictil-launcher.exe" --shutdown-all --no-ui'
  Pop $0
fictil_preinstall_skip_shutdown:
  IfFileExists "$INSTDIR\appkiln-launcher.exe" 0 fictil_preinstall_skip_legacy_shutdown
  DetailPrint "Stopping legacy AppKiln processes..."
  nsExec::ExecToLog /TIMEOUT=30000 '"$INSTDIR\appkiln-launcher.exe" --shutdown-all --no-ui'
  Pop $0
fictil_preinstall_skip_legacy_shutdown:
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  IfFileExists "$INSTDIR\fictil-launcher.exe" 0 fictil_preuninstall_skip_shutdown
  DetailPrint "Stopping running Fictil processes..."
  nsExec::ExecToLog /TIMEOUT=30000 '"$INSTDIR\fictil-launcher.exe" --shutdown-all --no-ui'
  Pop $0
fictil_preuninstall_skip_shutdown:
  IfFileExists "$INSTDIR\fictil-guard.exe" 0 fictil_preuninstall_skip_guard
  DetailPrint "Removing optional FictilGuard WFP service (if installed)..."
  nsExec::ExecToLog /TIMEOUT=15000 '"$INSTDIR\fictil-guard.exe" --uninstall'
  Pop $0
fictil_preuninstall_skip_guard:
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "Fictil"
!macroend
