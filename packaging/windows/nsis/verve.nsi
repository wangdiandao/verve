; Verve Windows Installer Script (NSIS 3.x / MUI2)
; Locked Windows packaging format for Verve desktop releases.
;
; Expected defines passed via makensis:
;   /DVERSION=0.8.0
;   /DARCH=x64
;   /DSTAGING_DIR=path\to\staging
;   /DOUTFILE=path\to\Verve-0.8.0-windows-x64-setup.exe
;   /DICON_FILE=path\to\verve.ico
;   /DLICENSE_FILE=path\to\LICENSE

Unicode true
SetCompressor /SOLID lzma

!include "MUI2.nsh"
!include "x64.nsh"
!include "LogicLib.nsh"
!include "FileFunc.nsh"

!ifndef VERSION
  !define VERSION "0.8.0"
!endif
!ifndef ARCH
  !define ARCH "x64"
!endif
!ifndef STAGING_DIR
  !error "STAGING_DIR must be defined (e.g. /DSTAGING_DIR=target\nsis-staging)"
!endif
!ifndef OUTFILE
  !define OUTFILE "Verve-${VERSION}-windows-${ARCH}-setup.exe"
!endif
!ifndef ICON_FILE
  !define ICON_FILE "..\verve.ico"
!endif
!ifndef LICENSE_FILE
  !define LICENSE_FILE "..\..\..\LICENSE"
!endif

!define APP_NAME "Verve"
!define APP_EXE "verve-app.exe"
!define SERVICE_EXE "verve-service.exe"
!define KERNEL_EXE "mihomo.exe"
!define SERVICE_NAME "verve-service"
!define FIREWALL_RULE_NAME "Verve Privileged Mihomo Inbound"
!define PUBLISHER "Verve Contributors"
!define REPO_URL "https://github.com/wangdiandao/verve"
!define UNINSTALL_REG_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_NAME}"
!define INSTALL_REG_KEY "Software\${APP_NAME}"

Name "${APP_NAME} ${VERSION}"
OutFile "${OUTFILE}"
InstallDir "$PROGRAMFILES64\${APP_NAME}"
; Note: Do NOT use `InstallDirRegKey` here. NSIS stubs are 32-bit and evaluate `InstallDirRegKey`
; before `.onInit` runs `SetRegView 64`, which would only inspect `WOW6432Node` and miss custom
; 64-bit install paths (e.g. `D:\Program Files\Verve`). `.onInit` reads the 64-bit `InstallDir`
; value explicitly after `SetRegView 64`.
RequestExecutionLevel admin
ShowInstDetails show
ShowUnInstDetails show

; Modern UI configuration
!define MUI_ABORTWARNING
!define MUI_ICON "${ICON_FILE}"
!define MUI_UNICON "${ICON_FILE}"
; The installer runs elevated; launch Verve through Explorer so it starts with the
; signed-in user's normal (non-administrator) token.
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_FUNCTION LaunchVerveAsUser
!define MUI_FINISHPAGE_RUN_TEXT "$(LAUNCH_VERVE)"
!define MUI_LANGDLL_REGISTRY_ROOT "HKLM"
!define MUI_LANGDLL_REGISTRY_KEY "${INSTALL_REG_KEY}"
!define MUI_LANGDLL_REGISTRY_VALUENAME "InstallerLanguage"

; Installer pages
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_LICENSE "${LICENSE_FILE}"
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

; Uninstaller pages
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

; Languages (Simplified Chinese & English)
!insertmacro MUI_LANGUAGE "SimpChinese"
!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_RESERVEFILE_LANGDLL

; Installer / Uninstaller metadata (defined after MUI_LANGUAGE so LANG_ENGLISH is loaded)
VIProductVersion "${VERSION}.0"
VIAddVersionKey /LANG=${LANG_ENGLISH} "ProductName" "${APP_NAME}"
VIAddVersionKey /LANG=${LANG_ENGLISH} "CompanyName" "${PUBLISHER}"
VIAddVersionKey /LANG=${LANG_ENGLISH} "FileDescription" "${APP_NAME} Windows Installer"
VIAddVersionKey /LANG=${LANG_ENGLISH} "FileVersion" "${VERSION}"
VIAddVersionKey /LANG=${LANG_ENGLISH} "ProductVersion" "${VERSION}"
VIAddVersionKey /LANG=${LANG_ENGLISH} "LegalCopyright" "GPL-3.0-or-later"

