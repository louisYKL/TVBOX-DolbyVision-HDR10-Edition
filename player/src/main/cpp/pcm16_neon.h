#pragma once
#include <cmath>
#include <cstdint>
#include <cstring>
#if defined(__ARM_NEON) || defined(__aarch64__)
#include <arm_neon.h>
#endif

namespace tvbox {
// Q31 preserves the existing center coefficient and exact quarter/half surround weights.
// Exhaustive PCM16 center/fraction tests cover the two rounding boundary values below.
constexpr int32_t kCenterQ31 = 1518500247;

inline int16_t stereoRound(int32_t quarters, int16_t center) {
    int64_t value = static_cast<int64_t>(quarters) * (int64_t{1} << 29) +
                    static_cast<int64_t>(center) * kCenterQ31 + (int64_t{1} << 30);
    int32_t rounded = static_cast<int32_t>(value >> 31);
    if (center == -32272 || center == 32272) {
        // These are the only PCM16 centers where the Q31 approximation can straddle a
        // Math.round boundary. Correct them without changing the matrix or output precision.
        const double exact = quarters * 0.25 + center * 0.70710678;
        rounded = static_cast<int32_t>(std::floor(exact + 0.5));
    }
    return static_cast<int16_t>(rounded > INT16_MAX   ? INT16_MAX
                                : rounded < INT16_MIN ? INT16_MIN
                                                      : rounded);
}

inline int downmixPcm16Neon(const uint8_t* input, uint8_t* output, int channels, int frames) {
#if defined(__ARM_NEON) || defined(__aarch64__)
    if ((channels != 6 && channels != 8) || (reinterpret_cast<uintptr_t>(input) & 1) ||
        (reinterpret_cast<uintptr_t>(output) & 1))
        return 0;
    const auto* source = reinterpret_cast<const int16_t*>(input);
    auto* target = reinterpret_cast<int16_t*>(output);
    int done = 0;
    for (; done + 4 <= frames; done += 4, source += channels * 4, target += 8) {
        int16x4_t left, right, center, lfe, surroundLeft, surroundRight;
        int16x4_t backLeft = vdup_n_s16(0), backRight = vdup_n_s16(0);
        if (channels == 8) {
            const auto first = vld4_s16(source);
            const auto second = vld4_s16(source + 16);
            const auto a = vuzp_s16(first.val[0], second.val[0]);
            const auto b = vuzp_s16(first.val[1], second.val[1]);
            const auto c = vuzp_s16(first.val[2], second.val[2]);
            const auto d = vuzp_s16(first.val[3], second.val[3]);
            left = a.val[0];
            surroundLeft = a.val[1];
            right = b.val[0];
            surroundRight = b.val[1];
            center = c.val[0];
            backLeft = c.val[1];
            lfe = d.val[0];
            backRight = d.val[1];
        } else {
            const auto packed = vld3q_s16(source);
            const auto a = vuzpq_s16(packed.val[0], packed.val[0]);
            const auto b = vuzpq_s16(packed.val[1], packed.val[1]);
            const auto c = vuzpq_s16(packed.val[2], packed.val[2]);
            left = vget_low_s16(a.val[0]);
            lfe = vget_low_s16(a.val[1]);
            right = vget_low_s16(b.val[0]);
            surroundLeft = vget_low_s16(b.val[1]);
            center = vget_low_s16(c.val[0]);
            surroundRight = vget_low_s16(c.val[1]);
        }
        const int32x4_t l =
            vaddq_s32(vaddq_s32(vshll_n_s16(left, 2), vmovl_s16(lfe)),
                      vaddq_s32(vshll_n_s16(surroundLeft, 1), vshll_n_s16(backLeft, 1)));
        const int32x4_t r =
            vaddq_s32(vaddq_s32(vshll_n_s16(right, 2), vmovl_s16(lfe)),
                      vaddq_s32(vshll_n_s16(surroundRight, 1), vshll_n_s16(backRight, 1)));
        const int32x4_t c = vmovl_s16(center);
        const int64x2_t centerLow = vmull_n_s32(vget_low_s32(c), kCenterQ31);
        const int64x2_t centerHigh = vmull_n_s32(vget_high_s32(c), kCenterQ31);
        const int64x2_t rounding = vdupq_n_s64(int64_t{1} << 30);
        auto mix = [&](int32x4_t quarters) {
            const auto low =
                vaddq_s64(vaddq_s64(vshll_n_s32(vget_low_s32(quarters), 29), centerLow), rounding);
            const auto high = vaddq_s64(
                vaddq_s64(vshll_n_s32(vget_high_s32(quarters), 29), centerHigh), rounding);
            return vqmovn_s32(
                vcombine_s32(vmovn_s64(vshrq_n_s64(low, 31)), vmovn_s64(vshrq_n_s64(high, 31))));
        };
        int16x4x2_t stereo = {{mix(l), mix(r)}};
        vst2_s16(target, stereo);
        int16_t centers[4];
        vst1_s16(centers, center);
        for (int lane = 0; lane < 4; ++lane) {
            if (centers[lane] != -32272 && centers[lane] != 32272)
                continue;
            const int16_t* frame = source + lane * channels;
            target[lane * 2] = stereoRound(
                frame[0] * 4 + frame[3] + frame[4] * 2 + (channels == 8 ? frame[6] * 2 : 0),
                centers[lane]);
            target[lane * 2 + 1] = stereoRound(
                frame[1] * 4 + frame[3] + frame[5] * 2 + (channels == 8 ? frame[7] * 2 : 0),
                centers[lane]);
        }
    }
    return done;
#else
    return 0;
#endif
}

#if defined(__ARM_NEON) || defined(__aarch64__)
inline void mixStereoFromInt16Lanes(int16x4_t left, int16x4_t right, int16x4_t center,
                                    int16x4_t lfe, int16x4_t surroundLeft, int16x4_t surroundRight,
                                    int16x4_t backLeft, int16x4_t backRight, int16_t* target) {
    const int32x4_t l =
        vaddq_s32(vaddq_s32(vshll_n_s16(left, 2), vmovl_s16(lfe)),
                  vaddq_s32(vshll_n_s16(surroundLeft, 1), vshll_n_s16(backLeft, 1)));
    const int32x4_t r =
        vaddq_s32(vaddq_s32(vshll_n_s16(right, 2), vmovl_s16(lfe)),
                  vaddq_s32(vshll_n_s16(surroundRight, 1), vshll_n_s16(backRight, 1)));
    const int32x4_t c = vmovl_s16(center);
    const int64x2_t centerLow = vmull_n_s32(vget_low_s32(c), kCenterQ31);
    const int64x2_t centerHigh = vmull_n_s32(vget_high_s32(c), kCenterQ31);
    const int64x2_t rounding = vdupq_n_s64(int64_t{1} << 30);
    auto mix = [&](int32x4_t quarters) {
        const auto low =
            vaddq_s64(vaddq_s64(vshll_n_s32(vget_low_s32(quarters), 29), centerLow), rounding);
        const auto high = vaddq_s64(
            vaddq_s64(vshll_n_s32(vget_high_s32(quarters), 29), centerHigh), rounding);
        return vqmovn_s32(
            vcombine_s32(vmovn_s64(vshrq_n_s64(low, 31)), vmovn_s64(vshrq_n_s64(high, 31))));
    };
    int16x4x2_t stereo = {{mix(l), mix(r)}};
    vst2_s16(target, stereo);
    int16_t centers[4];
    vst1_s16(centers, center);
    for (int lane = 0; lane < 4; ++lane) {
        if (centers[lane] != -32272 && centers[lane] != 32272) continue;
        int32_t lq[4], rq[4];
        vst1q_s32(lq, l);
        vst1q_s32(rq, r);
        target[lane * 2] = stereoRound(lq[lane], centers[lane]);
        target[lane * 2 + 1] = stereoRound(rq[lane], centers[lane]);
    }
}

// Bit-exact match to readSample<kPcmFloat>: NaN -> 0, >=1.0 -> 32767, <=-1.0 -> -32768,
// else floor(double(v * 32767.0f) + 0.5) via exact Sterbenz fractional split.
inline int16x4_t float4ToPcm16(float32x4_t v) {
    const uint32x4_t notNan = vceqq_f32(v, v);
    const float32x4_t clean = vreinterpretq_f32_u32(vandq_u32(vreinterpretq_u32_f32(v), notNan));
    const float32x4_t one = vdupq_n_f32(1.0f);
    const float32x4_t negOne = vdupq_n_f32(-1.0f);
    const uint32x4_t geOne = vcgeq_f32(clean, one);
    const uint32x4_t leNegOne = vcleq_f32(clean, negOne);
    const float32x4_t clamped = vmaxq_f32(vminq_f32(clean, one), negOne);
    const float32x4_t scaled = vmulq_f32(clamped, vdupq_n_f32(32767.0f));
    const int32x4_t trunc = vcvtq_s32_f32(scaled);
    const float32x4_t frac = vsubq_f32(scaled, vcvtq_f32_s32(trunc));
    const uint32x4_t upMask = vcgeq_f32(frac, vdupq_n_f32(0.5f));
    const uint32x4_t downMask = vcltq_f32(frac, vdupq_n_f32(-0.5f));
    int32x4_t rounded = vsubq_s32(trunc, vreinterpretq_s32_u32(upMask));
    rounded = vaddq_s32(rounded, vreinterpretq_s32_u32(downMask));
    rounded = vbslq_s32(geOne, vdupq_n_s32(INT16_MAX), rounded);
    rounded = vbslq_s32(leNegOne, vdupq_n_s32(INT16_MIN), rounded);
    return vqmovn_s32(rounded);
}
#endif

inline int downmixPcm32Neon(const uint8_t* input, uint8_t* output, int channels, int frames) {
#if defined(__ARM_NEON) || defined(__aarch64__)
    if ((channels != 6 && channels != 8) || (reinterpret_cast<uintptr_t>(input) & 3) ||
        (reinterpret_cast<uintptr_t>(output) & 1))
        return 0;
    const auto* source = reinterpret_cast<const int32_t*>(input);
    auto* target = reinterpret_cast<int16_t*>(output);
    int done = 0;
    for (; done + 4 <= frames; done += 4, source += channels * 4, target += 8) {
        int16x4_t left, right, center, lfe, surroundLeft, surroundRight;
        int16x4_t backLeft = vdup_n_s16(0), backRight = vdup_n_s16(0);
        if (channels == 8) {
            const auto first = vld4q_s32(source);
            const auto second = vld4q_s32(source + 16);
            const auto a = vuzpq_s32(first.val[0], second.val[0]);
            const auto b = vuzpq_s32(first.val[1], second.val[1]);
            const auto c = vuzpq_s32(first.val[2], second.val[2]);
            const auto d = vuzpq_s32(first.val[3], second.val[3]);
            left = vshrn_n_s32(a.val[0], 16);
            surroundLeft = vshrn_n_s32(a.val[1], 16);
            right = vshrn_n_s32(b.val[0], 16);
            surroundRight = vshrn_n_s32(b.val[1], 16);
            center = vshrn_n_s32(c.val[0], 16);
            backLeft = vshrn_n_s32(c.val[1], 16);
            lfe = vshrn_n_s32(d.val[0], 16);
            backRight = vshrn_n_s32(d.val[1], 16);
        } else {
            const auto first = vld3q_s32(source);
            const auto second = vld3q_s32(source + 12);
            const auto a = vuzpq_s32(first.val[0], second.val[0]);
            const auto b = vuzpq_s32(first.val[1], second.val[1]);
            const auto c = vuzpq_s32(first.val[2], second.val[2]);
            left = vshrn_n_s32(a.val[0], 16);
            lfe = vshrn_n_s32(a.val[1], 16);
            right = vshrn_n_s32(b.val[0], 16);
            surroundLeft = vshrn_n_s32(b.val[1], 16);
            center = vshrn_n_s32(c.val[0], 16);
            surroundRight = vshrn_n_s32(c.val[1], 16);
        }
        mixStereoFromInt16Lanes(left, right, center, lfe, surroundLeft, surroundRight,
                                backLeft, backRight, target);
    }
    return done;
#else
    return 0;
#endif
}

inline int downmixPcmFloatNeon(const uint8_t* input, uint8_t* output, int channels, int frames) {
#if defined(__ARM_NEON) || defined(__aarch64__)
    if ((channels != 6 && channels != 8) || (reinterpret_cast<uintptr_t>(input) & 3) ||
        (reinterpret_cast<uintptr_t>(output) & 1))
        return 0;
    const auto* source = reinterpret_cast<const float*>(input);
    auto* target = reinterpret_cast<int16_t*>(output);
    int done = 0;
    for (; done + 4 <= frames; done += 4, source += channels * 4, target += 8) {
        int16x4_t left, right, center, lfe, surroundLeft, surroundRight;
        int16x4_t backLeft = vdup_n_s16(0), backRight = vdup_n_s16(0);
        if (channels == 8) {
            const auto first = vld4q_f32(source);
            const auto second = vld4q_f32(source + 16);
            const auto a = vuzpq_f32(first.val[0], second.val[0]);
            const auto b = vuzpq_f32(first.val[1], second.val[1]);
            const auto c = vuzpq_f32(first.val[2], second.val[2]);
            const auto d = vuzpq_f32(first.val[3], second.val[3]);
            left = float4ToPcm16(a.val[0]);
            surroundLeft = float4ToPcm16(a.val[1]);
            right = float4ToPcm16(b.val[0]);
            surroundRight = float4ToPcm16(b.val[1]);
            center = float4ToPcm16(c.val[0]);
            backLeft = float4ToPcm16(c.val[1]);
            lfe = float4ToPcm16(d.val[0]);
            backRight = float4ToPcm16(d.val[1]);
        } else {
            const auto first = vld3q_f32(source);
            const auto second = vld3q_f32(source + 12);
            const auto a = vuzpq_f32(first.val[0], second.val[0]);
            const auto b = vuzpq_f32(first.val[1], second.val[1]);
            const auto c = vuzpq_f32(first.val[2], second.val[2]);
            left = float4ToPcm16(a.val[0]);
            lfe = float4ToPcm16(a.val[1]);
            right = float4ToPcm16(b.val[0]);
            surroundLeft = float4ToPcm16(b.val[1]);
            center = float4ToPcm16(c.val[0]);
            surroundRight = float4ToPcm16(c.val[1]);
        }
        mixStereoFromInt16Lanes(left, right, center, lfe, surroundLeft, surroundRight,
                                backLeft, backRight, target);
    }
    return done;
#else
    return 0;
#endif
}
}  // namespace tvbox
