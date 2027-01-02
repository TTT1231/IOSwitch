; IOSwitch 安装包的钩子：随桌面端安装 ioswitch 命令，维护当前用户的 PATH，
; 更新和卸载前关掉 IOSwitch、终端和网页版。
; 具体的事都在 ioswitch.exe 里做，这里只用临时目录里的副本调用、检查退出码，不占用原文件。

!define IOSWITCH_CLI "${__FILEDIR__}\..\target\release\cli\ioswitch.exe"
!define IOSWITCH_MAINT "$PLUGINSDIR\ioswitch-maint.exe"
!define IOSWITCH_TEXT "$PLUGINSDIR\close.ini"

; 先问，确认后全部关掉，都退出了才往下走。取消或关不掉就中止，这时还没有改过文件、PATH 和断网保护。
; 静默时没法问：开着终端或网页版就以退出码 3 中止，不关；只有 IOSwitch 自己在运行时直接退出它
!macro IOSWITCH_CLOSE MODE
  ${Do}
    ; 检查程序没跑起来时显示这两句
    StrCpy $1 "IOSwitch"
    StrCpy $2 "没能检查 IOSwitch 是否还在运行，请重试。"
    nsExec::ExecToLog '"${IOSWITCH_MAINT}" __close list "$INSTDIR" "${IOSWITCH_TEXT}" ${MODE}'
    Pop $0
    ${If} $0 == "0"
      ${Break}
    ${EndIf}
    ${If} $0 == "3"
    ${AndIf} ${Silent}
      SetErrorLevel 3
      Abort
    ${EndIf}
    ${If} ${FileExists} "${IOSWITCH_TEXT}"
      ReadINIStr $1 "${IOSWITCH_TEXT}" close title
      ReadINIStr $2 "${IOSWITCH_TEXT}" close failed
    ${EndIf}
    ${If} $0 == "3"
    ${OrIf} $0 == "4"
      ${IfNot} ${Silent}
        ReadINIStr $3 "${IOSWITCH_TEXT}" close body
        ; MB_OKCANCEL | MB_ICONEXCLAMATION，返回 1 是确定
        System::Call 'user32::MessageBoxW(p $HWNDPARENT, w r3, w r1, i 0x31) i .r0'
        ${If} $0 <> 1
          SetErrorLevel 1
          Abort
        ${EndIf}
      ${EndIf}
      nsExec::ExecToLog '"${IOSWITCH_MAINT}" __close run "$INSTDIR"'
      Pop $0
      ${If} $0 == "0"
        ${Break}
      ${EndIf}
    ${EndIf}
    ${If} ${Silent}
      SetErrorLevel 3
      Abort
    ${EndIf}
    ; MB_RETRYCANCEL | MB_ICONEXCLAMATION，返回 4 是重试
    System::Call 'user32::MessageBoxW(p $HWNDPARENT, w r2, w r1, i 0x35) i .r0'
    ${If} $0 <> 4
      SetErrorLevel 1
      Abort
    ${EndIf}
  ${Loop}
!macroend

; 用新版的程序关旧版的
!macro NSIS_HOOK_PREINSTALL
  InitPluginsDir
  File "/oname=${IOSWITCH_MAINT}" "${IOSWITCH_CLI}"
  !insertmacro IOSWITCH_CLOSE install
!macroend

!macro NSIS_HOOK_POSTINSTALL
  nsExec::ExecToLog '"$INSTDIR\cli\ioswitch.exe" __path add "$INSTDIR\cli"'
  Pop $0
  ; 装断网保护，连「Claude防护」和记录拦截用的采集组件也一起装，要管理员确认。装过的、用户关掉的不再问；
  ; 没确认的，打开终端时 IOSwitch 会再问
  ${IfNot} ${Silent}
    nsExec::ExecToLog '"$INSTDIR\cli\ioswitch.exe" __fence install claude collector'
    Pop $0
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  ${If} ${FileExists} "$INSTDIR\cli\ioswitch.exe"
    InitPluginsDir
    CopyFiles /SILENT "$INSTDIR\cli\ioswitch.exe" "${IOSWITCH_MAINT}"
    ${If} $UpdateMode = 1
      !insertmacro IOSWITCH_CLOSE install
    ${Else}
      !insertmacro IOSWITCH_CLOSE uninstall
      ; 卸载时勾了删除数据，账号的也删掉。位置记在 profiles.json 里，后面就删了，所以放在这里。
      ; 不能用 RmDir /r：它会顺着里面的链接，删掉别处的项目。
      ; Cowork 的虚拟机刚关掉时，要等它放开文件，最多一分半
      ${If} $DeleteAppDataCheckboxState = 1
        DetailPrint "正在删除账号数据，可能要一两分钟"
        nsExec::ExecToLog '"${IOSWITCH_MAINT}" __erase "$PROFILE\.ioswitch" "$LOCALAPPDATA\${BUNDLEID}\profiles.json"'
        Pop $0
        ${If} $0 != "0"
        ${AndIfNot} ${Silent}
          StrCpy $1 "卸载 IOSwitch"
          StrCpy $2 "有些账号数据没有删掉，里面可能还有登录信息。卸载完请手动删除 $PROFILE\.ioswitch"
          ${If} $0 == "2"
            StrCpy $2 "账号数据已经删掉，但 Claude 虚拟机的文件还被占着，可能有几个 GB。$\n$\n重启电脑后，在 $LOCALAPPDATA\Packages\Claude_pzs8sxrjxfjjc\LocalCache\Roaming 或 $APPDATA 里，删掉名字是「Claude-」加 8 位编号的文件夹。"
          ${EndIf}
          ; MB_ICONEXCLAMATION
          System::Call 'user32::MessageBoxW(p $HWNDPARENT, w r2, w r1, i 0x30) i .r0'
        ${EndIf}
      ${EndIf}
    ${EndIf}
  ${EndIf}
!macroend

; 文件删除后用维护副本删掉安装时加的那一项。升级时新版安装完会重新加上。
; 断网保护、Claude防护的浏览器策略、采集组件和给 Chrome 写过的策略也删掉，一起只要一次管理员确认；都没有就不弹，升级时保留。
; 删规则前再查一次，还有带标记的程序开着就留着规则
!macro NSIS_HOOK_POSTUNINSTALL
  ${If} ${FileExists} "${IOSWITCH_MAINT}"
  ${AndIfNot} ${FileExists} "$INSTDIR\cli\ioswitch.exe"
    nsExec::ExecToLog '"${IOSWITCH_MAINT}" __path remove'
    Pop $0
    ${If} $UpdateMode <> 1
      nsExec::ExecToLog '"${IOSWITCH_MAINT}" __cleanup'
      Pop $0
    ${EndIf}
  ${EndIf}
!macroend
