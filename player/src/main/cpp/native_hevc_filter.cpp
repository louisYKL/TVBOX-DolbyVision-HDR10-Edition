#include <jni.h>
#include "hevc_base_filter.h"

extern "C" JNIEXPORT jlong JNICALL
Java_xyz_doikki_videoplayer_player_NativeHevcFilter_nativeFilter(
        JNIEnv* env, jclass, jobject buffer, jint offset, jint bytes) {
    auto* data = static_cast<uint8_t*>(env->GetDirectBufferAddress(buffer));
    const jlong capacity = env->GetDirectBufferCapacity(buffer);
    if (data == nullptr || offset < 0 || bytes < 0 || offset > capacity
            || bytes > capacity - offset) return -1;
    const auto result = tvbox::filterHevcBase(data + offset, static_cast<size_t>(bytes));
    return static_cast<jlong>((static_cast<uint64_t>(result.removed) << 32) | result.bytes);
}
