"""Prepare the native Windows PhoneMic render/capture endpoints from a pinned WDK sample."""

import pathlib
import shutil
import subprocess
import sys

expected = "bc620750290b6bd463a8168ade5e54255ab9cac7"
checkout, output = map(pathlib.Path, sys.argv[1:3])
commit = subprocess.check_output(["git", "-C", str(checkout), "rev-parse", "HEAD"], text=True)
if commit.strip() != expected:
    raise SystemExit(f"Expected Microsoft sample revision {expected}.")

shutil.copytree(checkout / "audio/simpleaudiosample", output, dirs_exist_ok=True)
shutil.copy2(checkout / "LICENSE", output / "Microsoft-Sample-LICENSE.txt")
source = output / "Source/Main"
shutil.copy2(pathlib.Path(__file__).with_name("PhoneMicLoopback.h"), source)
stream = source / "minwavertstream.cpp"
code = stream.read_text(encoding="utf-8-sig")


def replace_once(old, new):
    global code
    if code.count(old) != 1:
        raise SystemExit(f"Unexpected WDK sample marker: {old!r}")
    code = code.replace(old, new)


first_method = code.index("#pragma code_seg")
code = code[:first_method] + '#include "PhoneMicLoopback.h"\n\n' + code[first_method:]
start = code.index("    if (m_bCapture)\n    {\n        ReadRegistrySettings();")
end = code.index("    // Register this stream.", start)
code = code[:start] + "    // Both PhoneMic endpoints use memory-only audio.\n\n    //\n" + code[end:]
replace_once(
    """        if (!g_DoNotCreateDataFiles)
        {
            // Read from buffer and write to a file.
            ReadBytes(ByteDisplacement);
        }""",
    "        ReadBytes(ByteDisplacement);",
)
replace_once(
    "        m_ToneGenerator.GenerateSine(m_pDmaBuffer + bufferOffset, runWrite);",
    """        if ((runWrite % 8) == 0 && (bufferOffset % 8) == 0)
            PhoneMicCapture(reinterpret_cast<LONG*>(m_pDmaBuffer + bufferOffset), runWrite / 8);
        else
            RtlZeroMemory(m_pDmaBuffer + bufferOffset, runWrite);""",
)
replace_once(
    "        m_SaveData.WriteData(m_pDmaBuffer + bufferOffset, runWrite);",
    """        if ((runWrite % 4) == 0 && (bufferOffset % 4) == 0)
            PhoneMicFeed(reinterpret_cast<const SHORT*>(m_pDmaBuffer + bufferOffset), runWrite / 4);""",
)
replace_once(
    "        case KSSTATE_STOP:\n            if (m_KsState == KSSTATE_ACQUIRE)",
    "        case KSSTATE_STOP:\n            if (!m_bCapture) PhoneMicReset();\n            if (m_KsState == KSSTATE_ACQUIRE)",
)
stream.write_text(code, encoding="utf-8")

adapter = source / "adapter.cpp"
text = adapter.read_text(encoding="utf-8-sig")
text = "\n".join(line for line in text.split("\n") if 'L"DoNotCreateDataFiles"' not in line)
adapter.write_text(text, encoding="utf-8")

inf = source / "SimpleAudioSample.inx"
metadata = inf.read_text(encoding="utf-16")
for old, new in {
    r"ROOT\SimpleAudioSample": r"ROOT\PhoneMic",
    "TODO-Set-Provider": "PhoneMic",
    "TODO-Set-Manufacturer": "PhoneMic",
    "TODO-Set-Copyright": "PhoneMic",
    "Virtual Audio Device (WDM) - Simple Audio Sample Driver": "PhoneMic Loopback Driver",
    "Virtual Audio Device (WDM) - Simple Audio Sample": "PhoneMic",
    "Simple Audio Sample Wave Speaker": "PhoneMic Playback",
    "Simple Audio Sample Topology Speaker": "PhoneMic Playback",
    "Simple Audio Sample Wave Microphone Array - Front": "PhoneMic",
    "Simple Audio Sample Topology Microphone Array - Front": "PhoneMic",
    "Internal Microphone Array - Front": "PhoneMic",
}.items():
    if old not in metadata:
        raise SystemExit(f"Unexpected WDK INF marker: {old!r}")
    metadata = metadata.replace(old, new)
inf.write_text(metadata, encoding="utf-16")

resource = source / "SimpleAudioSample.rc"
metadata = resource.read_text(encoding="utf-8-sig")
marker = '#include "common.ver"'
if metadata.count(marker) != 1:
    raise SystemExit("Unexpected WDK driver version resource.")
metadata = metadata.replace(
    marker,
    '''#undef VER_PRODUCTVERSION
#undef VER_PRODUCTVERSION_STR
#undef VER_FILEVERSION
#undef VER_FILEVERSION_STR
#undef VER_PRODUCTNAME_STR
#undef VER_FILEDESCRIPTION_STR
#define VER_PRODUCTVERSION          0,1,0,0
#define VER_PRODUCTVERSION_STR      "v0.1"
#define VER_FILEVERSION             0,1,0,0
#define VER_FILEVERSION_STR         "v0.1"
#define VER_PRODUCTNAME_STR          "PhoneMic"
#define VER_FILEDESCRIPTION_STR      "PhoneMic Loopback Driver"

#include "common.ver"''',
)
resource.write_text(metadata, encoding="utf-8")
