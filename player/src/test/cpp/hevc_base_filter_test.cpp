#include "hevc_base_filter.h"

#include <cassert>
#include <cstdint>
#include <vector>
#include <random>

int main() {
    std::mt19937 random(314);
    for (int round = 0; round < 10000; ++round) {
        std::vector<uint8_t> sample(random() % 4096);
        for (auto& byte : sample) byte = static_cast<uint8_t>(random());
        size_t expected = sample.size();
        for (size_t i = 0; i + 2 < sample.size(); ++i) {
            if (sample[i] == 0 && sample[i + 1] == 0 && (sample[i + 2] == 1
                    || (i + 3 < sample.size() && sample[i + 2] == 0 && sample[i + 3] == 1))) {
                expected = i;
                break;
            }
        }
        assert(tvbox::startCode(sample.data(), sample.size(), 0) == expected);
    }
    for (size_t boundary = 0; boundary < 96; ++boundary) {
        std::vector<uint8_t> sample(boundary + 64, 0x55);
        sample[boundary] = 0; sample[boundary + 1] = 0; sample[boundary + 2] = 1;
        assert(tvbox::startCode(sample.data(), sample.size(), 0) == boundary);
        sample[boundary + 2] = 0; sample[boundary + 3] = 1;
        assert(tvbox::startCode(sample.data(), sample.size(), 0) == boundary);
    }
    std::vector<uint8_t> annex{
            0, 0, 1, 0x40, 1,
            0, 0, 0, 1, 0x7c, 2, 3,
            0, 0, 1, 0x7e, 3,
            0, 0, 1, 0x42, 4};
    auto result = tvbox::filterHevcBase(annex.data(), annex.size());
    assert(result.removed == 2 && result.bytes == 10);
    assert((std::vector<uint8_t>(annex.begin(), annex.begin() + 10)
            == std::vector<uint8_t>{0, 0, 1, 0x40, 1, 0, 0, 1, 0x42, 4}));

    std::vector<uint8_t> lengths{0, 0, 1, 0, 0x40, 1};
    lengths.resize(260, 9);
    lengths.insert(lengths.end(), {0, 0, 0, 2, 0x7c, 1});
    result = tvbox::filterHevcBase(lengths.data(), lengths.size());
    assert(result.removed == 1 && result.bytes == 260);

    for (auto malformed : std::vector<std::vector<uint8_t>>{
                 {0x80, 0, 0, 1, 0x7c, 1},
                 {0, 0, 1, 0x7c, 1, 0, 0, 1},
                 {0, 0, 1, 0, 0x7c, 1, 0, 0, 0, 2, 0x40, 1}}) {
        const auto original = malformed;
        result = tvbox::filterHevcBase(malformed.data(), malformed.size());
        assert(result.removed == 0 && result.bytes == original.size());
        assert(malformed == original);
    }

    std::vector<uint8_t> metadataOnly{0, 0, 1, 0x7c, 1};
    result = tvbox::filterHevcBase(metadataOnly.data(), metadataOnly.size());
    assert(result.removed == 0 && metadataOnly.size() == result.bytes);
}
