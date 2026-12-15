// Proxy objects (see proxy.h): thin C++ COM vtable / Win32 / DXMT-header shell delegating all core stateful
// logic (registry, identity, private data, descriptor spans, dynamic pieces, caches) to mn-d3d-guest/proxy.
#include <algorithm>
#include <atomic>
#include <cstddef>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <cwchar>
#include <mutex>
#include <stddef.h>
#include <stdint.h>
#include <vector>
#include "proxy.h"
#include "formats.h"
#include "d3d12_barrier_legacy.hpp" // DXMT's: enhanced barriers as legacy ones
#include "d3d12_shared_fence.hpp"   // and a fence's shared handles
#ifndef MN_D3D_LOOPBACK
#include "wsi_window.hpp" // DXMT's own Win32 window code, built in (build-guest.sh): the window's changes, made here
#endif

// Wrap C ABI core declarations in `core` so `mn_proxy_out`/`mn_proxy_known` keep their C++ linkage from `proxy.h`.
namespace core {
#include "proxy_core.h"
}

static_assert(sizeof(mn_proxy) == sizeof(core::MnProxy), "mn_proxy ABI size");
static_assert(alignof(mn_proxy) == alignof(core::MnProxy), "mn_proxy ABI align");
static_assert(offsetof(mn_proxy, vtbl) == offsetof(core::MnProxy, vtbl), "mn_proxy vtbl offset");
static_assert(offsetof(mn_proxy, magic) == offsetof(core::MnProxy, magic), "mn_proxy magic offset");
static_assert(offsetof(mn_proxy, iface) == offsetof(core::MnProxy, iface), "mn_proxy iface offset");
static_assert(offsetof(mn_proxy, handle) == offsetof(core::MnProxy, handle), "mn_proxy handle offset");
static_assert(offsetof(mn_proxy, obj) == offsetof(core::MnProxy, obj), "mn_proxy obj offset");
static_assert(sizeof(D3D12_RESOURCE_DESC) == 56, "D3D12_RESOURCE_DESC ABI size");
static_assert(sizeof(D3D12_COMMAND_QUEUE_DESC) == 16, "D3D12_COMMAND_QUEUE_DESC ABI size");
static_assert(sizeof(DXGI_QUERY_VIDEO_MEMORY_INFO) == 32, "DXGI_QUERY_VIDEO_MEMORY_INFO ABI size");
static_assert(sizeof(DXGI_RGBA) == 16, "DXGI_RGBA ABI size");
static_assert(sizeof(D3D12_CPU_DESCRIPTOR_HANDLE) == sizeof(size_t), "D3D12_CPU_DESCRIPTOR_HANDLE ABI size");
static_assert(offsetof(D3D12_CPU_DESCRIPTOR_HANDLE, ptr) == 0, "D3D12_CPU_DESCRIPTOR_HANDLE ptr offset");
static_assert(sizeof(D3D12_GRAPHICS_PIPELINE_STATE_DESC) == (sizeof(void *) == 8 ? 656 : 572),
              "D3D12_GRAPHICS_PIPELINE_STATE_DESC ABI size");
static_assert(sizeof(D3D12_COMPUTE_PIPELINE_STATE_DESC) == (sizeof(void *) == 8 ? 56 : 28),
              "D3D12_COMPUTE_PIPELINE_STATE_DESC ABI size");
static_assert(sizeof(mn_d3d_window) == 48, "mn_d3d_window ABI size");
static_assert(sizeof(mn_d3d_action) == 48, "mn_d3d_action ABI size");

static inline core::MnProxy *as_core(mn_proxy *p) { return reinterpret_cast<core::MnProxy *>(p); }

struct pacing;
static void end_pacing(pacing *p);
static int32_t call_raw(uint32_t id, uint32_t flags, void *params);

extern "C" {
static int32_t cb_iface_count(void) { return MN_D3D_IFACES; }
static int32_t cb_iface_base(int32_t iface) {
    return (iface >= 0 && iface < MN_D3D_IFACES) ? mn_d3d_ifaces[iface].base : -1;
}
static int32_t cb_iface_of_iid(const void *iid) { return iid ? mn_d3d_iface_of(iid) : -1; }
static const char *cb_iface_name(int32_t iface) {
    return (iface >= 0 && iface < MN_D3D_IFACES) ? mn_d3d_ifaces[iface].name : "?";
}
static const void *const *cb_vtable_of(int32_t derived_iface) {
    if (derived_iface < 0 || derived_iface >= MN_D3D_IFACES) return nullptr;
    return mn_d3d_vtables[derived_iface];
}
static int32_t cb_d3d_call(uint32_t id, uint32_t flags, void *params) { return call_raw(id, flags, params); }
static uint32_t cb_com_addref(void *iface_ptr) {
    return iface_ptr ? (uint32_t)((IUnknown *)iface_ptr)->AddRef() : 0u;
}
static uint32_t cb_com_release(void *iface_ptr) {
    return iface_ptr ? (uint32_t)((IUnknown *)iface_ptr)->Release() : 0u;
}
static void cb_end_pacing(void *p) {
    if (p) end_pacing((pacing *)p);
}
static void cb_free_wsi_saved(void *) {}
static uint32_t get_ctx_type_cb(core::MnProxy *ctx) {
    return ctx ? (uint32_t)((ID3D11DeviceContext *)ctx)->GetType() : 0u;
}
}

static std::once_flag proxy_core_once;
static void register_proxy_callbacks() {
    core::MnProxyCallbacks cb = {};
    cb.iface_count = cb_iface_count;
    cb.iface_base = cb_iface_base;
    cb.iface_of_iid = cb_iface_of_iid;
    cb.iface_name = cb_iface_name;
    cb.vtable_of = cb_vtable_of;
    cb.d3d_call = cb_d3d_call;
    cb.com_addref = cb_com_addref;
    cb.com_release = cb_com_release;
    cb.end_pacing = cb_end_pacing;
    cb.free_wsi_saved = cb_free_wsi_saved;
    core::mn_proxy_init_callbacks(&cb);
}
static inline void init_proxy_core() { std::call_once(proxy_core_once, register_proxy_callbacks); }
static struct proxy_core_boot {
    proxy_core_boot() { init_proxy_core(); }
} g_proxy_core_boot;

// An interface's mn_d3d_ifaces index (natively __uuidof is a temporary).
template <class T> static int iface_of() {
    static const GUID iid = __uuidof(T);
    return mn_d3d_iface_of(&iid);
}

void *mn_proxy_out(uint64_t handle, int iface, const IID *riid, const uint64_t ifaces[9]) {
    init_proxy_core();
    return core::mn_proxy_out(handle, iface, riid, ifaces);
}

void *mn_proxy_known(uint64_t handle, int iface) {
    init_proxy_core();
    return core::mn_proxy_known(handle, iface);
}

HRESULT mn_d3d_hr(int32_t status) {
    init_proxy_core();
    return (HRESULT)core::mn_proxy_hr(status);
}

uintptr_t mn_in(const void *object) {
    init_proxy_core();
    if (!object || core::mn_proxy_is_ours(object)) return (uintptr_t)object;
    IUnknown *ours = nullptr;
    const IID &iid = *(const IID *)core::mn_proxy_iid();
    if (FAILED(((IUnknown *)object)->QueryInterface(iid, (void **)&ours)) || !ours) return (uintptr_t)object;
    ours->Release(); // the wrapper holds it
    return (uintptr_t)ours;
}

void mn_d3d_unhandled(uint32_t id, const char *name, int refused) {
    init_proxy_core();
    core::mn_proxy_unhandled(id, name, refused);
}

HRESULT STDMETHODCALLTYPE mn_px_QueryInterface(mn_proxy *This, REFIID riid, void **out) {
    init_proxy_core();
    return (HRESULT)core::mn_proxy_query_interface(as_core(This), &riid, out);
}

ULONG STDMETHODCALLTYPE mn_px_AddRef(mn_proxy *This) {
    init_proxy_core();
    return (ULONG)core::mn_proxy_add_ref(as_core(This));
}

ULONG STDMETHODCALLTYPE mn_px_Release(mn_proxy *This) {
    init_proxy_core();
    return (ULONG)core::mn_proxy_release(as_core(This));
}

// ---- specials ----

static LPVOID STDMETHODCALLTYPE blob_pointer(mn_proxy *This) {
    return const_cast<LPVOID>(core::mn_proxy_blob_pointer(as_core(This)));
}
static SIZE_T STDMETHODCALLTYPE blob_size(mn_proxy *This) { return (SIZE_T)core::mn_proxy_blob_size(as_core(This)); }

// Map (rules.txt's own): the unix side answers our address of the host's memory (in an arena) in the first word.
static HRESULT STDMETHODCALLTYPE map(mn_proxy *This, UINT sub, const D3D12_RANGE *read_range, void **data) {
    mn_d3d_p_ID3D12Resource_Map p = {};
    uint64_t at[2] = {};
    p.self = (uintptr_t)This, p.sub_resource = sub, p.read_range = (uintptr_t)read_range;
    p.data = data ? (uintptr_t)at : 0;
    int32_t s = mn_d3d_call(MN_D3D_ID_ID3D12Resource_Map, &p);
    HRESULT hr = s ? mn_d3d_hr(s) : (HRESULT)(uint32_t)p.ret;
    if (SUCCEEDED(hr) && data && !at[0]) hr = E_FAIL; /* not in an arena of ours: the host said so too */
    if (data) *data = SUCCEEDED(hr) ? (void *)(uintptr_t)at[0] : nullptr;
    return hr;
}

// SetName (a special): SetPrivateData(WKPDID_D3DDebugObjectNameW) of the name, as D3D12's is, in the guest's WCHARs.
static HRESULT STDMETHODCALLTYPE set_name(mn_proxy *This, LPCWSTR name) {
    if constexpr (sizeof(WCHAR) == 2) {
        return (HRESULT)core::mn_proxy_set_name_w(as_core(This), reinterpret_cast<const uint16_t *>(name));
    } else {
        static const GUID debug_name = {0x4cca5fd8, 0x921f, 0x42c8, {0x85, 0x66, 0x70, 0xca, 0xf2, 0xa9, 0xb7, 0x41}};
        UINT size = name ? (UINT)(sizeof(WCHAR) * (wcslen(name) + 1)) : 0;
        return ((ID3D12Object *)This)->SetPrivateData(debug_name, size, name);
    }
}

// Unified root-MnObj PrivateData across all 6 interfaces.
static HRESULT STDMETHODCALLTYPE get_private_data(mn_proxy *This, const GUID *guid, UINT *size, void *data) {
    return (HRESULT)core::mn_proxy_get_private_data(as_core(This), guid, size, data);
}
static HRESULT STDMETHODCALLTYPE set_private_data(mn_proxy *This, const GUID *guid, UINT size, const void *data) {
    return (HRESULT)core::mn_proxy_set_private_data(as_core(This), guid, size, data);
}
static HRESULT STDMETHODCALLTYPE set_private_data_interface(mn_proxy *This, const GUID *guid,
                                                            const IUnknown *unknown) {
    return (HRESULT)core::mn_proxy_set_private_data_interface(as_core(This), guid, unknown);
}

// ---- fences (rules.txt's own, Task 8) ----

static HRESULT STDMETHODCALLTYPE create_fence(mn_proxy *This, UINT64 initial, D3D12_FENCE_FLAGS flags, REFIID riid,
                                              void **fence) {
    mn_d3d_p_ID3D12Device_CreateFence p = {};
    p.self = (uintptr_t)This, p.initial_value = initial, p.flags = (uint32_t)flags, p.riid = (uintptr_t)&riid;
    p.fence = (uintptr_t)fence;
    int32_t s = mn_d3d_call(MN_D3D_ID_ID3D12Device_CreateFence, &p);
    HRESULT hr = s ? mn_d3d_hr(s) : (HRESULT)(uint32_t)p.ret;
    if (!fence) return hr;
    *fence = SUCCEEDED(hr) && p.fence ? mn_proxy_out(p.fence, -1, &riid, p.fence_ifaces) : nullptr;
    if (*fence && p.aux[1]) core::mn_proxy_set_mirror(as_core((mn_proxy *)*fence), (uint64_t *)(uintptr_t)p.aux[1]);
    return hr;
}

