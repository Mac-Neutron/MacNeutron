// Wave 4 Track 2 end-to-end verification (both natively and through the loopback, wave4.sh):
//   1. CopyDescriptors with dst_sizes == NULL, src_sizes == NULL, and count == 0 ranges, CopyDescriptorsSimple(0).
//   2. Wave 3 zero-atomic descriptor rules: async CPU->shader-visible CopyDescriptors/CopyDescriptorsSimple,
//      HANDOFF CreateSRV/CreateUAV on CPU-only heaps, cross-thread & CPU->CPU & RTV CopyDescriptors, ClearUAV.
//   3. 6-interface root-mn_obj PrivateData (ID3D12Object, IDXGIObject, ID3D11Device, ID3D11DeviceChild,
//      ID3D10Device, ID3D10DeviceChild) + companion identity + COM refcounting + edge cases.
//   4. ID3D12CommandQueue::GetDesc caching.
//   5. D3D12 & D3D11 IDXGISwapChain caching (GetBuffer, GetCurrentBackBufferIndex, GetLastPresentCount,
//      GetFullscreenState, ResizeBuffers(0), DXGI_PRESENT_TEST, DXGI_STATUS_OCCLUDED).
// Prints "wave4 ..." lines.
#include "d3d12_common.hpp"
#include <d3d10_1.h>
#include <d3d11_4.h>
#include <dxgi1_4.h>
#include <atomic>
#include <condition_variable>
#include <mutex>
#include <thread>

extern "C" HRESULT WINAPI D3D10CoreCreateDevice(IDXGIFactory *, IDXGIAdapter *, UINT, D3D_FEATURE_LEVEL, ID3D10Device **);

struct CountedUnknown : IUnknown {
    std::atomic<long> refs{1};
    HRESULT STDMETHODCALLTYPE QueryInterface(REFIID riid, void **out) override {
        if (!out) return E_POINTER;
        if (riid == __uuidof(IUnknown)) {
            *out = this;
            AddRef();
            return S_OK;
        }
        *out = nullptr;
        return E_NOINTERFACE;
    }
    ULONG STDMETHODCALLTYPE AddRef() override { return (ULONG)++refs; }
    ULONG STDMETHODCALLTYPE Release() override { return (ULONG)--refs; }
};

static ID3D12DescriptorHeap *Heap(Gpu &gpu, D3D12_DESCRIPTOR_HEAP_TYPE type, UINT n, bool visible) {
    D3D12_DESCRIPTOR_HEAP_DESC d = {type, n, visible ? D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE
                                                     : D3D12_DESCRIPTOR_HEAP_FLAG_NONE, 0};
    ID3D12DescriptorHeap *h = nullptr;
    CHECK(gpu.device->CreateDescriptorHeap(&d, __uuidof(ID3D12DescriptorHeap), (void **)&h));
    return h;
}

static D3D12_CPU_DESCRIPTOR_HANDLE CpuAt(ID3D12DescriptorHeap *h, UINT i, UINT inc) {
    return {h->GetCPUDescriptorHandleForHeapStart().ptr + (SIZE_T)i * inc};
}
static D3D12_GPU_DESCRIPTOR_HANDLE GpuAt(ID3D12DescriptorHeap *h, UINT i, UINT inc) {
    return {h->GetGPUDescriptorHandleForHeapStart().ptr + (SIZE_T)i * inc};
}

