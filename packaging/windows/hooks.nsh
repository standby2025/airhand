; Airhand: English / Simplified Chinese UI and installation path checks.
!define AIRHAND_UNINSTKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Airhand"
!define AIRHAND_USERKEY "Software\Airhand"
!define AIRHAND_STARTUPKEY "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run"
!define AIRHAND_VDDKEY "Software\Airhand\VirtualDisplay"
!define AIRHAND_USBIP_UNINSTKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\{199505b0-b93d-4521-a8c7-897818e0205a}_is1"
!include nsDialogs.nsh
!include WinVer.nsh

Var AirhandAdmin
Var AirhandExisting
Var AirhandRelaunch
LangString AirhandModeTop 2052 "为所有用户安装：Airhand 作为系统服务运行，锁屏、登录界面和 UAC 确认框也能被远程控制，开机后不用登录就能连上。$\r$\n$\r$\n仅为我安装：不需要管理员权限，但上面这些都不行，以管理员身份运行的窗口也只能看、不能操作。"
LangString AirhandModeTop 1033 "For all users: Airhand runs as a system service, so the lock screen, the sign-in screen and UAC prompts can be controlled too, even before anyone signs in.$\r$\n$\r$\nJust for me: no administrator rights needed, but none of the above, and windows running as administrator can only be viewed."
LangString AirhandModeAllUsers 2052 "为所有用户安装（推荐）"
LangString AirhandModeAllUsers 1033 "Install for all users (recommended)"
LangString AirhandModeCurrentUser 2052 "仅为我安装"
LangString AirhandModeCurrentUser 1033 "Install just for me"
LangString AirhandUpgradeNeedsAdmin 2052 "这台电脑已经为所有用户安装了 Airhand，升级或重新安装需要管理员权限。$\r$\n$\r$\n点“确定”后按提示输入管理员密码。"
LangString AirhandUpgradeNeedsAdmin 1033 "Airhand is installed for all users on this computer, so upgrading or reinstalling it needs administrator rights.$\r$\n$\r$\nClick OK, then enter an administrator password when asked."
LangString AirhandNoAdmin 2052 "没有获得管理员权限，安装程序将退出。"
LangString AirhandNoAdmin 1033 "Didn't get administrator rights, Setup will exit."
LangString AirhandUninstallNeedsAdmin 2052 "卸载为所有用户安装的 Airhand 需要管理员权限。"
LangString AirhandUninstallNeedsAdmin 1033 "Uninstalling Airhand installed for all users needs administrator rights."
LangString RemoveTitle 2052 "卸载 Airhand"
LangString RemoveTitle 1033 "Uninstall Airhand"
LangString RemoveSubtitle 2052 "如果只是升级，取消卸载，直接运行新版安装包即可。"
LangString RemoveSubtitle 1033 "Just upgrading? Cancel and run the new installer instead."
LangString RemoveIntro 2052 "卸载会断开远程连接并停止共享。已保存的设备和个人偏好会保留。"
LangString RemoveIntro 1033 "Uninstalling ends remote sessions and stops sharing. Your saved devices and personal preferences stay on this computer."
LangString KeepChoice 2052 "准备重装，保留本机控制码和配对"
LangString KeepChoice 1033 "Reinstall later — keep this computer's control code and pairings"
LangString KeepDetail 2052 "按相同方式重装后，已配对的设备仍可连接。"
LangString KeepDetail 1033 "Previously paired devices can reconnect after reinstalling for the same users."
LangString DeleteChoice 2052 "删除本机配置和配对"
LangString DeleteChoice 1033 "Delete this computer's host settings and pairings"
LangString DeleteDetail 2052 "重装后需要重新配对。不再共享这台电脑时请选择此项。"
LangString DeleteDetail 1033 "Pair again if you reinstall. Choose this if you no longer want to share this computer."
LangString ResumeRemoval 2052 "上次卸载未完成。点击“卸载”继续，沿用上次的数据保留选择。"
LangString ResumeRemoval 1033 "The previous uninstall was interrupted. Click Uninstall to finish with the previous data choice."
LangString ComponentTitle 2052 "同时卸载哪些组件？"
LangString ComponentTitle 1033 "Also remove optional components?"
LangString ComponentSubtitle 2052 "只卸载勾选的组件。不确定时请保留。"
LangString ComponentSubtitle 1033 "Only checked components will be removed. Leave unchecked if unsure."
LangString VddRemove 2052 "虚拟显示器驱动（Airhand 的 VDD）"
LangString VddRemove 1033 "Airhand virtual display driver (VDD)"
LangString UsbRemove 2052 "虚拟 USB 驱动（usbip-win2，系统共享）"
LangString UsbRemove 1033 "Virtual USB driver (usbip-win2, shared system-wide)"
LangString ConptyRemove 2052 "终端增强包（不影响 Windows 自带的 ConPTY）"
LangString ConptyRemove 1033 "Terminal add-on (does not remove Windows ConPTY)"
LangString UsbWarning 2052 "卸载 usbip-win2 需要管理员权限，USB 设备可能短暂断开，其他应用也会受影响。"
LangString UsbWarning 1033 "Removing usbip-win2 requires admin rights. USB devices may briefly disconnect and other apps may be affected."