static UINT64 STDMETHODCALLTYPE completed_value(mn_proxy *This) {
    uint64_t v = 0;
    if (core::mn_proxy_mirror_load(as_core(This), &v)) return v;
    mn_d3d_p_ID3D12Fence_GetCompletedValue p = {};
    p.self = (uintptr_t)This;
    return mn_d3d_call(MN_D3D_ID_ID3D12Fence_GetCompletedValue, &p) ? 0 : p.ret;
}

// A fence's shared handles (specials): the guest's own, kept by DXMT's table (d3d12_shared_fence.hpp).
static HRESULT STDMETHODCALLTYPE create_shared_handle(mn_proxy *, ID3D12DeviceChild *object, const SECURITY_ATTRIBUTES *,
                                                      DWORD, LPCWSTR name, HANDLE *handle) {
    return dxmt::ShareFence(object, name, handle);
}

static HRESULT STDMETHODCALLTYPE open_shared_handle(mn_proxy *, HANDLE handle, REFIID riid, void **object) {
    return dxmt::OpenSharedFence(handle, riid, object);
}

// A CPU signal: complete at once, here too, before the host hears of it; it sets the value, lower too (M3 Task 5).
static HRESULT STDMETHODCALLTYPE fence_signal(mn_proxy *This, UINT64 value) {
    core::mn_proxy_mirror_store(as_core(This), value);
    mn_d3d_p_ID3D12Fence_Signal p = {};
    p.self = (uintptr_t)This, p.value = value;
    int32_t s = mn_d3d_call(MN_D3D_ID_ID3D12Fence_Signal, &p);
    return s ? mn_d3d_hr(s) : (HRESULT)(uint32_t)p.ret;
}

#ifndef MN_D3D_LOOPBACK
// The thread that sets the events the host posts (op 6): a Wine thread of its own, started with the first event a fence
// is given.
static DWORD WINAPI listener_main(void *) {
    mn_d3d_call(MN_D3D_OP_LISTEN, nullptr);
    return 0;
}
static BOOL CALLBACK start_listener(INIT_ONCE *, void *, void **) {
    if (HANDLE t = CreateThread(nullptr, 0, listener_main, nullptr, 0, nullptr)) CloseHandle(t);
    return TRUE;
}
#endif

// The listener, started once (the loopback's unix side starts its own).
static void listen() {
#ifndef MN_D3D_LOOPBACK
    static INIT_ONCE listening = INIT_ONCE_STATIC_INIT;
    InitOnceExecuteOnce(&listening, start_listener, nullptr, nullptr);
#endif
}

// The host's relay posts the event, which the unix side's listener sets. NULL: we wait here, never the host.
static HRESULT on_event(HANDLE event, HRESULT (*send)(void *, HANDLE), void *ctx) {
    listen();
    HANDLE own = event ? nullptr : CreateEventA(nullptr, FALSE, FALSE, nullptr);
    HANDLE e = event ? event : own;
    if (!e) return E_OUTOFMEMORY;
#ifdef MN_D3D_LOOPBACK
    mn_win32_ref(e);
    HANDLE theirs = e;
#else
    HANDLE theirs = nullptr;
    if (!DuplicateHandle(GetCurrentProcess(), e, GetCurrentProcess(), &theirs, 0, FALSE, DUPLICATE_SAME_ACCESS)) {
        if (own) CloseHandle(own);
        return E_INVALIDARG;
    }
#endif
    HRESULT hr = send(ctx, theirs);
#ifdef MN_D3D_LOOPBACK
    if (FAILED(hr)) mn_win32_unref(theirs);
#else
    if (FAILED(hr)) CloseHandle(theirs);
#endif
    if (own) {
        if (SUCCEEDED(hr)) WaitForSingleObject(own, INFINITE);
        CloseHandle(own);
    }
    return hr;
}

struct on_completion { mn_proxy *fence; UINT64 value; };
static HRESULT send_completion(void *ctx, HANDLE e) {
    auto *c = (on_completion *)ctx;
    mn_d3d_p_ID3D12Fence_SetEventOnCompletion p = {};
    p.self = (uintptr_t)c->fence, p.value = c->value, p.event = (uintptr_t)e;
    int32_t s = mn_d3d_call(MN_D3D_ID_ID3D12Fence_SetEventOnCompletion, &p);
    return s ? mn_d3d_hr(s) : (HRESULT)(uint32_t)p.ret;
}
static HRESULT STDMETHODCALLTYPE set_event(mn_proxy *This, UINT64 value, HANDLE event) {
    uint64_t cur = 0;
    if (core::mn_proxy_mirror_load(as_core(This), &cur) && cur >= value) {
        if (event) SetEvent(event);
        return S_OK;
    }
    on_completion c = {This, value};
    return on_event(event, send_completion, &c);
}

struct on_multiple {
    mn_proxy *device;
    ID3D12Fence *const *fences;
    const UINT64 *values;
    UINT count;
    D3D12_MULTIPLE_FENCE_WAIT_FLAGS flags;
};
static HRESULT send_multiple(void *ctx, HANDLE e) {
    auto *c = (on_multiple *)ctx;
    mn_d3d_p_ID3D12Device1_SetEventOnMultipleFenceCompletion p = {};
    p.self = (uintptr_t)c->device, p.fences = (uintptr_t)c->fences, p.values = (uintptr_t)c->values;
    p.fence_count = c->count, p.flags = (uint32_t)c->flags, p.event = (uintptr_t)e;
    int32_t s = mn_d3d_call(MN_D3D_ID_ID3D12Device1_SetEventOnMultipleFenceCompletion, &p);
    return s ? mn_d3d_hr(s) : (HRESULT)(uint32_t)p.ret;
}
static HRESULT STDMETHODCALLTYPE set_event_multiple(mn_proxy *This, ID3D12Fence *const *fences, const UINT64 *values,
                                                    UINT count, D3D12_MULTIPLE_FENCE_WAIT_FLAGS flags, HANDLE event) {
    on_multiple c = {This, fences, values, count, flags};
    return on_event(event, send_multiple, &c);
}

// D3D11's (M4 Task 6), as D3D12's: the fence's slot, its value read there, its events relayed; Flush1's event too.
static HRESULT STDMETHODCALLTYPE create_fence11(mn_proxy *This, UINT64 initial, D3D11_FENCE_FLAG flags, REFIID riid,
                                                void **fence) {
    mn_d3d_p_ID3D11Device5_CreateFence p = {};
    p.self = (uintptr_t)This, p.initial_value = initial, p.flags = (uint32_t)flags, p.iid = (uintptr_t)&riid;
    p.fence = (uintptr_t)fence;
    int32_t s = mn_d3d_call(MN_D3D_ID_ID3D11Device5_CreateFence, &p);
    HRESULT hr = s ? mn_d3d_hr(s) : (HRESULT)(uint32_t)p.ret;
    if (!fence) return hr;
    *fence = SUCCEEDED(hr) && p.fence ? mn_proxy_out(p.fence, -1, &riid, p.fence_ifaces) : nullptr;
    if (*fence && p.aux[1]) core::mn_proxy_set_mirror(as_core((mn_proxy *)*fence), (uint64_t *)(uintptr_t)p.aux[1]);
    return hr;
}

static UINT64 STDMETHODCALLTYPE completed_value11(mn_proxy *This) {
    uint64_t v = 0;
    if (core::mn_proxy_mirror_load(as_core(This), &v)) return v;
    mn_d3d_p_ID3D11Fence_GetCompletedValue p = {};
    p.self = (uintptr_t)This;
    return mn_d3d_call(MN_D3D_ID_ID3D11Fence_GetCompletedValue, &p) ? 0 : p.ret;
}

static HRESULT send_completion11(void *ctx, HANDLE e) {
    auto *c = (on_completion *)ctx;
    mn_d3d_p_ID3D11Fence_SetEventOnCompletion p = {};
    p.self = (uintptr_t)c->fence, p.value = c->value, p.event = (uintptr_t)e;
    int32_t s = mn_d3d_call(MN_D3D_ID_ID3D11Fence_SetEventOnCompletion, &p);
    return s ? mn_d3d_hr(s) : (HRESULT)(uint32_t)p.ret;
}
static HRESULT STDMETHODCALLTYPE set_event11(mn_proxy *This, UINT64 value, HANDLE event) {
    uint64_t cur = 0;
    if (core::mn_proxy_mirror_load(as_core(This), &cur) && cur >= value) {
        if (event) SetEvent(event);
        return S_OK;
    }
    on_completion c = {This, value};
    return on_event(event, send_completion11, &c);
}

struct on_flush { mn_proxy *context; D3D11_CONTEXT_TYPE type; };
static HRESULT send_flush(void *ctx, HANDLE e) {
    auto *c = (on_flush *)ctx;
    mn_d3d_p_ID3D11DeviceContext3_Flush1 p = {};
    p.self = (uintptr_t)c->context, p.type = (uint32_t)c->type, p.event = (uintptr_t)e;
    int32_t s = mn_d3d_record(c->context, MN_D3D_ID_ID3D11DeviceContext3_Flush1, &p);
    return s ? mn_d3d_hr(s) : S_OK;
}
static void STDMETHODCALLTYPE flush1(mn_proxy *This, D3D11_CONTEXT_TYPE type, HANDLE event) {
    on_flush c = {This, type};
    if (event) on_event(event, send_flush, &c);
    else send_flush(&c, nullptr);
}

// ---- frame pacing (M3 Task 4): in the guest, so no present waits on the host's vCPU for the GPU or a drawable ----

static const UINT kInFlight = 3;

struct pacing {
    ID3D12CommandQueue *queue = nullptr;
    ID3D12Fence *fence = nullptr;
    ID3D11DeviceContext4 *context = nullptr;
    ID3D11Fence *fence11 = nullptr;
    IDXGIDevice1 *dxgi = nullptr;
    std::atomic<uint64_t> presented{0};
    UINT latency = kInFlight;
    HANDLE waitable = nullptr;
    HANDLE thread = nullptr, wake = nullptr;
    std::atomic<bool> waitable_used{false};
    std::atomic<uint64_t> waitable_base{0};
    std::atomic<bool> stop{false};
    std::mutex m;
    std::atomic<uint64_t> *drawables = nullptr;
};

static HANDLE shown_event() {
    static HANDLE e = [] {
        listen();
        HANDLE h = CreateEventA(nullptr, FALSE, FALSE, nullptr);
        uint64_t v = (uintptr_t)h;
        if (h && mn_d3d_call(MN_D3D_OP_SHOWN, &v)) CloseHandle(h), h = nullptr;
        return h;
    }();
    return e;
}

template <class F> static void wait_fence(F *fence, uint64_t v, HANDLE e = nullptr) {
    if (!v || fence->GetCompletedValue() >= v) return;
    static thread_local HANDLE own = CreateEventA(nullptr, FALSE, FALSE, nullptr);
    HANDLE w = e ? e : own;
    if (SUCCEEDED(fence->SetEventOnCompletion(v, w))) WaitForSingleObject(w, INFINITE);
}

static void wait_frame(pacing *p, uint64_t v, HANDLE e = nullptr) {
    if (p->fence) wait_fence(p->fence, v, e);
    else wait_fence(p->fence11, v, e);
}
static void signal(pacing *p, uint64_t v) {
    if (p->queue) p->queue->Signal(p->fence, v);
    else p->context->Signal(p->fence11, v);
}

#ifndef MN_D3D_LOOPBACK
static uint64_t completed(pacing *p) { return p->fence ? p->fence->GetCompletedValue() : p->fence11->GetCompletedValue(); }

static DWORD WINAPI pacer(void *arg) {
    auto *p = (pacing *)arg;
    bool active = false;
    for (uint64_t released = 0; !p->stop;) {
        if (!p->waitable_used.load(std::memory_order_acquire)) {
            WaitForSingleObject(p->wake, INFINITE);
            continue;
        }
        if (!active) {
            released = p->waitable_base.load(std::memory_order_acquire);
            active = true;
        }
        if (released + 1 > p->presented) {
            WaitForSingleObject(p->wake, INFINITE);
            continue;
        }
        if (completed(p) < released + 1) {
            wait_frame(p, released + 1, p->wake);
            continue;
        }
        ReleaseSemaphore(p->waitable, 1, nullptr);
        released++;
    }
    return 0;
}
#endif

