!macro NSIS_HOOK_POSTINSTALL
  ; Skip the interactive autostart prompt during silent auto-upgrades (/S) so
  ; upgrades finish unattended while preserving any existing autostart entry.
  IfSilent no_autostart
  ; Optional autostart prompt.
  MessageBox MB_ICONQUESTION|MB_YESNO "Run ${PRODUCTNAME} on Windows startup?" IDNO no_autostart
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${PRODUCTNAME}" '"$INSTDIR\${MAINBINARYNAME}.exe" --windows-startup'
  no_autostart:
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ; Do not leave an autostart entry pointing at a removed executable.
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${PRODUCTNAME}"
!macroend
