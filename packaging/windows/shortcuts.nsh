; Keep the shell identity used by existing taskbar pins. Upgrades leave
; links in place, including a user's choice to remove or rename a link.
!macro Shortcut LINK
  ${IfNot} ${FileExists} "${LINK}"
    CreateShortcut "${LINK}" "$INSTDIR\airhand.exe"
    System::Call 'shell32::SHGetPropertyStoreFromParsingName(w "${LINK}", p 0, i 2, g "${IID_IPropertyStore}", *p .r1) i .r0'
    ${If} $0 == 0
      System::Call '*${SYSSTRUCT_PROPERTYKEY}(${PKEY_AppUserModel_ID}) p .r2'
      System::Call '*(&w32 "${APPID}") p .r3'
      System::Call '*${SYSSTRUCT_PROPVARIANT}(${VT_LPWSTR},,&i4 $3) p .r4'
      ${IPropertyStore::SetValue} $1 '($2,$4)'
      ${IPropertyStore::Commit} $1 ''
      ${IUnknown::Release} $1 ''
      System::Free $4
      System::Free $3
      System::Free $2
    ${EndIf}
  ${EndIf}
!macroend

Function DesktopShortcut
  ${If} $NoShortcut != 1
    !insertmacro Shortcut "$DESKTOP\Airhand.lnk"
  ${EndIf}
FunctionEnd

!macro RemoveShortcut LINK
  ${If} ${FileExists} "${LINK}"
    !insertmacro ComHlpr_CreateInProcInstance ${CLSID_ShellLink} ${IID_IShellLink} r0 ""
    ${If} $0 P<> 0
      ${IUnknown::QueryInterface} $0 '("${IID_IPersistFile}",.r1)'
      ${If} $1 P<> 0
        ${IPersistFile::Load} $1 '("${LINK}",${STGM_READ})i.r2'
        ${If} $2 == 0
          ${IShellLink::GetPath} $0 '(.r3,${NSIS_MAX_STRLEN},0,4)i.r2'
          ${If} $2 == 0
          ${AndIf} $3 == "$INSTDIR\airhand.exe"
            Delete "${LINK}"
          ${EndIf}
        ${EndIf}
        ${IUnknown::Release} $1 ''
      ${EndIf}
      ${IUnknown::Release} $0 ''
    ${EndIf}
  ${EndIf}
!macroend
