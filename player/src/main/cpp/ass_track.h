#pragma once
#include <algorithm>
#include <cmath>
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <limits>
#include <new>
#include <string_view>

namespace tvbox {
using Text = std::string_view;

inline Text trim(Text s) {
    while (!s.empty() && (s.front() == ' ' || s.front() == '\t' || s.front() == '\r'))
        s.remove_prefix(1);
    while (!s.empty() && (s.back() == ' ' || s.back() == '\t' || s.back() == '\r'))
        s.remove_suffix(1);
    return s;
}
inline bool equalAscii(Text a, Text b) {
    if (a.size() != b.size())
        return false;
    for (size_t i = 0; i < a.size(); ++i) {
        auto lower = [](char c) { return c >= 'A' && c <= 'Z' ? c + ('a' - 'A') : c; };
        if (lower(a[i]) != lower(b[i]))
            return false;
    }
    return true;
}
inline Text nextLine(Text& input) {
    size_t end = input.find('\n');
    Text line = input.substr(0, end);
    input.remove_prefix(end == Text::npos ? input.size() : end + 1);
    return trim(line);
}
inline bool number(Text text, double& value) {
    text = trim(text);
    if (text.empty() || text.size() >= 64)
        return false;
    char local[64];
    memcpy(local, text.data(), text.size());
    local[text.size()] = 0;
    char* end;
    value = strtod(local, &end);
    return end == local + text.size() && std::isfinite(value);
}
inline int timeMs(Text text, double timer) {
    size_t first = text.find(':'), last = text.rfind(':');
    if (first == Text::npos || first == last)
        return -1;
    double hours, minutes, seconds;
    if (!number(text.substr(0, first), hours) ||
        !number(text.substr(first + 1, last - first - 1), minutes) ||
        !number(text.substr(last + 1), seconds) || hours < 0 || minutes < 0 || minutes >= 60 ||
        seconds < 0 || seconds >= 60)
        return -1;
    double ms = (hours * 3600000 + minutes * 60000 + seconds * 1000) * 100 / timer;
    return ms <= INT32_MAX ? static_cast<int>(ms + 0.00001) : -1;
}
struct AssStyle {
    Text name, font, size;
    uint32_t color = 0xffffffff, background = 0x000000ff;
    int flags = 0, alignment = 2;
};
struct AssCue {
    int start, end, maxEnd;
    uint32_t order;
    Text text, styleName;
    int style;
};

// One bounded arena owns source text, compact timeline/style records and the reusable
// current-cue output. Parsing and lookup never allocate per dialogue or style.
class AssTrack {
   public:
    static constexpr size_t kMaxInput = 8 * 1024 * 1024;
    static constexpr size_t kMaxArena = 48 * 1024 * 1024;
    static AssTrack* create(const char* data, size_t size) {
        if (data == nullptr || size == 0 || size > kMaxInput)
            return nullptr;
        Text source(data, size), rest = source;
        size_t cues = 0, styles = 0, longest = 0;
        while (!rest.empty()) {
            Text line = nextLine(rest);
            size_t colon = line.find(':');
            if (colon == Text::npos)
                continue;
            if (equalAscii(trim(line.substr(0, colon)), "Dialogue")) {
                ++cues;
                longest = std::max(longest, line.size());
            } else if (equalAscii(trim(line.substr(0, colon)), "Style"))
                ++styles;
        }
        if (cues == 0 || cues > 100000 || styles > 2048)
            return nullptr;
        // Each normalized ASCII escape can expand to <br />. UTF-8 bytes copy verbatim.
        size_t output = 64 + longest * 6 + size;
        size_t inputAligned = (size + 1 + 7) & ~size_t(7);
        size_t bytes = inputAligned + cues * sizeof(AssCue) + styles * sizeof(AssStyle) + output;
        if (bytes > kMaxArena)
            return nullptr;
        auto* track = new (std::nothrow) AssTrack();
        if (track == nullptr)
            return nullptr;
        track->arena_ = static_cast<char*>(malloc(bytes));
        if (track->arena_ == nullptr) {
            delete track;
            return nullptr;
        }
        memcpy(track->arena_, data, size);
        track->arena_[size] = 0;
        track->cues_ = reinterpret_cast<AssCue*>(track->arena_ + inputAligned);
        track->styles_ = reinterpret_cast<AssStyle*>(track->cues_ + cues);
        track->output_ = reinterpret_cast<char*>(track->styles_ + styles);
        track->outputCapacity_ = output;
        if (!track->parse(Text(track->arena_, size))) {
            delete track;
            return nullptr;
        }
        return track;
    }
    ~AssTrack() {
        free(arena_);
    }
    int count() const {
        return cueCount_;
    }
    char* output() const {
        return output_;
    }
    size_t outputCapacity() const {
        return outputCapacity_;
    }
    int find(int64_t position, int64_t delay) const {
        int low = 0, high = cueCount_;
        while (low < high) {
            int mid = low + (high - low) / 2;
            if (adjust(cues_[mid].start, delay) <= position)
                low = mid + 1;
            else
                high = mid;
        }
        for (int i = low - 1; i >= 0 && adjust(cues_[i].maxEnd, delay) >= position; --i) {
            if (adjust(cues_[i].end, delay) >= position)
                return i;
        }
        return -1;
    }
    static int adjust(int value, int64_t delay) {
        return static_cast<int>(std::clamp<int64_t>(value + delay, 0, INT32_MAX));
    }
    bool read(int index, int64_t delay) {
        if (index < 0 || index >= cueCount_)
            return false;
        const auto& cue = cues_[index];
        AssStyle fallback;
        const auto& style = cue.style < 0 ? fallback : styles_[cue.style];
        // Fixed 16-word header followed by UTF-8 content, font and font size.
        auto* meta = reinterpret_cast<int32_t*>(output_);
        memset(meta, 0, 64);
        meta[0] = adjust(cue.start, delay);
        meta[1] = adjust(cue.end, delay);
        meta[2] = style.flags;
        meta[3] = style.alignment;
        meta[4] = static_cast<int32_t>(style.color);
        meta[5] = static_cast<int32_t>(style.background);
        size_t written = 64;
        bool drawing = false;
        for (size_t i = 0; i < cue.text.size();) {
            char c = cue.text[i++];
            if (c == '{') {
                size_t end = cue.text.find('}', i);
                if (end != Text::npos) {
                    Text tags = cue.text.substr(i, end - i);
                    // ASS vector drawing commands are not text. Resume with \p0.
                    size_t p = 0;
                    while ((p = tags.find("\\p", p)) != Text::npos) {
                        p += 2;
                        if (p < tags.size() && tags[p] >= '0' && tags[p] <= '9')
                            drawing = tags[p] != '0';
                    }
                    i = end + 1;
                    continue;
                }
            }
            if (drawing)
                continue;
            if (c == '\\' && i < cue.text.size()) {
                char escaped = cue.text[i];
                if (escaped == 'N' || escaped == 'n') {
                    memcpy(output_ + written, "<br />", 6);
                    written += 6;
                    ++i;
                    continue;
                }
                if (escaped == 'h') {
                    c = ' ';
                    ++i;
                }
            }
            output_[written++] = c;
        }
        meta[6] = static_cast<int32_t>(written - 64);
        if (!style.font.empty())
            memcpy(output_ + written, style.font.data(), style.font.size());
        written += style.font.size();
        meta[7] = static_cast<int32_t>(style.font.size());
        if (!style.size.empty())
            memcpy(output_ + written, style.size.data(), style.size.size());
        meta[8] = static_cast<int32_t>(style.size.size());
        return true;
    }

