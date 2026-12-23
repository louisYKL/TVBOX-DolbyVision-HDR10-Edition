#pragma once
#include <array>
#include <cstddef>
#include <cstdint>
#include <cstring>
#include <limits>
#include <vector>

namespace tvbox {

struct StreamMarkerScanResult {
    int32_t flags;
    int32_t dolbyVisionProfile;
};

class StreamByteMarkers {
   public:
    static constexpr uint32_t kDolbyVision = 1u;
    static constexpr uint32_t kHevc = 1u << 1;
    static constexpr uint32_t kMatroska = 1u << 2;
    static constexpr uint32_t kHdr10 = 1u << 3;
    static constexpr uint32_t kHdr10Plus = 1u << 4;
    static constexpr uint32_t kDovi = 1u << 5;
    static constexpr uint32_t kProfileBaseBit = 8u;
    static constexpr size_t kProfileCount = 12;
    static constexpr uint32_t kProfile5 = 1u << 20;
    static constexpr uint32_t kProfile7 = 1u << 21;
    static constexpr uint32_t kProfile8 = 1u << 22;
    static constexpr size_t kAlphabetSize = 44;

    static const StreamByteMarkers& instance() {
        static const StreamByteMarkers kInstance;
        return kInstance;
    }

    bool contains(const uint8_t* data, size_t length, uint32_t marker) const {
        if (data == nullptr || length == 0) return false;
        if ((marker & kMatroska) != 0 && hasEbmlSignature(data, length)) {
            return true;
        }
        uint16_t state = 0;
        const uint16_t* trans = transitions_.data();
        const uint32_t* outs = outputs_.data();
        for (size_t offset = 0; offset < length; ++offset) {
            const int8_t sym = symbolTable_[data[offset]];
            state = sym < 0 ? 0 : trans[static_cast<size_t>(state) * kAlphabetSize + sym];
            if ((outs[state] & marker) != 0) return true;
        }
        return false;
    }

    StreamMarkerScanResult scan(const uint8_t* data, size_t length) const {
        if (data == nullptr || length == 0) return {0, -1};
        uint32_t flags = hasEbmlSignature(data, length) ? kMatroska : 0u;
        uint16_t state = 0;
        int32_t profiles[kProfileCount];
        for (size_t i = 0; i < kProfileCount; ++i) profiles[i] = -1;
        const uint16_t* trans = transitions_.data();
        const uint32_t* outs = outputs_.data();
        for (size_t offset = 0; offset < length; ++offset) {
            const int8_t sym = symbolTable_[data[offset]];
            state = sym < 0 ? 0 : trans[static_cast<size_t>(state) * kAlphabetSize + sym];
            const uint32_t found = outs[state];
            flags |= found;
            if ((found >> kProfileBaseBit) != 0u) {
                for (size_t profile = 0; profile < kProfileCount; ++profile) {
                    if ((found & (1u << (kProfileBaseBit + profile))) != 0u &&
                        profiles[profile] < 0) {
                        profiles[profile] = firstIntAfter(data, offset + 1, length);
                    }
                }
            }
        }
        int32_t profile = -1;
        for (size_t index = 0; index < kProfileCount; ++index) {
            const int32_t value = profiles[index];
            if (index == 3 && (flags & kDovi) == 0u) continue;
            if (value > 0) {
                profile = value;
                break;
            }
        }
        if (profile < 0) {
            profile = (flags & kProfile5) != 0u ? 5
                    : (flags & kProfile7) != 0u ? 7
                    : (flags & kProfile8) != 0u ? 8
                                                : -1;
        }
        return {static_cast<int32_t>(flags), profile};
    }

   private:
    std::array<int8_t, 256> symbolTable_{};
    std::vector<uint16_t> transitions_;
    std::vector<uint32_t> outputs_;

    static bool hasEbmlSignature(const uint8_t* data, size_t length) {
        return length >= 4 && data[0] == 0x1Au && data[1] == 0x45u && data[2] == 0xDFu &&
               data[3] == 0xA3u;
    }

    static int32_t firstIntAfter(const uint8_t* data, size_t start, size_t limit) {
        const size_t end = start + 64 < limit ? start + 64 : limit;
        int32_t value = -1;
        for (size_t offset = start; offset < end; ++offset) {
            const uint8_t ch = data[offset];
            if (ch >= '0' && ch <= '9') {
                if (value < 0) value = 0;
                if (value > (std::numeric_limits<int32_t>::max() - (ch - '0')) / 10) return -1;
                value = value * 10 + (ch - '0');
            } else if (value >= 0) {
                return value;
            } else if (ch != ' ' && ch != ':' && ch != '=' && ch != '_' && ch != '-' && ch != '.') {
                return -1;
            }
        }
        return value;
    }

    size_t addState() {
        const size_t id = outputs_.size();
        transitions_.resize(transitions_.size() + kAlphabetSize, 0);
        outputs_.push_back(0u);
        return id;
    }