static bool d3d11_pacing(pacing *p, IUnknown *device) {
    ID3D11Device5 *d5 = nullptr;
    ID3D11DeviceContext *imm = nullptr;
    if (FAILED(device->QueryInterface(__uuidof(ID3D11Device5), (void **)&d5))) return false;
    d5->GetImmediateContext(&imm);
    if (imm) imm->QueryInterface(__uuidof(ID3D11DeviceContext4), (void **)&p->context), imm->Release();
    d5->CreateFence(0, D3D11_FENCE_FLAG_NONE, __uuidof(ID3D11Fence), (void **)&p->fence11);
    d5->QueryInterface(__uuidof(IDXGIDevice1), (void **)&p->dxgi);
    d5->Release();
    return p->context && p->fence11;
}

static pacing *start_pacing(IUnknown *device, IUnknown *swapchain, UINT flags) {
    ID3D12CommandQueue *queue = nullptr;
    ID3D12Device *dev = nullptr;
    if (!device) return nullptr;
    auto *p = new pacing;
    if (SUCCEEDED(device->QueryInterface(__uuidof(ID3D12CommandQueue), (void **)&queue))) {
        p->queue = queue;
        if (SUCCEEDED(queue->GetDevice(__uuidof(ID3D12Device), (void **)&dev))) {
            dev->CreateFence(0, D3D12_FENCE_FLAG_NONE, __uuidof(ID3D12Fence), (void **)&p->fence);
            dev->Release();
        }
        if (!p->fence) return end_pacing(p), nullptr;
    } else if (!d3d11_pacing(p, device)) {
        return end_pacing(p), nullptr;
    }
    uint64_t at = 0;
    if (!mn_d3d_call(MN_D3D_OP_DRAWABLES, &at)) p->drawables = (std::atomic<uint64_t> *)(uintptr_t)at;
#ifndef MN_D3D_LOOPBACK
    if (flags & DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT) {
        IDXGISwapChain2 *sc2 = nullptr;
        if (SUCCEEDED(swapchain->QueryInterface(__uuidof(IDXGISwapChain2), (void **)&sc2))) {
            sc2->GetMaximumFrameLatency(&p->latency);
            sc2->Release();
        }
        p->waitable = CreateSemaphoreA(nullptr, (LONG)p->latency, DXGI_MAX_SWAP_CHAIN_BUFFERS, nullptr);
        p->wake = CreateEventA(nullptr, FALSE, FALSE, nullptr);
        p->thread = p->waitable && p->wake ? CreateThread(nullptr, 0, pacer, p, 0, nullptr) : nullptr;
    }
#else
    (void)swapchain, (void)flags;
#endif
    return p;
}

static void end_pacing(pacing *p) {
    if (p->thread) {
        p->stop = true;
        SetEvent(p->wake);
        WaitForSingleObject(p->thread, INFINITE);
        CloseHandle(p->thread);
    }
    if (p->wake) CloseHandle(p->wake);
    if (p->waitable) CloseHandle(p->waitable);
    if (p->fence) p->fence->Release();
    if (p->queue) p->queue->Release();
    if (p->fence11) p->fence11->Release();
    if (p->context) p->context->Release();
    if (p->dxgi) p->dxgi->Release();
    delete p;
}

static std::atomic<uint64_t> spent[5], timed;
static void spend(int k, uint64_t since) { spent[k] += core::mn_proxy_now_us() - since; }
static void timed_present() {
    if (++timed % 300) return;
    uint64_t v[5];
    for (int k = 0; k < 5; k++) v[k] = spent[k].exchange(0);
    fprintf(stderr, "mn-d3d: presents: push %.2f, frames %.2f, display %.2f, present %.2f, after %.2f ms a present\n",
            v[0] / 300e3, v[1] / 300e3, v[2] / 300e3, v[3] / 300e3, v[4] / 300e3);
}

static uint64_t max_drawables() {
    static const uint64_t cap = [] {
        const char *v = std::getenv("MN_MAX_DRAWABLES");
        return v && !std::strcmp(v, "2") ? 2u : 3u;
    }();
    return cap;
}

static UINT min_d3d12_pacing_latency() {
    static const UINT floor = [] {
        const char *v = std::getenv("MN_D3D12_MIN_LATENCY");
        if (v && v[0] >= '1' && v[0] <= '8' && !v[1]) return (UINT)(v[0] - '0');
        return 2u;
    }();
    return floor;
}

static void pace_before(pacing *p, UINT flags, bool is_d3d12) {
    core::mn_proxy_note_present(flags);
    if (!p || (flags & DXGI_PRESENT_TEST)) return;
    uint64_t n = p->presented, t = core::mn_proxy_tracing() ? core::mn_proxy_now_us() : 0;
    if (!p->waitable || !p->waitable_used.load(std::memory_order_acquire)) {
        UINT latency = p->dxgi ? core::mn_proxy_get_latency(as_core((mn_proxy *)p->dxgi)) : 0;
        UINT cap = latency ? latency : kInFlight;
        if (is_d3d12) cap = std::max(cap, min_d3d12_pacing_latency());
        wait_frame(p, n + 1 > cap ? n + 1 - cap : 0);
    }
    if (t) spend(1, t), t = core::mn_proxy_now_us();
    HANDLE shown = p->drawables ? shown_event() : nullptr;
    const uint8_t waitable_paced =
        (p && p->waitable && p->waitable_used.load(std::memory_order_acquire)) ? 1 : 0;
    const uint64_t max_unshown =
        core::mn_proxy_max_unshown_drawables(max_drawables() - 1, is_d3d12 ? 1 : 0, waitable_paced);
    for (int i = 0; shown && i < 10; i++) {
        uint64_t d0 = p->drawables[0].load(std::memory_order_acquire);
        uint64_t d1 = p->drawables[1].load(std::memory_order_acquire);
        if (d0 <= d1 + max_unshown) break;
        WaitForSingleObject(shown, 10);
    }
    if (t) spend(2, t);
}

static void pace_after(pacing *p, HRESULT hr, UINT flags) {
    if (!p || FAILED(hr) || (flags & DXGI_PRESENT_TEST)) return;
    if (p->waitable) {
        std::lock_guard<std::mutex> l(p->m);
        signal(p, p->presented + 1);
        p->presented++;
        if (p->waitable_used.load(std::memory_order_relaxed) && p->wake) SetEvent(p->wake);
    } else {
        signal(p, p->presented + 1);
        p->presented++;
    }
}

// ---- the window and displays (wraps, M3 Task 2): native DXMT's window system answers from what the guest pushes ----

#ifndef MN_D3D_LOOPBACK
static mn_d3d_window window_state(HWND hwnd) {
    mn_d3d_window w = {};
    w.hwnd = (uintptr_t)hwnd;
    RECT r;
    if (IsWindow(hwnd)) w.flags |= 4;
    if (GetClientRect(hwnd, &r)) w.width = (uint32_t)(r.right - r.left), w.height = (uint32_t)(r.bottom - r.top);
    if (IsIconic(hwnd)) w.flags |= 1;
    HWND front = GetForegroundWindow();
    DWORD pid = 0;
    if (front == hwnd) w.flags |= 2;
    if (front && GetWindowThreadProcessId(front, &pid) && pid == GetCurrentProcessId()) w.flags |= 8;
    HMONITOR m = MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY);
    w.monitor = (uintptr_t)m;
    MONITORINFO mi = {};
    mi.cbSize = sizeof mi;
    POINT origin = {0, 0};
    if (GetMonitorInfoW(m, &mi) && ClientToScreen(hwnd, &origin)) {
        w.x = origin.x - mi.rcMonitor.left, w.y = origin.y - mi.rcMonitor.top;
        w.monitor_width = (uint32_t)(mi.rcMonitor.right - mi.rcMonitor.left);
        w.monitor_height = (uint32_t)(mi.rcMonitor.bottom - mi.rcMonitor.top);
    }
    return w;
}

static BOOL CALLBACK one_display(HMONITOR m, HDC, LPRECT, LPARAM out) {
    auto *v = (std::vector<uint8_t> *)out;
    MONITORINFOEXW mi = {};
    mi.cbSize = sizeof mi;
    DEVMODEW dm = {};
    dm.dmSize = sizeof dm;
    if (!GetMonitorInfoW(m, &mi) || !EnumDisplaySettingsW(mi.szDevice, ENUM_CURRENT_SETTINGS, &dm)) return TRUE;
    std::vector<mn_d3d_mode> modes = {{dm.dmPelsWidth, dm.dmPelsHeight, dm.dmDisplayFrequency, 1}};
    for (DWORD i = 0; EnumDisplaySettingsW(mi.szDevice, i, &dm); i++)
        if (dm.dmBitsPerPel == 32) modes.push_back({dm.dmPelsWidth, dm.dmPelsHeight, dm.dmDisplayFrequency, 1});
    mn_d3d_display d = {};
    d.monitor = (uintptr_t)m, d.left = mi.rcMonitor.left, d.top = mi.rcMonitor.top, d.right = mi.rcMonitor.right;
    d.bottom = mi.rcMonitor.bottom, d.modes = (uint32_t)modes.size();
    for (int i = 0; i < 31 && mi.szDevice[i]; i++) d.name[i] = (uint16_t)mi.szDevice[i];
    v->insert(v->end(), (uint8_t *)&d, (uint8_t *)(&d + 1));
    v->insert(v->end(), (uint8_t *)modes.data(), (uint8_t *)(modes.data() + modes.size()));
    ++*(uint32_t *)v->data();
    return TRUE;
}

static void push_displays() {
    std::vector<uint8_t> v(8, 0);
    EnumDisplayMonitors(nullptr, nullptr, one_display, (LPARAM)&v);
    core::mn_proxy_push_displays(v.data(), (uint32_t)v.size());
}

static bool push_window(HWND hwnd, mn_proxy *px = nullptr, bool changed = false) {
    if (!hwnd) return false;
    mn_d3d_window w = window_state(hwnd);
    return core::mn_proxy_push_window(as_core(px), reinterpret_cast<const core::mn_d3d_window *>(&w),
                                      changed ? 1 : 0) != 0;
}

static void replay(mn_proxy *px) {
    mn_d3d_action v[32];
    uint32_t count = core::mn_proxy_take_actions(reinterpret_cast<core::mn_d3d_action *>(v), 32);
    if (!count) return;
    core::mn_proxy_invalidate_fullscreen(as_core(px));
    namespace wsi = dxmt::wsi;
    dxmt::wsi::DXMTWindowState saved = {};
    core::mn_proxy_get_wsi_saved(as_core(px), &saved);
    for (uint32_t i = 0; i < count; i++) {
        const mn_d3d_action &x = v[i];
        HWND w = (HWND)(uintptr_t)x.hwnd;
        HMONITOR m = (HMONITOR)(uintptr_t)x.monitor;
        wsi::WsiMode mode = {x.width, x.height, {x.refresh_num, x.refresh_den}, x.bits_per_pixel, x.interlaced != 0};
        switch (x.kind) {
        case MN_D3D_ACTION_SAVE: wsi::saveWindowState(w, &saved); break;
        case MN_D3D_ACTION_SET_MODE: wsi::setWindowMode(m, w, mode); break;
        case MN_D3D_ACTION_ENTER: wsi::enterFullscreenMode(m, w, &saved, x.arg != 0); break;
        case MN_D3D_ACTION_LEAVE: wsi::leaveFullscreenMode(w, &saved, x.arg != 0); break;
        case MN_D3D_ACTION_RESTORE_MODE: wsi::restoreDisplayMode(m); break;
        case MN_D3D_ACTION_RESIZE: wsi::resizeWindow(w, &saved, x.width, x.height); break;
        case MN_D3D_ACTION_UPDATE_FULLSCREEN: wsi::updateFullscreenWindow(m, w, x.arg != 0); break;
        case MN_D3D_ACTION_MINIMIZE: wsi::minimizeWindow(w); break;
        }
    }
    core::mn_proxy_set_wsi_saved(as_core(px), &saved);
    push_displays();
    push_window(static_cast<HWND>(core::mn_proxy_window_of(as_core(px))), px);
}
#else
static void push_displays() {}
static bool push_window(HWND, mn_proxy * = nullptr, bool = false) { return false; }
static void replay(mn_proxy *px) { core::mn_proxy_invalidate_fullscreen(as_core(px)); }
#endif

static const void *px_create_swapchain, *px_create_for_hwnd, *px_resize, *px_resize1, *px_resize_target,
    *px_fullscreen, *px_present, *px_present1, *px_containing_output, *px_enum_outputs, *px_get_buffer,
    *px_current_back_buffer_index, *px_last_present_count, *px_get_fullscreen;
#define PX(fn, p) ((decltype(&fn))(p))

static void bind_window(void **out, HWND hwnd) {
    if (out && *out) core::mn_proxy_bind_window(as_core((mn_proxy *)*out), hwnd);
}

