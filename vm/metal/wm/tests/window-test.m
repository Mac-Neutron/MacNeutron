/* Milestone 4c, Task 1: the host's game window (the stand-in winemac.so, host/winemac.m), through MacNeutron's real
 * winemetal.so, its slots called directly. Usage: window-test <metal-host dir>. The main thread runs NSApp, as in
 * macneutron-vm; the cases run on a worker thread started from its run loop.
 *   view       slot 72 gives a view and a layer in the window "MacNeutron VM" (1280x720 points, or with MN_SCREEN
 *              that screen's shape, kept when resized); a 320x180 BGRA8
 *              drawable (slots 70, 67, 66) cleared to (0, 0.3, 0), blitted into a Shared buffer and presented (47)
 *              reads (0, 77, 0)
 *   two-views  a second HWND's view goes on top; slot 73 on it leaves the first on top, its layer intact
 *   place      mn_window_place resizes the window to match the active guest window's resolution and aspect ratio,
 *              the view fills the window across resizes, and un-captured EV_ABS maps to the guest's virtual monitor
 *   release    slot 73 on the last view leaves no metal view in the window
 *   hide       mn_window_hide orders the window out (the game exited); MN_WINDOW_HIDE_ON_EXIT=0 keeps it visible,
 *              and a new metal view re-shows it (launcher -> game)
 *   capture    Control+Option captures the mouse: a move with deltas reaches the input sink as EV_REL; without the
 *              chord, a move is EV_ABS; the chord again lets it go
 *   no-quit    once the window shows (a Dock icon), AppKit's quit (the Dock's Quit, logout) is refused: it would end
 *              the process under a running VM, its state disk mid-write */
#import <AppKit/AppKit.h>
#import <Metal/Metal.h>
#import <QuartzCore/QuartzCore.h>
#include <dlfcn.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>
#include "../host/loader.h"
#include "winemetal_thunks.h"

