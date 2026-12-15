#include <android/bitmap.h>
#include <jni.h>

#include "pgs_rle.h"

extern "C" JNIEXPORT jboolean JNICALL
Java_xyz_doikki_videoplayer_player_NativePgsBitmap_nativeDecode(JNIEnv* env, jclass, jobject buffer,
                                                                jint bytes, jobject bitmap) {
    auto* data = static_cast<const uint8_t*>(env->GetDirectBufferAddress(buffer));
    jlong capacity = env->GetDirectBufferCapacity(buffer);
    if (data == nullptr || bytes <= 0 || capacity < 1024 || bytes > capacity - 1024)
        return false;
    AndroidBitmapInfo info{};
    if (AndroidBitmap_getInfo(env, bitmap, &info) != ANDROID_BITMAP_RESULT_SUCCESS ||
        info.format != ANDROID_BITMAP_FORMAT_RGBA_8888)
        return false;
    void* pixels = nullptr;
    if (AndroidBitmap_lockPixels(env, bitmap, &pixels) != ANDROID_BITMAP_RESULT_SUCCESS)
        return false;
    bool ok =
        tvbox::decodePgs(data + 1024, static_cast<size_t>(bytes),
                         reinterpret_cast<const uint32_t*>(data), static_cast<uint8_t*>(pixels),
                         info.stride, static_cast<int>(info.width), static_cast<int>(info.height));
    AndroidBitmap_unlockPixels(env, bitmap);
    return ok;
}