static uint32_t ReadU32(Gpu &gpu, ID3D12Resource *uav_buf) {
    ID3D12Resource *rb = gpu.Buffer(D3D12_HEAP_TYPE_READBACK, 256, D3D12_RESOURCE_STATE_COPY_DEST);
    gpu.Barrier(uav_buf, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE);
    gpu.list->CopyBufferRegion(rb, 0, uav_buf, 0, 256);
    gpu.Submit();
    gpu.Barrier(uav_buf, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    uint32_t *p = nullptr;
    CHECK(rb->Map(0, nullptr, (void **)&p));
    uint32_t v = p[0];
    rb->Unmap(0, nullptr);
    rb->Release();
    return v;
}

static void TestDescriptors(Gpu &gpu) {
    UINT inc = gpu.device->GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
    ID3D12DescriptorHeap *cpu = Heap(gpu, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, 16, false);
    ID3D12DescriptorHeap *vis = Heap(gpu, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, 16, true);

    ID3D12Resource *bufA = gpu.Buffer(D3D12_HEAP_TYPE_DEFAULT, 256, D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                                      D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
    ID3D12Resource *bufB = gpu.Buffer(D3D12_HEAP_TYPE_DEFAULT, 256, D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                                      D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);

    D3D12_UNORDERED_ACCESS_VIEW_DESC ud = {};
    ud.Format = DXGI_FORMAT_R32_UINT;
    ud.ViewDimension = D3D12_UAV_DIMENSION_BUFFER;
    ud.Buffer.NumElements = 64;

    // Same-thread async: CreateUAV -> CopyDescriptors(dst_sizes == nullptr, count == 0) -> CopyDescriptorsSimple -> ClearUAV
    gpu.device->CreateUnorderedAccessView(bufA, nullptr, &ud, CpuAt(cpu, 0, inc));
    gpu.device->CreateUnorderedAccessView(bufB, nullptr, &ud, CpuAt(cpu, 1, inc));

    // dst_sizes == nullptr / src_sizes == nullptr (each range is size 1) + count == 0 range + CreateSRV HANDOFF
    // Each fast-path case runs 64x so reverting any of them blows past the submit/call budget in wave4.sh.
    D3D12_CPU_DESCRIPTOR_HANDLE dst_null[2] = {CpuAt(vis, 0, inc), CpuAt(vis, 1, inc)};
    D3D12_CPU_DESCRIPTOR_HANDLE src_null[2] = {CpuAt(cpu, 0, inc), CpuAt(cpu, 1, inc)};
    UINT src_sz[2] = {1, 1};
    for (int i = 0; i < 64; i++)
        gpu.device->CopyDescriptors(2, dst_null, nullptr, 2, src_null, src_sz, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);

    D3D12_SHADER_RESOURCE_VIEW_DESC sd = {};
    sd.Format = DXGI_FORMAT_R32_UINT;
    sd.ViewDimension = D3D12_SRV_DIMENSION_BUFFER;
    sd.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
    sd.Buffer.NumElements = 64;
    gpu.device->CreateShaderResourceView(bufA, &sd, CpuAt(cpu, 7, inc));
    D3D12_CPU_DESCRIPTOR_HANDLE srv_dst = CpuAt(vis, 7, inc), srv_src = CpuAt(cpu, 7, inc);
    for (int i = 0; i < 64; i++)
        gpu.device->CopyDescriptors(1, &srv_dst, nullptr, 1, &srv_src, nullptr, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);

    D3D12_CPU_DESCRIPTOR_HANDLE dst_zero[2] = {CpuAt(vis, 2, inc), CpuAt(vis, 2, inc)};
    UINT dst_zsz[2] = {0, 1};
    D3D12_CPU_DESCRIPTOR_HANDLE src_zero[2] = {CpuAt(cpu, 0, inc), CpuAt(cpu, 0, inc)};
    UINT src_zsz[2] = {0, 1};
    for (int i = 0; i < 64; i++)
        gpu.device->CopyDescriptors(2, dst_zero, dst_zsz, 2, src_zero, src_zsz, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
    for (int i = 0; i < 64; i++)
        gpu.device->CopyDescriptorsSimple(0, CpuAt(vis, 0, inc), CpuAt(cpu, 0, inc), D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
    gpu.device->CopyDescriptorsSimple(1, CpuAt(vis, 3, inc), CpuAt(cpu, 1, inc), D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);

    ID3D12DescriptorHeap *heaps[] = {vis};
    gpu.list->SetDescriptorHeaps(1, heaps);
    UINT cA[4] = {0x11223344u, 0, 0, 0};
    UINT cB[4] = {0x55667788u, 0, 0, 0};
    gpu.list->ClearUnorderedAccessViewUint(GpuAt(vis, 0, inc), CpuAt(cpu, 0, inc), bufA, cA, 0, nullptr);
    gpu.list->ClearUnorderedAccessViewUint(GpuAt(vis, 3, inc), CpuAt(cpu, 1, inc), bufB, cB, 0, nullptr);
    gpu.Submit();
    uint32_t vA = ReadU32(gpu, bufA), vB = ReadU32(gpu, bufB);

    // Cross-thread Writer -> Reader: Thread A writes cpu[4], stays idle; Thread B copies cpu[4]->vis[4] & clears.
    {
        std::mutex m;
        std::condition_variable cv;
        int stage = 0;
        std::thread writer([&] {
            gpu.device->CreateUnorderedAccessView(bufA, nullptr, &ud, CpuAt(cpu, 4, inc));
            std::unique_lock<std::mutex> l(m);
            stage = 1;
            cv.notify_all();
            cv.wait(l, [&] { return stage == 2; });
        });
        std::thread reader([&] {
            {
                std::unique_lock<std::mutex> l(m);
                cv.wait(l, [&] { return stage == 1; });
            }
            gpu.device->CopyDescriptorsSimple(1, CpuAt(vis, 4, inc), CpuAt(cpu, 4, inc),
                                              D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            ID3D12CommandAllocator *al = nullptr;
            ID3D12GraphicsCommandList *cl = nullptr;
            CHECK(gpu.device->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT, __uuidof(ID3D12CommandAllocator),
                                                     (void **)&al));
            CHECK(gpu.device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, al, nullptr,
                                                __uuidof(ID3D12GraphicsCommandList), (void **)&cl));
            cl->SetDescriptorHeaps(1, heaps);
            UINT val[4] = {0xAABBCCDDu, 0, 0, 0};
            cl->ClearUnorderedAccessViewUint(GpuAt(vis, 4, inc), CpuAt(cpu, 4, inc), bufA, val, 0, nullptr);
            CHECK(cl->Close());
            ID3D12CommandList *ls[] = {cl};
            gpu.queue->ExecuteCommandLists(1, ls);
            CHECK(gpu.queue->Signal(gpu.fence, ++gpu.value));
            HANDLE ev = CreateEventA(nullptr, FALSE, FALSE, nullptr);
            CHECK(gpu.fence->SetEventOnCompletion(gpu.value, ev));
            WaitForSingleObject(ev, 10000);
            CloseHandle(ev);
            cl->Release();
            al->Release();
            std::unique_lock<std::mutex> l(m);
            stage = 2;
            cv.notify_all();
        });
        reader.join();
        writer.join();
    }
    uint32_t vWR = ReadU32(gpu, bufA);

    // Cross-thread Reader -> Writer: Thread B records ClearUAV using cpu[5] (bufA), stays idle before Submit;
    // Thread A overwrites cpu[5] with bufB; Thread B closes & submits. bufA must receive new value, bufB unchanged!
    {
        gpu.device->CreateUnorderedAccessView(bufA, nullptr, &ud, CpuAt(cpu, 5, inc));
        gpu.device->CopyDescriptorsSimple(1, CpuAt(vis, 5, inc), CpuAt(cpu, 5, inc),
                                          D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
        // Reset bufB to known value first
        gpu.list->SetDescriptorHeaps(1, heaps);
        UINT resetB[4] = {0x10203040u, 0, 0, 0};
        gpu.list->ClearUnorderedAccessViewUint(GpuAt(vis, 1, inc), CpuAt(cpu, 1, inc), bufB, resetB, 0, nullptr);
        gpu.Submit();

        std::mutex m;
        std::condition_variable cv;
        int stage = 0;
        ID3D12CommandAllocator *al = nullptr;
        ID3D12GraphicsCommandList *cl = nullptr;
        CHECK(gpu.device->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT, __uuidof(ID3D12CommandAllocator),
                                                 (void **)&al));
        CHECK(gpu.device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, al, nullptr,
                                            __uuidof(ID3D12GraphicsCommandList), (void **)&cl));
        std::thread reader([&] {
            cl->SetDescriptorHeaps(1, heaps);
            UINT val[4] = {0xDEAD1234u, 0, 0, 0};
            cl->ClearUnorderedAccessViewUint(GpuAt(vis, 5, inc), CpuAt(cpu, 5, inc), bufA, val, 0, nullptr);
            {
                std::unique_lock<std::mutex> l(m);
                stage = 1;
                cv.notify_all();
                cv.wait(l, [&] { return stage == 2; });
            }
            CHECK(cl->Close());
        });
        std::thread writer([&] {
            {
                std::unique_lock<std::mutex> l(m);
                cv.wait(l, [&] { return stage == 1; });
            }
            gpu.device->CreateUnorderedAccessView(bufB, nullptr, &ud, CpuAt(cpu, 5, inc));
            std::unique_lock<std::mutex> l(m);
            stage = 2;
            cv.notify_all();
        });
        writer.join();
        reader.join();
        ID3D12CommandList *ls[] = {cl};
        gpu.queue->ExecuteCommandLists(1, ls);
        CHECK(gpu.queue->Signal(gpu.fence, ++gpu.value));
        HANDLE ev = CreateEventA(nullptr, FALSE, FALSE, nullptr);
        CHECK(gpu.fence->SetEventOnCompletion(gpu.value, ev));
        WaitForSingleObject(ev, 10000);
        CloseHandle(ev);
        cl->Release();
        al->Release();
    }
    uint32_t vRW_A = ReadU32(gpu, bufA), vRW_B = ReadU32(gpu, bufB);

    // Sticky-free recovery check: after cross-thread writes + copies on `cpu`, subsequent same-thread
    // writes and CopyDescriptors calls on `cpu -> vis` must resume 0-submit async operation (keeps submits < 60).
    D3D12_CPU_DESCRIPTOR_HANDLE rec_dst = CpuAt(vis, 6, inc), rec_src = CpuAt(cpu, 6, inc);
    for (int i = 0; i < 64; i++) {
        gpu.device->CreateShaderResourceView(bufA, &sd, rec_src);
        gpu.device->CopyDescriptors(1, &rec_dst, nullptr, 1, &rec_src, nullptr, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
    }

    printf("wave4 desc %08x %08x %08x %08x %08x", vA, vB, vWR, vRW_A, vRW_B);
    bufA->Release(), bufB->Release(), vis->Release(), cpu->Release();

    // RTV CopyDescriptors + CopyDescriptorsSimple across threads (must handoff safely without thread-exit flush)
    UINT rtv_inc = gpu.device->GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV);
    ID3D12DescriptorHeap *rtv = Heap(gpu, D3D12_DESCRIPTOR_HEAP_TYPE_RTV, 4, false);
    ID3D12Resource *rt = gpu.Texture(Tex2D(4, 4, DXGI_FORMAT_R8G8B8A8_UNORM, 1, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET),
                                     D3D12_RESOURCE_STATE_RENDER_TARGET);
    ID3D12Resource *rt_rb = gpu.Buffer(D3D12_HEAP_TYPE_READBACK, 4096, D3D12_RESOURCE_STATE_COPY_DEST);
    {
        std::mutex m;
        std::condition_variable cv;
        int stage = 0;
        std::thread rtv_writer([&] {
            gpu.device->CreateRenderTargetView(rt, nullptr, CpuAt(rtv, 0, rtv_inc));
            std::unique_lock<std::mutex> l(m);
            stage = 1;
            cv.notify_all();
            cv.wait(l, [&] { return stage >= 2; });
        });
        std::thread rtv_copier([&] {
            {
                std::unique_lock<std::mutex> l(m);
                cv.wait(l, [&] { return stage >= 1; });
            }
            D3D12_CPU_DESCRIPTOR_HANDLE rtv_dst = CpuAt(rtv, 1, rtv_inc), rtv_src = CpuAt(rtv, 0, rtv_inc);
            UINT rtv_one = 1;
            gpu.device->CopyDescriptors(1, &rtv_dst, nullptr, 1, &rtv_src, &rtv_one, D3D12_DESCRIPTOR_HEAP_TYPE_RTV);
            gpu.device->CopyDescriptorsSimple(1, CpuAt(rtv, 2, rtv_inc), CpuAt(rtv, 1, rtv_inc),
                                              D3D12_DESCRIPTOR_HEAP_TYPE_RTV);
            std::unique_lock<std::mutex> l(m);
            stage = 2;
            cv.notify_all();
            cv.wait(l, [&] { return stage == 3; });
        });
        {
            std::unique_lock<std::mutex> l(m);
            cv.wait(l, [&] { return stage >= 2; });
        }
        const float rtv_rgba[4] = {0.0f, 1.0f, 0.0f, 1.0f};
        gpu.list->ClearRenderTargetView(CpuAt(rtv, 2, rtv_inc), rtv_rgba, 0, nullptr);
        gpu.Barrier(rt, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE);
        D3D12_TEXTURE_COPY_LOCATION dst_loc = {rt_rb, D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                                               {0, {DXGI_FORMAT_R8G8B8A8_UNORM, 4, 4, 1, 256}}};
        D3D12_TEXTURE_COPY_LOCATION src_loc = {rt, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, {0}};
        gpu.list->CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, nullptr);
        gpu.Submit();
        {
            std::unique_lock<std::mutex> l(m);
            stage = 3;
            cv.notify_all();
        }
        rtv_copier.join();
        rtv_writer.join();
    }
    uint32_t *rt_px = nullptr;
    CHECK(rt_rb->Map(0, nullptr, (void **)&rt_px));
    uint32_t vRTV = rt_px[0];
    rt_rb->Unmap(0, nullptr);
    printf(" rtv:%08x\n", vRTV);
    rt_rb->Release(), rt->Release(), rtv->Release();

    // 4-thread concurrent CPU-heap reads (split writer_state/reader_state: zero ping-pong across readers),
    // followed by a writer that must handoff against reader_state (MULTI_THREAD_TID).
    {
        ID3D12DescriptorHeap *rcpu = Heap(gpu, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, 8, false);
        ID3D12DescriptorHeap *rvis[4];
        for (int t = 0; t < 4; t++)
            rvis[t] = Heap(gpu, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, 8, true);
        ID3D12Resource *rbuf = gpu.Buffer(D3D12_HEAP_TYPE_DEFAULT, 256, D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                                          D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        ID3D12Resource *rbuf2 = gpu.Buffer(D3D12_HEAP_TYPE_DEFAULT, 256, D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                                           D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        D3D12_UNORDERED_ACCESS_VIEW_DESC rud = {};
        rud.Format = DXGI_FORMAT_R32_UINT;
        rud.ViewDimension = D3D12_UAV_DIMENSION_BUFFER;
        rud.Buffer.NumElements = 64;
        for (int t = 0; t < 4; t++)
            gpu.device->CreateUnorderedAccessView(rbuf, nullptr, &rud, CpuAt(rcpu, t, inc));
        // Drain initial writer state cleanly before concurrent reads begin.
        gpu.Submit();

        std::mutex rm;
        std::condition_variable rcv;
        int ready = 0;
        std::thread readers[4];
        for (int t = 0; t < 4; t++) {
            readers[t] = std::thread([&, t] {
                {
                    std::unique_lock<std::mutex> l(rm);
                    if (++ready == 4) rcv.notify_all();
                    else rcv.wait(l, [&] { return ready == 4; });
                }
                D3D12_CPU_DESCRIPTOR_HANDLE d = CpuAt(rvis[t], 0, inc);
                D3D12_CPU_DESCRIPTOR_HANDLE s = CpuAt(rcpu, t, inc);
                for (int i = 0; i < 32; i++)
                    gpu.device->CopyDescriptors(1, &d, nullptr, 1, &s, nullptr, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            });
        }
        for (int t = 0; t < 4; t++) readers[t].join();

        // Subsequent writer on main thread must handoff against MULTI_THREAD_TID in reader_state.
        gpu.device->CreateUnorderedAccessView(rbuf2, nullptr, &rud, CpuAt(rcpu, 0, inc));
        gpu.device->CopyDescriptorsSimple(1, CpuAt(rvis[0], 1, inc), CpuAt(rcpu, 0, inc),
                                          D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
        ID3D12DescriptorHeap *rh[] = {rvis[0]};
        gpu.list->SetDescriptorHeaps(1, rh);
        UINT rval[4] = {0x2468ACE0u, 0, 0, 0};
        gpu.list->ClearUnorderedAccessViewUint(GpuAt(rvis[0], 1, inc), CpuAt(rcpu, 0, inc), rbuf2, rval, 0, nullptr);
        gpu.Submit();
        uint32_t vR2 = ReadU32(gpu, rbuf2);
        printf("wave4 readers %08x\n", vR2);
        rbuf2->Release(), rbuf->Release();
        for (int t = 0; t < 4; t++) rvis[t]->Release();
        rcpu->Release();
    }
}

static void TestPrivateData(Gpu &gpu) {
    static const GUID g1 = {0x11111111, 0x2222, 0x3333, {0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb}};
    static const GUID g2 = {0x22222222, 0x2222, 0x3333, {0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb}};
    static const GUID g3 = {0x33333333, 0x2222, 0x3333, {0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb}};
    static const GUID g_missing = {0x99999999, 0, 0, {0, 0, 0, 0, 0, 0, 0, 1}};

    ID3D12Resource *res = gpu.Buffer(D3D12_HEAP_TYPE_DEFAULT, 4096, D3D12_RESOURCE_STATE_COMMON);
    char buf[32] = {};
    UINT sz = sizeof buf;
    HRESULT hr_null_sz = res->GetPrivateData(g1, nullptr, buf);
    HRESULT hr_missing = res->GetPrivateData(g_missing, &sz, buf);
    UINT sz_missing = sz;

    const char msg[] = "wave4-pdata";
    CHECK(res->SetPrivateData(g1, sizeof msg, msg));
    sz = 0;
    HRESULT hr_query_sz = res->GetPrivateData(g1, &sz, nullptr);
    UINT sz_query = sz;
    sz = 3;
    HRESULT hr_short = res->GetPrivateData(g1, &sz, buf);
    UINT sz_short = sz;
    sz = sizeof buf;
    for (int i = 0; i < 100; i++) {
        sz = sizeof buf;
        CHECK(res->GetPrivateData(g1, &sz, buf));
    }
    bool match12 = sz == sizeof msg && std::memcmp(buf, msg, sizeof msg) == 0;
    HRESULT hr_erase1 = res->SetPrivateData(g1, 0, nullptr);
    HRESULT hr_erase2 = res->SetPrivateData(g1, 0, nullptr);

    // COM interface refcounting + NULL guid check
    CountedUnknown unk;
    void **vt = *(void ***)res;
    auto get_pd = (HRESULT (STDMETHODCALLTYPE *)(void *, const GUID *, UINT *, void *))vt[3];
    auto set_pd = (HRESULT (STDMETHODCALLTYPE *)(void *, const GUID *, UINT, const void *))vt[4];
    auto set_pdi = (HRESULT (STDMETHODCALLTYPE *)(void *, const GUID *, const IUnknown *))vt[5];
    sz = sizeof buf;
    HRESULT hr_null_guid_get = get_pd(res, nullptr, &sz, buf);
    HRESULT hr_null_guid_set = set_pd(res, nullptr, sizeof msg, msg);
    HRESULT hr_null_guid_seti = set_pdi(res, nullptr, &unk);
    CHECK(res->SetPrivateDataInterface(g2, &unk));
    long r_after_set = unk.refs.load();
    IUnknown *got_unk = nullptr;
    sz = sizeof got_unk;
    CHECK(res->GetPrivateData(g2, &sz, &got_unk));
    long r_after_get = unk.refs.load();
    if (got_unk) got_unk->Release();
    uint32_t overwrite_val = 42;
    CHECK(res->SetPrivateData(g2, sizeof overwrite_val, &overwrite_val));
    long r_after_overwrite = unk.refs.load();
    CHECK(res->SetPrivateDataInterface(g2, &unk));
    CHECK(res->SetPrivateData(g2, 0, nullptr));
    long r_after_erase = unk.refs.load();
    CHECK(res->SetPrivateDataInterface(g2, &unk));
    res->Release();
    long r_after_destroy = unk.refs.load();

    // IDXGIObject + D3D11Device <-> IDXGIDevice + D3D10CoreCreateDevice (ID3D10Device <-> ID3D11Device <-> IDXGIDevice)
    IDXGIFactory4 *fac = nullptr;
    IDXGIAdapter *adp = nullptr;
    CHECK(CreateDXGIFactory2(0, __uuidof(IDXGIFactory4), (void **)&fac));
    CHECK(fac->EnumAdapters(0, &adp));
    uint64_t tag = 0x123456789abcdef0ull, got_tag = 0;
    CHECK(fac->SetPrivateData(g3, sizeof tag, &tag));
    sz = sizeof got_tag;
    CHECK(fac->GetPrivateData(g3, &sz, &got_tag));

    // D3D11Device <-> IDXGIDevice + D3D11Buffer <-> IDXGIResource
    ID3D11Device *d11 = nullptr;
    ID3D11DeviceContext *ctx11 = nullptr;
    D3D_FEATURE_LEVEL fl = D3D_FEATURE_LEVEL_11_0;
    CHECK(D3D11CreateDevice(nullptr, D3D_DRIVER_TYPE_HARDWARE, nullptr, 0, &fl, 1, D3D11_SDK_VERSION, &d11, nullptr, &ctx11));
    IDXGIDevice *dxgid11 = nullptr;
    CHECK(d11->QueryInterface(__uuidof(IDXGIDevice), (void **)&dxgid11));
    uint32_t d11_magic = 0x1122aabbU, g_dxgi11 = 0;
    CHECK(d11->SetPrivateData(g1, sizeof d11_magic, &d11_magic));
    sz = sizeof g_dxgi11;
    CHECK(dxgid11->GetPrivateData(g1, &sz, &g_dxgi11));
    D3D11_BUFFER_DESC bd = {256, D3D11_USAGE_DEFAULT, D3D11_BIND_VERTEX_BUFFER, 0, 0, 0};
    ID3D11Buffer *b11 = nullptr;
    IDXGIResource *xr11 = nullptr;
    CHECK(d11->CreateBuffer(&bd, nullptr, &b11));
    CHECK(b11->QueryInterface(__uuidof(IDXGIResource), (void **)&xr11));
    uint32_t b11_magic = 0x3344ccddU, g_xr11 = 0;
    CHECK(b11->SetPrivateData(g1, sizeof b11_magic, &b11_magic));
    sz = sizeof g_xr11;
    CHECK(xr11->GetPrivateData(g1, &sz, &g_xr11));
    xr11->Release(), b11->Release(), dxgid11->Release(), ctx11->Release(), d11->Release();

    // D3D10CoreCreateDevice: ID3D10Device <-> ID3D11Device <-> IDXGIDevice & ID3D10Buffer <-> ID3D11Buffer <-> IDXGIResource
    ID3D10Device *d10 = nullptr;
    CHECK(D3D10CoreCreateDevice(fac, adp, 0, D3D_FEATURE_LEVEL_10_0, &d10));
    ID3D11Device *d10_11 = nullptr;
    IDXGIDevice *dxgid10 = nullptr;
    CHECK(d10->QueryInterface(__uuidof(ID3D11Device), (void **)&d10_11));
    CHECK(d10->QueryInterface(__uuidof(IDXGIDevice), (void **)&dxgid10));
    uint32_t dev_magic = 0xCAFEBABEu, g_dxgi = 0, g_d10 = 0, g_d11 = 0;
    CHECK(d10_11->SetPrivateData(g1, sizeof dev_magic, &dev_magic));
    sz = sizeof g_dxgi;
    CHECK(dxgid10->GetPrivateData(g1, &sz, &g_dxgi));
    sz = sizeof g_d10;
    CHECK(d10->GetPrivateData(g1, &sz, &g_d10));
    uint32_t dev_magic2 = 0xFEEDFACEu;
    CHECK(d10->SetPrivateData(g2, sizeof dev_magic2, &dev_magic2));
    sz = sizeof g_d11;
    CHECK(d10_11->GetPrivateData(g2, &sz, &g_d11));

    D3D10_BUFFER_DESC bd10 = {256, D3D10_USAGE_DEFAULT, D3D10_BIND_VERTEX_BUFFER, 0, 0};
    ID3D10Buffer *b10 = nullptr;
    ID3D11Buffer *b10_11 = nullptr;
    IDXGIResource *xres = nullptr;
    CHECK(d10->CreateBuffer(&bd10, nullptr, &b10));
    CHECK(b10->QueryInterface(__uuidof(ID3D11Buffer), (void **)&b10_11));
    CHECK(b10->QueryInterface(__uuidof(IDXGIResource), (void **)&xres));
    uint32_t child_magic = 0x55AA55AAu, g_xr = 0, g_b11 = 0;
    CHECK(b10->SetPrivateData(g1, sizeof child_magic, &child_magic));
    sz = sizeof g_xr;
    CHECK(xres->GetPrivateData(g1, &sz, &g_xr));
    sz = sizeof g_b11;
    CHECK(b10_11->GetPrivateData(g1, &sz, &g_b11));

    xres->Release(), b10_11->Release(), b10->Release();
    dxgid10->Release(), d10_11->Release(), d10->Release();
    adp->Release(), fac->Release();

    printf("wave4 pdata %08lx %08lx/%u %08lx/%u %08lx/%u %d %08lx %08lx nullg:%08lx/%08lx/%08lx refs:%ld/%ld/%ld/%ld/%ld dxgi:%d c11:%d/%d c10:%d/%d/%d/%d/%d\n",
           (unsigned long)(unsigned)hr_null_sz,
           (unsigned long)(unsigned)hr_missing, sz_missing,
           (unsigned long)(unsigned)hr_query_sz, sz_query,
           (unsigned long)(unsigned)hr_short, sz_short,
           match12,
           (unsigned long)(unsigned)hr_erase1,
           (unsigned long)(unsigned)hr_erase2,
           (unsigned long)(unsigned)hr_null_guid_get,
           (unsigned long)(unsigned)hr_null_guid_set,
           (unsigned long)(unsigned)hr_null_guid_seti,
           r_after_set, r_after_get, r_after_overwrite, r_after_erase, r_after_destroy,
           got_tag == tag,
           g_dxgi11 == d11_magic, g_xr11 == b11_magic,
           g_dxgi == dev_magic, g_d10 == dev_magic, g_d11 == dev_magic2,
           g_xr == child_magic, g_b11 == child_magic);
}

static void TestQueueDesc(Gpu &gpu) {
    D3D12_COMMAND_QUEUE_DESC d0 = gpu.queue->GetDesc();
    bool same = true;
    for (int i = 0; i < 100; i++) {
        D3D12_COMMAND_QUEUE_DESC d = gpu.queue->GetDesc();
        same &= (d.Type == d0.Type && d.Priority == d0.Priority && d.Flags == d0.Flags && d.NodeMask == d0.NodeMask);
    }
    printf("wave4 qdesc %d type:%u prio:%d flags:%u node:%u\n",
           same, (unsigned)d0.Type, (int)d0.Priority, (unsigned)d0.Flags, (unsigned)d0.NodeMask);
}

#ifdef __APPLE__
#include <dlfcn.h>
namespace {
struct HeadlessMacdrv {
    struct WinData { void *hwnd, *cocoa_window, *cocoa_view, *client_cocoa_view; };
    using MsgFn = void *(*)(void *, void *);
    using MsgPtrFn = void *(*)(void *, void *, void *);
    using MsgBoolFn = void *(*)(void *, void *, signed char);
    using GetClassFn = void *(*)(const char *);
    using SelFn = void *(*)(const char *);
    static void *objc(const char *sym) { return dlsym(RTLD_DEFAULT, sym); }
    static void *nsview_alloc() {
        auto getClass = (GetClassFn)objc("objc_getClass");
        auto sel = (SelFn)objc("sel_registerName");
        auto msg0 = (MsgFn)objc("objc_msgSend");
        struct Rect { double x, y, w, h; };
        using MsgRectFn = void *(*)(void *, void *, Rect);
        auto msgRect = (MsgRectFn)objc("objc_msgSend");
        void *cls = getClass("NSView");
        void *v = msg0(cls, sel("alloc"));
        return msgRect(v, sel("initWithFrame:"), {0, 0, 128, 128});
    }
    static WinData *get_win_data(void *hwnd) {
        auto *d = new WinData{hwnd, nullptr, nullptr, nsview_alloc()};
        return d;
    }
    static void release_win_data(WinData *d) {
        auto sel = (SelFn)objc("sel_registerName");
        auto msg0 = (MsgFn)objc("objc_msgSend");
        if (d->client_cocoa_view) msg0(d->client_cocoa_view, sel("release"));
        delete d;
    }
    static void *create_metal_view(void *parent, void *dev) {
        auto getClass = (GetClassFn)objc("objc_getClass");
        auto sel = (SelFn)objc("sel_registerName");
        auto msg0 = (MsgFn)objc("objc_msgSend");
        auto msgPtr = (MsgPtrFn)objc("objc_msgSend");
        auto msgBool = (MsgBoolFn)objc("objc_msgSend");
        void *layer = msg0(getClass("CAMetalLayer"), sel("layer"));
        if (dev) msgPtr(layer, sel("setDevice:"), dev);
        void *view = nsview_alloc();
        msgBool(view, sel("setWantsLayer:"), 1);
        msgPtr(view, sel("setLayer:"), layer);
        (void)parent;
        return view;
    }
    static void *get_metal_layer(void *v) {
        auto sel = (SelFn)objc("sel_registerName");
        auto msg0 = (MsgFn)objc("objc_msgSend");
        return msg0(v, sel("layer"));
    }
    static void release_metal_view(void *v) {
        auto sel = (SelFn)objc("sel_registerName");
        auto msg0 = (MsgFn)objc("objc_msgSend");
        if (v) msg0(v, sel("release"));
    }
    static void on_main(void (^b)(void)) { b(); }
};
} // namespace
extern "C" __attribute__((visibility("default"))) const struct {
    void *init_display_devices;
    HeadlessMacdrv::WinData *(*get_win_data)(void *hwnd);
    void (*release_win_data)(HeadlessMacdrv::WinData *d);
    void *get_cocoa_window, *create_metal_device, *release_metal_device;
    void *(*view_create_metal_view)(void *view, void *device);
    void *(*view_get_metal_layer)(void *view);
    void (*view_release_metal_view)(void *view);
    void (*on_main_thread)(void (^b)(void));
} macdrv_functions = {
    nullptr,
    HeadlessMacdrv::get_win_data,
    HeadlessMacdrv::release_win_data,
    nullptr,
    nullptr,
    nullptr,
    HeadlessMacdrv::create_metal_view,
    HeadlessMacdrv::get_metal_layer,
    HeadlessMacdrv::release_metal_view,
    HeadlessMacdrv::on_main,
};
#endif

static void TestSwapChains(Gpu &gpu) {
    IDXGIFactory4 *fac = nullptr;
    CHECK(CreateDXGIFactory2(0, __uuidof(IDXGIFactory4), (void **)&fac));
    HWND hwnd = (HWND)(uintptr_t)0x4242;

    // D3D12 swapchain (BufferCount = 3)
    DXGI_SWAP_CHAIN_DESC1 scd = {};
    scd.Width = 64, scd.Height = 64, scd.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
    scd.SampleDesc.Count = 1, scd.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
    scd.BufferCount = 3, scd.SwapEffect = DXGI_SWAP_EFFECT_FLIP_DISCARD;
    IDXGISwapChain1 *sc1 = nullptr;
    CHECK(fac->CreateSwapChainForHwnd(gpu.queue, hwnd, &scd, nullptr, nullptr, &sc1));
    IDXGISwapChain3 *sc3 = nullptr;
    CHECK(sc1->QueryInterface(__uuidof(IDXGISwapChain3), (void **)&sc3));

    ID3D12Resource *b0 = nullptr, *b0_2 = nullptr, *bad = nullptr;
    IUnknown *b0_u = nullptr;
    CHECK(sc3->GetBuffer(0, __uuidof(ID3D12Resource), (void **)&b0));
    CHECK(sc3->GetBuffer(0, __uuidof(ID3D12Resource), (void **)&b0_2));
    CHECK(sc3->GetBuffer(0, __uuidof(IUnknown), (void **)&b0_u));
    HRESULT hr_bad_iid = sc3->GetBuffer(0, __uuidof(ID3D12Device), (void **)&bad);
    HRESULT hr_null_out = sc3->GetBuffer(0, __uuidof(ID3D12Resource), nullptr);
    HRESULT hr_oob_null_12 = sc3->GetBuffer(99, __uuidof(IUnknown), nullptr);
    bool same_buf = (b0 == b0_2) && (b0->GetDesc().Width == 64);

    UINT c0 = sc3->GetCurrentBackBufferIndex();
    UINT p0 = 99;
    HRESULT hr_null_pc = sc3->GetLastPresentCount(nullptr);
    CHECK(sc3->GetLastPresentCount(&p0));
    CHECK(sc3->Present(0, DXGI_PRESENT_TEST));
    UINT c_test = sc3->GetCurrentBackBufferIndex(), p_test = 99;
    CHECK(sc3->GetLastPresentCount(&p_test));

    for (int i = 0; i < 4; i++) CHECK(sc3->Present(0, 0));
    UINT c4 = sc3->GetCurrentBackBufferIndex(), p4 = 99;
    CHECK(sc3->GetLastPresentCount(&p4));

    // Release cached refs before ResizeBuffers(0, 128, 128)
    b0_u->Release(), b0_2->Release(), b0->Release();
    CHECK(sc3->ResizeBuffers(0, 128, 128, DXGI_FORMAT_UNKNOWN, 0));
    UINT c_res0 = sc3->GetCurrentBackBufferIndex(); // 4 % 3 == 1
    ID3D12Resource *b0_new = nullptr;
    CHECK(sc3->GetBuffer(0, __uuidof(ID3D12Resource), (void **)&b0_new));
    UINT64 w_after_res = b0_new->GetDesc().Width;
    b0_new->Release();

    CHECK(sc3->ResizeBuffers(2, 64, 64, DXGI_FORMAT_UNKNOWN, 0));
    UINT c_res2 = sc3->GetCurrentBackBufferIndex(); // 4 % 2 == 0

    BOOL fs = TRUE;
    IDXGIOutput *out = (IDXGIOutput *)1;
    CHECK(sc3->GetFullscreenState(nullptr, nullptr));
    CHECK(sc3->GetFullscreenState(&fs, nullptr));
    CHECK(sc3->GetFullscreenState(nullptr, &out));
    BOOL fs2 = TRUE;
    IDXGIOutput *out2 = (IDXGIOutput *)1;
    for (int i = 0; i < 50; i++) CHECK(sc3->GetFullscreenState(&fs2, &out2));

    sc3->Release(), sc1->Release();

    // D3D11 swapchain
    DXGI_SWAP_CHAIN_DESC d11_sd = {};
    d11_sd.BufferDesc.Width = 64, d11_sd.BufferDesc.Height = 64, d11_sd.BufferDesc.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
    d11_sd.SampleDesc.Count = 1, d11_sd.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT, d11_sd.BufferCount = 2;
    d11_sd.OutputWindow = hwnd, d11_sd.Windowed = TRUE, d11_sd.SwapEffect = DXGI_SWAP_EFFECT_FLIP_DISCARD;
    D3D_FEATURE_LEVEL fl = D3D_FEATURE_LEVEL_11_0;
    IDXGISwapChain *sc11 = nullptr;
    ID3D11Device *dev11 = nullptr;
    ID3D11DeviceContext *ctx11 = nullptr;
    CHECK(D3D11CreateDeviceAndSwapChain(nullptr, D3D_DRIVER_TYPE_HARDWARE, nullptr, 0, &fl, 1, D3D11_SDK_VERSION,
                                        &d11_sd, &sc11, &dev11, nullptr, &ctx11));
    IDXGISwapChain3 *sc11_3 = nullptr;
    CHECK(sc11->QueryInterface(__uuidof(IDXGISwapChain3), (void **)&sc11_3));
    ID3D11Texture2D *t0 = nullptr, *t0_again = nullptr;
    HRESULT hr_null_out_11 = sc11->GetBuffer(0, __uuidof(ID3D11Texture2D), nullptr);
    HRESULT hr_oob_null_11 = sc11->GetBuffer(99, __uuidof(IUnknown), nullptr);
    CHECK(sc11->GetBuffer(0, __uuidof(ID3D11Texture2D), (void **)&t0));
    CHECK(sc11->GetBuffer(0, __uuidof(ID3D11Texture2D), (void **)&t0_again));
    D3D11_TEXTURE2D_DESC td = {};
    t0->GetDesc(&td);
    bool same_t11 = (t0 == t0_again) && td.Width == 64;
    t0_again->Release(), t0->Release();

    UINT idx11_0 = sc11_3->GetCurrentBackBufferIndex();
    sc11->Present(0, DXGI_PRESENT_TEST);
    UINT pc11_test = 99;
    CHECK(sc11->GetLastPresentCount(&pc11_test));
    HRESULT hr_p11 = sc11->Present(0, 0);
    UINT pc11_1 = 99, idx11_1 = sc11_3->GetCurrentBackBufferIndex();
    CHECK(sc11->GetLastPresentCount(&pc11_1));
    CHECK(sc11->ResizeBuffers(0, 128, 128, DXGI_FORMAT_UNKNOWN, 0));
    CHECK(sc11->GetBuffer(0, __uuidof(ID3D11Texture2D), (void **)&t0));
    t0->GetDesc(&td);
    UINT w11_after = td.Width;
    t0->Release();
    BOOL fs11 = TRUE;
    CHECK(sc11->GetFullscreenState(&fs11, nullptr));

    sc11_3->Release(), sc11->Release(), ctx11->Release(), dev11->Release(), fac->Release();

    printf("wave4 sc12 same:%d bad:%08lx nullout:%08lx oobnull:%08lx nullpc:%08lx idx:%u/%u/%u/%u/%u pc:%u/%u/%u w:%llu fs:%d/%d/%p sc11 same:%d nullout:%08lx oobnull:%08lx idx:%u/%u pc:%u/%u(hr:%08lx) w:%u fs:%d\n",
           same_buf, (unsigned long)(unsigned)hr_bad_iid, (unsigned long)(unsigned)hr_null_out,
           (unsigned long)(unsigned)hr_oob_null_12, (unsigned long)(unsigned)hr_null_pc,
           c0, c_test, c4, c_res0, c_res2,
           p0, p_test, p4, (unsigned long long)w_after_res, fs, fs2, (void *)out2,
           same_t11, (unsigned long)(unsigned)hr_null_out_11, (unsigned long)(unsigned)hr_oob_null_11,
           idx11_0, idx11_1, pc11_test, pc11_1, (unsigned long)(unsigned)hr_p11, w11_after, fs11);
}

static void TestCachedGettersAndMap(Gpu &gpu) {
    ID3D12Resource *buf = gpu.Buffer(D3D12_HEAP_TYPE_UPLOAD, 4096, D3D12_RESOURCE_STATE_GENERIC_READ);
    ID3D12Resource *tex = gpu.Texture(Tex2D(4, 4, DXGI_FORMAT_R8G8B8A8_UNORM), D3D12_RESOURCE_STATE_COMMON);

    D3D12_GPU_VIRTUAL_ADDRESS va0 = buf->GetGPUVirtualAddress();
    bool va_buf_ok = (va0 != 0);
    bool va_tex_ok = true;
    for (int i = 0; i < 100; i++) {
        va_buf_ok &= (buf->GetGPUVirtualAddress() == va0);
        va_tex_ok &= (tex->GetGPUVirtualAddress() == 0);
    }

    UINT inc0 = gpu.device->GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
    bool inc_ok = (inc0 > 0);
    for (int i = 0; i < 100; i++)
        inc_ok &= (gpu.device->GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) == inc0);

    ID3D12DescriptorHeap *cpu_h = Heap(gpu, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, 8, false);
    ID3D12DescriptorHeap *vis_h = Heap(gpu, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, 8, true);
    bool hd_cpu_ok = true, hd_vis_ok = true, gs_cpu_ok = true, gs_vis_ok = true;
    D3D12_GPU_DESCRIPTOR_HANDLE gs0 = vis_h->GetGPUDescriptorHandleForHeapStart();
    gs_vis_ok = (gs0.ptr != 0);
    for (int i = 0; i < 100; i++) {
        D3D12_DESCRIPTOR_HEAP_DESC dcpu = cpu_h->GetDesc();
        D3D12_DESCRIPTOR_HEAP_DESC dvis = vis_h->GetDesc();
        hd_cpu_ok &= (dcpu.Type == D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV && dcpu.NumDescriptors == 8 &&
                      dcpu.Flags == D3D12_DESCRIPTOR_HEAP_FLAG_NONE && dcpu.NodeMask == 0);
        hd_vis_ok &= (dvis.Type == D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV && dvis.NumDescriptors == 8 &&
                      dvis.Flags == D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE && dvis.NodeMask == 0);
        gs_cpu_ok &= (cpu_h->GetGPUDescriptorHandleForHeapStart().ptr == 0);
        gs_vis_ok &= (vis_h->GetGPUDescriptorHandleForHeapStart().ptr == gs0.ptr);
    }

    void *p0 = nullptr;
    CHECK(buf->Map(0, nullptr, &p0));
    *(uint32_t *)p0 = 0xCAFE1234u;
    buf->Unmap(0, nullptr);
    bool map_ok = (p0 != nullptr);
    for (int i = 0; i < 100; i++) {
        void *p = nullptr;
        D3D12_RANGE rr = {0, 0};
        CHECK(buf->Map(0, &rr, &p));
        map_ok &= (p == p0 && *(uint32_t *)p == 0xCAFE1234u);
        buf->Unmap(0, nullptr);
    }
    void *pbad = nullptr;
    HRESULT hr_bad_sub = buf->Map(1, nullptr, &pbad);
    HRESULT hr_tex_map = tex->Map(0, nullptr, &pbad);

    vis_h->Release(), cpu_h->Release(), tex->Release(), buf->Release();
    printf("wave4 getters va:%d/%d inc:%d hd:%d/%d gs:%d/%d map:%d/%08lx/%08lx\n",
           va_buf_ok, va_tex_ok, inc_ok, hd_cpu_ok, hd_vis_ok, gs_cpu_ok, gs_vis_ok,
           map_ok, (unsigned long)(unsigned)hr_bad_sub, (unsigned long)(unsigned)hr_tex_map);
}

static void TestAsyncListAndParity(Gpu &gpu) {
    ID3D12CommandAllocator *al = nullptr;
    ID3D12GraphicsCommandList *cl = nullptr;
    CHECK(gpu.device->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT, __uuidof(ID3D12CommandAllocator),
                                             (void **)&al));
    CHECK(gpu.device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, al, nullptr,
                                        __uuidof(ID3D12GraphicsCommandList), (void **)&cl));

    HRESULT hr_reset_null_open = cl->Reset(nullptr, nullptr);
    HRESULT hr_reset_open = cl->Reset(al, nullptr);
    HRESULT hr_alloc_reset_rec = al->Reset();

    ID3D12Device4 *dev4 = nullptr;
    ID3D12GraphicsCommandList *cl1 = nullptr;
    CHECK(gpu.device->QueryInterface(__uuidof(ID3D12Device4), (void **)&dev4));
    CHECK(dev4->CreateCommandList1(0, D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_LIST_FLAG_NONE,
                                   __uuidof(ID3D12GraphicsCommandList), (void **)&cl1));
    HRESULT hr_cl1_close = cl1->Close();
    HRESULT hr_reset_active_alloc = cl1->Reset(al, nullptr);
    ID3D12GraphicsCommandList *cl_bad = nullptr;
    HRESULT hr_create_active_alloc = dev4->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, al, nullptr,
                                                             __uuidof(ID3D12GraphicsCommandList), (void **)&cl_bad);

    CHECK(cl->Close());
    HRESULT hr_double_close = cl->Close();
    HRESULT hr_reset_null_closed = cl->Reset(nullptr, nullptr);

    bool loop_ok = true;
    for (int i = 0; i < 50; i++) {
        loop_ok &= SUCCEEDED(al->Reset());
        loop_ok &= SUCCEEDED(cl->Reset(al, nullptr));
        loop_ok &= SUCCEEDED(cl->Close());
    }
    CHECK(cl1->Reset(al, nullptr));
    CHECK(cl1->Close());

    cl1->Release(), dev4->Release(), cl->Release(), al->Release();
    printf("wave4 list dclose:%08lx rnull:%08lx/%08lx ropen:%08lx arec:%08lx cl1c:%08lx ract:%08lx cact:%08lx loop:%d\n",
           (unsigned long)(unsigned)hr_double_close,
           (unsigned long)(unsigned)hr_reset_null_open,
           (unsigned long)(unsigned)hr_reset_null_closed,
           (unsigned long)(unsigned)hr_reset_open,
           (unsigned long)(unsigned)hr_alloc_reset_rec,
           (unsigned long)(unsigned)hr_cl1_close,
           (unsigned long)(unsigned)hr_reset_active_alloc,
           (unsigned long)(unsigned)hr_create_active_alloc,
           loop_ok);
}

int main() {
    Gpu gpu;
    TestDescriptors(gpu);
    TestPrivateData(gpu);
    TestQueueDesc(gpu);
    TestSwapChains(gpu);
    TestCachedGettersAndMap(gpu);
    TestAsyncListAndParity(gpu);
    return 0;
}
