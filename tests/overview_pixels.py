#!/usr/bin/env python3
"""Optional exact-binary pixel and history overlay test on an isolated Xvfb."""
import ctypes as C, hashlib, os, subprocess as S, time, tempfile, select, shutil
from pathlib import Path as P
R=P(__file__).resolve().parent.parent
tmp=R/'.tmp';tmp.mkdir(exist_ok=True)
exact=P(os.environ['MYTERM_EXACT']).resolve()
xvfb=os.environ.get('MYTERM_TEST_XVFB') or shutil.which('Xvfb')
assert xvfb,'Provide Xvfb for the optional isolated pixel test.'
x11=C.CDLL('libX11.so.6'); xtst=C.CDLL('libXtst.so.6')
U=C.c_ulong; I=C.c_int; V=C.c_void_p; PP=C.POINTER; B=C.c_char_p
def bind(lib,name,ret,args): f=getattr(lib,name); f.restype=ret;f.argtypes=args;return f
open_display=bind(x11,'XOpenDisplay',V,[B]); close_display=bind(x11,'XCloseDisplay',I,[V])
root_window=bind(x11,'XDefaultRootWindow',U,[V]); query_tree=bind(x11,'XQueryTree',I,[V,U,PP(U),PP(U),PP(PP(U)),PP(C.c_uint)])
get_geometry=bind(x11,'XGetGeometry',I,[V,U,PP(U),PP(I),PP(I),PP(C.c_uint),PP(C.c_uint),PP(C.c_uint),PP(C.c_uint)])
translate=bind(x11,'XTranslateCoordinates',I,[V,U,U,I,I,PP(I),PP(I),PP(U)])
free=bind(x11,'XFree',I,[V]); sync=bind(x11,'XSync',I,[V,I])
class XWindowAttributes(C.Structure):
    _fields_=[(k,I) for k in ('x','y','width','height','border_width','depth')]+[('visual',V),('root',U)]+[(k,I) for k in ('klass','bit_gravity','win_gravity','backing_store')]+[('backing_planes',U),('backing_pixel',U),('save_under',I),('colormap',U),('map_installed',I),('map_state',I),('all_event_masks',C.c_long),('your_event_mask',C.c_long),('do_not_propagate_mask',C.c_long),('override_redirect',I),('screen',V)]
getattrs=bind(x11,'XGetWindowAttributes',I,[V,U,PP(XWindowAttributes)])
getfocus=bind(x11,'XGetInputFocus',I,[V,PP(U),PP(I)])
# Xlib's default fatal asynchronous handler exits through C, bypassing Python
# cleanup. Private fixture catches errors and raises in controlled code.
errors=[]
@C.CFUNCTYPE(I,V,V)
def error_handler(d,e):errors.append(1);return 0
bind(x11,'XSetErrorHandler',V,[C.CFUNCTYPE(I,V,V)])(error_handler)

focus=bind(x11,'XSetInputFocus',I,[V,U,I,U]); keysym=bind(x11,'XStringToKeysym',U,[B]); keycode=bind(x11,'XKeysymToKeycode',C.c_ubyte,[V,U])
fakekey=bind(xtst,'XTestFakeKeyEvent',I,[V,C.c_uint,I,U]); fakebutton=bind(xtst,'XTestFakeButtonEvent',I,[V,C.c_uint,I,U]); fakemotion=bind(xtst,'XTestFakeMotionEvent',I,[V,I,I,I,U])
class XImage(C.Structure):
    _fields_=[('width',I),('height',I),('xoffset',I),('format',I),('data',V),('byte_order',I),('bitmap_unit',I),('bitmap_bit_order',I),('bitmap_pad',I),('depth',I),('bytes_per_line',I),('bits_per_pixel',I)]
getimage=bind(x11,'XGetImage',PP(XImage),[V,U,I,I,C.c_uint,C.c_uint,U,I]); destroyimage=bind(x11,'XDestroyImage',I,[PP(XImage)])
def wait_for(fn,timeout=3):
    end=time.monotonic()+timeout
    while time.monotonic()<end:
        v=fn()
        if v:return v
        time.sleep(.03)
    raise RuntimeError('timeout '+str(fn))
def stop(p):
    if p.poll() is None:p.terminate()
    try:p.wait(timeout=2)
    except S.TimeoutExpired:p.kill();p.wait()
