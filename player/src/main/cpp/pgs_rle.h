#pragma once
#include <cstddef>
#include <cstdint>
#include <cstring>

namespace tvbox {
// Android RGBA_8888 uses premultiplied RGBA bytes. Palette entries are Java ARGB ints.
inline bool decodePgs(const uint8_t* input, size_t bytes, const uint32_t* palette, uint8_t* output,
                      size_t stride, int width, int height) {
    if (!input || !palette || !output || width <= 0 || height <= 0 ||
        static_cast<size_t>(width) * height > 8 * 1024 * 1024 ||
        stride < static_cast<size_t>(width) * 4)
        return false;
    const size_t pixels = static_cast<size_t>(width) * height;
    size_t position = 0, cursor = 0;
    while (cursor < pixels && position < bytes) {
        unsigned index = input[position++];
        size_t run = 1;
        uint32_t color;
        if (index != 0)
            color = palette[index];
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
                color = 0;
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
                    color = palette[input[position++]];
                } else
                    color = 0;
                if (run == 0)
                    return false;
            }
        }
        if (run > pixels - cursor || run > static_cast<size_t>(width) - cursor % width)
            return false;
        const unsigned alpha = color >> 24;
        const uint8_t rgba[4] = {static_cast<uint8_t>(((color >> 16 & 255) * alpha + 127) / 255),
                                 static_cast<uint8_t>(((color >> 8 & 255) * alpha + 127) / 255),
                                 static_cast<uint8_t>(((color & 255) * alpha + 127) / 255),
                                 static_cast<uint8_t>(alpha)};
        auto* row = output + (cursor / width) * stride + (cursor % width) * 4;
        for (size_t i = 0; i < run; ++i)
            memcpy(row + i * 4, rgba, 4);
        cursor += run;
    }
    return cursor == pixels;
}
}  // namespace tvbox