; Localized strings
LangString SEC_CORE_NAME ${LANG_SIMPCHINESE} "Verve 核心程序（必需）"
LangString SEC_CORE_NAME ${LANG_ENGLISH} "Verve Core Application (Required)"
LangString SEC_CORE_DESC ${LANG_SIMPCHINESE} "安装 Verve 桌面客户端、内置 Mihomo 侧车内核、默认 GeoData 数据库与特权服务二进制，并注册 clash:// 协议。"
LangString SEC_CORE_DESC ${LANG_ENGLISH} "Install the Verve desktop client, bundled Mihomo sidecar, default GeoData databases, privileged service binary, and register clash:// deep links."

LangString SEC_DESKTOP_NAME ${LANG_SIMPCHINESE} "创建桌面快捷方式"
LangString SEC_DESKTOP_NAME ${LANG_ENGLISH} "Create Desktop Shortcut"
LangString SEC_DESKTOP_DESC ${LANG_SIMPCHINESE} "在桌面创建 Verve 启动快捷方式。"
LangString SEC_DESKTOP_DESC ${LANG_ENGLISH} "Create a Verve shortcut on the Desktop."

LangString LAUNCH_VERVE ${LANG_SIMPCHINESE} "安装完成后启动 Verve"
LangString LAUNCH_VERVE ${LANG_ENGLISH} "Launch Verve after installation"

LangString ERR_64BIT_ONLY ${LANG_SIMPCHINESE} "Verve 仅支持 64 位 Windows 系统。"
LangString ERR_64BIT_ONLY ${LANG_ENGLISH} "Verve requires a 64-bit version of Windows."

Var ServiceWasInstalled
Var ServiceWasRunning
Var ServiceWasDisabled
Var AppWasRunning
Var ShouldRelaunchSilent
Var CommitPhaseStarted
Var InstallFailedFile

LangString MSG_STOPPING_APP ${LANG_SIMPCHINESE} "正在停止正在运行的 Verve 进程…"
LangString MSG_STOPPING_APP ${LANG_ENGLISH} "Stopping running Verve processes..."

LangString ERR_INSTALL_FILE_FAILED ${LANG_SIMPCHINESE} "无法写入文件 $InstallFailedFile，升级已中止并保留原有程序文件。请检查磁盘可用空间或关闭占用进程后重试。"
LangString ERR_INSTALL_FILE_FAILED ${LANG_ENGLISH} "Failed to write $InstallFailedFile. The upgrade was aborted and existing application files were preserved. Check available disk space or close locking processes and try again."

LangString WARN_SERVICE_UPGRADE_FAILED ${LANG_SIMPCHINESE} "特权服务升级或重启失败（退出码 $0）。安装已完成，您可以在打开 Verve 后前往设置页重新安装或修复服务。"
LangString WARN_SERVICE_UPGRADE_FAILED ${LANG_ENGLISH} "Failed to upgrade or restart the privileged service (exit code $0). Installation completed; you can repair the service from Verve Settings after launching."

Function .onInit
  ${If} ${RunningX64}
    SetRegView 64
  ${Else}
    MessageBox MB_OK|MB_ICONSTOP "$(ERR_64BIT_ONLY)"
    Abort
  ${EndIf}

  StrCpy $ServiceWasInstalled "0"
  StrCpy $ServiceWasRunning "0"
  StrCpy $ServiceWasDisabled "0"
  StrCpy $AppWasRunning "0"
  StrCpy $ShouldRelaunchSilent "0"
  StrCpy $CommitPhaseStarted "0"
  StrCpy $InstallFailedFile ""

  ; Restore the previous 64-bit installation directory unless `/D=` was explicitly passed.
  ClearErrors
  ${GetOptions} $CMDLINE "/D=" $R2
  ${If} ${Errors}
    ReadRegStr $R3 HKLM "${INSTALL_REG_KEY}" "InstallDir"
    ${If} $R3 != ""
      StrCpy $INSTDIR $R3
    ${EndIf}
  ${EndIf}
  ClearErrors

  ; Check /VERVE_LAUNCH=1 flag passed by in-app updater for post-upgrade launch.
  ${GetParameters} $R0
  ${GetOptions} $R0 "/VERVE_LAUNCH=" $R1
  ${If} $R1 == "1"
    StrCpy $ShouldRelaunchSilent "1"
  ${EndIf}

  ${IfNot} ${Silent}
    !insertmacro MUI_LANGDLL_DISPLAY
  ${EndIf}
