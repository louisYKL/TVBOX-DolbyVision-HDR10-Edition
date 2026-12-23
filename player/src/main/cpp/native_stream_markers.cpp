#include <jni.h>
#include <cstdint>
#include <vector>
#include "stream_byte_markers.h"

extern "C" JNIEXPORT jboolean JNICALL
Java_xyz_doikki_videoplayer_player_NativeStreamMarkers_nativeContains(
        JNIEnv* env, jclass, jbyteArray data, jint length, jint marker) {
    if (data == nullptr || length <= 0) return JNI_FALSE;
    const jsize arrayLen = env->GetArrayLength(data);
    const size_t limit = static_cast<size_t>(length < arrayLen ? length : arrayLen);
    if (limit == 0) return JNI_FALSE;
    jboolean isCopy = JNI_FALSE;
    auto* bytes = static_cast<jbyte*>(env->GetPrimitiveArrayCritical(data, &isCopy));
    if (bytes == nullptr) return JNI_FALSE;
    const bool found = tvbox::StreamByteMarkers::instance().contains(
            reinterpret_cast<const uint8_t*>(bytes), limit, static_cast<uint32_t>(marker));
    env->ReleasePrimitiveArrayCritical(data, bytes, JNI_ABORT);
    return found ? JNI_TRUE : JNI_FALSE;
}

extern "C" JNIEXPORT jlong JNICALL
Java_xyz_doikki_videoplayer_player_NativeStreamMarkers_nativeScan(
        JNIEnv* env, jclass, jbyteArray data, jint length) {
    if (data == nullptr || length <= 0) {
        return static_cast<jlong>(static_cast<uint32_t>(-1));
    }
    const jsize arrayLen = env->GetArrayLength(data);
    const size_t limit = static_cast<size_t>(length < arrayLen ? length : arrayLen);
    if (limit == 0) {
        return static_cast<jlong>(static_cast<uint32_t>(-1));
    }
    jboolean isCopy = JNI_FALSE;
    auto* bytes = static_cast<jbyte*>(env->GetPrimitiveArrayCritical(data, &isCopy));
    if (bytes == nullptr) {
        return static_cast<jlong>(static_cast<uint32_t>(-1));
    }
    const auto result = tvbox::StreamByteMarkers::instance().scan(
            reinterpret_cast<const uint8_t*>(bytes), limit);
    env->ReleasePrimitiveArrayCritical(data, bytes, JNI_ABORT);
    return (static_cast<jlong>(static_cast<uint32_t>(result.flags)) << 32)
           | static_cast<uint32_t>(result.dolbyVisionProfile);
}
