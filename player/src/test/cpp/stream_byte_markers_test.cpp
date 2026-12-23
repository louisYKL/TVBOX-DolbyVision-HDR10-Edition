#include <cassert>
#include <cstring>
#include <string>
#include "../../main/cpp/stream_byte_markers.h"

using tvbox::StreamByteMarkers;

static tvbox::StreamMarkerScanResult scanStr(const std::string& s) {
    return StreamByteMarkers::instance().scan(
        reinterpret_cast<const uint8_t*>(s.data()), s.size());
}

static bool containsStr(const std::string& s, uint32_t marker) {
    return StreamByteMarkers::instance().contains(
        reinterpret_cast<const uint8_t*>(s.data()), s.size(), marker);
}

int main() {
    // EBML Matroska header + HEVC + Dolby Vision profile 8.1
    std::string mkv("\x1A\x45\xDF\xA3" "V_MPEGH/ISO/HEVC dovi configuration dvhe.08.06", 50);
    auto r1 = scanStr(mkv);
    assert((r1.flags & StreamByteMarkers::kMatroska) != 0);
    assert((r1.flags & StreamByteMarkers::kHevc) != 0);
    assert((r1.flags & StreamByteMarkers::kDolbyVision) != 0);
    assert(r1.dolbyVisionProfile == 8);
    assert(containsStr(mkv, StreamByteMarkers::kMatroska));
    assert(containsStr(mkv, StreamByteMarkers::kDolbyVision));

    // HDR10+ & HDR10
    std::string hdr = "transfer=smpte2084 SMPTE2094-40 HDR10Plus";
    auto r2 = scanStr(hdr);
    assert((r2.flags & StreamByteMarkers::kHdr10) != 0);
    assert((r2.flags & StreamByteMarkers::kHdr10Plus) != 0);
    assert((r2.flags & StreamByteMarkers::kDolbyVision) == 0);
    assert(r2.dolbyVisionProfile == -1);

    // profile= without dovi must not be misread as DV profile
    std::string plainProfile = "hevc profile=10 main";
    auto r3 = scanStr(plainProfile);
    assert((r3.flags & StreamByteMarkers::kHevc) != 0);
    assert(r3.dolbyVisionProfile == -1);

    // profile= WITH dovi must extract profile 7
    std::string doviProfile = "dovi profile=7";
    auto r4 = scanStr(doviProfile);
    assert(r4.dolbyVisionProfile == 7);

    // Empty / null
    auto r5 = StreamByteMarkers::instance().scan(nullptr, 0);
    assert(r5.flags == 0 && r5.dolbyVisionProfile == -1);
    assert(!StreamByteMarkers::instance().contains(nullptr, 0, StreamByteMarkers::kHevc));
    return 0;
}
