#include <jni.h>
#include <cmath>
#include <cstdint>
#include <cstring>
#include "pcm16_neon.h"

namespace {
constexpr int kPcm8 = 3;
constexpr int kPcm16 = 2;
constexpr int kPcm24 = 0x20000000;
constexpr int kPcm32 = 0x30000000;
constexpr int kPcmFloat = 4;

template <int Encoding>
int16_t readSample(const uint8_t* data) {
    if constexpr (Encoding == kPcm8) {
        return static_cast<int16_t>((static_cast<int>(data[0]) - 128) * 256);
    } else if constexpr (Encoding == kPcm16) {
        int16_t value;
        std::memcpy(&value, data, sizeof(value));
        return value;
    } else if constexpr (Encoding == kPcm24) {
        int16_t value;
#if defined(__BYTE_ORDER__) && __BYTE_ORDER__ == __ORDER_BIG_ENDIAN__
        std::memcpy(&value, data, sizeof(value));
#else
        std::memcpy(&value, data + 1, sizeof(value));
#endif
        return value;
    } else if constexpr (Encoding == kPcm32) {
        int32_t value;
        std::memcpy(&value, data, sizeof(value));
        return static_cast<int16_t>(value >> 16);
    } else {
        float value;
        std::memcpy(&value, data, sizeof(value));
        if (std::isnan(value)) return 0;
        if (value >= 1.0f) return INT16_MAX;
        if (value <= -1.0f) return INT16_MIN;
        // Match Math.round(float), including negative half values and PCM16 endpoints.
        const float scaled = value * 32767.0f;
        return static_cast<int16_t>(std::floor(static_cast<double>(scaled) + 0.5));
    }
}

int16_t clampSample(double value) {
    if (value >= INT16_MAX) return INT16_MAX;
    if (value <= INT16_MIN) return INT16_MIN;
    return static_cast<int16_t>(std::floor(value + 0.5));
}

template <int Encoding, int SampleBytes>
void downmix(const uint8_t* input, uint8_t* output, int channels, int frames) {
    if constexpr (Encoding == kPcm16) {
        const int processed = tvbox::downmixPcm16Neon(input, output, channels, frames);
        input += processed * channels * SampleBytes;
        output += processed * 4;
        frames -= processed;
    } else if constexpr (Encoding == kPcm32) {
        const int processed = tvbox::downmixPcm32Neon(input, output, channels, frames);
        input += processed * channels * SampleBytes;
        output += processed * 4;
        frames -= processed;
    } else if constexpr (Encoding == kPcmFloat) {
        const int processed = tvbox::downmixPcmFloatNeon(input, output, channels, frames);
        input += processed * channels * SampleBytes;
        output += processed * 4;
        frames -= processed;
    }
    // One JNI call processes the decoder buffer without per-frame arrays or JNI copies.
    for (int frame = 0; frame < frames; ++frame, input += channels * SampleBytes, output += 4) {
        double left = readSample<Encoding>(input);
        double right = channels == 1 ? left : readSample<Encoding>(input + SampleBytes);
        if (channels > 2) {
            const double center = readSample<Encoding>(input + 2 * SampleBytes) * 0.70710678;
            left += center;
            right += center;
        }
        if (channels > 3) {
            const double lfe = readSample<Encoding>(input + 3 * SampleBytes) * 0.25;
            left += lfe;
            right += lfe;
        }
        if (channels > 4) left += readSample<Encoding>(input + 4 * SampleBytes) * 0.5;
        if (channels > 5) right += readSample<Encoding>(input + 5 * SampleBytes) * 0.5;
        if (channels > 6) left += readSample<Encoding>(input + 6 * SampleBytes) * 0.5;
        if (channels > 7) right += readSample<Encoding>(input + 7 * SampleBytes) * 0.5;
        for (int channel = 8; channel < channels; ++channel) {
            const double value = readSample<Encoding>(input + channel * SampleBytes) * 0.35;
            if ((channel & 1) == 0) left += value;
            else right += value;
        }
        const int16_t stereo[2] = {clampSample(left), clampSample(right)};
        std::memcpy(output, stereo, sizeof(stereo));
    }
}
}

extern "C" JNIEXPORT jint JNICALL
Java_xyz_doikki_videoplayer_player_NativePcmAudio_nativeDownmix(
        JNIEnv* env, jclass, jobject input, jint inputOffset, jint inputLength,
        jobject output, jint outputOffset, jint outputLength, jint channels,
        jint encoding, jint frames) {
    int sampleBytes;
    switch (encoding) {
        case kPcm8: sampleBytes = 1; break;
        case kPcm16: sampleBytes = 2; break;
        case kPcm24: sampleBytes = 3; break;
        case kPcm32:
        case kPcmFloat: sampleBytes = 4; break;
        default: return 0;
    }
    if (channels <= 0 || frames <= 0 || inputOffset < 0 || outputOffset < 0
            || inputLength < 0 || outputLength < 0) return 0;
    if (frames > inputLength / sampleBytes / channels || frames > outputLength / 4) return 0;
    const jlong inputBytes = static_cast<jlong>(frames) * channels * sampleBytes;
    const jlong outputBytes = static_cast<jlong>(frames) * 4;
    const jlong inputCapacity = env->GetDirectBufferCapacity(input);
    const jlong outputCapacity = env->GetDirectBufferCapacity(output);
    if (inputBytes > inputLength || outputBytes > outputLength
            || inputOffset > inputCapacity - inputBytes
            || outputOffset > outputCapacity - outputBytes) return 0;
    const auto* source = static_cast<const uint8_t*>(env->GetDirectBufferAddress(input));
    auto* target = static_cast<uint8_t*>(env->GetDirectBufferAddress(output));
    if (source == nullptr || target == nullptr) return 0;
    source += inputOffset;
    target += outputOffset;
    switch (encoding) {
        case kPcm8: downmix<kPcm8, 1>(source, target, channels, frames); break;
        case kPcm16: downmix<kPcm16, 2>(source, target, channels, frames); break;
        case kPcm24: downmix<kPcm24, 3>(source, target, channels, frames); break;
        case kPcm32: downmix<kPcm32, 4>(source, target, channels, frames); break;
        case kPcmFloat: downmix<kPcmFloat, 4>(source, target, channels, frames); break;
    }
    return static_cast<jint>(outputBytes);
}
