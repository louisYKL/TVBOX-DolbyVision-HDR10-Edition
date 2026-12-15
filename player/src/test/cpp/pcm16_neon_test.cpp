#include "../../main/cpp/pcm16_neon.h"

#include <cassert>
#include <cmath>
#include <cstdio>
#include <random>
#include <vector>

int16_t reference(double value) {
    return static_cast<int16_t>(value >= 32767    ? 32767
                                : value <= -32768 ? -32768
                                                  : std::floor(value + 0.5));
}

int main() {
    for (int center = -32768; center <= 32767; ++center) {
        for (int quarter = -16; quarter <= 16; ++quarter) {
            assert(tvbox::stereoRound(quarter, static_cast<int16_t>(center)) ==
                   reference(quarter * 0.25 + center * 0.70710678));
        }
    }
    std::mt19937 random(7314);
    for (int channels : {6, 8}) {
        for (int frames : {1, 3, 4, 5, 31, 4096, 65536}) {
            std::vector<int16_t> input(frames * channels);
            std::vector<int16_t> output(frames * 2 + 8, 12345);
            for (auto& value : input)
                value = static_cast<int16_t>(random());
            for (int i = 0; i < frames; ++i) {
                if ((i % 7) == 0)
                    input[i * channels + 2] = (i & 1) ? 32272 : -32272;
            }
            int processed = tvbox::downmixPcm16Neon(reinterpret_cast<const uint8_t*>(input.data()),
                                                    reinterpret_cast<uint8_t*>(output.data()),
                                                    channels, frames);
#if defined(__ARM_NEON) || defined(__aarch64__)
            assert(processed == frames / 4 * 4);
#endif
            for (int i = 0; i < processed; ++i) {
                auto* f = input.data() + i * channels;
                double l = f[0] + f[2] * 0.70710678 + f[3] * 0.25 + f[4] * 0.5;
                double r = f[1] + f[2] * 0.70710678 + f[3] * 0.25 + f[5] * 0.5;
                if (channels == 8) {
                    l += f[6] * 0.5;
                    r += f[7] * 0.5;
                }
                assert(output[i * 2] == reference(l));
                assert(output[i * 2 + 1] == reference(r));
            }
            assert(output[processed * 2] == 12345);
        }
    }
    std::puts("PCM16 matrix rounding, SIMD batches, tails and saturation passed");
}
