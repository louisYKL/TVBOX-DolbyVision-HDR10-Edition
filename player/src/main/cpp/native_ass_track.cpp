#include <jni.h>

#include <new>

#include "ass_track.h"

using tvbox::AssTrack;
extern "C" JNIEXPORT jlong JNICALL Java_xyz_doikki_videoplayer_player_NativeAssTrack_nativeOpen(
    JNIEnv* env, jclass, jobject input, jint length) {
    auto* data = static_cast<const char*>(env->GetDirectBufferAddress(input));
    if (data == nullptr || length < 0 || length > env->GetDirectBufferCapacity(input))
        return 0;
    return reinterpret_cast<jlong>(AssTrack::create(data, length));
}
extern "C" JNIEXPORT jlong JNICALL Java_xyz_doikki_videoplayer_player_NativeAssTrack_nativeOpenSrt(
    JNIEnv* env, jclass, jobject input, jint length) {
    auto* data = static_cast<const char*>(env->GetDirectBufferAddress(input));
    if (data == nullptr || length < 0 || length > env->GetDirectBufferCapacity(input))
        return 0;
    return reinterpret_cast<jlong>(AssTrack::createSrt(data, length));
}
extern "C" JNIEXPORT jlong JNICALL Java_xyz_doikki_videoplayer_player_NativeAssTrack_nativeOpenVtt(
    JNIEnv* env, jclass, jobject input, jint length) {
    auto* data = static_cast<const char*>(env->GetDirectBufferAddress(input));
    if (data == nullptr || length < 0 || length > env->GetDirectBufferCapacity(input))
        return 0;
    return reinterpret_cast<jlong>(AssTrack::createVtt(data, length));
}
extern "C" JNIEXPORT jobject JNICALL
Java_xyz_doikki_videoplayer_player_NativeAssTrack_nativeOutput(JNIEnv* env, jclass, jlong handle) {
    auto* track = reinterpret_cast<AssTrack*>(handle);
    return track == nullptr ? nullptr
                            : env->NewDirectByteBuffer(track->output(), track->outputCapacity());
}
extern "C" JNIEXPORT jint JNICALL
Java_xyz_doikki_videoplayer_player_NativeAssTrack_nativeCount(JNIEnv*, jclass, jlong handle) {
    return reinterpret_cast<AssTrack*>(handle)->count();
}
extern "C" JNIEXPORT jint JNICALL Java_xyz_doikki_videoplayer_player_NativeAssTrack_nativeFind(
    JNIEnv*, jclass, jlong handle, jlong position, jlong delay) {
    return reinterpret_cast<AssTrack*>(handle)->find(position, delay);
}
extern "C" JNIEXPORT jboolean JNICALL Java_xyz_doikki_videoplayer_player_NativeAssTrack_nativeRead(
    JNIEnv*, jclass, jlong handle, jint index, jlong delay) {
    return reinterpret_cast<AssTrack*>(handle)->read(index, delay);
}
extern "C" JNIEXPORT void JNICALL
Java_xyz_doikki_videoplayer_player_NativeAssTrack_nativeClose(JNIEnv*, jclass, jlong handle) {
    delete reinterpret_cast<AssTrack*>(handle);
}
