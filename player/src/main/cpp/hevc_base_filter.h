#pragma once

#include <cstddef>
#include <cstdint>
#include <cstring>
#if defined(__ARM_NEON) || defined(__aarch64__)
#include <arm_neon.h>
#endif

namespace tvbox {
struct HevcFilterResult {
    size_t bytes;
    uint32_t removed;
};

inline size_t nalLength(const uint8_t* data, size_t width) {
    size_t value = 0;
    for (size_t i = 0; i < width; ++i) value = (value << 8) | data[i];
    return value;
}

inline bool isDolbyNal(uint8_t header) {
    const unsigned type = (header >> 1) & 63;
    return type == 62 || type == 63;
}

inline bool validLengths(const uint8_t* data, size_t bytes, size_t width) {
    size_t cursor = 0;
    while (cursor < bytes) {
        if (bytes - cursor < width) return false;
        const size_t length = nalLength(data + cursor, width);
        cursor += width;
        if (length < 2 || length > bytes - cursor) return false;
        cursor += length;
    }
    return cursor == bytes;
}

inline size_t startCode(const uint8_t* data, size_t bytes, size_t from) {
    size_t i = from;
    for (; i + 2 < bytes; ++i) {
#if defined(__ARM_NEON) || defined(__aarch64__)
        // Skip 16 candidates only when no byte can start a prefix. Read at most the
        // available input and retain the scalar tail for prefixes crossing vector edges.
        if (bytes - i >= 18) {
            const uint8x16_t zero = vceqq_u8(vld1q_u8(data + i), vdupq_n_u8(0));
            const uint64x2_t words = vreinterpretq_u64_u8(zero);
            if ((vgetq_lane_u64(words, 0) | vgetq_lane_u64(words, 1)) == 0) {
                i += 15;
                continue;
            }
        }
#endif
        if (data[i] != 0 || data[i + 1] != 0) continue;
        if (data[i + 2] == 1) return i;
        if (i + 3 < bytes && data[i + 2] == 0 && data[i + 3] == 1) return i;
    }
    return bytes;
}

inline size_t startCodeWidth(const uint8_t* data, size_t bytes, size_t at) {
    return at + 3 < bytes && data[at + 2] == 0 ? 4 : 3;
}

// Validate framing before touching bytes. Compact inside the decoder-owned direct buffer.
inline HevcFilterResult filterHevcBase(uint8_t* data, size_t bytes) {
    if (bytes < 5) return {bytes, 0};
    const size_t width = validLengths(data, bytes, 4) ? 4
            : validLengths(data, bytes, 2) ? 2 : 0;
    if (width != 0) {
        bool hasKeptUnit = false;
        for (size_t cursor = 0; cursor < bytes;) {
            hasKeptUnit |= !isDolbyNal(data[cursor + width]);
            cursor += width + nalLength(data + cursor, width);
        }
        if (!hasKeptUnit) return {bytes, 0};
        size_t read = 0, write = 0;
        uint32_t removed = 0;
        while (read < bytes) {
            const size_t length = width + nalLength(data + read, width);
            const uint8_t header = data[read + width];
            if (isDolbyNal(header)) ++removed;
            else {
                if (write != read) std::memmove(data + write, data + read, length);
                write += length;
            }
            read += length;
        }
        return {write, removed};
    }
    const size_t first = startCode(data, bytes, 0);
    if (first == bytes) return {bytes, 0};
    // A partial length-prefixed packet can contain 00 00 01 in its length or
    // payload. Annex B must start at the supplied access-unit boundary.
    if (first != 0) return {bytes, 0};
    bool hasKeptUnit = false;
    for (size_t read = first; read < bytes;) {
        const size_t payload = read + startCodeWidth(data, bytes, read);
        const size_t next = startCode(data, bytes, payload + 2);
        if (payload > next || next - payload < 2) return {bytes, 0};
        hasKeptUnit |= !isDolbyNal(data[payload]);
        read = next;
    }
    if (!hasKeptUnit) return {bytes, 0};
    size_t read = first, write = first;
    uint32_t removed = 0;
    while (read < bytes) {
        const size_t payload = read + startCodeWidth(data, bytes, read);
        const size_t next = startCode(data, bytes, payload + 2);
        if (isDolbyNal(data[payload])) ++removed;
        else {
            if (write != read) std::memmove(data + write, data + read, next - read);
            write += next - read;
        }
        read = next;
    }
    return {write, removed};
}
}