static HRESULT STDMETHODCALLTYPE create_swapchain(mn_proxy *This, IUnknown *device, DXGI_SWAP_CHAIN_DESC *desc,
                                                  IDXGISwapChain **out) {
    device = (IUnknown *)mn_in(device);
    HWND hwnd = desc ? desc->OutputWindow : nullptr;
    push_window(hwnd);
    HRESULT hr = PX(create_swapchain, px_create_swapchain)(This, device, desc, out);
    if (SUCCEEDED(hr)) bind_window((void **)out, hwnd);
    if (SUCCEEDED(hr) && out && *out) {
        auto *so = (mn_proxy *)*out;
        core::mn_proxy_set_buffer_count(as_core(so), desc ? desc->BufferCount : 0);
        core::mn_proxy_set_pace(as_core(so), start_pacing(device, *out, desc ? desc->Flags : 0));
        replay(so);
    }
    return hr;
}

static HRESULT STDMETHODCALLTYPE create_for_hwnd(mn_proxy *This, IUnknown *device, HWND hwnd,
                                                 const DXGI_SWAP_CHAIN_DESC1 *desc,
                                                 const DXGI_SWAP_CHAIN_FULLSCREEN_DESC *fullscreen,
                                                 IDXGIOutput *restrict_to, IDXGISwapChain1 **out) {
    device = (IUnknown *)mn_in(device);
    push_window(hwnd);
    HRESULT hr = PX(create_for_hwnd, px_create_for_hwnd)(This, device, hwnd, desc, fullscreen, restrict_to, out);
    if (SUCCEEDED(hr)) bind_window((void **)out, hwnd);
    if (SUCCEEDED(hr) && out && *out) {
        auto *so = (mn_proxy *)*out;
        core::mn_proxy_set_buffer_count(as_core(so), desc ? desc->BufferCount : 0);
        core::mn_proxy_set_pace(as_core(so), start_pacing(device, *out, desc ? desc->Flags : 0));
        replay(so);
    }
    return hr;
}

static void drain(pacing *p) {
    if (p) wait_frame(p, p->presented);
}

static HRESULT STDMETHODCALLTYPE resize(mn_proxy *This, UINT count, UINT width, UINT height, DXGI_FORMAT format,
                                        UINT flags) {
    drain((pacing *)core::mn_proxy_get_pace(as_core(This)));
    core::mn_proxy_clear_swapchain_buffers(as_core(This));
    push_window((HWND)core::mn_proxy_window_of(as_core(This)), This);
    HRESULT hr = PX(resize, px_resize)(This, count, width, height, format, flags);
    if (SUCCEEDED(hr)) core::mn_proxy_resized(as_core(This), count);
    return hr;
}

static HRESULT STDMETHODCALLTYPE resize1(mn_proxy *This, UINT count, UINT width, UINT height, DXGI_FORMAT format,
                                         UINT flags, const UINT *node_mask, IUnknown *const *queues) {
    drain((pacing *)core::mn_proxy_get_pace(as_core(This)));
    core::mn_proxy_clear_swapchain_buffers(as_core(This));
    push_window((HWND)core::mn_proxy_window_of(as_core(This)), This);
    HRESULT hr = PX(resize1, px_resize1)(This, count, width, height, format, flags, node_mask, queues);
    if (SUCCEEDED(hr)) core::mn_proxy_resized(as_core(This), count);
    return hr;
}

static HRESULT STDMETHODCALLTYPE resize_target(mn_proxy *This, const DXGI_MODE_DESC *mode) {
    core::mn_proxy_invalidate_fullscreen(as_core(This));
    push_displays();
    push_window((HWND)core::mn_proxy_window_of(as_core(This)), This);
    HRESULT hr = PX(resize_target, px_resize_target)(This, mode);
    core::mn_proxy_invalidate_fullscreen(as_core(This));
    replay(This);
    return hr;
}

static HRESULT STDMETHODCALLTYPE fullscreen(mn_proxy *This, BOOL on, IDXGIOutput *target) {
    core::mn_proxy_invalidate_fullscreen(as_core(This));
    push_displays();
    push_window((HWND)core::mn_proxy_window_of(as_core(This)), This);
    HRESULT hr = PX(fullscreen, px_fullscreen)(This, on, target);
    core::mn_proxy_invalidate_fullscreen(as_core(This));
    replay(This);
    return hr;
}

extern "C" HRESULT WINAPI mn_px_D3D11CreateDeviceAndSwapChain(IDXGIAdapter *, D3D_DRIVER_TYPE, HMODULE, UINT,
                                                              const D3D_FEATURE_LEVEL *, UINT, UINT,
                                                              const DXGI_SWAP_CHAIN_DESC *, IDXGISwapChain **,
                                                              ID3D11Device **, D3D_FEATURE_LEVEL *,
                                                              ID3D11DeviceContext **);
extern "C" HRESULT WINAPI D3D11CreateDeviceAndSwapChain(IDXGIAdapter *adapter, D3D_DRIVER_TYPE type, HMODULE swrast,
                                                        UINT flags, const D3D_FEATURE_LEVEL *levels, UINT nlevels,
                                                        UINT sdk, const DXGI_SWAP_CHAIN_DESC *desc,
                                                        IDXGISwapChain **swapchain, ID3D11Device **device,
                                                        D3D_FEATURE_LEVEL *level, ID3D11DeviceContext **context) {
    HWND hwnd = desc ? desc->OutputWindow : nullptr;
    if (swapchain) push_window(hwnd);
    HRESULT hr = mn_px_D3D11CreateDeviceAndSwapChain(adapter, type, swrast, flags, levels, nlevels, sdk, desc, swapchain,
                                                     device, level, context);
    if (SUCCEEDED(hr) && swapchain) bind_window((void **)swapchain, hwnd);
    if (SUCCEEDED(hr) && swapchain && *swapchain) {
        auto *so = (mn_proxy *)*swapchain;
        core::mn_proxy_set_buffer_count(as_core(so), desc ? desc->BufferCount : 0);
        if (device && *device) {
            core::mn_proxy_set_pace(as_core(so), start_pacing(*device, *swapchain, desc ? desc->Flags : 0));
        }
        replay(so);
    }
    return hr;
}

static void STDMETHODCALLTYPE mt_enter(mn_proxy *) {
    init_proxy_core();
    core::mn_proxy_mt_enter();
}
static void STDMETHODCALLTYPE mt_leave(mn_proxy *) {
    init_proxy_core();
    core::mn_proxy_mt_leave();
}

static HANDLE STDMETHODCALLTYPE latency_object(mn_proxy *This) {
    auto *p = (pacing *)core::mn_proxy_get_pace(as_core(This));
    HANDLE h = nullptr;
    if (p && p->waitable) {
        {
            std::lock_guard<std::mutex> l(p->m);
            if (!p->waitable_used.load(std::memory_order_relaxed)) {
                p->waitable_base.store(p->presented.load(std::memory_order_relaxed), std::memory_order_release);
                p->waitable_used.store(true, std::memory_order_release);
                if (p->wake) SetEvent(p->wake);
            }
        }
        DuplicateHandle(GetCurrentProcess(), p->waitable, GetCurrentProcess(), &h, 0, FALSE, DUPLICATE_SAME_ACCESS);
    }
    return h;
}

static const void *px_set_latency;
static HRESULT STDMETHODCALLTYPE set_latency(mn_proxy *This, UINT latency) {
    HRESULT hr = PX(set_latency, px_set_latency)(This, latency);
    auto *p = (pacing *)core::mn_proxy_get_pace(as_core(This));
    if (SUCCEEDED(hr) && p && p->waitable) {
        UINT eff = p->queue ? std::max(latency, min_d3d12_pacing_latency()) : latency;
        std::lock_guard<std::mutex> l(p->m);
        if (eff > p->latency) {
            ReleaseSemaphore(p->waitable, (LONG)(eff - p->latency), nullptr);
            p->latency = eff;
        }
    }
    return hr;
}

static const void *px_device_latency;
static HRESULT STDMETHODCALLTYPE device_latency(mn_proxy *This, UINT latency) {
    HRESULT hr = PX(device_latency, px_device_latency)(This, latency);
    if (SUCCEEDED(hr)) core::mn_proxy_set_latency(as_core(This), latency);
    return hr;
}

// ---- a swapchain's own answers (specials, M3 Task 3) ----

static HRESULT STDMETHODCALLTYPE restrict_to_output(mn_proxy *, IDXGIOutput **out) {
    if (!out) return E_INVALIDARG;
    *out = nullptr;
    return S_OK;
}

static HRESULT STDMETHODCALLTYPE set_background(mn_proxy *This, const DXGI_RGBA *color) {
    return (HRESULT)core::mn_proxy_set_background(as_core(This), color ? &color->r : nullptr);
}

static HRESULT STDMETHODCALLTYPE get_background(mn_proxy *This, DXGI_RGBA *color) {
    return (HRESULT)core::mn_proxy_get_background(as_core(This), color ? &color->r : nullptr);
}

static HRESULT STDMETHODCALLTYPE set_rotation(mn_proxy *, DXGI_MODE_ROTATION rotation) {
    return rotation == DXGI_MODE_ROTATION_IDENTITY ? S_OK : DXGI_ERROR_INVALID_CALL;
}

static HRESULT STDMETHODCALLTYPE get_rotation(mn_proxy *, DXGI_MODE_ROTATION *rotation) {
    if (!rotation) return E_INVALIDARG;
    *rotation = DXGI_MODE_ROTATION_IDENTITY;
    return S_OK;
}

static HRESULT STDMETHODCALLTYPE set_source_size(mn_proxy *This, UINT width, UINT height) {
    DXGI_SWAP_CHAIN_DESC1 d = {};
    if (FAILED(((IDXGISwapChain1 *)This)->GetDesc1(&d))) return E_FAIL;
    return (HRESULT)core::mn_proxy_set_source_size(as_core(This), width, height, d.Width, d.Height);
}

static HRESULT STDMETHODCALLTYPE get_source_size(mn_proxy *This, UINT *width, UINT *height) {
    HRESULT hr = (HRESULT)core::mn_proxy_get_source_size(as_core(This), width, height);
    if (FAILED(hr)) return hr;
    DXGI_SWAP_CHAIN_DESC1 d = {};
    if (!*width && SUCCEEDED(((IDXGISwapChain1 *)This)->GetDesc1(&d))) *width = d.Width, *height = d.Height;
    return S_OK;
}

static bool is_d3d12_swapchain(mn_proxy *This) {
    auto *p = (pacing *)core::mn_proxy_get_pace(as_core(This));
    return p && p->queue != nullptr;
}

static UINT ensure_buffer_count(mn_proxy *This) {
    UINT count = core::mn_proxy_get_buffer_count(as_core(This));
    if (count) return count;
    DXGI_SWAP_CHAIN_DESC d = {};
    if (SUCCEEDED(((IDXGISwapChain *)This)->GetDesc(&d)) && d.BufferCount) {
        core::mn_proxy_set_buffer_count(as_core(This), d.BufferCount);
        return core::mn_proxy_get_buffer_count(as_core(This));
    }
    return 0;
}

static HRESULT STDMETHODCALLTYPE get_buffer(mn_proxy *This, UINT index, REFIID riid, void **out) {
    if (!out) {
        if (is_d3d12_swapchain(This)) {
            UINT n = ensure_buffer_count(This);
            if (!n || index >= n) return PX(get_buffer, px_get_buffer)(This, index, riid, out);
            return E_POINTER;
        }
        return index == 0 ? E_POINTER : PX(get_buffer, px_get_buffer)(This, index, riid, out);
    }
    *out = nullptr;
    if (void *cached = core::mn_proxy_take_cached_buffer(as_core(This), index)) {
        HRESULT hr = mn_px_QueryInterface((mn_proxy *)cached, riid, out);
        ((IUnknown *)cached)->Release();
        return hr;
    }
    HRESULT hr = PX(get_buffer, px_get_buffer)(This, index, riid, out);
    if (SUCCEEDED(hr) && *out) core::mn_proxy_store_cached_buffer(as_core(This), index, *out);
    return hr;
}

static UINT STDMETHODCALLTYPE current_back_buffer_index(mn_proxy *This) {
    uint8_t d3d12 = is_d3d12_swapchain(This) ? 1 : 0;
    if (!d3d12) return 0;
    ensure_buffer_count(This);
    uint32_t idx = 0;
    if (core::mn_proxy_current_back_buffer_index(as_core(This), d3d12, &idx)) return idx;
    return PX(current_back_buffer_index, px_current_back_buffer_index)(This);
}

