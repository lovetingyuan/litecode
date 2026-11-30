!macro LiteCodeContextMenu KEY TARGET
  WriteRegStr HKCU "Software\Classes\${KEY}\shell\LiteCode" "" "Open with LiteCode"
  WriteRegStr HKCU "Software\Classes\${KEY}\shell\LiteCode" "Icon" '"$INSTDIR\${MAINBINARYNAME}.exe",0'
  !if "${KEY}" == "Directory\Background"
    ; Background clicks select no items. Also remove the restriction left by older installs.
    DeleteRegValue HKCU "Software\Classes\${KEY}\shell\LiteCode" "MultiSelectModel"
  !else
    WriteRegStr HKCU "Software\Classes\${KEY}\shell\LiteCode" "MultiSelectModel" "Single"
  !endif
  WriteRegStr HKCU "Software\Classes\${KEY}\shell\LiteCode\command" "" '"$INSTDIR\${MAINBINARYNAME}.exe" --open-path "${TARGET}"'
!macroend

!macro LiteCodeRemoveContextMenu KEY TARGET
  ReadRegStr $R0 HKCU "Software\Classes\${KEY}\shell\LiteCode\command" ""
  ${If} $R0 == '"$INSTDIR\${MAINBINARYNAME}.exe" --open-path "${TARGET}"'
    DeleteRegKey HKCU "Software\Classes\${KEY}\shell\LiteCode"
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTINSTALL
  !insertmacro LiteCodeContextMenu "*" "%1"
  ; A final dot prevents a drive root's trailing backslash from escaping the closing quote.
  !insertmacro LiteCodeContextMenu "Directory" "%1\."
  !insertmacro LiteCodeContextMenu "Directory\Background" "%V\."
  ${If} ${FileExists} "$INSTDIR\bin\litecode.exe"
    nsExec::ExecToLog '"$INSTDIR\bin\litecode.exe" --internal-register-path "$INSTDIR\bin"'
  ${EndIf}
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  ${If} ${FileExists} "$INSTDIR\bin\litecode.exe"
    InitPluginsDir
    CopyFiles /SILENT "$INSTDIR\bin\litecode.exe" "$PLUGINSDIR\litecode-cli.exe"
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  !insertmacro LiteCodeRemoveContextMenu "*" "%1"
  !insertmacro LiteCodeRemoveContextMenu "Directory" "%1\."
  !insertmacro LiteCodeRemoveContextMenu "Directory\Background" "%V\."
  ${If} ${FileExists} "$PLUGINSDIR\litecode-cli.exe"
    nsExec::ExecToLog '"$PLUGINSDIR\litecode-cli.exe" --internal-unregister-path "$INSTDIR\bin"'
    Delete "$PLUGINSDIR\litecode-cli.exe"
  ${EndIf}
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
!macroend
