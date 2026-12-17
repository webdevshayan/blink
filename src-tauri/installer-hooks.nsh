;; Blink NSIS installer hooks (Tauri: bundle.windows.nsis.installerHooks).
;;
;; THE v0.5.0 UPGRADE BUG (user-reported): the installer could not write
;; ggml-rpc-server.exe / ggml-base.dll / ggml-cpu-*.dll — "Error opening
;; file for writing" — because a previous Blink run had left the engine
;; processes alive and Windows had their files locked. The NSIS template
;; only kills the main app; the fleet + ASR children (llama-server.exe,
;; ggml-rpc-server.exe, whisper-server.exe) were never killed.
;;
;; Fix: kill every Blink-owned process BEFORE any file is copied, and wait
;; so Windows has released the handles. Same on uninstall.

!macro BLINK_KILL_PROCS
  nsExec::Exec 'taskkill /F /T /IM Blink.exe'
  Pop $0
  nsExec::Exec 'taskkill /F /T /IM llama-server.exe'
  Pop $0
  nsExec::Exec 'taskkill /F /T /IM ggml-rpc-server.exe'
  Pop $0
  nsExec::Exec 'taskkill /F /T /IM whisper-server.exe'
  Pop $0
  Sleep 800
!macroend

!macro NSIS_HOOK_PREINSTALL
  !insertmacro BLINK_KILL_PROCS
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro BLINK_KILL_PROCS
!macroend
