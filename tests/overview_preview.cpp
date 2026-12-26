#include "../ui/overview_preview.hpp"
#include <cassert>
#include <memory>
#include <unordered_map>

struct Rect {
    int x,y,w,h;
    bool isEmpty() const { return w<=0 || h<=0; }
    bool intersects(Rect b) const {
        return x<b.x+b.w && b.x<x+w && y<b.y+b.h && b.y<y+h;
    }
};

int main() {
    const Rect viewport{0,28,800,400};
    // Cards use a one-pixel border. At both edges the card can still
    // intersect while the last preview pixel has left the viewport.
    for (int y : {8,427}) {
        assert(viewport.intersects({0,y,157,21}));
        assert(!overview_preview::visible(viewport,{1,y+1,155,19}));
    }
    assert(overview_preview::visible(viewport,{1,10,155,19}));
    assert(overview_preview::visible(viewport,{1,427,155,19}));
    assert(!overview_preview::visible(viewport,{1,40,0,19}));

    // Three dense 512x256 grids cannot fit together. A paused third
    // tile must be eligible again after closing either captured pane.
    constexpr std::size_t limit=8*1024*1024, dense=512*256*24+257*4;
    for (int removed : {1,2}) {
        std::unordered_map<int,std::unique_ptr<std::size_t>> cache;
        std::size_t bytes=0;
        int attempts=0;
        auto paint=[&](int id){
            auto [it,inserted]=cache.try_emplace(id);
            if (!inserted) return;
            ++attempts;
            if (dense<=limit-bytes) {
                it->second=std::make_unique<std::size_t>(dense);
                bytes+=dense;
            }
        };
        auto charge=[](std::size_t n){return n;};
        paint(1);paint(2);paint(3);
        const auto *retained=cache.at(3-removed).get();
        assert(retained && !cache.at(3) && bytes==2*dense);
        overview_preview::prune(cache,bytes,[](int){return true;},charge);
        for (int i=0;i<1000;++i) paint(3);
        assert(attempts==3);
        overview_preview::prune(cache,bytes,[=](int id){return id!=removed;},charge);
        assert(bytes==dense && cache.size()==1 && cache.at(3-removed).get()==retained);
        paint(3);
        assert(cache.at(3) && attempts==4 && bytes==2*dense && bytes<=limit);
        overview_preview::prune(cache,bytes,[](int){return false;},charge);
        assert(cache.empty() && bytes==0);
    }
}
