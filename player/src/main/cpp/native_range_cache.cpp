#include <jni.h>
#include <cstddef>
#include <sys/mman.h>
#include <unistd.h>
#include <array>
#include <mutex>

namespace {
// ExoPlayer's 64 KiB blocks share one virtual reservation. Pages are committed only
// when written, discarded on trim, and the entire mapping is unmapped at zero owners.
// Rolling 24 MiB Range windows reuse up to two active-playback slabs to avoid repeated
// mmap/munmap TLB shootdowns and 6,144 zero-fill page faults per window; when active
// Range slab count drops to zero, all pooled slabs are unmapped immediately.
constexpr std::size_t kSampleBlock = 64 * 1024;
constexpr std::size_t kSampleSlots = 96 * 1024 * 1024 / kSampleBlock;
constexpr std::size_t kRangeSlabBytes = 24 * 1024 * 1024;
constexpr std::size_t kMaxPooledRangeSlabs = 2;

std::mutex sampleMutex;
void* sampleMapping = nullptr;
std::array<uint16_t, kSampleSlots> freeSampleSlots{};
std::array<bool, kSampleSlots> liveSampleSlots{};
std::size_t freeSampleCount = 0;

std::mutex rangeSlabMutex;
std::array<void*, kMaxPooledRangeSlabs> pooledRangeSlabs{};
std::size_t pooledRangeSlabCount = 0;
std::size_t activeRangeSlabCount = 0;

void* allocateRangeSlab() {
    std::lock_guard<std::mutex> lock(rangeSlabMutex);
    void* mapping = nullptr;
    if (pooledRangeSlabCount > 0) {
        mapping = pooledRangeSlabs[--pooledRangeSlabCount];
        pooledRangeSlabs[pooledRangeSlabCount] = nullptr;
    } else {
        mapping = mmap(nullptr, kRangeSlabBytes, PROT_READ | PROT_WRITE,
                       MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (mapping == MAP_FAILED) return nullptr;
    }
    ++activeRangeSlabCount;
    return mapping;
}

void releaseRangeSlab(void* mapping, std::size_t mappedBytes) {
    if (mappedBytes != kRangeSlabBytes) {
        munmap(mapping, mappedBytes);
        return;
    }
    std::array<void*, kMaxPooledRangeSlabs + 1> toUnmap{};
    std::size_t unmapCount = 0;
    {
        std::lock_guard<std::mutex> lock(rangeSlabMutex);
        if (activeRangeSlabCount > 0) {
            --activeRangeSlabCount;
        }
        if (activeRangeSlabCount == 0) {
            // Playback stopped or closed: immediately return every pooled slab to the OS.
            toUnmap[unmapCount++] = mapping;
            while (pooledRangeSlabCount > 0) {
                toUnmap[unmapCount++] = pooledRangeSlabs[--pooledRangeSlabCount];
                pooledRangeSlabs[pooledRangeSlabCount] = nullptr;
            }
        } else if (pooledRangeSlabCount < kMaxPooledRangeSlabs) {
            pooledRangeSlabs[pooledRangeSlabCount++] = mapping;
        } else {
            toUnmap[unmapCount++] = mapping;
        }
    }
    for (std::size_t i = 0; i < unmapCount; ++i) {
        munmap(toUnmap[i], kRangeSlabBytes);
    }
}

void noteRangeSlabTrimmed(std::size_t originalBytes, std::size_t retainedBytes) {
    if (originalBytes != kRangeSlabBytes || retainedBytes == kRangeSlabBytes) {
        return;
    }
    std::array<void*, kMaxPooledRangeSlabs> toUnmap{};
    std::size_t unmapCount = 0;
    {
        std::lock_guard<std::mutex> lock(rangeSlabMutex);
        if (activeRangeSlabCount > 0) {
            --activeRangeSlabCount;
        }
        if (activeRangeSlabCount == 0) {
            while (pooledRangeSlabCount > 0) {
                toUnmap[unmapCount++] = pooledRangeSlabs[--pooledRangeSlabCount];
                pooledRangeSlabs[pooledRangeSlabCount] = nullptr;
            }
        }
    }
    for (std::size_t i = 0; i < unmapCount; ++i) {
        munmap(toUnmap[i], kRangeSlabBytes);
    }
}

bool sampleSlot(void* address, std::size_t& slot) {
    if (sampleMapping == nullptr) return false;
    uintptr_t start = reinterpret_cast<uintptr_t>(sampleMapping);
    uintptr_t pointer = reinterpret_cast<uintptr_t>(address);
    if (pointer < start || pointer - start >= kSampleBlock * kSampleSlots
            || (pointer - start) % kSampleBlock != 0) return false;
    slot = (pointer - start) / kSampleBlock;
    return true;
}
void* allocateSampleBlock() {
    std::lock_guard<std::mutex> lock(sampleMutex);
    if (sampleMapping == nullptr) {
        void* mapping = mmap(nullptr, kSampleBlock * kSampleSlots, PROT_READ | PROT_WRITE,
                             MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (mapping == MAP_FAILED) return nullptr;
        sampleMapping = mapping;
        freeSampleCount = kSampleSlots;
        for (std::size_t i = 0; i < kSampleSlots; ++i) freeSampleSlots[i] = static_cast<uint16_t>(i);
    }
    if (freeSampleCount == 0) return nullptr;
    const auto slot = freeSampleSlots[--freeSampleCount];
    liveSampleSlots[slot] = true;
    return static_cast<char*>(sampleMapping) + slot * kSampleBlock;
}
bool releaseSampleBlock(void* address) {
    std::lock_guard<std::mutex> lock(sampleMutex);
    std::size_t slot;
    if (!sampleSlot(address, slot)) return false;
    if (!liveSampleSlots[slot]) return true;
    liveSampleSlots[slot] = false;
    freeSampleSlots[freeSampleCount++] = static_cast<uint16_t>(slot);
#if defined(MADV_DONTNEED)
    madvise(address, kSampleBlock, MADV_DONTNEED);
#endif
    if (freeSampleCount == kSampleSlots) {
        munmap(sampleMapping, kSampleBlock * kSampleSlots);
        sampleMapping = nullptr;
        freeSampleCount = 0;
    }
    return true;
}
std::size_t pageSize() {
    static const long size = sysconf(_SC_PAGESIZE);
    return size > 0 ? static_cast<std::size_t>(size) : 0;
}

void throwBoundsException(JNIEnv* env) {
    jclass type = env->FindClass("java/lang/IndexOutOfBoundsException");
    if (type != nullptr) {
        env->ThrowNew(type, "Invalid native Range copy");
    }
}
}

extern "C" JNIEXPORT jobject JNICALL
Java_xyz_doikki_videoplayer_player_NativeRangeBuffer_nativeAllocate(
        JNIEnv* env, jclass, jint capacity) {
    if (capacity <= 0 || pageSize() == 0) {
        return nullptr;
    }
    auto length = static_cast<std::size_t>(capacity);
    void* mapping = nullptr;
    if (length == kSampleBlock) {
        mapping = allocateSampleBlock();
    } else if (length == kRangeSlabBytes) {
        mapping = allocateRangeSlab();
    }
    if (mapping == nullptr) {
        mapping = mmap(nullptr, length, PROT_READ | PROT_WRITE,
                       MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    }
    if (mapping == MAP_FAILED) {
        return nullptr;
    }
    jobject buffer = env->NewDirectByteBuffer(mapping, capacity);
    if (buffer == nullptr) {
        if (!releaseSampleBlock(mapping)) {
            releaseRangeSlab(mapping, length);
        }
    }
    return buffer;
}

extern "C" JNIEXPORT jint JNICALL
Java_xyz_doikki_videoplayer_player_NativeRangeBuffer_nativeTrim(
        JNIEnv* env, jclass, jobject buffer, jint length) {
    void* mapping = env->GetDirectBufferAddress(buffer);
    const jlong capacity = env->GetDirectBufferCapacity(buffer);
    if (mapping == nullptr || length <= 0 || length > capacity) {
        throwBoundsException(env);
        return 0;
    }
    {
        std::lock_guard<std::mutex> lock(sampleMutex);
        std::size_t slot;
        if (sampleSlot(mapping, slot)) return static_cast<jint>(capacity);
    }
    const std::size_t page = pageSize();
    const std::size_t retained = (static_cast<std::size_t>(length) + page - 1) / page * page;
    if (retained >= static_cast<std::size_t>(capacity)) {
        return static_cast<jint>(capacity);
    }
    auto* unused = static_cast<char*>(mapping) + retained;
    if (munmap(unused, static_cast<std::size_t>(capacity) - retained) == 0) {
        noteRangeSlabTrimmed(static_cast<std::size_t>(capacity), retained);
        return static_cast<jint>(retained);
    }
    return static_cast<jint>(capacity);
}

extern "C" JNIEXPORT void JNICALL
Java_xyz_doikki_videoplayer_player_NativeRangeBuffer_nativeRelease(
        JNIEnv* env, jclass, jobject buffer, jint mappedBytes) {
    void* mapping = env->GetDirectBufferAddress(buffer);
    if (mapping != nullptr && mappedBytes > 0) {
        if (!releaseSampleBlock(mapping)) {
            releaseRangeSlab(mapping, static_cast<std::size_t>(mappedBytes));
        }
    }
}
