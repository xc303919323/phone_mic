"""Add PhoneMic loopback to the pinned Apple Audio Server Plug-in sample."""

import pathlib
import plistlib
import re
import sys
import zipfile

archive, output = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2])
output.mkdir(parents=True, exist_ok=True)
with zipfile.ZipFile(archive) as baseline:
    driver = baseline.read("NullAudio.c").decode()
    plist = plistlib.loads(baseline.read("NullAudio-Info.plist"))
    (output / "Apple-Sample-LICENSE.txt").write_bytes(baseline.read("LICENSE.txt"))


def replace_once(old, new):
    global driver
    if driver.count(old) != 1:
        raise ValueError(f"Unexpected Apple source for {old!r}")
    driver = driver.replace(old, new)


names = {
    "com.apple.audio.NullAudio": "cn.local.phonemic.driver",
    "NullAudioBox_UID": "cn.local.phonemic.box",
    "NullAudioDevice_UID": "cn.local.phonemic.input",
    "NullAudioDevice_ModelUID": "cn.local.phonemic.model",
    'CFSTR("DeviceName")': 'CFSTR("PhoneMic")',
    'CFSTR("ManufacturerName")': 'CFSTR("PhoneMic")',
    'CFSTR("Null Box")': 'CFSTR("PhoneMic Audio")',
    'CFSTR("Null Model")': 'CFSTR("PhoneMic Loopback")',
}
for old, new in names.items():
    replace_once(old, new)
driver = driver.replace('CFSTR("Apple Inc.")', 'CFSTR("PhoneMic")')

# The sample advertises zero volume on both endpoints by default. Publish
# unity gain so an application using the device controls opens unmuted.
for property_name, initial_value in (
    ("kVolume_MaxDB", "0.0"),
    ("gVolume_Input_Master_Value", "1.0"),
    ("gVolume_Output_Master_Value", "1.0"),
):
    driver, substitutions = re.subn(
        rf"({property_name}\s*= )[-.\d]+(?=;)", rf"\g<1>{initial_value}", driver
    )
    if substitutions != 1:
        raise ValueError(f"Unexpected Apple volume definition for {property_name}")

driver = '#include "Loopback.h"\n' + driver
replace_once("\t\tgDevice_IOIsRunning = 1;", "\t\tPhoneMicReset();\n\t\tgDevice_IOIsRunning = 1;")
replace_once(
    "\t\tmemset(ioMainBuffer, 0, inIOBufferFrameSize * 8);",
    """        PhoneMicRead(ioMainBuffer, (uint32_t)(int64_t)inIOCycleInfo->mInputTime.mSampleTime, inIOBufferFrameSize);
    }
    else if(inOperationID == kAudioServerPlugInIOOperationWriteMix)
    {
        PhoneMicWrite(ioMainBuffer, (uint32_t)(int64_t)inIOCycleInfo->mOutputTime.mSampleTime, inIOBufferFrameSize);""",
)
# Never let the injection side take over default system playback.
for selector, available in (
    ("kAudioDevicePropertyDeviceCanBeDefaultDevice", "inAddress->mScope == kAudioObjectPropertyScopeInput"),
    ("kAudioDevicePropertyDeviceCanBeDefaultSystemDevice", "0"),
):
    marker = f"return value of {selector} for the device\");\n\t\t\t*((UInt32*)outData) = 1;"
    replace_once(marker, marker[:-2] + available + ";")
replace_once(
    "return value of kAudioDevicePropertyLatency for the device\");\n\t\t\t*((UInt32*)outData) = 0;",
    "return value of kAudioDevicePropertyLatency for the device\");\n"
    "\t\t\t*((UInt32*)outData) = inAddress->mScope == kAudioObjectPropertyScopeInput ? PhoneMicLatency : 0;",
)

factory = "180211C6-A4E3-4710-AA58-1D62CD35248A"
plist.update(
    CFBundleExecutable="PhoneMic",
    CFBundleName="PhoneMic",
    CFBundleIdentifier="cn.local.phonemic.driver",
    CFBundleShortVersionString="0.1.0",
    CFBundleVersion="3",
    CFPlugInFactories={factory: "NullAudio_Create"},
    CFPlugInTypes={"443ABAB8-E7B3-491A-B985-BEB9187030DB": [factory]},
)
(output / "Driver.c").write_text(driver)
(output / "Info.plist").write_bytes(plistlib.dumps(plist))