    void addPattern(uint32_t flags, const char* marker) {
        size_t state = 0;
        for (const unsigned char* p = reinterpret_cast<const unsigned char*>(marker); *p != 0; ++p) {
            const int8_t sym = symbolTable_[*p];
            if (sym < 0) continue;
            const size_t idx = state * kAlphabetSize + static_cast<size_t>(sym);
            uint16_t next = transitions_[idx];
            if (next == 0) {
                next = static_cast<uint16_t>(addState());
                transitions_[idx] = next;
            }
            state = next;
        }
        outputs_[state] |= flags;
    }

    StreamByteMarkers() {
        symbolTable_.fill(-1);
        for (int c = 'a'; c <= 'z'; ++c) symbolTable_[c] = static_cast<int8_t>(c - 'a');
        for (int c = 'A'; c <= 'Z'; ++c) symbolTable_[c] = static_cast<int8_t>(c - 'A');
        for (int c = '0'; c <= '9'; ++c) symbolTable_[c] = static_cast<int8_t>(26 + c - '0');
        symbolTable_['.'] = 36;
        symbolTable_['+'] = 37;
        symbolTable_['_'] = 38;
        symbolTable_['-'] = 39;
        symbolTable_['='] = 40;
        symbolTable_[':'] = 41;
        symbolTable_['/'] = 42;
        symbolTable_[' '] = 43;

        addState();

        const char* dvMarkers[] = {
            "video/dolby-vision", "dovi configuration", "dolby vision", "dolby_vision",
            "dolby-vision", "dolbyvision", "dv profile", "dv_profile", "dv-profile",
            "dvhe", "dvh1", "dvav", "dva1", "dvc1", "dvcc", "dvvc", "dvv1"
        };
        for (const char* m : dvMarkers) addPattern(kDolbyVision, m);

        const char* hevcMarkers[] = {
            "video/hevc", "hev1", "hvc1", "hevc", "h265", "v_mpegh/iso/hevc"
        };
        for (const char* m : hevcMarkers) addPattern(kHevc, m);

        const char* mkvMarkers[] = {".mkv", "matroska", "webm"};
        for (const char* m : mkvMarkers) addPattern(kMatroska, m);

        const char* hdr10Markers[] = {
            "hdr10", "smpte2084", "smpte 2084", "arib-std-b67",
            "color-transfer=6", "color-transfer=7", "color_transfer=6", "color_transfer=7",
            "colortransfer=6", "colortransfer=7", "transfer=6", "transfer=7",
            "transfer:6", "transfer:7", "transfer=st2084", "transfer=smpte2084",
            "transfer=smpte-st-2084", "transfer=pq", "transfer=hlg", "transfer:hlg",
            "video-range=pq", "video-range=hlg", "video_range=pq", "video_range=hlg",
            "video range=pq", "video range=hlg", "smpte-st-2084", "hdr-static-info",
            "hdr vivid", "hdr-vivid", "hdrvivid", "cuva"
        };
        for (const char* m : hdr10Markers) addPattern(kHdr10, m);

        const char* hdr10PlusMarkers[] = {
            "hdr10+", "hdr10plus", "hdr10_plus", "hdr10-plus", "smpte2094", "smpte 2094"
        };
        for (const char* m : hdr10PlusMarkers) addPattern(kHdr10Plus, m);

        addPattern(kDovi, "dovi");

        const char* profileMarkers[kProfileCount] = {
            "dv_profile", "dv profile", "dv-profile", "profile=",
            "dvhe.", "dvh1.", "dvav.", "dva1.", "dvc1.", "dvcc.", "dvvc.", "dvv1."
        };
        for (size_t i = 0; i < kProfileCount; ++i) {
            addPattern(1u << (kProfileBaseBit + i), profileMarkers[i]);
        }

        addPattern(kProfile5, "profile 5");
        addPattern(kProfile5, "profile: 5");
        addPattern(kProfile7, "profile 7");
        addPattern(kProfile7, "profile: 7");
        addPattern(kProfile8, "profile 8");
        addPattern(kProfile8, "profile: 8");

        // Build Aho-Corasick failure links in BFS order.
        const size_t stateCount = outputs_.size();
        std::vector<uint16_t> fallback(stateCount, 0);
        std::vector<uint16_t> queue;
        queue.reserve(stateCount);
        for (size_t sym = 0; sym < kAlphabetSize; ++sym) {
            const uint16_t next = transitions_[sym];
            if (next != 0) queue.push_back(next);
        }
        for (size_t head = 0; head < queue.size(); ++head) {
            const uint16_t state = queue[head];
            const size_t row = static_cast<size_t>(state) * kAlphabetSize;
            const size_t fbRow = static_cast<size_t>(fallback[state]) * kAlphabetSize;
            for (size_t sym = 0; sym < kAlphabetSize; ++sym) {
                const uint16_t next = transitions_[row + sym];
                if (next == 0) {
                    transitions_[row + sym] = transitions_[fbRow + sym];
                } else {
                    fallback[next] = transitions_[fbRow + sym];
                    outputs_[next] |= outputs_[fallback[next]];
                    queue.push_back(next);
                }
            }
        }
    }
};

}  // namespace tvbox