FunctionEnd

Function un.onInit
  ${If} ${RunningX64}
    SetRegView 64
  ${EndIf}
  !insertmacro MUI_UNGETLANGUAGE
FunctionEnd

Function LaunchVerveAsUser
  Exec '"$WINDIR\explorer.exe" "$INSTDIR\${APP_EXE}"'
FunctionEnd

Function StopServiceWithWait
  Exch $R0 ; service name
  Push $R1
  Push $0
  Push $1

  nsExec::ExecToStack 'sc stop "$R0"'
  Pop $0
  Pop $1

  ; Poll up to 10 seconds (20 x 500ms) until SCM reports STOPPED.
  StrCpy $R1 0
  ${DoWhile} $R1 < 20
    nsExec::ExecToStack 'cmd /C sc query "$R0" | findstr /C:"STOPPED"'
    Pop $0
    Pop $1
    ${If} $0 == 0
      ${ExitDo}
    ${EndIf}
    Sleep 500
    IntOp $R1 $R1 + 1
  ${Loop}

  Pop $1
  Pop $0
  Pop $R1
  Pop $R0
FunctionEnd

LangString ERR_MAINTENANCE ${LANG_SIMPCHINESE} "无法安全停止 Verve 或恢复代理。请退出其他副本，检查服务所属目录，并在原 Windows 账户中正常退出 Verve 后重试。"
LangString ERR_MAINTENANCE ${LANG_ENGLISH} "Verve could not stop safely or restore the proxy. Close other copies, check the service location and quit Verve from the original Windows account before retrying."

!macro MaintenanceFailed
  SetErrorLevel 1
  MessageBox MB_ICONSTOP|MB_OK "$(ERR_MAINTENANCE)" /SD IDOK
  Abort
!macroend

!macro MaintenanceScript ACTION
  nsExec::ExecToStack '"$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$PLUGINSDIR\maintenance.ps1" -Action ${ACTION}'
  Pop $0
  Pop $1
!macroend

!macro PrepareMaintenance
  InitPluginsDir
  ClearErrors
  File "/oname=$PLUGINSDIR\maintenance.ps1" "maintenance.ps1"
  File "/oname=$PLUGINSDIR\verve-recover.exe" "${STAGING_DIR}\verve-recover.exe"
  ${If} ${Errors}
    !insertmacro MaintenanceFailed
  ${EndIf}
  System::Call 'kernel32::SetEnvironmentVariableW(w "VERVE_NSIS_INSTDIR", w "$INSTDIR") i.r0'
  ${If} $0 == 0
    !insertmacro MaintenanceFailed
  ${EndIf}
  !insertmacro MaintenanceScript Prepare
  ${If} $0 == "10"
    StrCpy $AppWasRunning "1"
  ${ElseIf} $0 != "0"
    !insertmacro MaintenanceFailed
  ${EndIf}

  ; The packaged helper takes the same single-instance lock as Verve before reading the marker.
  nsExec::ExecToStack '"$PLUGINSDIR\verve-recover.exe"'
  Pop $0
  Pop $1
  ${If} $0 != "0"
    !insertmacro MaintenanceFailed
  ${EndIf}
!macroend

!macro StopWorkers
  !insertmacro MaintenanceScript StopWorkers
  ${If} $0 != "0"
    !insertmacro MaintenanceFailed
  ${EndIf}
!macroend

