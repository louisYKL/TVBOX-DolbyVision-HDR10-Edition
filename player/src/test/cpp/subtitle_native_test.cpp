#include <cassert>
#include <cstdio>
#include <random>
#include <string>
#include <vector>

#include "ass_track.h"
#include "pgs_rle.h"

int main() {
    const std::string script =
        "\xef\xbb\xbf[Script Info]\nTimer: 100.0000\n[V4+ Styles]\n"
        "Format: Name, Fontname, Fontsize, PrimaryColour, BackColour, Bold, Italic, Underline, "
        "Alignment\n"
        "Style: Main,Arial,32,&H00030201,&H80060504,-1,0,1,8\n[Events]\n"
        "Format: Layer, Start, End, Style, Text\n"
        "Dialogue: 0,0:00:01.00,0:00:10.00,Main,hello{\\b1}\\Nworld,comma\n"
        "Dialogue: 0,0:00:02.00,0:00:03.00,Main,\xe4\xb8\xad\xe6\x96\x87\n"
        "Dialogue: 0,0:00:12.00,0:00:13.00,Main,{\\p1}m 0 0 l 1 1{\\p0}text\n";
    auto* track = tvbox::AssTrack::create(script.data(), script.size());
    assert(track && track->count() == 3);
    assert(track->find(500, 0) == -1);
    assert(track->find(2500, 0) == 1);
    assert(track->find(5000, 0) == 0);
    assert(track->find(11000, 0) == -1);
    assert(track->find(0, -1000) == 0);
    assert(track->find(1500, 1000) == -1);
    assert(track->read(0, 200));
    auto* meta = reinterpret_cast<int32_t*>(track->output());
    assert(meta[0] == 1200 && meta[1] == 10200 && meta[2] == 5 && meta[3] == 8);
    assert(static_cast<uint32_t>(meta[4]) == 0x010203ff);
    assert(static_cast<uint32_t>(meta[5]) == 0x0405067f);
    assert(std::string(track->output() + 64, meta[6]) == "hello<br />world,comma");
    assert(track->read(1, 0));
    assert(std::string(track->output() + 64, meta[6]) == "\xe4\xb8\xad\xe6\x96\x87");
    assert(track->read(2, 0));
    assert(std::string(track->output() + 64, meta[6]) == "text");
    assert(!track->read(3, 0));
    delete track;
    for (int i = 0; i < 1000; ++i) {
        track = tvbox::AssTrack::create(script.data(), script.size());
        assert(track && track->read(1, 0));
        delete track;
    }
    const std::string ssa =
        "[Script Info]\nTimer: 200\n[V4 Styles]\n"
        "Format: Name,Alignment,PrimaryColour\nStyle: Main,10,16711680\n[Events]\n"
        "Format: Start,End,Style,Text\nDialogue: 10:00:00.00,10:00:01.00,Main,test\n";
    track = tvbox::AssTrack::create(ssa.data(), ssa.size());
    assert(track && track->read(0, 0));
    meta = reinterpret_cast<int32_t*>(track->output());
    assert(meta[0] == 18000000 && meta[3] == 2 && static_cast<uint32_t>(meta[4]) == 0x0000ffff);
    delete track;
    uint32_t palette[256]{};
    palette[1] = 0xff112233;
    palette[2] = 0x80ff0000;
    const uint8_t rle[] = {1, 0, 0x82, 2, 0, 0, 0, 0x84, 1};
    uint8_t pixels[40];
    memset(pixels, 0xee, sizeof(pixels));
    assert(tvbox::decodePgs(rle, sizeof(rle), palette, pixels, 20, 4, 2));
    assert(pixels[0] == 0x11 && pixels[1] == 0x22 && pixels[2] == 0x33 && pixels[3] == 255);
    assert(pixels[4] == 128 && pixels[5] == 0 && pixels[7] == 128);
    assert(pixels[12] == 0 && pixels[15] == 0 && pixels[16] == 0xee);
    assert(pixels[20] == 0x11 && pixels[36] == 0xee);
    for (const auto& invalid :
         std::vector<std::vector<uint8_t>>{{0}, {0, 0x80}, {0, 0x85, 1}, {0, 0x40}, {1}}) {
        assert(!tvbox::decodePgs(invalid.data(), invalid.size(), palette, pixels, 20, 4, 2));
    }
    // Random malformed segments must stay within arena and pixel bounds.
    std::mt19937 random(314);
    for (int i = 0; i < 20000; ++i) {
        std::vector<uint8_t> input(1 + random() % 256);
        for (auto& byte : input)
            byte = static_cast<uint8_t>(random());
        tvbox::decodePgs(input.data(), input.size(), palette, pixels, 20, 4, 2);
        auto* parsed =
            tvbox::AssTrack::create(reinterpret_cast<const char*>(input.data()), input.size());
        delete parsed;
    }
    std::puts(
        "ASS/SSA arena, styles, overlap/seek, release, PGS RLE/premultiplication and malformed "
        "input passed");
}
