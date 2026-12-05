; GNU/LLVM Windows builds load WebView2Loader.dll dynamically. WiX bundles
; the loader automatically, but NSIS needs to copy it beside the executable.
; Resolve it from the actual binary path so custom targets/build folders work.
!macro NSIS_HOOK_POSTINSTALL
  !searchreplace KOALACOPY_BINARY_DIR "${MAINBINARYSRCPATH}" "${MAINBINARYNAME}.exe" ""
  !if /FileExists "${KOALACOPY_BINARY_DIR}WebView2Loader.dll"
    SetOutPath "$INSTDIR"
    File /oname=WebView2Loader.dll "${KOALACOPY_BINARY_DIR}WebView2Loader.dll"
  !endif
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  Delete "$INSTDIR\WebView2Loader.dll"
  RMDir "$INSTDIR"
!macroend
