; Run only as a temporary, silent test fixture. No install, registry writes,
; application launch or UAC. Verify the return-code channel used after UAC.
Unicode true
Name "Airhand handoff test"
RequestExecutionLevel user
SilentInstall silent
OutFile "${OUTPUT}"
!include FileFunc.nsh
!include LogicLib.nsh
!include "handoff.nsh"

!macro CheckExit CODE
  StrCpy $0 "/child=${CODE}"
  !insertmacro WaitForSetup "open"
  ${If} ${Errors}
  ${OrIf} $1 != ${CODE}
    SetErrorLevel 1
    Quit
  ${EndIf}
!macroend

Section
  ${GetParameters} $0
  ${If} $0 == ""
    !insertmacro CheckExit ${AH_INSTALLED_RUN}
    !insertmacro CheckExit ${AH_RESTORED_RUN}
  ${ElseIf} $0 == "/child=${AH_INSTALLED_RUN}"
    SetErrorLevel ${AH_INSTALLED_RUN}
  ${ElseIf} $0 == "/child=${AH_RESTORED_RUN}"
    SetErrorLevel ${AH_RESTORED_RUN}
  ${Else}
    SetErrorLevel 1
  ${EndIf}
SectionEnd
