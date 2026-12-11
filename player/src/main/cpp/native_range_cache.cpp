#include <jni.h>
#include <cstddef>
#include <sys/mman.h>
#include <unistd.h>

namespace {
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
    void* mapping = mmap(nullptr, length, PROT_READ | PROT_WRITE,
                         MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (mapping == MAP_FAILED) {
        return nullptr;
    }
    jobject buffer = env->NewDirectByteBuffer(mapping, capacity);
    if (buffer == nullptr) {
        munmap(mapping, length);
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
        munmap(mapping, static_cast<std::size_t>(mappedBytes));
    }
}

extern "C" JNIEXPORT void JNICALL
Java_xyz_doikki_videoplayer_player_NativeRangeBuffer_nativeRead(
        JNIEnv* env, jclass, jobject buffer, jint sourceOffset,
        jbyteArray target, jint targetOffset, jint length) {
    const auto* source = static_cast<const jbyte*>(env->GetDirectBufferAddress(buffer));
    const jlong capacity = env->GetDirectBufferCapacity(buffer);
    if (source == nullptr || target == nullptr || sourceOffset < 0 || length < 0
            || sourceOffset > capacity - length || targetOffset < 0
            || targetOffset > env->GetArrayLength(target) - length) {
        throwBoundsException(env);
        return;
    }
    env->SetByteArrayRegion(target, targetOffset, length, source + sourceOffset);
}
