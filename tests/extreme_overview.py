#!/usr/bin/env python3
"""Resize terminal and overview through extreme real X11 window shapes. Private Xvfb only."""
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
resize_window=bind(x11,'XResizeWindow',I,[V,U,C.c_uint,C.c_uint])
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
server=S.Popen([xvfb,'-displayfd',str(fdout),'-screen','0',os.environ.get('MYTERM_TEST_SCREEN','1920x1800x24'),'-nolisten','tcp','-noreset','-ac'],env=xenv,pass_fds=(fdout,),stdout=log,stderr=log,start_new_session=True)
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


    def geometry(w):
        rr=U();x=I();y=I();ww=C.c_uint();hh=C.c_uint();border=C.c_uint();depth=C.c_uint()
        if not get_geometry(d,w,C.byref(rr),C.byref(x),C.byref(y),C.byref(ww),C.byref(hh),C.byref(border),C.byref(depth)):return None
        return ww.value,hh.value
    def pixels(w,width,height):
        im=getimage(d,w,0,0,width,height,U(-1).value,2)
        assert im
        try:
            q=im.contents;assert q.bits_per_pixel==32 and q.byte_order==0
            return C.string_at(q.data,q.bytes_per_line*height),q.bytes_per_line
        finally:destroyimage(im)
    def pixel_hash(w,width,height):return hashlib.sha256(pixels(w,width,height)[0]).hexdigest()
    def selected_pixels(w,width,height):
        data,stride=pixels(w,width,height)
        return sum(data[y*stride+x*4:y*stride+x*4+3]==bytes((57,48,48))
          for y in range(min(height,24)) for x in range(min(width,80)))
    def case(panes):
        r=P(tempfile.mkdtemp(prefix='shape-case-',dir=run));e=os.environ.copy()
        for k in ['DISPLAY','WAYLAND_DISPLAY','WAYLAND_SOCKET','DBUS_SESSION_BUS_ADDRESS']:e.pop(k,None)
        for k,n in [('HOME','home'),('XDG_RUNTIME_DIR','runtime'),('XDG_CONFIG_HOME','config'),('XDG_CACHE_HOME','cache'),('XDG_DATA_HOME','data')]:
            sub=r/n;sub.mkdir(mode=0o700);e[k]=str(sub)
        shell=r/'shell';shell.write_text('#!/bin/sh\ni=0; while [ $i -lt 200 ]; do i=$((i+1)); printf "history%03d\\n" "$i"; done\nprintf "\\033[2J\\033[H\\033[?25lEXTREME SHAPE FIXTURE\\nABCDEFGHIJKL\\n"\nexec sleep 60\n');shell.chmod(0o700)
        e.update(DISPLAY=display,QT_QPA_PLATFORM='xcb',SHELL=str(shell))
        with (r/'terminal.log').open('wb') as l:
            p=S.Popen([str(exact),'--shell',str(shell),'--panes',str(panes),'--all-panes','--size','900x600'],env=e,cwd=r,stdout=l,stderr=l,start_new_session=True)
            try:
                w,x,y,_,_=wait_for(find_window);focus(d,w,1,0);sync(d,0);time.sleep(.5)
                for width,height in [(160,100),(160,1400),(1600,100),(320,1000),(1000,320),(240,160),(20,20),(900,600)]:
                    resize_window(d,w,width,height);sync(d,0)
                    wait_for(lambda:geometry(w)==(width,height));time.sleep(.2)
                    assert p.poll() is None
                    # Terminal on narrow panes: plain click never paints a
                    # selection; real drag promotes a visible range.
                    if width>=160 and height>=100:
                        xx=x+3;yy=y+3;dx=x+min(35,width//2-5)
                        click(xx,yy);assert selected_pixels(w,width,height)==0,('click selects',panes,width,height)
                        # Ordinary clicks must not be interpreted as a double/triple
                        # click by Qt or the terminal reducer. Separate gestures.
                        time.sleep(.65)
                        click(xx,yy,dx);assert selected_pixels(w,width,height)>0,('drag not visible',panes,width,height)
                        time.sleep(.65)
                        click(xx,yy);assert selected_pixels(w,width,height)==0,('click cannot deselect',panes,width,height)
                    normal=pixel_hash(w,width,height)
                    chord('Control_L','space');time.sleep(.1)
                    assert geometry(w)==(width,height),('overview forced resize',width,height,geometry(w))
                    if width>=160 and height>=100:assert pixel_hash(w,width,height)!=normal,('overview not presented',width,height)
                    # Scroll overview and close by keyboard even when its
                    # visual controls physically do not fit a 20px window.
                    fakemotion(d,0,x+width//2,y+height//2,0);wheel(5);wheel(4)
                    chord('Escape');time.sleep(.1)
                    assert geometry(w)==(width,height) and p.poll() is None,('return resized or closed',width,height)
                    print('SHAPE_PASS',panes,width,height,flush=True)
                print('EXTREME_SHAPES_PASS',panes,flush=True)
            finally:stop(p)
    for panes in (1,4):case(panes)
finally:
    try:close_display(d)
    except Exception:pass
    stop(server);os.close(fdin);log.close()
