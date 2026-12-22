// Bench the exact retained VT data and upstream page codec, not an RSS guess.
#include <ghostty/vt.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <assert.h>
#include <time.h>
#include <inttypes.h>

static double now_ms(void) {
    struct timespec t; clock_gettime(CLOCK_MONOTONIC,&t);
    return t.tv_sec*1e3+t.tv_nsec*1e-6;
}
static void mem(GhosttyTerminal t,const char *label) {
    GhosttyTerminalMemoryUsage m=GHOSTTY_INIT_SIZED(GhosttyTerminalMemoryUsage);
    size_t n;
    assert(ghostty_terminal_get(t,GHOSTTY_TERMINAL_DATA_MEMORY_USAGE,&m)==GHOSTTY_SUCCESS);
    assert(ghostty_terminal_get(t,GHOSTTY_TERMINAL_DATA_TOTAL_ROWS,&n)==GHOSTTY_SUCCESS);
    printf("%s rows=%zu resident=%"PRIu64" virtual=%"PRIu64" compressed=%"PRIu64" pages=%"PRIu64"/%"PRIu64"\n",
       label,n,m.primary_resident_bytes,m.primary_virtual_bytes,m.primary_compressed_bytes,m.primary_compressed_pages,m.primary_pages);
}
static uint32_t rng=123456789;
static char rnd(void){rng^=rng<<13;rng^=rng>>17;rng^=rng<<5;return 33+rng%94;}
static uint64_t hash(GhosttyTerminal t,unsigned cols) {
    size_t n; assert(ghostty_terminal_get(t,GHOSTTY_TERMINAL_DATA_TOTAL_ROWS,&n)==GHOSTTY_SUCCESS);
    uint64_t h=1469598103934665603ULL;
    for (size_t y=0;y<n;y++) for (unsigned x=0;x<cols;x++) {
        GhosttyPoint p={.tag=GHOSTTY_POINT_TAG_SCREEN,.value={.coordinate={.x=x,.y=y}}};
        GhosttyGridRef r={0};GhosttyCell c;
        assert(ghostty_terminal_grid_ref(t,p,&r)==GHOSTTY_SUCCESS);
        assert(ghostty_grid_ref_cell(&r,&c)==GHOSTTY_SUCCESS);
        h=(h^c)*1099511628211ULL;
    }
    return h;
}
int main(int argc,char **argv) {
    assert(argc==3);
    unsigned c=atoi(argv[1]);int sparse=atoi(argv[2]);assert(c>=20&&c<=200);
    GhosttyTerminal t;assert(ghostty_terminal_new(NULL,&t,c,24)==GHOSTTY_SUCCESS);
    size_t bytes=128*1024*1024, lines=11000;
    assert(ghostty_terminal_set(t,GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES,&bytes)==GHOSTTY_SUCCESS);
    assert(ghostty_terminal_set(t,GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_LINES,&lines)==GHOSTTY_SUCCESS);
    mem(t,"empty");double s=now_ms();
    for(int y=0;y<10000;y++){char b[202];int n=sparse?12:c-1;for(int x=0;x<n;x++)b[x]=rnd();b[n++]='\r';b[n++]='\n';ghostty_terminal_vt_write(t,(uint8_t*)b,n);}
    printf("write_ms=%.3f\n",now_ms()-s);mem(t,"raw");
    s=now_ms();uint64_t h=hash(t,c);printf("raw_read_ms=%.3f hash=%"PRIx64"\n",now_ms()-s,h);
    GhosttyTerminalCompressionResult r;double max=0;s=now_ms();unsigned steps=0;
    do{double a=now_ms();assert(ghostty_terminal_compress(t,GHOSTTY_TERMINAL_COMPRESSION_MODE_INCREMENTAL,&r)==GHOSTTY_SUCCESS);double dt=now_ms()-a;if(dt>max)max=dt;assert(++steps<100000);}while(r==GHOSTTY_TERMINAL_COMPRESSION_RESULT_PENDING);
    assert(r==GHOSTTY_TERMINAL_COMPRESSION_RESULT_COMPLETE);
    printf("compress_ms=%.3f max_step_ms=%.3f steps=%u\n",now_ms()-s,max,steps);mem(t,"cold");
    s=now_ms();assert(hash(t,c)==h);printf("cold_read_ms=%.3f exact_hash=%"PRIx64"\n",now_ms()-s,h);mem(t,"readback");
    ghostty_terminal_free(t);
}