LangString AirhandDirTop 2052 "为所有用户安装时只能装在 Program Files 里：Airhand 作为系统服务运行，别的位置普通用户可能改得了它的程序。仅为我安装时，请选择 Program Files 和 Windows 文件夹之外的可写位置。"
LangString AirhandDirTop 1033 "For all users, Airhand must be in Program Files: it runs as a system service, and elsewhere ordinary users might be able to change it. Just for you, choose a writable location outside Program Files and the Windows folder."
!define MUI_DIRECTORYPAGE_TEXT_TOP "$(AirhandDirTop)"
!macro AIRHAND_UNDER RESULT DIR
  Push $R0
  Push $R1
  StrLen $R0 "${DIR}\"
  StrCpy $R1 $INSTDIR $R0
  StrCpy ${RESULT} 0
  ${IfThen} $R1 == "${DIR}\" ${|} StrCpy ${RESULT} 1 ${|}
  Pop $R1
  Pop $R0
!macroend
Function AirhandCheckInstDir
  Push $1
  ${If} $Mode == "AllUsers"
    StrCpy $0 0
    !insertmacro AIRHAND_UNDER $1 $PROGRAMFILES64
    ${IfThen} $1 == 1 ${|} StrCpy $0 1 ${|}
    !insertmacro AIRHAND_UNDER $1 $PROGRAMFILES32
    ${IfThen} $1 == 1 ${|} StrCpy $0 1 ${|}
  ${Else}
    StrCpy $0 1
    !insertmacro AIRHAND_UNDER $1 $PROGRAMFILES64
    ${IfThen} $1 == 1 ${|} StrCpy $0 0 ${|}
    !insertmacro AIRHAND_UNDER $1 $PROGRAMFILES32
    ${IfThen} $1 == 1 ${|} StrCpy $0 0 ${|}
    !insertmacro AIRHAND_UNDER $1 $WINDIR
    ${IfThen} $1 == 1 ${|} StrCpy $0 0 ${|}
  ${EndIf}
  Pop $1
FunctionEnd

Function .onVerifyInstDir
  Push $0
  Call AirhandCheckInstDir
  ${If} $0 != 1
    Pop $0
    Abort
  ${EndIf}
  Pop $0
FunctionEnd

Function AirhandCheckRunning
  Push $0
  System::Call 'kernel32::OpenEventW(i 0x00100000, i 0, w "Local\Airhand.Quit") p .r0'
  ${If} $0 P<> 0
    StrCpy $AirhandRelaunch 1
    System::Call 'kernel32::CloseHandle(p r0)'
  ${EndIf}
  Pop $0
FunctionEnd

Var KeepHost
Var KeepChoiceButton
Var DeleteChoiceButton
Var ComponentMask
Var VddCheckbox
Var UsbCheckbox
Var ConptyCheckbox

Function un.ChooseRemoval
  Pop $0
  GetDlgItem $0 $HWNDPARENT 1
  EnableWindow $0 1
FunctionEnd

