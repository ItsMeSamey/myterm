#pragma once
#include <algorithm>

// A mapped window can wait indefinitely for a frame. A null QPointer
// prevents dereference but still occupies a slot and retains its QRegion.
// Keep the window's outstanding request for surviving or newly queued work.
template<class Refreshes, class Damage, class Pane>
void discardPaneFrame(Refreshes &refreshes, Damage &damage, Pane *pane) {
    refreshes.erase(std::remove_if(refreshes.begin(), refreshes.end(),
        [pane](const auto &view) { return view == pane; }), refreshes.end());
    damage.erase(std::remove_if(damage.begin(), damage.end(),
        [pane](const auto &entry) { return entry.first == pane; }), damage.end());
}
