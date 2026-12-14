; 9-zip installer hooks: add the Explorer menu after installing and remove it
; before uninstalling, so nothing is left in the registry. The installer is
; per-machine and runs as administrator, so the menu is written for all users.

!macro NSIS_HOOK_POSTINSTALL
  ExecWait '"$INSTDIR\9-zip.exe" --register-shell --all-users'
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  ExecWait '"$INSTDIR\9-zip.exe" --unregister-shell --all-users'
!macroend
