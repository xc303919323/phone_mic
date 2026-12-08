#include <stdatomic.h>
#include <stdint.h>
#include <string.h>

// HAL input/output share one device clock. Store each mono frame and its
// position in a single atomic word so readers cannot observe a partial write.
enum { PhoneMicRingSize = 65536, PhoneMicLatency = 2048 };
static _Atomic(uint64_t) phoneMicFrames[PhoneMicRingSize];

static void PhoneMicReset(void) {
    for (size_t i = 0; i < PhoneMicRingSize; i++) {
        atomic_store_explicit(&phoneMicFrames[i], 0, memory_order_relaxed);
    }
}

static void PhoneMicWrite(const float *stereo, uint32_t position, uint32_t count) {
    for (uint32_t i = 0; i < count; i++) {
        float mono = (stereo[2 * i] + stereo[2 * i + 1]) * 0.5f;
        uint32_t bits;
        memcpy(&bits, &mono, sizeof(bits));
        const uint32_t frame = position + i;
        uint64_t stamp = ((uint64_t)(frame + 1) << 32) | bits;
        atomic_store_explicit(&phoneMicFrames[frame % PhoneMicRingSize], stamp, memory_order_relaxed);
    }
}

static void PhoneMicRead(float *stereo, uint32_t position, uint32_t count) {
    for (uint32_t i = 0; i < count; i++) {
        const uint32_t frame = position + i - PhoneMicLatency;
        uint64_t stamp = atomic_load_explicit(&phoneMicFrames[frame % PhoneMicRingSize], memory_order_relaxed);
        const uint32_t bits = (uint32_t)(stamp >> 32) == frame + 1 ? (uint32_t)stamp : 0;
        float mono;
        memcpy(&mono, &bits, sizeof(mono));
        stereo[2 * i] = mono;
        stereo[2 * i + 1] = mono;
    }
}