Function un.RemovalPage
  StrCpy $KeepHost ""
  StrCpy $KeepChoiceButton 0
  ${If} $PassiveMode == 1
    Abort
  ${EndIf}
  !insertmacro MUI_HEADER_TEXT "$(RemoveTitle)" "$(RemoveSubtitle)"
  nsDialogs::Create 1018
  Pop $0
  ${If} $0 == error
    SetErrorLevel 1603
    Quit
  ${EndIf}
  ${If} ${FileExists} "$INSTDIR\.airhand-unregistered"
    StrCpy $KeepHost "resume"
    ${NSD_CreateLabel} 0 0 100% 38u "$(ResumeRemoval)"
    Pop $0
  ${Else}
    ${NSD_CreateLabel} 0 0 100% 26u "$(RemoveIntro)"
    Pop $0
    ${NSD_CreateFirstRadioButton} 0 30u 100% 14u "$(KeepChoice)"
    Pop $KeepChoiceButton
    ${NSD_OnClick} $KeepChoiceButton un.ChooseRemoval
    ${NSD_CreateLabel} 12u 46u 95% 24u "$(KeepDetail)"
    Pop $0
    ${NSD_CreateAdditionalRadioButton} 0 73u 100% 14u "$(DeleteChoice)"
    Pop $DeleteChoiceButton
    ${NSD_OnClick} $DeleteChoiceButton un.ChooseRemoval
    ${NSD_CreateLabel} 12u 89u 95% 24u "$(DeleteDetail)"
    Pop $0
    GetDlgItem $0 $HWNDPARENT 1
    EnableWindow $0 0
  ${EndIf}
  nsDialogs::Show
FunctionEnd

Function un.RemovalPageLeave
  ${If} $KeepHost == "resume"
    Return
  ${EndIf}
  ${NSD_GetState} $KeepChoiceButton $0
  ${NSD_GetState} $DeleteChoiceButton $1
  ${If} $0 == $1
    Abort
  ${EndIf}
  StrCpy $KeepHost $0
FunctionEnd

; No component work in setup, upgrades, silent uninstall or retries.
Function un.Components
  StrCpy $ComponentMask 0
  ${If} $PassiveMode == 1
  ${OrIf} $KeepHost == "resume"
    Abort
  ${EndIf}
  StrCpy $VddCheckbox 0
  StrCpy $UsbCheckbox 0
  StrCpy $ConptyCheckbox 0
  StrCpy $1 ""
  ${If} $Mode == "AllUsers"
    ReadRegStr $1 HKLM "${AIRHAND_VDDKEY}" "Instance"
  ${EndIf}
  ReadRegStr $2 HKLM "${AIRHAND_USBIP_UNINSTKEY}" "UninstallString"
  ${If} $2 == ""
    SetRegView 32
    ReadRegStr $2 HKLM "${AIRHAND_USBIP_UNINSTKEY}" "UninstallString"
    SetRegView 64
  ${EndIf}
  ${If} $1 == ""
  ${AndIf} $2 == ""
  ${AndIfNot} ${FileExists} "$INSTDIR\conpty\conpty.dll"
  ${AndIfNot} ${FileExists} "$INSTDIR\conpty\version.json"
    Abort
  ${EndIf}
  !insertmacro MUI_HEADER_TEXT "$(ComponentTitle)" "$(ComponentSubtitle)"
  nsDialogs::Create 1018
  Pop $0
  ${If} $0 == error
    SetErrorLevel 1603
    Quit
  ${EndIf}
  StrCpy $3 4
  ${If} $1 != ""
    ${NSD_CreateCheckbox} 0 $3u 100% 18u "$(VddRemove)"
    Pop $VddCheckbox
    IntOp $3 $3 + 26
  ${EndIf}
  ${If} ${FileExists} "$INSTDIR\conpty\conpty.dll"
  ${OrIf} ${FileExists} "$INSTDIR\conpty\version.json"
    ${NSD_CreateCheckbox} 0 $3u 100% 18u "$(ConptyRemove)"
    Pop $ConptyCheckbox
    IntOp $3 $3 + 26
  ${EndIf}
  ${If} $2 != ""
    ${NSD_CreateCheckbox} 0 $3u 100% 18u "$(UsbRemove)"
    Pop $UsbCheckbox
    IntOp $3 $3 + 20
    ${NSD_CreateLabel} 12u $3u 94% 42u "$(UsbWarning)"
    Pop $0
  ${EndIf}
  nsDialogs::Show
FunctionEnd

!macro ComponentChoice Control Bit
  ${If} ${Control} P<> 0
    ${NSD_GetState} ${Control} $0
    ${IfThen} $0 == ${BST_CHECKED} ${|} IntOp $ComponentMask $ComponentMask | ${Bit} ${|}
  ${EndIf}
!macroend

Function un.ComponentsLeave
  !insertmacro ComponentChoice $VddCheckbox 1
  !insertmacro ComponentChoice $UsbCheckbox 2
  !insertmacro ComponentChoice $ConptyCheckbox 4
FunctionEnd
