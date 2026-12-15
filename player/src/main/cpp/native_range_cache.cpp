#include <jni.h>
#include <cstddef>
#include <sys/mman.h>
#include <unistd.h>
#include <array>
#include <mutex>

namespace {
// ExoPlayer's 64 KiB blocks share one virtual reservation. Pages are committed only
// when written, discarded on trim, and the entire mapping is unmapped at zero owners.
// Large Range windows retain their existing separately budgeted mmap lifetime.
constexpr std::size_t kSampleBlock = 64 * 1024;
constexpr std::size_t kSampleSlots = 96 * 1024 * 1024 / kSampleBlock;
std::mutex sampleMutex;
void* sampleMapping = nullptr;
std::array<uint16_t, kSampleSlots> freeSampleSlots{};
std::array<bool, kSampleSlots> liveSampleSlots{};
std::size_t freeSampleCount = 0;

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
    void* mapping = length == kSampleBlock ? allocateSampleBlock() : nullptr;
    if (mapping == nullptr) mapping = mmap(nullptr, length, PROT_READ | PROT_WRITE,
                         MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (mapping == MAP_FAILED) {
        return nullptr;
    }
    jobject buffer = env->NewDirectByteBuffer(mapping, capacity);
    if (buffer == nullptr) {
        if (!releaseSampleBlock(mapping)) munmap(mapping, length);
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
    return munmap(unused, static_cast<std::size_t>(capacity) - retained) == 0
           ? static_cast<jint>(retained) : static_cast<jint>(capacity);
}

extern "C" JNIEXPORT void JNICALL
Java_xyz_doikki_videoplayer_player_NativeRangeBuffer_nativeRelease(
        JNIEnv* env, jclass, jobject buffer, jint mappedBytes) {
    void* mapping = env->GetDirectBufferAddress(buffer);
    if (mapping != nullptr && mappedBytes > 0) {
        if (!releaseSampleBlock(mapping)) munmap(mapping, static_cast<std::size_t>(mappedBytes));
    }
}
