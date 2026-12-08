#pragma once

// The pinned sample exposes 48 kHz stereo PCM16 playback and stereo PCM32
// capture. The queue stores mono PCM16 and is only used by those endpoints.
static const ULONG PhoneMicCapacity = 8192;
static SHORT PhoneMicSamples[PhoneMicCapacity];
static KSPIN_LOCK PhoneMicLock;
static ULONG PhoneMicReadIndex;
static ULONG PhoneMicWriteIndex;

static void PhoneMicReset()
{
    KIRQL irql;
    KeAcquireSpinLock(&PhoneMicLock, &irql);
    PhoneMicReadIndex = PhoneMicWriteIndex;
    KeReleaseSpinLock(&PhoneMicLock, irql);
}

static void PhoneMicFeed(const SHORT* stereo, ULONG frames)
{
    KIRQL irql;
    KeAcquireSpinLock(&PhoneMicLock, &irql);
    for (ULONG i = 0; i < frames; ++i)
    {
        if (PhoneMicWriteIndex - PhoneMicReadIndex == PhoneMicCapacity)
        {
            ++PhoneMicReadIndex;
        }
        const LONG mono = (static_cast<LONG>(stereo[2 * i]) + stereo[2 * i + 1]) / 2;
        PhoneMicSamples[PhoneMicWriteIndex++ % PhoneMicCapacity] = static_cast<SHORT>(mono);
    }
    KeReleaseSpinLock(&PhoneMicLock, irql);
}

static void PhoneMicCapture(LONG* stereo, ULONG frames)
{
    KIRQL irql;
    KeAcquireSpinLock(&PhoneMicLock, &irql);
    if (PhoneMicWriteIndex - PhoneMicReadIndex > 4096)
    {
        PhoneMicReadIndex = PhoneMicWriteIndex - 2048;
    }
    for (ULONG i = 0; i < frames; ++i)
    {
        LONG value = 0;
        if (PhoneMicReadIndex != PhoneMicWriteIndex)
        {
            value = static_cast<LONG>(PhoneMicSamples[PhoneMicReadIndex++ % PhoneMicCapacity]) * 65536;
        }
        stereo[2 * i] = value;
        stereo[2 * i + 1] = value;
    }
    KeReleaseSpinLock(&PhoneMicLock, irql);
}