static HRESULT STDMETHODCALLTYPE last_present_count(mn_proxy *This, UINT *count) {
    return (HRESULT)core::mn_proxy_last_present_count(as_core(This), count);
}

static HRESULT STDMETHODCALLTYPE get_fullscreen_state(mn_proxy *This, BOOL *fullscreen, IDXGIOutput **target) {
    if (core::mn_proxy_get_cached_fullscreen(as_core(This))) {
        if (fullscreen) *fullscreen = FALSE;
        if (target) *target = nullptr;
        return S_OK;
    }
    BOOL fs = FALSE;
    IDXGIOutput *out = nullptr;
    HRESULT hr = PX(get_fullscreen_state, px_get_fullscreen)(This, &fs, target ? &out : nullptr);
    if (SUCCEEDED(hr)) {
        if (fullscreen) *fullscreen = fs;
        if (target) *target = out;
        core::mn_proxy_update_fullscreen_cache(as_core(This), fs ? 1 : 0);
    }
    return hr;
}

static HRESULT STDMETHODCALLTYPE present(mn_proxy *This, UINT sync, UINT flags) {
    uint64_t t = core::mn_proxy_tracing() ? core::mn_proxy_now_us() : 0;
    bool minimised = push_window((HWND)core::mn_proxy_window_of(as_core(This)), This, true);
    if (t) spend(0, t);
    auto *pace = (pacing *)core::mn_proxy_get_pace(as_core(This));
    const bool d3d12 = is_d3d12_swapchain(This);
    pace_before(pace, flags, d3d12);
    if (t) t = core::mn_proxy_now_us();
    const uint8_t had_unshown =
        (pace && pace->drawables &&
         pace->drawables[0].load(std::memory_order_acquire) > pace->drawables[1].load(std::memory_order_acquire))
            ? 1
            : 0;
    const uint64_t t_host = core::mn_proxy_now_us();
    HRESULT hr = PX(present, px_present)(This, sync, flags);
    const uint64_t host_us = core::mn_proxy_now_us() - t_host;
    const uint8_t waitable_paced =
        (pace && pace->waitable && pace->waitable_used.load(std::memory_order_acquire)) ? 1 : 0;
    core::mn_proxy_record_present_latency(host_us, had_unshown, d3d12 ? 1 : 0, waitable_paced, minimised ? 1 : 0,
                                          flags);
    if (t) spend(3, t), t = core::mn_proxy_now_us();
    core::mn_proxy_swapchain_presented(as_core(This), (int32_t)hr, flags, d3d12 ? 1 : 0);
    pace_after(pace, hr, flags);
    if (t) spend(4, t), timed_present();
    if (minimised && !(flags & DXGI_PRESENT_TEST)) Sleep(16);
    return hr;
}

static HRESULT STDMETHODCALLTYPE present1(mn_proxy *This, UINT sync, UINT flags, const DXGI_PRESENT_PARAMETERS *p) {
    uint64_t t = core::mn_proxy_tracing() ? core::mn_proxy_now_us() : 0;
    bool minimised = push_window((HWND)core::mn_proxy_window_of(as_core(This)), This, true);
    if (t) spend(0, t);
    auto *pace = (pacing *)core::mn_proxy_get_pace(as_core(This));
    const bool d3d12 = is_d3d12_swapchain(This);
    pace_before(pace, flags, d3d12);
    if (t) t = core::mn_proxy_now_us();
    const uint8_t had_unshown =
        (pace && pace->drawables &&
         pace->drawables[0].load(std::memory_order_acquire) > pace->drawables[1].load(std::memory_order_acquire))
            ? 1
            : 0;
    const uint64_t t_host = core::mn_proxy_now_us();
    HRESULT hr = PX(present1, px_present1)(This, sync, flags, p);
    const uint64_t host_us = core::mn_proxy_now_us() - t_host;
    const uint8_t waitable_paced =
        (pace && pace->waitable && pace->waitable_used.load(std::memory_order_acquire)) ? 1 : 0;
    core::mn_proxy_record_present_latency(host_us, had_unshown, d3d12 ? 1 : 0, waitable_paced, minimised ? 1 : 0,
                                          flags);
    if (t) spend(3, t), t = core::mn_proxy_now_us();
    core::mn_proxy_swapchain_presented(as_core(This), (int32_t)hr, flags, d3d12 ? 1 : 0);
    pace_after(pace, hr, flags);
    if (t) spend(4, t), timed_present();
    if (minimised && !(flags & DXGI_PRESENT_TEST)) Sleep(16);
    return hr;
}

static HRESULT STDMETHODCALLTYPE containing_output(mn_proxy *This, IDXGIOutput **out) {
    push_displays();
    push_window((HWND)core::mn_proxy_window_of(as_core(This)), This);
    return PX(containing_output, px_containing_output)(This, out);
}

static HRESULT STDMETHODCALLTYPE enum_outputs(mn_proxy *This, UINT index, IDXGIOutput **out) {
    push_displays();
    return PX(enum_outputs, px_enum_outputs)(This, index, out);
}

// ---- pipeline state streams (specials, Task 10) ----

static HRESULT STDMETHODCALLTYPE create_pipeline_state(mn_proxy *This, const D3D12_PIPELINE_STATE_STREAM_DESC *desc,
                                                       REFIID riid, void **pipeline) {
    if (pipeline) *pipeline = nullptr;
    D3D12_GRAPHICS_PIPELINE_STATE_DESC g;
    D3D12_COMPUTE_PIPELINE_STATE_DESC c;
    uint8_t compute = 0;
    HRESULT hr = (HRESULT)core::mn_proxy_read_stream(desc, &g, &c, &compute);
    if (FAILED(hr)) return hr;
    auto *device = (ID3D12Device2 *)This;
    return compute ? device->CreateComputePipelineState(&c, riid, pipeline)
                   : device->CreateGraphicsPipelineState(&g, riid, pipeline);
}

static HRESULT STDMETHODCALLTYPE load_pipeline(mn_proxy *This, LPCWSTR name,
                                               const D3D12_PIPELINE_STATE_STREAM_DESC *desc, REFIID riid,
                                               void **pipeline) {
    if (pipeline) *pipeline = nullptr;
    D3D12_GRAPHICS_PIPELINE_STATE_DESC g;
    D3D12_COMPUTE_PIPELINE_STATE_DESC c;
    uint8_t compute = 0;
    HRESULT hr = (HRESULT)core::mn_proxy_read_stream(desc, &g, &c, &compute);
    if (FAILED(hr)) return hr;
    auto *library = (ID3D12PipelineLibrary1 *)This;
    return compute ? library->LoadComputePipeline(name, &c, riid, pipeline)
                   : library->LoadGraphicsPipeline(name, &g, riid, pipeline);
}

// ---- CheckFeatureSupport (own, Task 10) ----

static HRESULT STDMETHODCALLTYPE check_feature(mn_proxy *This, D3D12_FEATURE feature, void *data, UINT size) {
    return (HRESULT)core::mn_proxy_check_feature(as_core(This), MN_D3D_ID_ID3D12Device_CheckFeatureSupport,
                                                 (uint32_t)feature, data, size);
}

// ---- D3D11's and D3D10's data and maps (own, M4 Task 4) ----

template <class Res, class T, class Desc> static bool describe(Res *res, mn_res &r) {
    T *t = nullptr;
    if (FAILED(res->QueryInterface(__uuidof(T), (void **)&t))) return false;
    Desc d = {};
    t->GetDesc(&d);
    t->Release();
    r = described(d);
    return true;
}

static mn_res resource_of(IUnknown *resource) {
    mn_res r;
    if (core::mn_proxy_get_res(as_core((mn_proxy *)resource), reinterpret_cast<core::mn_res *>(&r))) return r;
    ID3D11Resource *r11 = nullptr;
    ID3D10Resource *r10 = nullptr;
    if (SUCCEEDED(resource->QueryInterface(__uuidof(ID3D11Resource), (void **)&r11))) {
        describe<ID3D11Resource, ID3D11Buffer, D3D11_BUFFER_DESC>(r11, r) ||
            describe<ID3D11Resource, ID3D11Texture1D, D3D11_TEXTURE1D_DESC>(r11, r) ||
            describe<ID3D11Resource, ID3D11Texture2D, D3D11_TEXTURE2D_DESC>(r11, r) ||
            describe<ID3D11Resource, ID3D11Texture3D, D3D11_TEXTURE3D_DESC>(r11, r);
        r11->Release();
    } else if (SUCCEEDED(resource->QueryInterface(__uuidof(ID3D10Resource), (void **)&r10))) {
        describe<ID3D10Resource, ID3D10Buffer, D3D10_BUFFER_DESC>(r10, r) ||
            describe<ID3D10Resource, ID3D10Texture1D, D3D10_TEXTURE1D_DESC>(r10, r) ||
            describe<ID3D10Resource, ID3D10Texture2D, D3D10_TEXTURE2D_DESC>(r10, r) ||
            describe<ID3D10Resource, ID3D10Texture3D, D3D10_TEXTURE3D_DESC>(r10, r);
        r10->Release();
    }
    core::mn_proxy_set_res(as_core((mn_proxy *)resource), reinterpret_cast<const core::mn_res *>(&r), 0);
    return r;
}

static bool would_wait(UINT type, UINT flags) {
    return !(flags & D3D11_MAP_FLAG_DO_NOT_WAIT) && type >= D3D11_MAP_READ && type <= D3D11_MAP_READ_WRITE;
}

static void wait_idle(mn_proxy *context) {
    void *fence_void = nullptr;
    uint64_t v = 0;
    if (!core::mn_proxy_take_idle_fence(as_core(context), &fence_void, &v)) return Sleep(1);
    auto *fence = (ID3D11Fence *)fence_void;
    if (!fence) {
        ID3D11Device *dev = nullptr;
        ID3D11Device5 *d5 = nullptr;
        ((ID3D11DeviceContext *)context)->GetDevice(&dev);
        if (dev && SUCCEEDED(dev->QueryInterface(__uuidof(ID3D11Device5), (void **)&d5))) {
            d5->CreateFence(0, D3D11_FENCE_FLAG_NONE, __uuidof(ID3D11Fence), (void **)&fence);
            d5->Release();
        }
        if (dev) dev->Release();
        if (!fence) return Sleep(1);
        auto *winner = (ID3D11Fence *)core::mn_proxy_install_idle_fence(as_core(context), fence);
        if (winner != fence) fence->Release(), fence = winner;
    }
    auto *ctx4 = (ID3D11DeviceContext4 *)core::mn_proxy_proxy_for_iface_name(as_core(context), "ID3D11DeviceContext4");
    if (!ctx4) return Sleep(1);
    ctx4->Signal(fence, v);
    wait_fence(fence, v);
}

static ID3D11DeviceContext *context_of(IUnknown *resource10) {
    ID3D10DeviceChild *child = nullptr;
    ID3D10Device *d10 = nullptr;
    ID3D11Device *d11 = nullptr;
    ID3D11DeviceContext *ctx = nullptr;
    if (SUCCEEDED(resource10->QueryInterface(__uuidof(ID3D10DeviceChild), (void **)&child))) {
        child->GetDevice(&d10);
        child->Release();
    }
    if (d10 && SUCCEEDED(d10->QueryInterface(__uuidof(ID3D11Device), (void **)&d11))) d11->GetImmediateContext(&ctx);
    if (d11) d11->Release();
    if (d10) d10->Release();
    return ctx;
}
static const int kMapTries = 64;

template <class Data> constexpr UINT kSharedMisc =
    D3D11_RESOURCE_MISC_SHARED | D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX | D3D11_RESOURCE_MISC_SHARED_NTHANDLE;
template <> constexpr UINT kSharedMisc<D3D10_SUBRESOURCE_DATA> =
    D3D10_RESOURCE_MISC_SHARED | D3D10_RESOURCE_MISC_SHARED_KEYEDMUTEX;