run=P(tempfile.mkdtemp(prefix='fixed-overview-x-',dir=tmp)); log=(run/'xvfb.log').open('wb')
fdin,fdout=os.pipe()
xenv=os.environ.copy()
if os.environ.get('MYTERM_TEST_XVFB_LIBS'):xenv['LD_LIBRARY_PATH']=os.environ['MYTERM_TEST_XVFB_LIBS']
xenv['PATH']=str(P(xvfb).resolve().parent)+':'+xenv.get('PATH','')
server=S.Popen([xvfb,'-displayfd',str(fdout),'-screen','0',os.environ.get('MYTERM_TEST_SCREEN','1600x1000x24'),'-nolisten','tcp','-noreset','-ac'],env=xenv,pass_fds=(fdout,),stdout=log,stderr=log,start_new_session=True)
os.close(fdout)
try:
    ready,_,_=select.select([fdin],[],[],5);assert ready,'Xvfb readiness'
    display=':'+os.read(fdin,64).decode().strip();assert display[1:].isdigit(),display
    d=open_display(display.encode());assert d,'private display unavailable'
    root=root_window(d)
    def find_window():
        rr=U();parent=U();children=PP(U)();n=C.c_uint()
        assert query_tree(d,root,C.byref(rr),C.byref(parent),C.byref(children),C.byref(n))
        try:
            for w in reversed(list(children[:n.value])):
                x=I();y=I();width=C.c_uint();height=C.c_uint();border=C.c_uint();depth=C.c_uint()
                attrs=XWindowAttributes()
                if not getattrs(d,w,C.byref(attrs)) or attrs.map_state!=2:continue
                if get_geometry(d,w,C.byref(rr),C.byref(x),C.byref(y),C.byref(width),C.byref(height),C.byref(border),C.byref(depth)) and width.value>=800 and height.value>=500:
                    xx=I();yy=I();child=U();translate(d,w,root,0,0,C.byref(xx),C.byref(yy),C.byref(child))
                    return w,xx.value,yy.value,width.value,height.value
        finally:
            if children:free(children)
    def chord(*names):
        codes=[keycode(d,keysym(n.encode())) for n in names];assert all(codes),codes
        for c in codes:fakekey(d,c,1,0)
        for c in reversed(codes):fakekey(d,c,0,0)
        sync(d,0);time.sleep(.12)
    def click(x,y,dx=None):
        fakemotion(d,0,x,y,0);fakebutton(d,1,1,0)
        if dx is not None:fakemotion(d,0,dx,y,0)
        fakebutton(d,1,0,0);sync(d,0);time.sleep(.1)
    def wheel(btn):
        fakebutton(d,btn,1,0);fakebutton(d,btn,0,0);sync(d,0);time.sleep(.08)

    def capture(w,width,height,path):
        im=getimage(d,w,0,0,width,height,U(-1).value,2)
        assert im,'image capture failed'
        try:
            q=im.contents; data=C.string_at(q.data,q.bytes_per_line*height)
            assert q.bits_per_pixel==32 and q.byte_order==0
            rows=[data[y*q.bytes_per_line:y*q.bytes_per_line+width*4] for y in range(height)]
            with path.open('wb') as f:
                f.write(f'P6\n{width} {height}\n255\n'.encode())
                for row in rows:
                    rgb=bytearray(width*3);rgb[0::3]=row[2::4];rgb[1::3]=row[1::4];rgb[2::3]=row[0::4];f.write(rgb)
            return rows
        finally:destroyimage(im)
    def color_runs(row):
        colors=[]; start=0
        for i in range(4,len(row),4):
            if row[i:i+3]!=row[start:start+3]:
                colors.append((start//4,i//4,tuple(row[start:start+3])))
                start=i
        colors.append((start//4,len(row)//4,tuple(row[start:start+3])))
        return colors
    observed={}
    def case(panes,size):
        r=P(tempfile.mkdtemp(prefix='case-',dir=run));e=os.environ.copy()
        for k in ['DISPLAY','WAYLAND_DISPLAY','WAYLAND_SOCKET','DBUS_SESSION_BUS_ADDRESS']:e.pop(k,None)
        for k,n in [('HOME','home'),('XDG_RUNTIME_DIR','runtime'),('XDG_CONFIG_HOME','config'),('XDG_CACHE_HOME','cache'),('XDG_DATA_HOME','data')]:
            sub=r/n;sub.mkdir(mode=0o700);e[k]=str(sub)
        shell=r/'shell';shell.write_text('#!/bin/sh\ni=0; while [ $i -lt 150 ]; do i=$((i+1)); printf "history%03d\\n" "$i"; done\nprintf "\\033[2J\\033[H\\033[?25lMyTerm preview geometry\\n0123456789\\n"\nexec sleep 60\n');shell.chmod(0o700)
        e.update(DISPLAY=display,QT_QPA_PLATFORM='xcb',SHELL=str(shell))
        with (r/'terminal.log').open('wb') as l:
            p=S.Popen([str(exact),'--shell',str(shell),'--panes',str(panes),'--all-panes','--size',size],env=e,cwd=r,stdout=l,stderr=l,start_new_session=True)
            try:
                w,x,y,width,height=wait_for(find_window);focus(d,w,1,0);sync(d,0);time.sleep(.6)
                if panes==1:
                    before=capture(w,width,height,r/'terminal-idle.ppm')
                    fakemotion(d,0,x+width//2,y+height//2,0);wheel(4)
                    shown=capture(w,width,height,r/'terminal-scroll.ppm')
                    # A genuine overlay paints the same terminal rightmost
                    # three columns only; no native scrollbar gutter. The
                    # live palette may use a colored rather than gray thumb.
                    # Fixture text never occupies this right-edge region.
                    coords=[(xx,yy) for yy in range(height) for xx in range(width-7,width)
                        if shown[yy][xx*4:xx*4+3]!=before[yy][xx*4:xx*4+3]]
                    assert coords,('no visible thumb',size)
                    xs=sorted(set(xx for xx,yy in coords))
                    assert xs==[width-3,width-2,width-1],('thumb is not three pixel overlay',xs)
                    ys=[yy for xx,yy in coords];center=(min(ys)+max(ys))//2
                    fakemotion(d,0,x+width-2,y+center,0);fakebutton(d,1,1,0);fakemotion(d,0,x+width-2,y+2,0);sync(d,0);time.sleep(.1)
                    fakebutton(d,1,0,0);sync(d,0);time.sleep(.92)
                    hidden=capture(w,width,height,r/'terminal-scroll-hidden.ppm')
                    assert all(hidden[yy][(width-1)*4:(width-1)*4+3]==b'\0\0\0' for yy in range(height)),('idle thumb remains painted',size)
                    print('THUMB_PIXEL_PASS',size,'cols',xs,'height',max(ys)-min(ys)+1,flush=True)
                chord('Control_L','space');time.sleep(.2)
                rows=capture(w,width,height,r/'top.ppm')
                # Pixel oracle identifies outlines by long uniform runs in actual
                # screenshot, independent of model rectangle metadata.
                long=[];bg=tuple(rows[0][0:3])
                for yy,row in enumerate(rows):
                    if yy<28:continue
                    rr=[(l,r,c) for l,r,c in color_runs(row) if width//8 <= r-l <= width//3 and c not in ((0,0,0),bg)]
                    if rr:long.append((yy,rr))
                print('PIXEL_RUNS',panes,size,width,height,long[:5],flush=True)
                # Same-size top edge of each row; a small horizontal run is not a tile.
                candidates=[(yy,rr) for yy,rr in long if len(rr)>=min(panes,4)]
                assert candidates,('no full preview row',panes,size)
                runs=candidates[0][1];assert max(r-l for l,r,c in runs)-min(r-l for l,r,c in runs)<=3,('nonuniform actual widths',runs)
                first=runs[0]
                # Find actual bottom edge of first card using matching run span.
                match=[yy for yy,rr in long if yy>candidates[0][0]+12 and any(abs(l-first[0])<=1 and 0<=r-first[1]<=21 and c==first[2] for l,r,c in rr)]
                assert match,('missing matching bottom border',panes,size)
                top=candidates[0][0];bottom=match[0];br=next((l,r,c) for yy,rr in long if yy==bottom for l,r,c in rr if abs(l-first[0])<=1 and 0<=r-first[1]<=21 and c==first[2]);card_w=br[1]-br[0];card_h=bottom-top+1
                assert abs((card_h-2)*width-(card_w-2)*height)<=width*3,('visible preview aspect mismatch',card_w,card_h,width,height)
                assert observed.setdefault(size,(card_w,card_h))==(card_w,card_h),('preview changes with count',observed,size,panes,card_w,card_h)
                print('FIRST_ROW',panes,size,top,first,'actual card',card_w,card_h,'window',width,height,flush=True)
                if panes>=30:
                    before=hashlib.sha256(b''.join(rows)).hexdigest()
                    fakemotion(d,0,x+width//2,y+height//2,0)
                    for i in range(30):wheel(5)
                    after=capture(w,width,height,r/'scrolled.ppm')
                    assert before!=hashlib.sha256(b''.join(after)).hexdigest(),'no actual scroll movement'
                chord('Escape');print('OVERVIEW_PIXEL_CASE_PASS',panes,size,'files',r,flush=True)
            finally:stop(p)
    for n in map(int,os.environ.get('MYTERM_TEST_COUNTS','1,4,5,16,17,30').split(',')):case(n,os.environ.get('MYTERM_TEST_SIZE','1000x700'))
finally:
    try:close_display(d)
    except Exception:pass
    stop(server)
    os.close(fdin)
    log.close()
