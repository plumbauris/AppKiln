; AppKiln NSIS installer lifecycle hooks.
; Gracefully stops any running appkiln-studio.exe (including tray/pill residents)
; and appkilnd.exe before upgrade/overwrite or uninstall so locked binaries can be
; replaced or removed cleanly without admin rights.

!macro NSIS_HOOK_PREINSTALL
  IfFileExists "$INSTDIR\appkiln-launcher.exe" 0 appkiln_preinstall_skip_shutdown
  DetailPrint "Stopping running AppKiln processes..."
  nsExec::ExecToLog /TIMEOUT=30000 '"$INSTDIR\appkiln-launcher.exe" --shutdown-all --no-ui'
  Pop $0
appkiln_preinstall_skip_shutdown:
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  IfFileExists "$INSTDIR\appkiln-launcher.exe" 0 appkiln_preuninstall_skip_shutdown
  DetailPrint "Stopping running AppKiln processes..."
  nsExec::ExecToLog /TIMEOUT=30000 '"$INSTDIR\appkiln-launcher.exe" --shutdown-all --no-ui'
  Pop $0
appkiln_preuninstall_skip_shutdown:
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "AppKiln"
!macroend
