; IOSwitch 安装包的钩子：随桌面端安装 ioswitch 命令，维护当前用户的 PATH。
; PATH 的读写和文件占用查询都在 ioswitch.exe 里，这里只按绝对路径调用、检查退出码。

; 旧的 ioswitch.exe 还在被普通子 Shell 使用时，不覆盖、不删除，也不改 PATH。
; 用临时目录里的副本查询，查询本身不占用原文件。
!macro IOSWITCH_WAIT_FOR_CLI RETRY SILENT
  ${If} ${FileExists} "$INSTDIR\cli\ioswitch.exe"
    InitPluginsDir
    CopyFiles /SILENT "$INSTDIR\cli\ioswitch.exe" "$PLUGINSDIR\ioswitch-maint.exe"
    ${RETRY}:
    nsExec::ExecToLog '"$PLUGINSDIR\ioswitch-maint.exe" __inuse "$INSTDIR\cli\ioswitch.exe"'
    Pop $0
    ${If} $0 == 3
      IfSilent ${SILENT}
      MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "请在使用 IOSwitch 的普通子 Shell 中输入 exit，然后重试。" IDRETRY ${RETRY}
      Abort
      ${SILENT}:
      SetErrorLevel 3
      Abort
    ${EndIf}
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREINSTALL
  !insertmacro IOSWITCH_WAIT_FOR_CLI ioswitch_install_retry ioswitch_install_silent
!macroend

!macro NSIS_HOOK_POSTINSTALL
  nsExec::ExecToLog '"$INSTDIR\cli\ioswitch.exe" __path add "$INSTDIR\cli"'
  Pop $0
  ; 装断网保护，要管理员确认。装过的不再问；没确认的，打开终端时 IOSwitch 会再问
  ${IfNot} ${Silent}
    nsExec::ExecToLog '"$INSTDIR\cli\ioswitch.exe" __fence install'
    Pop $0
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro IOSWITCH_WAIT_FOR_CLI ioswitch_uninstall_retry ioswitch_uninstall_silent
!macroend

; 文件删除后用维护副本删掉安装时加的那一项。升级时新版安装完会重新加上。
; 断网保护和给 Chrome 写过的策略也删掉，一起只要一次管理员确认；都没有就不弹，升级时保留
!macro NSIS_HOOK_POSTUNINSTALL
  ${If} ${FileExists} "$PLUGINSDIR\ioswitch-maint.exe"
  ${AndIfNot} ${FileExists} "$INSTDIR\cli\ioswitch.exe"
    nsExec::ExecToLog '"$PLUGINSDIR\ioswitch-maint.exe" __path remove'
    Pop $0
    ${If} $UpdateMode <> 1
      nsExec::ExecToLog '"$PLUGINSDIR\ioswitch-maint.exe" __cleanup'
      Pop $0
    ${EndIf}
  ${EndIf}
!macroend
