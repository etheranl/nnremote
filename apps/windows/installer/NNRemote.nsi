; NNRemote Formal Windows x64 Setup Installer (NSIS 3.x)
; Usage: makensis /DAPP_VERSION=0.2.0 /DSTAGE_DIR=win-stage /DOUT_FILE=NNRemote-v0.2.0-windows-x64-setup.exe NNRemote.nsi

!include "MUI2.nsh"
!include "x64.nsh"

!ifndef APP_VERSION
  !define APP_VERSION "0.2.0"
!endif
!ifndef STAGE_DIR
  !define STAGE_DIR "..\..\..\win-stage"
!endif
!ifndef OUT_FILE
  !define OUT_FILE "NNRemote-setup.exe"
!endif

Name "NNRemote ${APP_VERSION}"
OutFile "${OUT_FILE}"
Unicode True
InstallDir "$PROGRAMFILES64\NNRemote"
InstallDirRegKey HKLM "Software\NNRemote" "InstallDir"
RequestExecutionLevel admin
SetCompressor /SOLID lzma

!define MUI_ICON "..\..\..\assets\logo\nnremote.ico"
!define MUI_UNICON "..\..\..\assets\logo\nnremote.ico"
!define MUI_ABORTWARNING
!define MUI_FINISHPAGE_RUN "$INSTDIR\NNRemote.exe"
!define MUI_FINISHPAGE_RUN_PARAMETERS "--launch-service"
!define MUI_FINISHPAGE_RUN_TEXT "Launch NNRemote now"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "SimpChinese"
!insertmacro MUI_LANGUAGE "Russian"
!insertmacro MUI_LANGUAGE "French"

Section "NNRemote Core App (Required)" SecCore
  SectionIn RO
  SetOutPath "$INSTDIR"

  File "${STAGE_DIR}\NNRemote.exe"
  File "${STAGE_DIR}\nn-web.exe"
  File "${STAGE_DIR}\nn-cli.exe"
  File "${STAGE_DIR}\README.md"

  WriteUninstaller "$INSTDIR\Uninstall.exe"

  ; Start Menu & Desktop Shortcuts
  CreateDirectory "$SMPROGRAMS\NNRemote"
  CreateShortcut "$SMPROGRAMS\NNRemote\NNRemote.lnk" "$INSTDIR\NNRemote.exe" "" "$INSTDIR\NNRemote.exe" 0
  CreateShortcut "$SMPROGRAMS\NNRemote\Uninstall NNRemote.lnk" "$INSTDIR\Uninstall.exe"
  CreateShortcut "$DESKTOP\NNRemote.lnk" "$INSTDIR\NNRemote.exe" "" "$INSTDIR\NNRemote.exe" 0

  ; Allow inbound LAN/Tailscale direct UDP/TCP for installed NNRemote (clears stale Block rules too)
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name=all program="$INSTDIR\NNRemote.exe"'
  nsExec::ExecToLog 'netsh advfirewall firewall add rule name="NNRemote" dir=in action=allow program="$INSTDIR\NNRemote.exe" enable=yes profile=private,domain'

  ; Add / Remove Programs Registry Entry
  WriteRegStr HKLM "Software\NNRemote" "InstallDir" "$INSTDIR"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\NNRemote" "DisplayName" "NNRemote"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\NNRemote" "DisplayVersion" "${APP_VERSION}"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\NNRemote" "Publisher" "NNRemote"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\NNRemote" "DisplayIcon" "$INSTDIR\NNRemote.exe"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\NNRemote" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegDWORD HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\NNRemote" "NoModify" 1
  WriteRegDWORD HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\NNRemote" "NoRepair" 1
SectionEnd

Section "Elevated Host Service (Control Admin Windows & Firewall Ready)" SecService
  nsExec::ExecToLog '"$INSTDIR\NNRemote.exe" --install-service'
SectionEnd

Section "Uninstall"
  nsExec::ExecToLog '"$INSTDIR\NNRemote.exe" --uninstall-service'
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name=all program="$INSTDIR\NNRemote.exe"'
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "NNRemote"

  Delete "$DESKTOP\NNRemote.lnk"
  Delete "$SMPROGRAMS\NNRemote\NNRemote.lnk"
  Delete "$SMPROGRAMS\NNRemote\Uninstall NNRemote.lnk"
  RMDir "$SMPROGRAMS\NNRemote"

  Delete "$INSTDIR\NNRemote.exe"
  Delete "$INSTDIR\nn-web.exe"
  Delete "$INSTDIR\nn-cli.exe"
  Delete "$INSTDIR\README.md"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"

  DeleteRegKey HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\NNRemote"
  DeleteRegKey HKLM "Software\NNRemote"
SectionEnd

LangString DESC_SecCore ${LANG_ENGLISH} "NNRemote desktop client, Web Viewer gateway, and CLI."
LangString DESC_SecService ${LANG_ENGLISH} "Register elevated unattended host task so remote control works across lock screens and UAC admin prompts."
LangString DESC_SecCore ${LANG_SIMPCHINESE} "NNRemote 桌面客户端、Web 网关与命令行工具。"
LangString DESC_SecService ${LANG_SIMPCHINESE} "注册系统级无人值守服务，支持开机自启、锁屏界面与 UAC 管理员弹窗控制。"

!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${SecCore} $(DESC_SecCore)
  !insertmacro MUI_DESCRIPTION_TEXT ${SecService} $(DESC_SecService)
!insertmacro MUI_FUNCTION_DESCRIPTION_END