!macro DeleteProtocolIfOwned SCHEME
  Push $0
  ReadRegStr $0 HKCR "${SCHEME}\shell\open\command" ""
  ${If} $0 == '"$INSTDIR\${APP_EXE}" "%1"'
    DeleteRegKey HKCR "${SCHEME}"
  ${EndIf}
  Pop $0
!macroend

Function StopRunningInstances
  DetailPrint "$(MSG_STOPPING_APP)"
  !insertmacro PrepareMaintenance

  ; Inspect SCM registration, running state, and disabled start type before stopping the service:
  ; - `$ServiceWasInstalled = "1"` when `verve-service` exists in SCM;
  ; - `$ServiceWasRunning = "1"` only when actually `RUNNING`;
  ; - `$ServiceWasDisabled = "1"` when `START_TYPE` is `DISABLED` (never upgraded or force-started).
  nsExec::ExecToStack 'sc query "${SERVICE_NAME}"'
  Pop $0
  Pop $1
  ${If} $0 == 0
    StrCpy $ServiceWasInstalled "1"

    nsExec::ExecToStack 'cmd /C sc query "${SERVICE_NAME}" | findstr /C:"RUNNING"'
    Pop $0
    Pop $1
    ${If} $0 == 0
      StrCpy $ServiceWasRunning "1"
    ${EndIf}

    nsExec::ExecToStack 'cmd /C sc qc "${SERVICE_NAME}" | findstr /C:"DISABLED"'
    Pop $0
    Pop $1
    ${If} $0 == 0
      StrCpy $ServiceWasDisabled "1"
    ${EndIf}

    Push "${SERVICE_NAME}"
    Call StopServiceWithWait
  ${EndIf}

  !insertmacro StopWorkers
  Sleep 400
FunctionEnd

Function un.StopRunningInstances
  !insertmacro PrepareMaintenance

  ; Use the packaged service helper even when the installed file is missing or damaged.
  File "/oname=$PLUGINSDIR\${SERVICE_EXE}" "${STAGING_DIR}\${SERVICE_EXE}"
  nsExec::ExecToStack '"$PLUGINSDIR\${SERVICE_EXE}" --uninstall'
  Pop $0
  Pop $1

  ; Repeat the idempotent SCM and firewall cleanup if the service helper failed.
  nsExec::ExecToStack 'sc stop "${SERVICE_NAME}"'
  Pop $0
  Pop $1
  Sleep 500
  nsExec::ExecToStack 'sc delete "${SERVICE_NAME}"'
  Pop $0
  Pop $1

  nsExec::ExecToStack 'netsh advfirewall firewall delete rule name="${FIREWALL_RULE_NAME}"'
  Pop $0
  Pop $1

  !insertmacro StopWorkers
FunctionEnd

; Two-phase transactional file upgrade macros (`.new` staging -> `.old` swap -> bulk cleanup):
;   Phase 1 (`StageFileNew`): extract every file to `<dest>.new` before touching any existing file.
;   Pre-commit (`PrepareCleanOld`): purge any stale `<dest>.old` left by a prior power-lost install
;     while `$CommitPhaseStarted == "0"` so rollback can never restore an older generation's `.old`.
;   Phase 2 (`CommitFileAtomic`): with `$CommitPhaseStarted == "1"`, move existing `<dest>` ->
;     `<dest>.old` and `<dest>.new` -> `<dest>` WITHOUT deleting `<dest>.old`.
;   Phase 3 (`CleanupFileOld`): remove all `<dest>.old` backups only after every file committed.
;   Failure (`RollbackFileAtomic`): called in strict reverse order to delete `.new` files and,
;     only when `$CommitPhaseStarted == "1"`, restore every `.old` backup back to `<dest>`.
!macro StageFileNew TARGET_DIR SRC_FILE DEST_NAME
  SetOutPath "${TARGET_DIR}"
  ClearErrors
  Delete "${TARGET_DIR}\${DEST_NAME}.new"
  ClearErrors
  File "/oname=${DEST_NAME}.new" "${SRC_FILE}"
  ${If} ${Errors}
    Delete "${TARGET_DIR}\${DEST_NAME}.new"
    StrCpy $InstallFailedFile "${DEST_NAME}"
    Goto install_file_failed
  ${EndIf}
