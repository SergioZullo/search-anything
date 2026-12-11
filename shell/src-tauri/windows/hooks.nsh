; Search Anything's additions to Tauri's NSIS installer (bundle.windows.nsis.installerHooks).

; The helper folder is replaced whole: an update would otherwise leave behind what an older version had there and
; this one doesn't (another ffmpeg's DLLs).
!macro NSIS_HOOK_PREINSTALL
  ${If} $INSTDIR != ""
    RMDir /r "$INSTDIR\helper"
  ${EndIf}
!macroend

; "Delete the application data" also takes the model (865 MB) and the index: the app keeps them in
; %LOCALAPPDATA%\Search Anything, not in the data folders named after its identifier, which Tauri deletes. Never on an
; update. DigUp's own folder (%LOCALAPPDATA%\DigUp) is another app's and is left alone.
!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $DeleteAppDataCheckboxState = 1
  ${AndIf} $UpdateMode <> 1
    RMDir /r "$LOCALAPPDATA\Search Anything\Models"
    RMDir /r "$LOCALAPPDATA\Search Anything\index"
    RMDir "$LOCALAPPDATA\Search Anything"
  ${EndIf}
!macroend
