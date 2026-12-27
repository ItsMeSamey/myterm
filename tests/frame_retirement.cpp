#include "../ui/frame_retirement.hpp"
#include <cassert>
#include <memory>
#include <utility>
#include <vector>

struct Widget {};
struct Pane : Widget {};

int main() {
    Pane survivor, closing;
    Widget overview;
    std::vector<Pane*> refreshes{&survivor};
    std::vector<std::pair<Widget*,std::shared_ptr<int>>> damage;
    damage.emplace_back(&overview,std::make_shared<int>(1));
    damage.emplace_back(&survivor,std::make_shared<int>(2));
    // No frame receipt between retirements. Exercise both queues and
    // either queue in isolation. A later frame still needs both survivors.
    for (int i=0;i<10000;++i) {
        std::weak_ptr<int> region;
        if (i%3!=1) refreshes.insert(refreshes.begin(),&closing);
        if (i%3!=2) {
            damage.emplace(damage.begin()+1,&closing,std::make_shared<int>(3));
            region=damage[1].second;
            assert(!region.expired());
        }
        discardPaneFrame(refreshes,damage,&closing);
        assert(region.expired());
        assert(refreshes.size()==1 && refreshes.front()==&survivor);
        assert(damage.size()==2 && damage[0].first==&overview && *damage[0].second==1);
        assert(damage[1].first==&survivor && *damage[1].second==2);
        discardPaneFrame(refreshes,damage,&closing); // repeat retirement is harmless
        assert(refreshes.size()==1 && damage.size()==2);
    }
    discardPaneFrame(refreshes,damage,&survivor);
    assert(refreshes.empty() && damage.size()==1 && damage.front().first==&overview);
}
