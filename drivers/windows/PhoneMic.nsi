Unicode true
!include LogicLib.nsh
!define RELEASE_VERSION "v0.1"
Name "PhoneMic ${RELEASE_VERSION}"
OutFile "PhoneMic-${RELEASE_VERSION}-Windows-Setup.exe"
VIProductVersion "0.1.0.0"
VIAddVersionKey "ProductName" "PhoneMic"
VIAddVersionKey "ProductVersion" "${RELEASE_VERSION}"
VIAddVersionKey "FileDescription" "PhoneMic Setup"
VIAddVersionKey "FileVersion" "${RELEASE_VERSION}"
InstallDir "$PROGRAMFILES64\PhoneMic"
RequestExecutionLevel admin

!ifndef APP_PATH
    !error "Provide the Rust executable with /DAPP_PATH=path-to-phone-mic.exe"
!endif
!ifndef DRIVER_DIR
    !error "Provide the Microsoft-signed driver directory with /DDRIVER_DIR=path"
!endif
!ifndef REGISTRAR_PATH
    !error "Provide the device registrar with /DREGISTRAR_PATH=path-to-RegisterDevice.exe"
!endif

Page instfiles

Section "PhoneMic"
    SetOutPath "$INSTDIR\Driver"
    File "${DRIVER_DIR}\SimpleAudioSample.inf"
    File "${DRIVER_DIR}\SimpleAudioSample.sys"
    File "${DRIVER_DIR}\SimpleAudioSample.cat"
    File /oname=RegisterDevice.exe "${REGISTRAR_PATH}"
    ExecWait '"$INSTDIR\Driver\RegisterDevice.exe" "$INSTDIR\Driver\SimpleAudioSample.inf"' $0
    ${If} $0 == 3010
        SetRebootFlag true
    ${ElseIf} $0 != 0
        MessageBox MB_ICONSTOP "Windows could not install the signed PhoneMic driver (error $0)."
        Abort
    ${EndIf}
    SetOutPath "$INSTDIR"
    File /oname=PhoneMic.exe "${APP_PATH}"
    CreateShortcut "$SMPROGRAMS\PhoneMic.lnk" "$INSTDIR\PhoneMic.exe"
SectionEnd