static int failures;
#define CHECK(c)                                                                                                       \
    do {                                                                                                               \
        if (!(c)) {                                                                                                    \
            fprintf(stderr, "  FAIL %s:%d: %s\n", __func__, __LINE__, #c);                                             \
            failures++;                                                                                                \
        }                                                                                                              \
    } while (0)

static NTSTATUS_T W(unsigned slot, void *p) { return mn_wm_funcs[slot](p); }
static void on_main(dispatch_block_t b) { dispatch_sync(dispatch_get_main_queue(), b); }

static id<MTLDevice> device;
static NSView *content; /* the window's content view, kept past the views' release */
static obj_handle_t view1, layer1;

/* The window's metal views, back to front: each in its guest window's area (a subview of the content view). */
static NSArray *metal_views(void) {
    __block NSMutableArray *a;
    on_main(^{
        a = [[NSMutableArray alloc] init];
        for (NSView *area in content.subviews)
            for (NSView *v in area.subviews)
                if ([v.layer isKindOfClass:[CAMetalLayer class]]) [a addObject:v];
    });
    return [a autorelease];
}

static void view(void) {
    CHECK(dlsym(RTLD_DEFAULT, "macdrv_functions") != NULL); /* else winemetal never finds the window code */
    struct unixcall_create_metal_view_from_hwnd c = {0x1234, (obj_handle_t)device, 0, 0};
    CHECK(W(72, &c) == 0 && c.ret_view && c.ret_layer);
    if (!c.ret_view || !c.ret_layer) return;
    view1 = c.ret_view, layer1 = c.ret_layer;
    __block BOOL delegate_ok = NO, title_ok = NO;
    __block NSSize size = {0, 0}, aspect = {0, 0};
    on_main(^{
        NSView *v = (NSView *)((CAMetalLayer *)layer1).delegate;
        delegate_ok = v == (NSView *)view1;
        title_ok = [v.window.title isEqualToString:@"MacNeutron VM"];
        content = [v.window.contentView retain];
        size = content.frame.size;
        aspect = v.window.contentAspectRatio;
    });
    CHECK(delegate_ok && title_ok);
    unsigned sw = 0, sh = 0;
    const char *screen = getenv("MN_SCREEN"); /* the Makefile's second run: the guest's screen */
    if (screen && sscanf(screen, "%ux%u", &sw, &sh) == 2 && sw && sh) {
        CHECK(fabs(size.width / size.height - (double)sw / sh) < 0.01);
        CHECK(aspect.width * sh == aspect.height * sw && aspect.width > 0);
    } else {
        CHECK(size.width == 1280 && size.height == 720);
    }

    struct WMTLayerProps props = {.device = (obj_handle_t)device, .contents_scale = 1, .drawable_width = 320,
                                  .drawable_height = 180, .opaque = 1, .framebuffer_only = 0,
                                  .pixel_format = WMTPixelFormatBGRA8Unorm};
    struct unixcall_generic_obj_constptr_noret sp = {layer1, {&props}};
    CHECK(W(70, &sp) == 0);
    struct unixcall_generic_obj_obj_ret nd = {layer1, 0};
    CHECK(W(67, &nd) == 0 && nd.ret);
    if (!nd.ret) return;
    struct unixcall_generic_obj_obj_ret tx = {nd.ret, 0};
    CHECK(W(66, &tx) == 0 && tx.ret);
    id<MTLTexture> tex = (id<MTLTexture>)tx.ret;
    CHECK(tex.width == 320 && tex.height == 180 && tex.pixelFormat == MTLPixelFormatBGRA8Unorm);

    id<MTLCommandQueue> q = [device newCommandQueue];
    id<MTLCommandBuffer> cb = [q commandBuffer];
    MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
    rp.colorAttachments[0].texture = tex;
    rp.colorAttachments[0].loadAction = MTLLoadActionClear;
    rp.colorAttachments[0].storeAction = MTLStoreActionStore;
    rp.colorAttachments[0].clearColor = MTLClearColorMake(0, 0.3, 0, 1);
    [[cb renderCommandEncoderWithDescriptor:rp] endEncoding];
    id<MTLBuffer> buf = [device newBufferWithLength:320 * 180 * 4 options:MTLResourceStorageModeShared];
    id<MTLBlitCommandEncoder> blit = [cb blitCommandEncoder];
    [blit copyFromTexture:tex sourceSlice:0 sourceLevel:0 sourceOrigin:MTLOriginMake(0, 0, 0)
               sourceSize:MTLSizeMake(320, 180, 1) toBuffer:buf destinationOffset:0 destinationBytesPerRow:320 * 4
          destinationBytesPerImage:320 * 180 * 4];
    [blit endEncoding];
    struct unixcall_generic_obj_obj_noret pd = {(obj_handle_t)cb, nd.ret};
    CHECK(W(47, &pd) == 0);
    [cb commit];
    [cb waitUntilCompleted];
    CHECK(cb.status == MTLCommandBufferStatusCompleted);
    const uint8_t *px = buf.contents;
    int bad = 0;
    for (int i = 0; i < 320 * 180; i++) bad += px[i * 4] != 0 || px[i * 4 + 1] != 77 || px[i * 4 + 2] != 0;
    CHECK(bad == 0);
    [buf release];
    [q release];
}

static void two_views(void) {
    if (!view1) {
        CHECK(view1);
        return;
    }
    struct unixcall_create_metal_view_from_hwnd c = {0x5678, (obj_handle_t)device, 0, 0};
    CHECK(W(72, &c) == 0 && c.ret_view && c.ret_layer && c.ret_view != view1 && c.ret_layer != layer1);
    if (!c.ret_view) return;
    NSArray *v = metal_views();
    CHECK(v.count == 2 && v.lastObject == (NSView *)c.ret_view);
    struct unixcall_generic_obj_noret r = {c.ret_view};
    CHECK(W(73, &r) == 0);
    v = metal_views();
    CHECK(v.count == 1 && v.lastObject == (NSView *)view1);
    __block BOOL layer_ok = NO;
    on_main(^{
        layer_ok = ((NSView *)view1).layer == (CALayer *)layer1 && ((CAMetalLayer *)layer1).delegate == (id)view1;
    });
    CHECK(layer_ok);
}

static void release(void) {
    if (!view1) {
        CHECK(view1);
        return;
    }
    struct unixcall_generic_obj_noret r = {view1};
    CHECK(W(73, &r) == 0);
    CHECK(metal_views().count == 0);
}

/* mn_window_hide orders the window out when the guest's last GPU context ends (the game exited), so it does not
 * linger frozen through the power-off tail. MN_WINDOW_HIDE_ON_EXIT=0 keeps it visible (the kill-switch), and a new
 * metal view re-shows it, so a launcher -> game handoff never renders into a hidden window. */
static void hide(void) {
    void (*hide_fn)(void) = dlsym(RTLD_DEFAULT, "mn_window_hide");
    CHECK(hide_fn != NULL); /* winemac.so exports mn_window_hide */
    if (!hide_fn) return;

    const char *prev_raw = getenv("MN_WINDOW_HIDE_ON_EXIT");
    char *prev = prev_raw ? strdup(prev_raw) : NULL;

    // The first view makes the window (the_window) and shows it.
    struct unixcall_create_metal_view_from_hwnd v = {0x6001, (obj_handle_t)device, 0, 0};
    CHECK(W(72, &v) == 0 && v.ret_view && v.ret_layer);

    // The kill-switch off: a hide is a no-op, the window stays visible.
    setenv("MN_WINDOW_HIDE_ON_EXIT", "0", 1);
    hide_fn();
    __block BOOL vis = YES;
    on_main(^{ vis = content.window.isVisible; });
    CHECK(vis);

    // Default (on): a hide orders the window out.
    unsetenv("MN_WINDOW_HIDE_ON_EXIT");
    hide_fn();
    __block BOOL vis_off = YES;
    on_main(^{ vis_off = content.window.isVisible; });
    CHECK(!vis_off);

    // A new view re-shows it (launcher -> game handoff).
    struct unixcall_create_metal_view_from_hwnd v2 = {0x6002, (obj_handle_t)device, 0, 0};
    CHECK(W(72, &v2) == 0 && v2.ret_view && v2.ret_layer);
    __block BOOL vis_re = NO;
    on_main(^{ vis_re = content.window.isVisible; });
    CHECK(vis_re);

    // Leave no views behind.
    struct unixcall_generic_obj_noret r = {v.ret_view};
    CHECK(W(73, &r) == 0);
    struct unixcall_generic_obj_noret r2 = {v2.ret_view};
    CHECK(W(73, &r2) == 0);
    CHECK(metal_views().count == 0);

    if (prev) {
        setenv("MN_WINDOW_HIDE_ON_EXIT", prev, 1);
        free(prev);
    } else {
        unsetenv("MN_WINDOW_HIDE_ON_EXIT");
    }
}

/* The window's input sink (mn_window_set_input_sink): the last events, as macneutron-vm's input.c would get them. */
static uint16_t ev_type[64], ev_code[64];
static int32_t ev_value[64];
static int nev;
static void sink(uint16_t type, uint16_t code, int32_t value) {
    if (nev < 64) ev_type[nev] = type, ev_code[nev] = code, ev_value[nev] = value, nev++;
}
static int saw(uint16_t type, uint16_t code, int32_t value, int any_value) {
    for (int i = 0; i < nev; i++)
        if (ev_type[i] == type && ev_code[i] == code && (any_value || ev_value[i] == value)) return 1;
    return 0;
}

static void capture(void) {
    void (*set_sink)(void (*)(uint16_t, uint16_t, int32_t)) = dlsym(RTLD_DEFAULT, "mn_window_set_input_sink");
    CHECK(set_sink && content);
    if (!set_sink || !content) return;
    set_sink(sink);
    NSView *v = content;
    __block int abs_before = 0, rel_captured = 0, abs_after = 0;
    on_main(^{
        NSWindow *w = v.window;
        NSEvent *(^flags)(NSEventModifierFlags, unsigned short) = ^(NSEventModifierFlags f, unsigned short key) {
            return [NSEvent keyEventWithType:NSEventTypeFlagsChanged location:NSZeroPoint modifierFlags:f timestamp:0
                                windowNumber:w.windowNumber context:nil characters:@"" charactersIgnoringModifiers:@""
                                   isARepeat:NO keyCode:key];
        };
        NSEvent *(^move)(double, double) = ^(double dx, double dy) {
            CGEventRef cg = CGEventCreateMouseEvent(NULL, kCGEventMouseMoved, CGPointMake(100, 100), kCGMouseButtonLeft);
            CGEventSetIntegerValueField(cg, kCGMouseEventDeltaX, (int64_t)dx);
            CGEventSetIntegerValueField(cg, kCGMouseEventDeltaY, (int64_t)dy);
            NSEvent *e = [NSEvent eventWithCGEvent:cg];
            CFRelease(cg);
            return e;
        };
        nev = 0;
        [v mouseMoved:move(3, 4)];
        abs_before = saw(3, 0, 0, 1) && !saw(2, 0, 0, 1);
        [v flagsChanged:flags(NSEventModifierFlagControl | 0x01, 0x3B)];
        [v flagsChanged:flags(NSEventModifierFlagControl | NSEventModifierFlagOption | 0x21, 0x3A)];
        nev = 0;
        [v mouseMoved:move(7, -2)];
        rel_captured = saw(2, 0, 7, 0) && saw(2, 1, -2, 0) && !saw(3, 0, 0, 1);
        [v flagsChanged:flags(NSEventModifierFlagControl | 0x01, 0x3A)];
        [v flagsChanged:flags(0, 0x3B)];
        [v flagsChanged:flags(NSEventModifierFlagControl | 0x01, 0x3B)];
        [v flagsChanged:flags(NSEventModifierFlagControl | NSEventModifierFlagOption | 0x21, 0x3A)];
        [v flagsChanged:flags(NSEventModifierFlagControl | 0x01, 0x3A)];
        [v flagsChanged:flags(0, 0x3B)];
        nev = 0;
        [v mouseMoved:move(1, 1)];
        abs_after = saw(3, 0, 0, 1) && !saw(2, 0, 0, 1);
    });
    CHECK(abs_before);
    CHECK(rel_captured);
    CHECK(abs_after);
    set_sink(NULL);
}

/* mn_window_place sizes the window to the active guest window's resolution/aspect ratio, the metal view fills
 * 100% of content bounds across resizes, and un-captured EV_ABS maps through the virtual monitor placement. */
static void place(void) {
    void (*place_fn)(uint64_t, int32_t, int32_t, uint32_t, uint32_t, uint32_t, uint32_t) =
        dlsym(RTLD_DEFAULT, "mn_window_place");
    void (*set_sink)(void (*)(uint16_t, uint16_t, int32_t)) = dlsym(RTLD_DEFAULT, "mn_window_set_input_sink");
    CHECK(place_fn && set_sink && view1 && content);
    if (!place_fn || !set_sink || !view1 || !content) return;
    place_fn(0x1234, 640, 360, 1280, 720, 2560, 1440);
    set_sink(sink);
    __block NSSize b = NSZeroSize, b2 = NSZeroSize, aspect = NSZeroSize;
    __block NSRect got = NSZeroRect, resized = NSZeroRect;
    __block int32_t cx = -1, cy = -1, bl_x = -1, bl_y = -1;
    on_main(^{ /* after the place, which the main queue runs first */
        NSWindow *w = content.window;
        b = content.bounds.size;
        aspect = w.contentAspectRatio;
        got = [((NSView *)view1) convertRect:((NSView *)view1).bounds toView:content];
        [w setContentSize:NSMakeSize(b.width / 2, b.height / 2)]; /* never past the screen */
        b2 = content.bounds.size;
        resized = [((NSView *)view1) convertRect:((NSView *)view1).bounds toView:content];
        [w setContentSize:b];

        NSEvent *(^move_at)(NSPoint) = ^(NSPoint pt) {
            return [NSEvent mouseEventWithType:NSEventTypeMouseMoved
                                      location:[content convertPoint:pt toView:nil]
                                 modifierFlags:0
                                     timestamp:0
                                  windowNumber:w.windowNumber
                                       context:nil
                                   eventNumber:0
                                    clickCount:0
                                      pressure:0];
        };
        nev = 0;
        [content mouseMoved:move_at(NSMakePoint(b.width / 2.0, b.height / 2.0))];
        for (int i = 0; i < nev; i++) {
            if (ev_type[i] == 3 && ev_code[i] == 0) cx = ev_value[i];
            if (ev_type[i] == 3 && ev_code[i] == 1) cy = ev_value[i];
        }
        nev = 0;
        [content mouseMoved:move_at(NSMakePoint(0.0, 0.0))];
        for (int i = 0; i < nev; i++) {
            if (ev_type[i] == 3 && ev_code[i] == 0) bl_x = ev_value[i];
            if (ev_type[i] == 3 && ev_code[i] == 1) bl_y = ev_value[i];
        }
    });
    set_sink(NULL);
    CHECK(aspect.width * 720 == aspect.height * 1280 && aspect.width > 0);
    CHECK(b.width > 0 && b.height > 0 && fabs(b.width / b.height - 1280.0 / 720.0) < 0.01);
    CHECK(fabs(got.origin.x) < 1 && fabs(got.origin.y) < 1);
    CHECK(fabs(got.size.width - b.width) < 1 && fabs(got.size.height - b.height) < 1);
    CHECK(fabs(resized.origin.x) < 1 && fabs(resized.origin.y) < 1);
    CHECK(fabs(resized.size.width - b2.width) < 1 && fabs(resized.size.height - b2.height) < 1);

    unsigned sw = 2560, sh = 1440;
    const char *screen = getenv("MN_SCREEN");
    unsigned env_w = 0, env_h = 0;
    if (screen && sscanf(screen, "%ux%u", &env_w, &env_h) == 2 && env_w && env_h) {
        sw = env_w;
        sh = env_h;
    }
    double mw = 2560.0, mh = 1440.0;
    double scale = fmin((double)sw / mw, (double)sh / mh);
    double want_cx = ((1280.0 - mw * 0.5) * scale + sw * 0.5) / sw;
    double want_cy = ((720.0 - mh * 0.5) * scale + sh * 0.5) / sh;
    double want_bl_x = ((640.0 - mw * 0.5) * scale + sw * 0.5) / sw;
    double want_bl_y = ((1080.0 - mh * 0.5) * scale + sh * 0.5) / sh;
    CHECK(abs(cx - (int)llround(want_cx * 32767.0)) <= 2);
    CHECK(abs(cy - (int)llround(want_cy * 32767.0)) <= 2);
    CHECK(abs(bl_x - (int)llround(want_bl_x * 32767.0)) <= 2);
    CHECK(abs(bl_y - (int)llround(want_bl_y * 32767.0)) <= 2);
}

static void no_quit(void) {
    __block NSApplicationTerminateReply r = NSTerminateNow;
    on_main(^{
        id<NSApplicationDelegate> d = NSApp.delegate;
        if ([d respondsToSelector:@selector(applicationShouldTerminate:)]) r = [d applicationShouldTerminate:NSApp];
    });
    CHECK(r == NSTerminateCancel);
}

/* C4d-6 slots 158..163: latency activity, attach, sync/poll, presented event, retire (all views removed, 0 leaks). */
static void attach_lifecycle(void) {
    struct unixcall_generic_obj_ret lat = {0};
    CHECK(W(158, &lat) == 0 && lat.ret == 1);

    struct WMTViewAttachDesc desc = {.width = 320, .height = 180};
    struct WMTViewPollOut poll = {0};
    struct unixcall_wmt_attach_metal_view att = {0x2468, (obj_handle_t)device, {&desc}, {&poll}, 0, 0};
    CHECK(W(159, &att) == 0 && att.ret_view && att.ret_layer);
    if (!att.ret_view || !att.ret_layer) return;
    CHECK(poll.backing_scale >= 1 && poll.edr_potential >= 1.0f);
    CHECK(metal_views().count == 1);

    struct WMTViewPollOut poll2 = {0};
    struct unixcall_wmt_view_sync_and_poll sp = {
        att.ret_view, att.ret_layer, {&poll2}, WMTViewSyncFlagForceRefresh, 0,
    };
    CHECK(W(161, &sp) == 0 && poll2.backing_scale >= 1 && poll2.edr_potential >= 1.0f);

    id<MTLSharedEvent> ev = [device newSharedEvent];
    CHECK(ev != nil);
    @autoreleasepool {
        struct unixcall_generic_obj_obj_ret nd = {att.ret_layer, 0};
        CHECK(W(67, &nd) == 0 && nd.ret);
        struct unixcall_mtldrawable_setpresentedevent pe = {
            nd.ret, att.ret_view, (obj_handle_t)ev, 7, WMTPresentedEventFlagPaced, 0,
        };
        CHECK(W(163, &pe) == 0);
        if (nd.ret) {
            id<MTLCommandQueue> q = [device newCommandQueue];
            id<MTLCommandBuffer> cb = [q commandBuffer];
            struct unixcall_generic_obj_obj_noret pd = {(obj_handle_t)cb, nd.ret};
            CHECK(W(47, &pd) == 0);
            [cb commit];
            [cb waitUntilCompleted];
            [q release];
        }
    }
    struct timespec dl;
    clock_gettime(CLOCK_MONOTONIC, &dl);
    dl.tv_sec += 2;
    while (ev.signaledValue < 7) {
        struct timespec now;
        clock_gettime(CLOCK_MONOTONIC, &now);
        if (now.tv_sec > dl.tv_sec || (now.tv_sec == dl.tv_sec && now.tv_nsec >= dl.tv_nsec)) break;
        usleep(1000);
    }
    CHECK(ev.signaledValue >= 7);
    [ev release];

    struct unixcall_generic_obj_uint64_noret ret = {att.ret_view, 0};
    CHECK(W(160, &ret) == 0);
    [(id)att.ret_layer release];
    CHECK(metal_views().count == 0);
}

static void max_drawables(void) {
    const char *prev_raw = getenv("MN_MAX_DRAWABLES");
    char *prev = prev_raw ? strdup(prev_raw) : NULL;
    unsetenv("MN_MAX_DRAWABLES");

    struct unixcall_create_metal_view_from_hwnd def = {0x3333, (obj_handle_t)device, 0, 0};
    CHECK(W(72, &def) == 0 && def.ret_view && def.ret_layer);
    if (def.ret_view && def.ret_layer) {
        __block NSUInteger cnt = 0;
        on_main(^{ cnt = ((CAMetalLayer *)def.ret_layer).maximumDrawableCount; });
        CHECK(cnt == 3);
        struct unixcall_generic_obj_noret r = {def.ret_view};
        CHECK(W(73, &r) == 0);
    }

    setenv("MN_MAX_DRAWABLES", "2", 1);
    struct unixcall_create_metal_view_from_hwnd c2 = {0x3334, (obj_handle_t)device, 0, 0};
    CHECK(W(72, &c2) == 0 && c2.ret_view && c2.ret_layer);
    if (c2.ret_view && c2.ret_layer) {
        __block NSUInteger cnt = 0;
        on_main(^{ cnt = ((CAMetalLayer *)c2.ret_layer).maximumDrawableCount; });
        CHECK(cnt == 2);
        struct unixcall_generic_obj_noret r = {c2.ret_view};
        CHECK(W(73, &r) == 0);
    }

    setenv("MN_MAX_DRAWABLES", "3", 1);
    struct unixcall_create_metal_view_from_hwnd c3 = {0x4444, (obj_handle_t)device, 0, 0};
    CHECK(W(72, &c3) == 0 && c3.ret_view && c3.ret_layer);
    if (c3.ret_view && c3.ret_layer) {
        __block NSUInteger cnt = 0;
        on_main(^{ cnt = ((CAMetalLayer *)c3.ret_layer).maximumDrawableCount; });
        CHECK(cnt == 3);
        struct unixcall_generic_obj_noret r = {c3.ret_view};
        CHECK(W(73, &r) == 0);
    }

    setenv("MN_MAX_DRAWABLES", "99", 1);
    struct unixcall_create_metal_view_from_hwnd cbad = {0x5555, (obj_handle_t)device, 0, 0};
    CHECK(W(72, &cbad) == 0 && cbad.ret_view && cbad.ret_layer);
    if (cbad.ret_view && cbad.ret_layer) {
        __block NSUInteger cnt = 0;
        on_main(^{ cnt = ((CAMetalLayer *)cbad.ret_layer).maximumDrawableCount; });
        CHECK(cnt == 3);
        struct unixcall_generic_obj_noret r = {cbad.ret_view};
        CHECK(W(73, &r) == 0);
    }

    if (prev) {
        setenv("MN_MAX_DRAWABLES", prev, 1);
        free(prev);
    } else {
        unsetenv("MN_MAX_DRAWABLES");
    }
    CHECK(metal_views().count == 0);
}

static void *run(void *arg) {
    (void)arg;
    struct { const char *name; void (*fn)(void); } tests[] = {
        {"view", view},       {"two-views", two_views}, {"place", place},
        {"capture", capture}, {"no-quit", no_quit},     {"release", release},
        {"hide", hide},       {"attach-lifecycle", attach_lifecycle}, {"max-drawables", max_drawables},
    };
    for (size_t i = 0; i < sizeof tests / sizeof *tests; i++) {
        @autoreleasepool {
            int before = failures;
            tests[i].fn();
            printf("%s %s\n", failures == before ? "ok  " : "FAIL", tests[i].name);
        }
    }
    printf("window-test: %s\n", failures ? "FAIL" : "all passed");
    fflush(stdout);
    exit(failures != 0);
}

int main(int argc, char **argv) {
    if (argc != 2 || mn_wm_load(argv[1])) {
        fprintf(stderr, "window-test: FAIL loading winemetal.so\n");
        return 1;
    }
    alarm(120); /* a main-thread deadlock fails the test instead of hanging it */
    device = MTLCreateSystemDefaultDevice();
    [NSApplication sharedApplication];
    dispatch_async(dispatch_get_main_queue(), ^{ /* runs once the main thread runs the application */
        pthread_t t;
        pthread_create(&t, NULL, run, NULL);
    });
    [NSApp run];
    return 1;
}
