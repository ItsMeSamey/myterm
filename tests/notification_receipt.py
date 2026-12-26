"""Run production receipt policy and route storage with synthetic reply fields, QtCore only."""
import pathlib,subprocess,tempfile,sys
src=pathlib.Path('ui/notification_router.hpp').read_text()
routes=src[src.index('class NotificationRoutes'):src.index('// Native D-Bus adapter')]
policy=src[src.index('if(reply.isError()'):src.index('routes_.remember(reply.value(),pane);')+len('routes_.remember(reply.value(),pane);')]
code="""#include <QtCore/QString>
#include <QtCore/QHash>
#include <optional>
#include <algorithm>
#include <cstdio>
#include <cassert>
"""+routes+"""
struct Reply { uint id; bool error=false; uint value()const{return id;} bool isError()const{return error;} };
int main(){
    NotificationRoutes routes_;
    QString owner_=":1.2";
    unsigned generation_=2;
    bool (*live)(uint32_t)=[](uint32_t pane){return pane!=22;};
    auto receive=[&](Reply reply, uint32_t pane, unsigned epoch=2,QString sender=":1.2"){
"""+policy+"""
    };
    receive({5},11); routes_.token(5,"old-token");
    receive({5},22,1); receive({5},22,2,":1.3"); receive({5,true},22);
    auto original=routes_.take(5);
    assert(original && original->pane==11 && original->token=="old-token");
    receive({5},11);routes_.token(5,"old-token");
    receive({5},33);
    auto replaced=routes_.take(5);
    assert(replaced && replaced->pane==33 && replaced->token.isEmpty() && !routes_.take(5));
    receive({6},44);
    receive({5},11);routes_.token(5,"old-token");
    routes_.forget(22); // pane 22 closed before its Notify reply
    receive({5},22);
    assert(routes_.take(6)->pane==44);
    auto stale=routes_.take(5);
    printf("same daemon ID 5 after origin 22 closed: routed pane=%u (0 means ignored)\\n",stale?stale->pane:0);
    return stale?1:0;
}
"""
with tempfile.TemporaryDirectory() as d:
    out=d+'/test'
    subprocess.run(['g++','-std=c++17','-fPIC','-x','c++','-','-o',out,*sys.argv[1:]],input=code,text=True,check=True)
    sys.exit(subprocess.run([out]).returncode)
