#pragma once
#include <cstddef>

namespace overview_preview {
// A border can intersect the viewport when no preview pixel does.
template<class Rect>
bool visible(const Rect &viewport, const Rect &preview) {
    return !preview.isEmpty() && viewport.intersects(preview);
}

// Null entries memoize paused previews. Retry them on their next paint
// only when removing old snapshots has actually freed budget. The order
// of an unordered map cannot determine which placeholders get another try.
template<class Cache, class Keep, class Charge>
void prune(Cache &cache, std::size_t &bytes, Keep keep, Charge charge) {
    const auto before = bytes;
    for (auto it = cache.begin(); it != cache.end();) {
        if (keep(it->first)) {
            ++it;
        } else {
            if (it->second) bytes -= charge(*it->second);
            it = cache.erase(it);
        }
    }
    if (bytes == before) return;
    for (auto it = cache.begin(); it != cache.end();) {
        if (it->second) ++it;
        else it = cache.erase(it);
    }
}
}
