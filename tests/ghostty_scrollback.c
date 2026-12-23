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
static void process_mem(void) {
    FILE *f=fopen("/proc/self/smaps_rollup","r");if(!f)return;
    unsigned rss=0,anon=0;char line[128];
    while(fgets(line,sizeof line,f)) {
        if(sscanf(line,"Rss: %u kB",&rss)==1)continue;
        if(sscanf(line,"Pss_Anon: %u kB",&anon)==1)continue;
    }
    fclose(f);printf("process_rss_kib=%u process_anon_kib=%u\n",rss,anon);
}
static void mem(GhosttyTerminal t,const char *label) {
    GhosttyTerminalMemoryUsage m=GHOSTTY_INIT_SIZED(GhosttyTerminalMemoryUsage);
    size_t n;
    assert(ghostty_terminal_get(t,GHOSTTY_TERMINAL_DATA_MEMORY_USAGE,&m)==GHOSTTY_SUCCESS);
    assert(ghostty_terminal_get(t,GHOSTTY_TERMINAL_DATA_TOTAL_ROWS,&n)==GHOSTTY_SUCCESS);
    printf("%s rows=%zu resident=%"PRIu64" virtual=%"PRIu64" compressed=%"PRIu64" pages=%"PRIu64"/%"PRIu64"\n",
       label,n,m.primary_resident_bytes,m.primary_virtual_bytes,m.primary_compressed_bytes,m.primary_compressed_pages,m.primary_pages);process_mem();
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
static int cmp_double(const void *a,const void *b) {
    const double x=*(const double*)a,y=*(const double*)b;return (x>y)-(x<y);
}
static void render_bench(GhosttyTerminal t) {
    GhosttyTerminalCompressionResult r;
    do{assert(ghostty_terminal_compress(t,GHOSTTY_TERMINAL_COMPRESSION_MODE_INCREMENTAL,&r)==GHOSTTY_SUCCESS);}while(r==GHOSTTY_TERMINAL_COMPRESSION_RESULT_PENDING);
    GhosttyRenderState state;assert(ghostty_render_state_new(NULL,&state)==GHOSTTY_SUCCESS);
    size_t rows;assert(ghostty_terminal_get(t,GHOSTTY_TERMINAL_DATA_TOTAL_ROWS,&rows)==GHOSTTY_SUCCESS);
    double elapsed[600],word_elapsed[600];uint32_t seq=0x157118ab;
    for(unsigned i=0;i<600;i++){
        seq=seq*1664525u+1013904223u;
        GhosttyTerminalScrollViewport v={.tag=GHOSTTY_TERMINAL_SCROLL_VIEWPORT_ROW,.value={.row=seq%(rows-24)}};
        const double start=now_ms();
        assert(ghostty_terminal_scroll_viewport(t,v)==GHOSTTY_SUCCESS);
        assert(ghostty_render_state_update(state,t)==GHOSTTY_SUCCESS);
        elapsed[i]=now_ms()-start;
        // Mirror the production MyTerm word_range path: two viewport refs,
        // Ghostty word selection, then screen-coordinate projections.
        const double word_start=now_ms();
        GhosttyGridRef top={0},ref={0};
        GhosttyPoint q={.tag=GHOSTTY_POINT_TAG_VIEWPORT,.value={.coordinate={.x=2,.y=4}}};
        GhosttyPoint origin={.tag=GHOSTTY_POINT_TAG_VIEWPORT,.value={.coordinate={.x=0,.y=0}}};
        assert(ghostty_terminal_grid_ref(t,q,&ref)==GHOSTTY_SUCCESS);
        assert(ghostty_terminal_grid_ref(t,origin,&top)==GHOSTTY_SUCCESS);
        GhosttyTerminalSelectWordOptions options=GHOSTTY_INIT_SIZED(GhosttyTerminalSelectWordOptions);options.ref=ref;
        GhosttySelection selected={0};GhosttyResult result=ghostty_terminal_select_word(t,&options,&selected);
        if(result==GHOSTTY_SUCCESS){
            GhosttyPointCoordinate a,b,c;
            assert(ghostty_terminal_point_from_grid_ref(t,&top,GHOSTTY_POINT_TAG_SCREEN,&a)==GHOSTTY_SUCCESS);
            assert(ghostty_terminal_point_from_grid_ref(t,&selected.start,GHOSTTY_POINT_TAG_SCREEN,&b)==GHOSTTY_SUCCESS);
            assert(ghostty_terminal_point_from_grid_ref(t,&selected.end,GHOSTTY_POINT_TAG_SCREEN,&c)==GHOSTTY_SUCCESS);
        }else assert(result==GHOSTTY_NO_VALUE);
        word_elapsed[i]=now_ms()-word_start;
    }
    ghostty_render_state_free(state);
    qsort(elapsed,600,sizeof(double),cmp_double);
    qsort(word_elapsed,600,sizeof(double),cmp_double);
    printf("word_selection_ms p50=%.4f p95=%.4f p99=%.4f max=%.4f\n",word_elapsed[300],word_elapsed[570],word_elapsed[594],word_elapsed[599]);
    printf("scroll_render_random_ms p50=%.4f p95=%.4f p99=%.4f max=%.4f\n",elapsed[300],elapsed[570],elapsed[594],elapsed[599]);
}
int main(int argc,char **argv) {
    assert(argc==3||argc==4);
    unsigned c=atoi(argv[1]);int mode=atoi(argv[2]);assert(c>=20&&c<=512&&mode>=0&&mode<=2);
    GhosttyTerminal t;assert(ghostty_terminal_new(NULL,&t,c,24)==GHOSTTY_SUCCESS);
    size_t bytes=128*1024*1024, lines=11000;
    assert(ghostty_terminal_set(t,GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES,&bytes)==GHOSTTY_SUCCESS);
    assert(ghostty_terminal_set(t,GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_LINES,&lines)==GHOSTTY_SUCCESS);
    mem(t,"empty");double s=now_ms();
    for(int y=0;y<10000;y++){
        char b[1024];int n;
        if(mode==2){
            // Deterministic code/log-oriented mix: indentation, real terminal
            // attributes, wide/combining glyphs and short hyperlinks.
            switch(y%5){
            case 0:n=snprintf(b,sizeof(b),"\033[38;5;111m[%05d] info\033[0m  parsing src/module_%03d.rs:%d\r\n",y,y%97,y%300);break;
            case 1:n=snprintf(b,sizeof(b),"    let value_%d = Some(%d);  // function call\r\n",y%37,y*7);break;
            case 2:n=snprintf(b,sizeof(b),"\033[38;2;%d;%d;%dmwarning\033[0m: 漢 é ── item %05d\r\n",y%256,y*7%256,y*13%256,y);break;
            case 3:n=snprintf(b,sizeof(b),"\033]8;;https://example.invalid/src/%d\033\\src/file_%d.rs\033]8;;\033\\:%d: checked\r\n",y%97,y%97,y%200);break;
            default:n=snprintf(b,sizeof(b),"  ✓ done %d\r\n",y);break;
            }
        }else{n=mode==1?12:c-1;for(int x=0;x<n;x++)b[x]=rnd();b[n++]='\r';b[n++]='\n';}
        assert(n>0&&(size_t)n<sizeof(b));ghostty_terminal_vt_write(t,(uint8_t*)b,n);
    }
    printf("write_ms=%.3f\n",now_ms()-s);mem(t,"raw");
    s=now_ms();uint64_t h=hash(t,c);printf("raw_read_ms=%.3f hash=%"PRIx64"\n",now_ms()-s,h);
    GhosttyTerminalCompressionResult r;double max=0;s=now_ms();unsigned steps=0;
    do{double a=now_ms();assert(ghostty_terminal_compress(t,GHOSTTY_TERMINAL_COMPRESSION_MODE_INCREMENTAL,&r)==GHOSTTY_SUCCESS);double dt=now_ms()-a;if(dt>max)max=dt;assert(++steps<100000);}while(r==GHOSTTY_TERMINAL_COMPRESSION_RESULT_PENDING);
    assert(r==GHOSTTY_TERMINAL_COMPRESSION_RESULT_COMPLETE);
    printf("compress_ms=%.3f max_step_ms=%.3f steps=%u\n",now_ms()-s,max,steps);mem(t,"cold");
    s=now_ms();assert(hash(t,c)==h);printf("cold_read_ms=%.3f exact_hash=%"PRIx64"\n",now_ms()-s,h);mem(t,"readback");
    if(argc==4)render_bench(t);
    ghostty_terminal_free(t);
}
