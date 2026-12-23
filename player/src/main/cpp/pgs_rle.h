#pragma once
#include <cstddef>
#include <cstdint>
#include <cstring>
#if defined(__ARM_NEON) || defined(__aarch64__)
#include <arm_neon.h>
#endif

namespace tvbox {
inline uint32_t premultiplyArgbToRgba(uint32_t color) {
    const unsigned alpha = color >> 24;
    if (alpha == 0) return 0;
    const uint8_t rgba[4] = {
        static_cast<uint8_t>((((color >> 16) & 255) * alpha + 127) / 255),
        static_cast<uint8_t>((((color >> 8) & 255) * alpha + 127) / 255),
        static_cast<uint8_t>(((color & 255) * alpha + 127) / 255),
        static_cast<uint8_t>(alpha)
    };
    uint32_t packed;
    std::memcpy(&packed, rgba, sizeof(packed));
    return packed;
}

inline void fillRgbaRun(uint8_t* row, size_t run, uint32_t packedRgba) {
    if (packedRgba == 0) {
        std::memset(row, 0, run * 4);
        return;
    }
    size_t i = 0;
#if defined(__ARM_NEON) || defined(__aarch64__)
    if (run >= 4) {
        const uint32x4_t vec = vdupq_n_u32(packedRgba);
        for (; i + 4 <= run; i += 4) {
            vst1q_u32(reinterpret_cast<uint32_t*>(row + i * 4), vec);
        }
    }
#endif
    for (; i < run; ++i) {
        std::memcpy(row + i * 4, &packedRgba, 4);
    }
}

// Android RGBA_8888 uses premultiplied RGBA bytes. Palette entries are Java ARGB ints.
inline bool decodePgs(const uint8_t* input, size_t bytes, const uint32_t* palette, uint8_t* output,
                      size_t stride, int width, int height) {
    if (!input || !palette || !output || width <= 0 || height <= 0 ||
        static_cast<size_t>(width) * height > 8 * 1024 * 1024 ||
        stride < static_cast<size_t>(width) * 4)
        return false;
    uint32_t premulPalette[256];
    for (int i = 0; i < 256; ++i) {
        premulPalette[i] = premultiplyArgbToRgba(palette[i]);
    }
    const size_t pixels = static_cast<size_t>(width) * height;
    size_t position = 0, cursor = 0;
    while (cursor < pixels && position < bytes) {
        unsigned index = input[position++];
        size_t run = 1;
        uint32_t packedRgba;
        if (index != 0)
            packedRgba = premulPalette[index];
        else {
            if (position == bytes)
                return false;
            unsigned flags = input[position++];
            if (flags == 0) {
                // End of line fills only an unfinished row. A full row already advanced.
                size_t column = cursor % width;
                if (column == 0)
                    continue;
                run = width - column;
                packedRgba = 0;
            } else {
                run = flags & 0x3f;
                if (flags & 0x40) {
                    if (position == bytes)
                        return false;
                    run = (run << 8) | input[position++];
                }
                if (flags & 0x80) {
                    if (position == bytes)
                        return false;
                    packedRgba = premulPalette[input[position++]];
                } else
                    packedRgba = 0;
                if (run == 0)
                    return false;
            }
        }
        if (run > pixels - cursor || run > static_cast<size_t>(width) - cursor % width)
            return false;
        auto* row = output + (cursor / width) * stride + (cursor % width) * 4;
        fillRgbaRun(row, run, packedRgba);
        cursor += run;
    }
    return cursor == pixels;
}
}  // namespace tvbox