!macroend

!macro PrepareCleanOld TARGET_DIR DEST_NAME
  ${If} ${FileExists} "${TARGET_DIR}\${DEST_NAME}.old"
    ClearErrors
    Delete "${TARGET_DIR}\${DEST_NAME}.old"
    ${If} ${Errors}
      StrCpy $InstallFailedFile "${DEST_NAME}.old"
      Goto install_file_failed
    ${EndIf}
  ${EndIf}
!macroend

!macro CommitFileAtomic TARGET_DIR DEST_NAME
  ${If} ${FileExists} "${TARGET_DIR}\${DEST_NAME}"
    ClearErrors
    Rename "${TARGET_DIR}\${DEST_NAME}" "${TARGET_DIR}\${DEST_NAME}.old"
    ${If} ${Errors}
      StrCpy $InstallFailedFile "${DEST_NAME}"
      Goto install_file_failed
    ${EndIf}
  ${EndIf}
  ClearErrors
  Rename "${TARGET_DIR}\${DEST_NAME}.new" "${TARGET_DIR}\${DEST_NAME}"
  ${If} ${Errors}
    StrCpy $InstallFailedFile "${DEST_NAME}"
    Goto install_file_failed
  ${EndIf}
!macroend

!macro RollbackFileAtomic TARGET_DIR DEST_NAME
  ClearErrors
  Delete "${TARGET_DIR}\${DEST_NAME}.new"
  ${If} $CommitPhaseStarted == "1"
    ${If} ${FileExists} "${TARGET_DIR}\${DEST_NAME}.old"
      ClearErrors
      Delete "${TARGET_DIR}\${DEST_NAME}"
      ClearErrors
      Rename "${TARGET_DIR}\${DEST_NAME}.old" "${TARGET_DIR}\${DEST_NAME}"
    ${EndIf}
  ${EndIf}
!macroend

!macro CleanupFileOld TARGET_DIR DEST_NAME
  ClearErrors
  Delete "${TARGET_DIR}\${DEST_NAME}.old"
!macroend