   private:
    AssTrack() = default;
    static int fields(Text text, Text* out, int limit) {
        int count = 0;
        while (count < limit) {
            size_t comma = count == limit - 1 ? Text::npos : text.find(',');
            out[count++] = trim(text.substr(0, comma));
            if (comma == Text::npos)
                break;
            text.remove_prefix(comma + 1);
        }
        return count;
    }
    static uint32_t color(Text text, bool ass, uint32_t fallback) {
        text = trim(text);
        if (text.empty() || text.size() >= 32)
            return fallback;
        char local[32];
        memcpy(local, text.data(), text.size());
        local[text.size()] = 0;
        char* end;
        bool hex = text.size() > 2 && text[0] == '&' && (text[1] == 'H' || text[1] == 'h');
        uint32_t raw = static_cast<uint32_t>(strtoll(local + (hex ? 2 : 0), &end, hex ? 16 : 10));
        if (*end != 0 && *end != '&')
            return fallback;
        uint32_t alpha = ass ? 255 - (raw >> 24) : 255;
        return ((raw & 255) << 24) | ((raw & 0xff00) << 8) | ((raw >> 16 & 255) << 8) | alpha;
    }
    bool parse(Text source) {
        if (source.size() >= 3 && source.substr(0, 3) == Text("\xef\xbb\xbf", 3))
            source.remove_prefix(3);
        enum Section { Other, Styles, Events } section = Other;
        bool ass = true;
        double timer = 100;
        Text styleFormat[64], eventFormat[64];
        int styleFields = 0, eventFields = 0;
        while (!source.empty()) {
            Text line = nextLine(source);
            if (line.empty() || line.front() == ';')
                continue;
            if (line.front() == '[') {
                if (equalAscii(line, "[V4+ Styles]") || equalAscii(line, "[V4 Styles+]")) {
                    section = Styles;
                    ass = true;
                } else if (equalAscii(line, "[V4 Styles]")) {
                    section = Styles;
                    ass = false;
                } else if (equalAscii(line, "[Events]"))
                    section = Events;
                else
                    section = Other;
                continue;
            }
            size_t colon = line.find(':');
            if (colon == Text::npos)
                continue;
            Text key = trim(line.substr(0, colon)), body = trim(line.substr(colon + 1));
            if (equalAscii(key, "Timer")) {
                double candidate;
                char decimal[64];
                if (body.size() < sizeof(decimal)) {
                    memcpy(decimal, body.data(), body.size());
                    for (size_t i = 0; i < body.size(); ++i)
                        if (decimal[i] == ',')
                            decimal[i] = '.';
                    if (number(Text(decimal, body.size()), candidate) && candidate > 0)
                        timer = candidate;
                }
            } else if (equalAscii(key, "Format")) {
                if (section == Styles)
                    styleFields = fields(body, styleFormat, 64);
                if (section == Events)
                    eventFields = fields(body, eventFormat, 64);
            } else if (section == Styles && equalAscii(key, "Style") && styleFields > 0) {
                Text values[64];
                if (fields(body, values, styleFields) != styleFields)
                    continue;
                AssStyle style;
                for (int i = 0; i < styleFields; ++i) {
                    Text f = styleFormat[i], v = values[i];
                    if (equalAscii(f, "Name"))
                        style.name = v;
                    else if (equalAscii(f, "Fontname"))
                        style.font = v;
                    else if (equalAscii(f, "Fontsize"))
                        style.size = v;
                    else if (equalAscii(f, "PrimaryColour"))
                        style.color = color(v, ass, style.color);
                    else if (equalAscii(f, "BackColour"))
                        style.background = color(v, ass, style.background);
                    else if (equalAscii(f, "Alignment")) {
                        double n;
                        if (number(v, n) && n >= 0 && n <= 11) {
                            static constexpr int ssa[] = {2, 4, 5, 6, 2, 7, 8, 9, 2, 1, 2, 3};
                            style.alignment = ass ? static_cast<int>(n) : ssa[static_cast<int>(n)];
                        }
                    } else {
                        int flag = equalAscii(f, "Bold")        ? 1
                                   : equalAscii(f, "Italic")    ? 2
                                   : equalAscii(f, "Underline") ? 4
                                                                : 0;
                        double n;
                        if (equalAscii(v, "true") || (number(v, n) && n != 0))
                            style.flags |= flag;
                    }
                }
                new (styles_ + styleCount_++) AssStyle(style);
            } else if (section == Events && equalAscii(key, "Dialogue") && eventFields > 0) {
                // Text must be last so commas inside dialogue remain intact.
                if (!equalAscii(eventFormat[eventFields - 1], "Text"))
                    return false;
                Text values[64];
                if (fields(body, values, eventFields) != eventFields)
                    continue;
                AssCue cue{};
                cue.start = cue.end = -1;
                cue.style = -1;
                cue.order = cueCount_;
                cue.text = values[eventFields - 1];
                for (int i = 0; i < eventFields; ++i) {
                    if (equalAscii(eventFormat[i], "Start"))
                        cue.start = timeMs(values[i], timer);
                    else if (equalAscii(eventFormat[i], "End"))
                        cue.end = timeMs(values[i], timer);
                    else if (equalAscii(eventFormat[i], "Style"))
                        cue.styleName = values[i];
                }
                if (cue.start >= 0 && cue.end >= cue.start)
                    new (cues_ + cueCount_++) AssCue(cue);
            }
        }
        std::sort(styles_, styles_ + styleCount_,
                  [](const AssStyle& a, const AssStyle& b) { return a.name < b.name; });
        std::sort(cues_, cues_ + cueCount_, [](const AssCue& a, const AssCue& b) {
            return a.start < b.start || (a.start == b.start && a.order < b.order);
        });
        int maxEnd = 0;
        for (int i = 0; i < cueCount_; ++i) {
            auto& cue = cues_[i];
            maxEnd = std::max(maxEnd, cue.end);
            cue.maxEnd = maxEnd;
            auto* found =
                std::lower_bound(styles_, styles_ + styleCount_, cue.styleName,
                                 [](const AssStyle& s, Text name) { return s.name < name; });
            if (found != styles_ + styleCount_ && found->name == cue.styleName)
                cue.style = static_cast<int>(found - styles_);
        }
        return cueCount_ > 0;
    }
    char* arena_ = nullptr;
    AssCue* cues_ = nullptr;
    AssStyle* styles_ = nullptr;
    char* output_ = nullptr;
    size_t outputCapacity_ = 0;
    int cueCount_ = 0, styleCount_ = 0;
};
}  // namespace tvbox