#define MN_CREATE(fn, NAME, Desc, Data, T, DESC, INIT, OUT)                                                            \
    static HRESULT STDMETHODCALLTYPE fn(mn_proxy *This, const Desc *desc, const Data *init, T **out) {                \
        mn_res r = desc ? described(*desc) : mn_res{};                                                                 \
        if (desc && init && !mn_described_ok(r)) {                                                                     \
            if (out) *out = nullptr;                                                                                   \
            return E_INVALIDARG;                                                                                       \
        }                                                                                                              \
        uint8_t *flat_ptr = nullptr;                                                                                   \
        size_t flat_len = 0;                                                                                           \
        if (desc && init &&                                                                                            \
            !core::mn_proxy_pack_subresources(reinterpret_cast<const core::mn_res *>(&r), init, &flat_ptr,             \
                                              &flat_len)) {                                                            \
            if (out) *out = nullptr;                                                                                   \
            return E_OUTOFMEMORY;                                                                                      \
        }                                                                                                              \
        Desc unshared = desc ? *desc : Desc{};                                                                         \
        unshared.MiscFlags &= ~kSharedMisc<Data>;                                                                      \
        mn_d3d_p_##NAME p = {};                                                                                        \
        p.self = (uintptr_t)This, p.DESC = desc ? (uintptr_t)&unshared : 0, p.OUT = (uintptr_t)out;                   \
        p.INIT = (uintptr_t)flat_ptr, p.aux[0] = flat_len;                                                             \
        int32_t s = mn_d3d_call(MN_D3D_ID_##NAME, &p);                                                                 \
        if (flat_ptr) core::mn_proxy_free_bytes(flat_ptr, flat_len);                                                   \
        HRESULT hr = s ? mn_d3d_hr(s) : (HRESULT)(uint32_t)p.ret;                                                      \
        if (out) {                                                                                                     \
            *out = SUCCEEDED(hr) && p.OUT                                                                              \
                       ? (T *)mn_proxy_out(p.OUT, iface_of<T>(), nullptr, p.OUT##_ifaces)                              \
                       : nullptr;                                                                                      \
            if (*out) {                                                                                                \
                core::mn_proxy_set_res(as_core((mn_proxy *)*out), reinterpret_cast<const core::mn_res *>(&r),          \
                                       p.aux[1]);                                                                      \
            }                                                                                                          \
        }                                                                                                              \
        return hr;                                                                                                     \
    }
MN_CREATE(create_buffer11, ID3D11Device_CreateBuffer, D3D11_BUFFER_DESC, D3D11_SUBRESOURCE_DATA, ID3D11Buffer, pDesc,
          pInitialData, ppBuffer)
MN_CREATE(create_tex1d11, ID3D11Device_CreateTexture1D, D3D11_TEXTURE1D_DESC, D3D11_SUBRESOURCE_DATA, ID3D11Texture1D,
          pDesc, pInitialData, ppTexture1D)
MN_CREATE(create_tex2d11, ID3D11Device_CreateTexture2D, D3D11_TEXTURE2D_DESC, D3D11_SUBRESOURCE_DATA, ID3D11Texture2D,
          pDesc, pInitialData, ppTexture2D)
MN_CREATE(create_tex3d11, ID3D11Device_CreateTexture3D, D3D11_TEXTURE3D_DESC, D3D11_SUBRESOURCE_DATA, ID3D11Texture3D,
          pDesc, pInitialData, ppTexture3D)
MN_CREATE(create_tex2d1_11, ID3D11Device3_CreateTexture2D1, D3D11_TEXTURE2D_DESC1, D3D11_SUBRESOURCE_DATA,
          ID3D11Texture2D1, desc, initial_data, texture)
MN_CREATE(create_tex3d1_11, ID3D11Device3_CreateTexture3D1, D3D11_TEXTURE3D_DESC1, D3D11_SUBRESOURCE_DATA,
          ID3D11Texture3D1, desc, initial_data, texture)
MN_CREATE(create_buffer10, ID3D10Device_CreateBuffer, D3D10_BUFFER_DESC, D3D10_SUBRESOURCE_DATA, ID3D10Buffer, pDesc,
          pInitialData, ppBuffer)
MN_CREATE(create_tex1d10, ID3D10Device_CreateTexture1D, D3D10_TEXTURE1D_DESC, D3D10_SUBRESOURCE_DATA, ID3D10Texture1D,
          pDesc, pInitialData, ppTexture1D)
MN_CREATE(create_tex2d10, ID3D10Device_CreateTexture2D, D3D10_TEXTURE2D_DESC, D3D10_SUBRESOURCE_DATA, ID3D10Texture2D,
          pDesc, pInitialData, ppTexture2D)
MN_CREATE(create_tex3d10, ID3D10Device_CreateTexture3D, D3D10_TEXTURE3D_DESC, D3D10_SUBRESOURCE_DATA, ID3D10Texture3D,
          pDesc, pInitialData, ppTexture3D)

#define MN_COMMA ,
#define MN_UPDATE(fn, NAME, Res, Box, EXTRA, SET)                                                                       \
    static void STDMETHODCALLTYPE fn(mn_proxy *This, Res *dst, UINT sub, const Box *box, const void *data, UINT pitch, \
                                     UINT slice EXTRA) {                                                               \
        mn_d3d_p_##NAME p = {};                                                                                        \
        p.self = (uintptr_t)This, p.pDstResource = (uintptr_t)dst, p.DstSubresource = sub, p.pDstBox = (uintptr_t)box; \
        p.pSrcData = (uintptr_t)data, p.SrcRowPitch = pitch, p.SrcDepthPitch = slice;                                 \
        SET;                                                                                                           \
        p.aux[0] = data && dst ? mn_subresource_bytes(resource_of(dst), sub, (const D3D11_BOX *)box, pitch, slice) : 0; \
        mn_d3d_record(This, MN_D3D_ID_##NAME, &p);                                                                     \
    }
MN_UPDATE(update11, ID3D11DeviceContext_UpdateSubresource, ID3D11Resource, D3D11_BOX, , (void)0)
MN_UPDATE(update1_11, ID3D11DeviceContext1_UpdateSubresource1, ID3D11Resource, D3D11_BOX, MN_COMMA UINT flags,
          p.CopyFlags = flags)
MN_UPDATE(update10, ID3D10Device_UpdateSubresource, ID3D10Resource, D3D10_BOX, , (void)0)

static HRESULT STDMETHODCALLTYPE map11(mn_proxy *This, ID3D11Resource *res, UINT sub, D3D11_MAP type, UINT flags,
                                       D3D11_MAPPED_SUBRESOURCE *mapped) {
    int32_t answered = E_FAIL;
    if (core::mn_proxy_piece_map(as_core(This), as_core((mn_proxy *)res), sub, (uint32_t)type, mapped, &answered,
                                 MN_D3D_ID_IMTLD3D11ContextExt2_GetPieces, MN_D3D_ID_ID3D11DeviceContext_Map,
                                 get_ctx_type_cb)) {
        return (HRESULT)answered;
    }
    core::mn_proxy_map11_fallback_note(as_core(This), as_core((mn_proxy *)res), (uint32_t)type);
    mn_d3d_p_ID3D11DeviceContext_Map p = {};
    D3D11_MAPPED_SUBRESOURCE m = {};
    const bool wait = would_wait(type, flags);
    const uint64_t alloc = core::mn_proxy_alloc_of(as_core((mn_proxy *)res));
    HRESULT hr;
    for (int tries = 0;; tries++) {
        p = {};
        p.self = (uintptr_t)This, p.pResource = (uintptr_t)res, p.Subresource = sub, p.MapType = (uint32_t)type;
        p.MapFlags = wait && tries < kMapTries ? flags | D3D11_MAP_FLAG_DO_NOT_WAIT : flags;
        p.pMappedResource = mapped ? (uintptr_t)&m : 0, p.aux[0] = alloc;
        int32_t s = mn_d3d_record(This, MN_D3D_ID_ID3D11DeviceContext_Map, &p);
        hr = s ? mn_d3d_hr(s) : (HRESULT)(uint32_t)p.ret;
        if (!wait || tries == kMapTries || hr != DXGI_ERROR_WAS_STILL_DRAWING) break;
        wait_idle(This);
    }
    if (SUCCEEDED(hr) && mapped && !p.aux[0]) hr = E_FAIL;
    if (mapped) *mapped = SUCCEEDED(hr) ? D3D11_MAPPED_SUBRESOURCE{(void *)(uintptr_t)p.aux[0], m.RowPitch, m.DepthPitch}
                                        : D3D11_MAPPED_SUBRESOURCE{};
    return hr;
}

static const void *px_unmap11;
static void STDMETHODCALLTYPE unmap11(mn_proxy *This, ID3D11Resource *res, UINT sub) {
    if (core::mn_proxy_unmap11(as_core(This), as_core((mn_proxy *)res), sub,
                               MN_D3D_ID_IMTLD3D11ContextExt2_UsePiece, get_ctx_type_cb)) {
        return;
    }
    PX(unmap11, px_unmap11)(This, res, sub);
}

static const void *px_finish, *px_execute;
static HRESULT STDMETHODCALLTYPE finish_list(mn_proxy *This, BOOL restore, ID3D11CommandList **list) {
    HRESULT hr = PX(finish_list, px_finish)(This, restore, list);
    core::mn_proxy_finish_list_commit(as_core(This), list ? as_core((mn_proxy *)*list) : nullptr,
                                      SUCCEEDED(hr) ? 1 : 0);
    return hr;
}
static void STDMETHODCALLTYPE execute_list(mn_proxy *This, ID3D11CommandList *list, BOOL restore) {
    core::mn_proxy_execute_list_invalidate(as_core((mn_proxy *)list));
    PX(execute_list, px_execute)(This, list, restore);
}

// ---- answers kept in the guest (M5 revisited, 2026-10-18) ----

static const void *px_removed_reason;
static HRESULT STDMETHODCALLTYPE removed_reason(mn_proxy *This) {
    return core::mn_proxy_is_device_removed() ? PX(removed_reason, px_removed_reason)(This) : S_OK;
}

static const void *px_frequency;
static HRESULT STDMETHODCALLTYPE frequency(mn_proxy *This, UINT64 *out) {
    uint64_t cached = 0;
    if (out && core::mn_proxy_frequency_get(as_core(This), &cached)) return *out = cached, S_OK;
    HRESULT hr = PX(frequency, px_frequency)(This, out);
    if (SUCCEEDED(hr) && out) core::mn_proxy_frequency_set(as_core(This), *out);
    return hr;
}

static const void *px_resource_desc;
static D3D12_RESOURCE_DESC *STDMETHODCALLTYPE resource_desc(mn_proxy *This, D3D12_RESOURCE_DESC *ret) {
    if (ret && core::mn_proxy_resource_desc_get(as_core(This), ret)) return ret;
    PX(resource_desc, px_resource_desc)(This, ret);
    if (ret) core::mn_proxy_resource_desc_set(as_core(This), ret);
    return ret;
}

static const void *px_queue_desc;
static D3D12_COMMAND_QUEUE_DESC *STDMETHODCALLTYPE queue_desc(mn_proxy *This, D3D12_COMMAND_QUEUE_DESC *ret) {
    if (ret && core::mn_proxy_queue_desc_get(as_core(This), ret)) return ret;
    PX(queue_desc, px_queue_desc)(This, ret);
    if (ret) core::mn_proxy_queue_desc_set(as_core(This), ret);
    return ret;
}

static const void *px_execute_command_lists;
static void STDMETHODCALLTYPE execute_command_lists(mn_proxy *This, UINT count,
                                                    ID3D12CommandList *const *lists) {
    if (count) core::mn_proxy_note_queue_execute();
    PX(execute_command_lists, px_execute_command_lists)(This, count, lists);
}

static const void *px_video_memory;
static HRESULT STDMETHODCALLTYPE video_memory(mn_proxy *This, UINT node, DXGI_MEMORY_SEGMENT_GROUP group,
                                              DXGI_QUERY_VIDEO_MEMORY_INFO *out) {
    uint64_t now = 0;
    if (core::mn_proxy_video_memory_get(as_core(This), node, (uint32_t)group, out, &now)) return S_OK;
    HRESULT hr = PX(video_memory, px_video_memory)(This, node, group, out);
    if (now && SUCCEEDED(hr)) core::mn_proxy_video_memory_set(as_core(This), (uint32_t)group, out, now);
    return hr;
}

static const void *px_reservation;
static HRESULT STDMETHODCALLTYPE reservation(mn_proxy *This, UINT node, DXGI_MEMORY_SEGMENT_GROUP group, UINT64 bytes) {
    core::mn_proxy_video_memory_invalidate(as_core(This));
    return PX(reservation, px_reservation)(This, node, group, bytes);
}

// ---- descriptor writes (the frame rate, 2026-10-18) ----

static const void *px_heap_start;
static D3D12_CPU_DESCRIPTOR_HANDLE *STDMETHODCALLTYPE heap_start(mn_proxy *This, D3D12_CPU_DESCRIPTOR_HANDLE *ret) {
    size_t cached = 0;
    if (ret && core::mn_proxy_heap_start_cached(as_core(This), &cached)) {
        ret->ptr = cached;
        return ret;
    }
    PX(heap_start, px_heap_start)(This, ret);
    D3D12_DESCRIPTOR_HEAP_DESC d = ((ID3D12DescriptorHeap *)This)->GetDesc();
    uint32_t inc = 0;
    if (d.Type < 4) {
        inc = core::mn_proxy_descriptor_inc((uint32_t)d.Type);
        if (!inc) {
            ID3D12Device *dev = nullptr;
            if (SUCCEEDED(((ID3D12DescriptorHeap *)This)->GetDevice(__uuidof(ID3D12Device), (void **)&dev))) {
                inc = dev->GetDescriptorHandleIncrementSize(d.Type);
                core::mn_proxy_set_descriptor_inc((uint32_t)d.Type, inc);
                dev->Release();
            }
        }
    }
    core::mn_proxy_heap_start_record(as_core(This), ret ? (uint64_t)ret->ptr : 0, (uint32_t)d.Type,
                                     d.NumDescriptors, (uint32_t)d.Flags, inc);
    return ret;
}

#define MN_VIEW(fn, NAME, ARGS, FILL, TYPE)                                                                            \
    static void STDMETHODCALLTYPE fn(mn_proxy *This ARGS, D3D12_CPU_DESCRIPTOR_HANDLE descriptor) {                    \
        mn_d3d_p_##NAME p = {};                                                                                        \
        p.self = (uintptr_t)This;                                                                                      \
        FILL;                                                                                                          \
        const uint64_t ptr = descriptor.ptr;                                                                           \
        std::memcpy(p.descriptor, &ptr, sizeof p.descriptor);                                                          \
        core::mn_proxy_call_descriptor_write(MN_D3D_ID_##NAME, (uint64_t)descriptor.ptr, (uint32_t)TYPE, &p);          \
    }
MN_VIEW(create_cbv, ID3D12Device_CreateConstantBufferView, MN_COMMA const D3D12_CONSTANT_BUFFER_VIEW_DESC *desc,
        p.desc = (uintptr_t)desc, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
MN_VIEW(create_srv, ID3D12Device_CreateShaderResourceView,
        MN_COMMA ID3D12Resource *res MN_COMMA const D3D12_SHADER_RESOURCE_VIEW_DESC *desc,
        (p.resource = (uintptr_t)res, p.desc = (uintptr_t)desc), D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
MN_VIEW(create_uav, ID3D12Device_CreateUnorderedAccessView,
        MN_COMMA ID3D12Resource *res MN_COMMA ID3D12Resource *counter MN_COMMA const D3D12_UNORDERED_ACCESS_VIEW_DESC *desc,
        (p.resource = (uintptr_t)res, p.counter_resource = (uintptr_t)counter, p.desc = (uintptr_t)desc),
        D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
MN_VIEW(create_sampler, ID3D12Device_CreateSampler, MN_COMMA const D3D12_SAMPLER_DESC *desc, p.desc = (uintptr_t)desc,
        D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER)

static void STDMETHODCALLTYPE copy_descriptors(mn_proxy *This, UINT ndst, const D3D12_CPU_DESCRIPTOR_HANDLE *dst,
                                               const UINT *dst_sizes, UINT nsrc, const D3D12_CPU_DESCRIPTOR_HANDLE *src,
                                               const UINT *src_sizes, D3D12_DESCRIPTOR_HEAP_TYPE type) {
    core::mn_proxy_copy_descriptors(as_core(This), ndst, reinterpret_cast<const size_t *>(dst), dst_sizes, nsrc,
                                    reinterpret_cast<const size_t *>(src), src_sizes, (uint32_t)type,
                                    MN_D3D_ID_ID3D12Device_CopyDescriptors);
}
static void STDMETHODCALLTYPE copy_descriptors_simple(mn_proxy *This, UINT count, D3D12_CPU_DESCRIPTOR_HANDLE dst,
                                                      D3D12_CPU_DESCRIPTOR_HANDLE src, D3D12_DESCRIPTOR_HEAP_TYPE type) {
    core::mn_proxy_copy_descriptors_simple(as_core(This), count, (size_t)dst.ptr, (size_t)src.ptr, (uint32_t)type,
                                           MN_D3D_ID_ID3D12Device_CopyDescriptorsSimple);
}

#define MN_MAP10(fn, NAME, SUB, Out, OUT, FILL)                                                                        \
    static HRESULT STDMETHODCALLTYPE fn(mn_proxy *This SUB, D3D10_MAP type, UINT flags, Out *out) {                    \
        using mn_out = Out;                                                                                            \
        mn_d3d_p_##NAME p = {};                                                                                        \
        mn_out m = {};                                                                                                 \
        const bool wait = would_wait(type, flags);                                                                     \
        const uint64_t alloc = core::mn_proxy_alloc_of(as_core(This));                                                 \
        HRESULT hr;                                                                                                    \
        for (int tries = 0;; tries++) {                                                                                \
            p = {};                                                                                                    \
            p.self = (uintptr_t)This, p.MapType = (uint32_t)type, p.OUT = out ? (uintptr_t)&m : 0, p.aux[0] = alloc;  \
            p.MapFlags = wait && tries < kMapTries ? flags | D3D10_MAP_FLAG_DO_NOT_WAIT : flags;                       \
            FILL;                                                                                                      \
            int32_t s = mn_d3d_call_with(MN_D3D_ID_##NAME, MN_D3D_ARG_HANDOFF, &p);                                    \
            hr = s ? mn_d3d_hr(s) : (HRESULT)(uint32_t)p.ret;                                                          \
            if (!wait || tries == kMapTries || hr != DXGI_ERROR_WAS_STILL_DRAWING) break;                              \
            if (ID3D11DeviceContext *ctx = context_of((IUnknown *)This)) {                                             \
                wait_idle((mn_proxy *)ctx);                                                                            \
                ctx->Release();                                                                                        \
            }                                                                                                          \
        }                                                                                                              \
        if (SUCCEEDED(hr) && out && !p.aux[0]) hr = E_FAIL;                                                            \
        if (out) {                                                                                                     \
            *out = SUCCEEDED(hr) ? m : mn_out{};                                                                       \
            *(void **)out = SUCCEEDED(hr) ? (void *)(uintptr_t)p.aux[0] : nullptr;                                     \
        }                                                                                                              \
        return hr;                                                                                                     \
    }
MN_MAP10(map10_buffer, ID3D10Buffer_Map, , void *, ppData, (void)0)
MN_MAP10(map10_tex1d, ID3D10Texture1D_Map, MN_COMMA UINT sub, void *, ppData, p.Subresource = sub)
MN_MAP10(map10_tex2d, ID3D10Texture2D_Map, MN_COMMA UINT sub, D3D10_MAPPED_TEXTURE2D, pMappedTex2D, p.Subresource = sub)
MN_MAP10(map10_tex3d, ID3D10Texture3D_Map, MN_COMMA UINT sub, D3D10_MAPPED_TEXTURE3D, pMappedTex3D, p.Subresource = sub)

static const void *px_om_uav;
static void STDMETHODCALLTYPE om_uav(mn_proxy *This, UINT nrtv, ID3D11RenderTargetView *const *rtvs,
                                     ID3D11DepthStencilView *dsv, UINT start, UINT nuav,
                                     ID3D11UnorderedAccessView *const *uavs, const UINT *counts) {
    if (nrtv == D3D11_KEEP_RENDER_TARGETS_AND_DEPTH_STENCIL) rtvs = nullptr;
    if (nuav == D3D11_KEEP_UNORDERED_ACCESS_VIEWS) uavs = nullptr, counts = nullptr;
    PX(om_uav, px_om_uav)(This, nrtv, rtvs, dsv, start, nuav, uavs, counts);
}

static const void *px_clear_uav_uint, *px_clear_uav_float;
template <class Fn, class Val>
static void clear_uav_call(const void *px, Fn, mn_proxy *This, D3D12_GPU_DESCRIPTOR_HANDLE gpu_handle,
                           D3D12_CPU_DESCRIPTOR_HANDLE cpu_handle, ID3D12Resource *resource, Val values,
                           UINT rect_count, const D3D12_RECT *rects) {
    core::MnSpanSnap snap = {};
    uint8_t claimed = core::mn_proxy_clear_uav_begin((uint64_t)cpu_handle.ptr, &snap);
    ((Fn)px)(This, gpu_handle, cpu_handle, resource, values, rect_count, rects);
    core::mn_proxy_clear_uav_end(&snap, claimed);
}
static void STDMETHODCALLTYPE clear_uav_uint(mn_proxy *This, D3D12_GPU_DESCRIPTOR_HANDLE gpu_handle,
                                             D3D12_CPU_DESCRIPTOR_HANDLE cpu_handle, ID3D12Resource *resource,
                                             const UINT values[4], UINT rect_count, const D3D12_RECT *rects) {
    clear_uav_call(px_clear_uav_uint, decltype(&clear_uav_uint)(nullptr), This, gpu_handle, cpu_handle, resource,
                   values, rect_count, rects);
}
static void STDMETHODCALLTYPE clear_uav_float(mn_proxy *This, D3D12_GPU_DESCRIPTOR_HANDLE gpu_handle,
                                              D3D12_CPU_DESCRIPTOR_HANDLE cpu_handle, ID3D12Resource *resource,
                                              const FLOAT values[4], UINT rect_count, const D3D12_RECT *rects) {
    clear_uav_call(px_clear_uav_float, decltype(&clear_uav_float)(nullptr), This, gpu_handle, cpu_handle, resource,
                   values, rect_count, rects);
}

static void STDMETHODCALLTYPE barrier(mn_proxy *This, UINT32 count, const D3D12_BARRIER_GROUP *groups) {
    thread_local std::vector<D3D12_RESOURCE_BARRIER> legacy;
    dxmt::LegacyBarriers(count, groups, legacy);
    if (!legacy.empty())
        ((ID3D12GraphicsCommandList *)This)->ResourceBarrier((UINT)legacy.size(), legacy.data());
}

static HRESULT STDMETHODCALLTYPE meta_commands(mn_proxy *, UINT *count, D3D12_META_COMMAND_DESC *) {
    return (HRESULT)core::mn_proxy_meta_commands(count);
}
static HRESULT STDMETHODCALLTYPE meta_command_parameters(mn_proxy *, REFGUID, D3D12_META_COMMAND_PARAMETER_STAGE, UINT *,
                                                         UINT *, D3D12_META_COMMAND_PARAMETER_DESC *) {
    return (HRESULT)core::mn_proxy_meta_command_parameters();
}

const void *mn_d3d_special(const char *name, const void *fallback) {
    init_proxy_core();
    static const struct {
        const char *name;
        const void *fn;
        const void **next = nullptr;
    } code[] = {
        {"IDXGIFactory::CreateSwapChain", (const void *)create_swapchain, &px_create_swapchain},
        {"IDXGIFactory2::CreateSwapChainForHwnd", (const void *)create_for_hwnd, &px_create_for_hwnd},
        {"IDXGISwapChain::ResizeBuffers", (const void *)resize, &px_resize},
        {"IDXGISwapChain3::ResizeBuffers1", (const void *)resize1, &px_resize1},
        {"IDXGISwapChain::ResizeTarget", (const void *)resize_target, &px_resize_target},
        {"IDXGISwapChain::SetFullscreenState", (const void *)fullscreen, &px_fullscreen},
        {"IDXGISwapChain::Present", (const void *)present, &px_present},
        {"IDXGISwapChain1::Present1", (const void *)present1, &px_present1},
        {"IDXGISwapChain::GetBuffer", (const void *)get_buffer, &px_get_buffer},
        {"IDXGISwapChain3::GetCurrentBackBufferIndex", (const void *)current_back_buffer_index,
         &px_current_back_buffer_index},
        {"IDXGISwapChain::GetLastPresentCount", (const void *)last_present_count, &px_last_present_count},
        {"IDXGISwapChain::GetFullscreenState", (const void *)get_fullscreen_state, &px_get_fullscreen},
        {"IDXGISwapChain::GetContainingOutput", (const void *)containing_output, &px_containing_output},
        {"IDXGIAdapter::EnumOutputs", (const void *)enum_outputs, &px_enum_outputs},
        {"IDXGISwapChain2::GetFrameLatencyWaitableObject", (const void *)latency_object},
        {"IDXGIDevice1::SetMaximumFrameLatency", (const void *)device_latency, &px_device_latency},
        {"ID3D11Device5::CreateFence", (const void *)create_fence11},
        {"ID3D11Fence::GetCompletedValue", (const void *)completed_value11},
        {"ID3D11Fence::SetEventOnCompletion", (const void *)set_event11},
        {"ID3D11DeviceContext3::Flush1", (const void *)flush1},
        {"ID3D12DescriptorHeap::GetCPUDescriptorHandleForHeapStart", (const void *)heap_start, &px_heap_start},
        {"ID3D12Device::GetDeviceRemovedReason", (const void *)removed_reason, &px_removed_reason},
        {"ID3D12CommandQueue::GetTimestampFrequency", (const void *)frequency, &px_frequency},
        {"ID3D12CommandQueue::GetDesc", (const void *)queue_desc, &px_queue_desc},
        {"ID3D12CommandQueue::ExecuteCommandLists", (const void *)execute_command_lists, &px_execute_command_lists},
        {"ID3D12Resource::GetDesc", (const void *)resource_desc, &px_resource_desc},
        {"IDXGIAdapter3::QueryVideoMemoryInfo", (const void *)video_memory, &px_video_memory},
        {"IDXGIAdapter3::SetVideoMemoryReservation", (const void *)reservation, &px_reservation},
        {"ID3D12Device::CreateConstantBufferView", (const void *)create_cbv},
        {"ID3D12Device::CreateShaderResourceView", (const void *)create_srv},
        {"ID3D12Device::CreateUnorderedAccessView", (const void *)create_uav},
        {"ID3D12Device::CreateSampler", (const void *)create_sampler},
        {"ID3D12Device::CopyDescriptors", (const void *)copy_descriptors},
        {"ID3D12Device::CopyDescriptorsSimple", (const void *)copy_descriptors_simple},
        {"ID3D12GraphicsCommandList::ClearUnorderedAccessViewUint", (const void *)clear_uav_uint, &px_clear_uav_uint},
        {"ID3D12GraphicsCommandList::ClearUnorderedAccessViewFloat", (const void *)clear_uav_float,
         &px_clear_uav_float},
        {"ID3D12Object::GetPrivateData", (const void *)get_private_data},
        {"ID3D12Object::SetPrivateData", (const void *)set_private_data},
        {"ID3D12Object::SetPrivateDataInterface", (const void *)set_private_data_interface},
        {"IDXGIObject::GetPrivateData", (const void *)get_private_data},
        {"IDXGIObject::SetPrivateData", (const void *)set_private_data},
        {"IDXGIObject::SetPrivateDataInterface", (const void *)set_private_data_interface},
        {"ID3D11Device::GetPrivateData", (const void *)get_private_data},
        {"ID3D11Device::SetPrivateData", (const void *)set_private_data},
        {"ID3D11Device::SetPrivateDataInterface", (const void *)set_private_data_interface},
        {"ID3D11DeviceChild::GetPrivateData", (const void *)get_private_data},
        {"ID3D11DeviceChild::SetPrivateData", (const void *)set_private_data},
        {"ID3D11DeviceChild::SetPrivateDataInterface", (const void *)set_private_data_interface},
        {"ID3D10Device::GetPrivateData", (const void *)get_private_data},
        {"ID3D10Device::SetPrivateData", (const void *)set_private_data},
        {"ID3D10Device::SetPrivateDataInterface", (const void *)set_private_data_interface},
        {"ID3D10DeviceChild::GetPrivateData", (const void *)get_private_data},
        {"ID3D10DeviceChild::SetPrivateData", (const void *)set_private_data},
        {"ID3D10DeviceChild::SetPrivateDataInterface", (const void *)set_private_data_interface},
        {"ID3D11Multithread::Enter", (const void *)mt_enter},
        {"ID3D11Multithread::Leave", (const void *)mt_leave},
        {"IDXGISwapChain2::SetMaximumFrameLatency", (const void *)set_latency, &px_set_latency},
        {"IDXGISwapChain1::GetRestrictToOutput", (const void *)restrict_to_output},
        {"IDXGISwapChain1::SetBackgroundColor", (const void *)set_background},
        {"IDXGISwapChain1::GetBackgroundColor", (const void *)get_background},
        {"IDXGISwapChain1::SetRotation", (const void *)set_rotation},
        {"IDXGISwapChain1::GetRotation", (const void *)get_rotation},
        {"IDXGISwapChain2::SetSourceSize", (const void *)set_source_size},
        {"IDXGISwapChain2::GetSourceSize", (const void *)get_source_size},
        {"ID3D12GraphicsCommandList7::Barrier", (const void *)barrier},
        {"ID3D12Device5::EnumerateMetaCommands", (const void *)meta_commands},
        {"ID3D12Device5::EnumerateMetaCommandParameters", (const void *)meta_command_parameters},
        {"ID3D12Device::CheckFeatureSupport", (const void *)check_feature},
        {"ID3D11Device::CreateBuffer", (const void *)create_buffer11},
        {"ID3D11Device::CreateTexture1D", (const void *)create_tex1d11},
        {"ID3D11Device::CreateTexture2D", (const void *)create_tex2d11},
        {"ID3D11Device::CreateTexture3D", (const void *)create_tex3d11},
        {"ID3D11Device3::CreateTexture2D1", (const void *)create_tex2d1_11},
        {"ID3D11Device3::CreateTexture3D1", (const void *)create_tex3d1_11},
        {"ID3D10Device::CreateBuffer", (const void *)create_buffer10},
        {"ID3D10Device::CreateTexture1D", (const void *)create_tex1d10},
        {"ID3D10Device::CreateTexture2D", (const void *)create_tex2d10},
        {"ID3D10Device::CreateTexture3D", (const void *)create_tex3d10},
        {"ID3D11DeviceContext::UpdateSubresource", (const void *)update11},
        {"ID3D11DeviceContext1::UpdateSubresource1", (const void *)update1_11},
        {"ID3D10Device::UpdateSubresource", (const void *)update10},
        {"ID3D11DeviceContext::Map", (const void *)map11},
        {"ID3D11DeviceContext::Unmap", (const void *)unmap11, &px_unmap11},
        {"ID3D11DeviceContext::FinishCommandList", (const void *)finish_list, &px_finish},
        {"ID3D11DeviceContext::ExecuteCommandList", (const void *)execute_list, &px_execute},
        {"ID3D10Buffer::Map", (const void *)map10_buffer},
        {"ID3D10Texture1D::Map", (const void *)map10_tex1d},
        {"ID3D10Texture2D::Map", (const void *)map10_tex2d},
        {"ID3D10Texture3D::Map", (const void *)map10_tex3d},
        {"ID3D11DeviceContext::OMSetRenderTargetsAndUnorderedAccessViews", (const void *)om_uav, &px_om_uav},
        {"ID3D12Device2::CreatePipelineState", (const void *)create_pipeline_state},
        {"ID3D12PipelineLibrary1::LoadPipeline", (const void *)load_pipeline},
        {"ID3D12Device::CreateFence", (const void *)create_fence},
        {"ID3D12Fence::GetCompletedValue", (const void *)completed_value},
        {"ID3D12Fence::Signal", (const void *)fence_signal},
        {"ID3D12Fence::SetEventOnCompletion", (const void *)set_event},
        {"ID3D12Device1::SetEventOnMultipleFenceCompletion", (const void *)set_event_multiple},
        {"ID3D12Device::CreateSharedHandle", (const void *)create_shared_handle},
        {"ID3D12Device::OpenSharedHandle", (const void *)open_shared_handle},
        {"ID3D12Resource::Map", (const void *)map},
        {"ID3D12Object::SetName", (const void *)set_name},
        {"ID3D10Blob::GetBufferPointer", (const void *)blob_pointer},
        {"ID3D10Blob::GetBufferSize", (const void *)blob_size},
    };
    for (const auto &c : code)
        if (!std::strcmp(c.name, name)) {
            if (c.next) *c.next = fallback;
            return c.fn;
        }
    return fallback;
}

// ---- DXMT's NVIDIA extension (a wrapped export, M3 Task 6) ----

extern "C" HRESULT WINAPI mn_px_DXGIGetDebugInterface1(UINT flags, REFIID iid, void **debug);
static const GUID nvext_guid = {0xba0af616, 0x4a43, 0x4259, {0x81, 0x5c, 0xdb, 0x3b, 0x89, 0x82, 0x99, 0x05}};

#ifndef MN_D3D_LOOPBACK
static void nvext_registry() {
    HKEY key1 = nullptr, key2 = nullptr, key3 = nullptr;
    const WCHAR *name1 = L"{41FCC608-8496-4DEF-B43E-7D9BD675A6FF}", *name2 = L"FullPath";
    WCHAR value3[] = L"C:\\Windows\\System32";
    const char *on = getenv("DXMT_ENABLE_NVEXT");
    if (!RegCreateKeyExW(HKEY_LOCAL_MACHINE, L"SOFTWARE\\NVIDIA Corporation\\Global", 0, nullptr, 0, KEY_ALL_ACCESS,
                         nullptr, &key1, nullptr) &&
        !RegCreateKeyExW(HKEY_LOCAL_MACHINE, L"SYSTEM\\ControlSet001\\Services\\nvlddmkm", 0, nullptr, 0,
                         KEY_ALL_ACCESS, nullptr, &key2, nullptr) &&
        !RegCreateKeyExW(HKEY_LOCAL_MACHINE, L"SOFTWARE\\NVIDIA Corporation\\Global\\NGXCore", 0, nullptr, 0,
                         KEY_ALL_ACCESS, nullptr, &key3, nullptr)) {
        if (!on || std::strcmp(on, "1")) {
            RegDeleteValueW(key1, name1);
            RegDeleteValueW(key2, name1);
            RegDeleteValueW(key3, name2);
        } else {
            DWORD one = 1;
            RegSetValueExW(key1, name1, 0, REG_DWORD, (const BYTE *)&one, sizeof one);
            RegSetValueExW(key2, name1, 0, REG_DWORD, (const BYTE *)&one, sizeof one);
            RegSetValueExW(key3, name2, 0, REG_SZ, (const BYTE *)value3, sizeof value3);
        }
    }
    if (key1) RegCloseKey(key1);
    if (key2) RegCloseKey(key2);
    if (key3) RegCloseKey(key3);
}
#else
static void nvext_registry() {}
#endif

static std::once_flag nvext_once;

extern "C" HRESULT WINAPI DXGIGetDebugInterface1(UINT flags, REFIID iid, void **debug) {
    if (!std::memcmp(&iid, &nvext_guid, sizeof iid)) std::call_once(nvext_once, nvext_registry);
    return mn_px_DXGIGetDebugInterface1(flags, iid, debug);
}

#ifndef MN_D3D_LOOPBACK
extern "C" BOOL WINAPI DllMain(HINSTANCE, DWORD reason, void *) {
    if (reason == DLL_PROCESS_ATTACH) {
        init_proxy_core();
        std::call_once(nvext_once, nvext_registry);
    }
    return TRUE;
}
#endif

#ifdef MN_D3D_LOOPBACK
extern "C" int32_t mn_d3d_unix_call(void *args);
static int32_t call_raw(uint32_t id, uint32_t flags, void *params) {
    mn_d3d_args a = {id, flags, (uintptr_t)params};
    return mn_d3d_unix_call(&a);
}
#else
extern "C" __declspec(dllimport) uint32_t WMTForward(uint32_t call, void *params);
static int32_t call_raw(uint32_t id, uint32_t flags, void *params) {
    mn_d3d_args a = {id, flags, (uintptr_t)params};
    return (int32_t)WMTForward(155 /* MN_WM_D3D */, &a);
}
#endif

extern "C" int32_t mn_d3d_call(uint32_t id, void *params) {
    init_proxy_core();
    return core::mn_proxy_call(id, 0, params);
}

int32_t mn_d3d_call_with(uint32_t id, uint32_t flags, void *params) {
    init_proxy_core();
    return core::mn_proxy_call(id, flags, params);
}

int32_t mn_d3d_record(mn_proxy *This, uint32_t id, void *params) {
    init_proxy_core();
    return core::mn_proxy_record(as_core(This), id, params, get_ctx_type_cb);
}