Section "$(SEC_CORE_NAME)" SecCore
  SectionIn RO

  Call StopRunningInstances

  ; Phase 1: Stage every shipped binary, asset, and bundled GeoData file to `<dest>.new`.
  ; Any disk-full or write failure aborts before touching any existing installed file.
  !insertmacro StageFileNew "$INSTDIR" "${STAGING_DIR}\${APP_EXE}" "${APP_EXE}"
  !insertmacro StageFileNew "$INSTDIR" "${STAGING_DIR}\${SERVICE_EXE}" "${SERVICE_EXE}"
  !insertmacro StageFileNew "$INSTDIR" "${STAGING_DIR}\${KERNEL_EXE}" "${KERNEL_EXE}"
  !insertmacro StageFileNew "$INSTDIR" "${STAGING_DIR}\verve.ico" "verve.ico"
  !insertmacro StageFileNew "$INSTDIR" "${STAGING_DIR}\LICENSE" "LICENSE"
  !insertmacro StageFileNew "$INSTDIR" "${STAGING_DIR}\THIRD-PARTY-LICENSES.txt" "THIRD-PARTY-LICENSES.txt"
  !insertmacro StageFileNew "$INSTDIR\geodata" "${STAGING_DIR}\geodata\Country.mmdb" "Country.mmdb"
  !insertmacro StageFileNew "$INSTDIR\geodata" "${STAGING_DIR}\geodata\GeoIP.dat" "GeoIP.dat"
  !insertmacro StageFileNew "$INSTDIR\geodata" "${STAGING_DIR}\geodata\GeoSite.dat" "GeoSite.dat"
  !insertmacro StageFileNew "$INSTDIR\geodata" "${STAGING_DIR}\geodata\ASN.mmdb" "ASN.mmdb"
  SetOutPath "$INSTDIR"

  ; Pre-commit: Purge any stale `.old` files left behind by an interrupted earlier install while
  ; `$CommitPhaseStarted == "0"` so a failed rollback can never overwrite live files with older `.old`.
  !insertmacro PrepareCleanOld "$INSTDIR" "${APP_EXE}"
  !insertmacro PrepareCleanOld "$INSTDIR" "${SERVICE_EXE}"
  !insertmacro PrepareCleanOld "$INSTDIR" "${KERNEL_EXE}"
  !insertmacro PrepareCleanOld "$INSTDIR" "verve.ico"
  !insertmacro PrepareCleanOld "$INSTDIR" "LICENSE"
  !insertmacro PrepareCleanOld "$INSTDIR" "THIRD-PARTY-LICENSES.txt"
  !insertmacro PrepareCleanOld "$INSTDIR\geodata" "Country.mmdb"
  !insertmacro PrepareCleanOld "$INSTDIR\geodata" "GeoIP.dat"
  !insertmacro PrepareCleanOld "$INSTDIR\geodata" "GeoSite.dat"
  !insertmacro PrepareCleanOld "$INSTDIR\geodata" "ASN.mmdb"

  ; Phase 2: Move existing files to `<dest>.old` and swap `<dest>.new` into place.
  ; All `.old` backups stay on disk until the entire set commits cleanly.
  StrCpy $CommitPhaseStarted "1"
  !insertmacro CommitFileAtomic "$INSTDIR" "${APP_EXE}"
  !insertmacro CommitFileAtomic "$INSTDIR" "${SERVICE_EXE}"
  !insertmacro CommitFileAtomic "$INSTDIR" "${KERNEL_EXE}"
  !insertmacro CommitFileAtomic "$INSTDIR" "verve.ico"
  !insertmacro CommitFileAtomic "$INSTDIR" "LICENSE"
  !insertmacro CommitFileAtomic "$INSTDIR" "THIRD-PARTY-LICENSES.txt"
  !insertmacro CommitFileAtomic "$INSTDIR\geodata" "Country.mmdb"
  !insertmacro CommitFileAtomic "$INSTDIR\geodata" "GeoIP.dat"
  !insertmacro CommitFileAtomic "$INSTDIR\geodata" "GeoSite.dat"
  !insertmacro CommitFileAtomic "$INSTDIR\geodata" "ASN.mmdb"

  ; Phase 3: Entire payload committed — clean up `.old` backups.
  !insertmacro CleanupFileOld "$INSTDIR" "${APP_EXE}"
  !insertmacro CleanupFileOld "$INSTDIR" "${SERVICE_EXE}"
  !insertmacro CleanupFileOld "$INSTDIR" "${KERNEL_EXE}"
  !insertmacro CleanupFileOld "$INSTDIR" "verve.ico"
  !insertmacro CleanupFileOld "$INSTDIR" "LICENSE"
  !insertmacro CleanupFileOld "$INSTDIR" "THIRD-PARTY-LICENSES.txt"
  !insertmacro CleanupFileOld "$INSTDIR\geodata" "Country.mmdb"
  !insertmacro CleanupFileOld "$INSTDIR\geodata" "GeoIP.dat"
  !insertmacro CleanupFileOld "$INSTDIR\geodata" "GeoSite.dat"
  !insertmacro CleanupFileOld "$INSTDIR\geodata" "ASN.mmdb"

  ; Write uninstaller
  WriteUninstaller "$INSTDIR\Uninstall.exe"

  ; Start Menu shortcuts
  CreateDirectory "$SMPROGRAMS\${APP_NAME}"
  CreateShortCut "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk" "$INSTDIR\${APP_EXE}" "" "$INSTDIR\verve.ico" 0
  CreateShortCut "$SMPROGRAMS\${APP_NAME}\Uninstall ${APP_NAME}.lnk" "$INSTDIR\Uninstall.exe" "" "$INSTDIR\verve.ico" 0

  ; Persist installation directory & metadata
  WriteRegStr HKLM "${INSTALL_REG_KEY}" "InstallDir" "$INSTDIR"
  WriteRegStr HKLM "${INSTALL_REG_KEY}" "Version" "${VERSION}"

  ; Register clash:// and clash-verge:// deep-link URI handlers
  WriteRegStr HKCR "clash" "" "URL:Clash Subscription Protocol"
  WriteRegStr HKCR "clash" "URL Protocol" ""
  WriteRegStr HKCR "clash\DefaultIcon" "" "$INSTDIR\verve.ico,0"
  WriteRegStr HKCR "clash\shell\open\command" "" '"$INSTDIR\${APP_EXE}" "%1"'

  WriteRegStr HKCR "clash-verge" "" "URL:Clash Verge Subscription Protocol"
  WriteRegStr HKCR "clash-verge" "URL Protocol" ""
  WriteRegStr HKCR "clash-verge\DefaultIcon" "" "$INSTDIR\verve.ico,0"
  WriteRegStr HKCR "clash-verge\shell\open\command" "" '"$INSTDIR\${APP_EXE}" "%1"'

  ; Register Add/Remove Programs entry
  WriteRegStr HKLM "${UNINSTALL_REG_KEY}" "DisplayName" "${APP_NAME}"
  WriteRegStr HKLM "${UNINSTALL_REG_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKLM "${UNINSTALL_REG_KEY}" "Publisher" "${PUBLISHER}"
  WriteRegStr HKLM "${UNINSTALL_REG_KEY}" "URLInfoAbout" "${REPO_URL}"
  WriteRegStr HKLM "${UNINSTALL_REG_KEY}" "DisplayIcon" "$INSTDIR\verve.ico,0"
  WriteRegStr HKLM "${UNINSTALL_REG_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKLM "${UNINSTALL_REG_KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKLM "${UNINSTALL_REG_KEY}" "QuietUninstallString" '"$INSTDIR\Uninstall.exe" /S'
  WriteRegDWORD HKLM "${UNINSTALL_REG_KEY}" "NoModify" 1
  WriteRegDWORD HKLM "${UNINSTALL_REG_KEY}" "NoRepair" 1

  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  IntFmt $0 "0x%08X" $0
  WriteRegDWORD HKLM "${UNINSTALL_REG_KEY}" "EstimatedSize" "$0"

  ; After all files have atomically committed, idempotently upgrade an already-registered,
  ; non-disabled privileged service. `--install` preserves the owner SID and custom allowlists:
  ; - Running before upgrade -> `--install --trusted-dir "$INSTDIR"` (stages, updates, starts, and
  ;   verifies IPC readiness in one step);
  ; - Stopped (and not DISABLED) before upgrade -> `--install --no-start --trusted-dir "$INSTDIR"`
  ;   (stages the new binary and updates config without force-starting a stopped service).
  ${If} $ServiceWasInstalled == "1"
    ${If} $ServiceWasDisabled != "1"
      ${If} $ServiceWasRunning == "1"
        nsExec::ExecToStack '"$INSTDIR\${SERVICE_EXE}" --install --trusted-dir "$INSTDIR"'
      ${Else}
        nsExec::ExecToStack '"$INSTDIR\${SERVICE_EXE}" --install --no-start --trusted-dir "$INSTDIR"'
      ${EndIf}
      Pop $0
      Pop $1
      ${If} $0 != 0
        DetailPrint "Warning: ${SERVICE_EXE} --install failed (exit code $0): $1"
        ${IfNot} ${Silent}
          MessageBox MB_OK|MB_ICONEXCLAMATION "$(WARN_SERVICE_UPGRADE_FAILED)"
        ${EndIf}
      ${EndIf}
    ${EndIf}
  ${EndIf}

  ; Auto-relaunch when triggered silently with /VERVE_LAUNCH=1 by the in-app updater
  ${If} ${Silent}
    ${If} $ShouldRelaunchSilent == "1"
      Call LaunchVerveAsUser
    ${EndIf}
  ${EndIf}
  Goto sec_core_done

install_file_failed:
  ; Reverse-order transactional rollback: delete any `.new` files and restore every `.old` backup
  ; so no partial mix of old and new files is ever left on disk.
  !insertmacro RollbackFileAtomic "$INSTDIR\geodata" "ASN.mmdb"
  !insertmacro RollbackFileAtomic "$INSTDIR\geodata" "GeoSite.dat"
  !insertmacro RollbackFileAtomic "$INSTDIR\geodata" "GeoIP.dat"
  !insertmacro RollbackFileAtomic "$INSTDIR\geodata" "Country.mmdb"
  !insertmacro RollbackFileAtomic "$INSTDIR" "THIRD-PARTY-LICENSES.txt"
  !insertmacro RollbackFileAtomic "$INSTDIR" "LICENSE"
  !insertmacro RollbackFileAtomic "$INSTDIR" "verve.ico"
  !insertmacro RollbackFileAtomic "$INSTDIR" "${KERNEL_EXE}"
  !insertmacro RollbackFileAtomic "$INSTDIR" "${SERVICE_EXE}"
  !insertmacro RollbackFileAtomic "$INSTDIR" "${APP_EXE}"

  ; Restore the previous privileged service if it was running before the aborted upgrade.
  ${If} $ServiceWasRunning == "1"
    nsExec::ExecToStack 'sc start "${SERVICE_NAME}"'
    Pop $0
    Pop $1
  ${EndIf}
  ; Always notify interactive installs and in-app silent updates (`/VERVE_LAUNCH=1`) instead of
  ; silently exiting on disk-full or file-write errors.
  ${IfNot} ${Silent}
    MessageBox MB_OK|MB_ICONSTOP "$(ERR_INSTALL_FILE_FAILED)"
  ${ElseIf} $ShouldRelaunchSilent == "1"
    MessageBox MB_OK|MB_ICONSTOP "$(ERR_INSTALL_FILE_FAILED)"
  ${EndIf}
  ; Relaunch the restored previous application if Verve was running (or invoked by the in-app
  ; updater) so the user is never stranded offline after an aborted upgrade.
  ${If} ${FileExists} "$INSTDIR\${APP_EXE}"
    ${If} $ShouldRelaunchSilent == "1"
    ${OrIf} $AppWasRunning == "1"
      Call LaunchVerveAsUser
    ${EndIf}
  ${EndIf}
  Abort

sec_core_done:
SectionEnd

Section "$(SEC_DESKTOP_NAME)" SecDesktop
  CreateShortCut "$DESKTOP\${APP_NAME}.lnk" "$INSTDIR\${APP_EXE}" "" "$INSTDIR\verve.ico" 0
SectionEnd

!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${SecCore} "$(SEC_CORE_DESC)"
  !insertmacro MUI_DESCRIPTION_TEXT ${SecDesktop} "$(SEC_DESKTOP_DESC)"
!insertmacro MUI_FUNCTION_DESCRIPTION_END

Section "Uninstall"
  Call un.StopRunningInstances

  Delete "$INSTDIR\geodata\Country.mmdb"
  Delete "$INSTDIR\geodata\GeoIP.dat"
  Delete "$INSTDIR\geodata\GeoSite.dat"
  Delete "$INSTDIR\geodata\ASN.mmdb"
  RMDir "$INSTDIR\geodata"
  Delete "$INSTDIR\${APP_EXE}"
  Delete "$INSTDIR\${SERVICE_EXE}"
  Delete "$INSTDIR\${KERNEL_EXE}"
  Delete "$INSTDIR\verve.ico"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\THIRD-PARTY-LICENSES.txt"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"

  Delete "$DESKTOP\${APP_NAME}.lnk"
  Delete "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk"
  Delete "$SMPROGRAMS\${APP_NAME}\Uninstall ${APP_NAME}.lnk"
  RMDir "$SMPROGRAMS\${APP_NAME}"

  !insertmacro DeleteProtocolIfOwned "clash"
  !insertmacro DeleteProtocolIfOwned "clash-verge"
  ReadRegStr $0 HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${APP_NAME}"
  ${If} $0 == '"$INSTDIR\${APP_EXE}" --autostart'
  ${OrIf} $0 == '"$INSTDIR\${APP_EXE}" --autostart --silent'
  ${OrIf} $0 == '"$INSTDIR\${APP_EXE}"'
    DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${APP_NAME}"
  ${EndIf}
  DeleteRegKey HKLM "${UNINSTALL_REG_KEY}"
  DeleteRegKey HKLM "${INSTALL_REG_KEY}"
SectionEnd
