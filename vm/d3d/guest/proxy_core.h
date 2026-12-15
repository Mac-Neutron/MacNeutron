/* C/C++ FFI contract for `mn-d3d-guest`'s `proxy` feature (`vm/d3d/guest/src/proxy/`). */
#pragma once

#include <stddef.h>
#include <stdint.h>

#define MN_PROXY_MAGIC 0x4433444Eu /* "ND3D" (same as MN_D3D_PROXY_MAGIC) */

#ifdef __cplusplus
extern "C" {
#endif

struct mn_res;
struct mn_d3d_window;
struct mn_d3d_action;

/* Guest proxy header matching `struct mn_proxy` in `proxy.h` and `struct mn_d3d_proxy_hdr` in `mn_d3d.h`. */
typedef struct MnProxy {
    const void *const *vtbl;
    uint32_t magic;
    int32_t iface;
    uint64_t handle;
    void *obj;
} MnProxy;

/* Callbacks supplied by the thin `proxy.cpp` COM/Win32 shell. */
typedef struct MnProxyCallbacks {
    int32_t (*iface_count)(void);
    int32_t (*iface_base)(int32_t iface);
    int32_t (*iface_of_iid)(const void *iid);
    const char *(*iface_name)(int32_t iface);
    const void *const *(*vtable_of)(int32_t derived_iface);
    int32_t (*d3d_call)(uint32_t id, uint32_t flags, void *params);
    uint32_t (*com_addref)(void *iface_ptr);
    uint32_t (*com_release)(void *iface_ptr);
    void (*end_pacing)(void *pacing);
    void (*free_wsi_saved)(void *wsi_saved);
} MnProxyCallbacks;

/* Snapshot of a CPU descriptor heap span across a handoff ClearUAV call. */
typedef struct MnSpanSnap {
    const void *span;
    uint64_t dirty;
    uint32_t inflight;
    uint32_t prev_extra_flags;
} MnSpanSnap;

/* Core runtime / dispatch / diagnostics */
void mn_proxy_init_callbacks(const MnProxyCallbacks *cb);
int32_t mn_proxy_hr(int32_t status);
int32_t mn_proxy_call(uint32_t id, uint32_t flags, void *params);
void mn_proxy_unhandled(uint32_t id, const char *name, int32_t refused);
uint8_t mn_proxy_is_device_removed(void);
uint8_t mn_proxy_tracing(void);
uint64_t mn_proxy_now_us(void);
const void *mn_proxy_iid(void);
uint8_t mn_proxy_is_ours(const void *object);

/* Object registry, COM identity, and multithread recording */
void *mn_proxy_out(uint64_t handle, int32_t iface, const void *riid, const uint64_t *ifaces);
void *mn_proxy_known(uint64_t handle, int32_t iface);
int32_t mn_proxy_query_interface(MnProxy *This, const void *riid, void **out);
uint32_t mn_proxy_add_ref(MnProxy *This);
uint32_t mn_proxy_release(MnProxy *This);
uint64_t mn_proxy_handle(const MnProxy *proxy);
int32_t mn_proxy_iface(const MnProxy *proxy);
void mn_proxy_mt_enter(void);
void mn_proxy_mt_leave(void);
uint8_t mn_proxy_mt_entered(void);
int32_t mn_proxy_record(MnProxy *This, uint32_t id, void *params, uint32_t (*get_ctx_type)(MnProxy *));
uint8_t mn_proxy_take_idle_fence(MnProxy *ctx, void **out_fence, uint64_t *out_value);
void *mn_proxy_install_idle_fence(MnProxy *ctx, void *fence);
MnProxy *mn_proxy_proxy_for_iface_name(MnProxy *proxy, const char *iface_name);

/* Private data */
int32_t mn_proxy_get_private_data(MnProxy *This, const void *guid, uint32_t *size, void *data);
int32_t mn_proxy_set_private_data(MnProxy *This, const void *guid, uint32_t size, const void *data);
int32_t mn_proxy_set_private_data_interface(MnProxy *This, const void *guid, const void *unknown);
int32_t mn_proxy_set_name_w(MnProxy *This, const uint16_t *name);

/* Descriptor heaps and async/handoff writes */
uint32_t mn_proxy_descriptor_inc(uint32_t heap_type);
void mn_proxy_set_descriptor_inc(uint32_t heap_type, uint32_t inc);
uint8_t mn_proxy_heap_start_cached(MnProxy *proxy, size_t *ret_ptr);
void mn_proxy_heap_start_record(MnProxy *proxy, uint64_t start_ptr, uint32_t heap_type,
                                uint32_t num_descriptors, uint32_t heap_flags, uint32_t inc);
void mn_proxy_call_descriptor_write(uint32_t call_id, uint64_t ptr_addr, uint32_t heap_type, void *params);
void mn_proxy_copy_descriptors(MnProxy *This, uint32_t ndst, const size_t *dst, const uint32_t *dst_sizes,
                               uint32_t nsrc, const size_t *src, const uint32_t *src_sizes,
                               uint32_t heap_type, uint32_t call_id);
void mn_proxy_copy_descriptors_simple(MnProxy *This, uint32_t count, size_t dst, size_t src,
                                      uint32_t heap_type, uint32_t call_id);
uint8_t mn_proxy_clear_uav_begin(uint64_t cpu_ptr, MnSpanSnap *out_snap);
void mn_proxy_clear_uav_end(const MnSpanSnap *snap, uint8_t claimed);

/* Dynamic pieces, subresources, blobs, PSO streams, feature checks, meta commands */
const void *mn_proxy_blob_pointer(MnProxy *proxy);
size_t mn_proxy_blob_size(MnProxy *proxy);
uint8_t mn_proxy_pack_subresources(const struct mn_res *r, const void *init, uint8_t **out_ptr, size_t *out_len);
void mn_proxy_free_bytes(uint8_t *ptr, size_t len);
void mn_proxy_set_res(MnProxy *proxy, const struct mn_res *r, uint64_t alloc);
uint8_t mn_proxy_get_res(MnProxy *proxy, struct mn_res *out);
uint64_t mn_proxy_alloc_of(MnProxy *resource);
uint8_t mn_proxy_piece_map(MnProxy *context, MnProxy *res, uint32_t sub, uint32_t map_type, void *mapped,
                           int32_t *out_hr, uint32_t id_get_pieces, uint32_t id_map11,
                           uint32_t (*get_ctx_type)(MnProxy *));
void mn_proxy_map11_fallback_note(MnProxy *context, MnProxy *res, uint32_t map_type);
uint8_t mn_proxy_unmap11(MnProxy *context, MnProxy *res, uint32_t sub, uint32_t id_use_piece,
                         uint32_t (*get_ctx_type)(MnProxy *));
void mn_proxy_finish_list_commit(MnProxy *context, MnProxy *list, uint8_t succeeded);
void mn_proxy_execute_list_invalidate(MnProxy *list);
int32_t mn_proxy_read_stream(const void *stream_desc, void *graphics_desc, void *compute_desc, uint8_t *out_compute);
int32_t mn_proxy_check_feature(MnProxy *This, uint32_t call_id, uint32_t feature, void *data, uint32_t size);
int32_t mn_proxy_meta_commands(uint32_t *count);
int32_t mn_proxy_meta_command_parameters(void);

/* Cached answers, fence mirrors, and swapchain/WSI state */
uint64_t mn_proxy_presents_count(void);
void mn_proxy_note_present(uint32_t flags);
void mn_proxy_note_queue_execute(void);
uint64_t mn_proxy_max_unshown_drawables(uint64_t default_max_unshown, uint8_t is_d3d12, uint8_t waitable_paced);
void mn_proxy_record_present_latency(uint64_t host_us, uint8_t had_unshown, uint8_t is_d3d12, uint8_t waitable_paced, uint8_t minimised, uint32_t flags);
uint8_t mn_proxy_frequency_get(MnProxy *proxy, uint64_t *out);
void mn_proxy_frequency_set(MnProxy *proxy, uint64_t freq);
uint8_t mn_proxy_resource_desc_get(MnProxy *proxy, void *out_desc);
void mn_proxy_resource_desc_set(MnProxy *proxy, const void *desc);
uint8_t mn_proxy_queue_desc_get(MnProxy *proxy, void *out_desc);
void mn_proxy_queue_desc_set(MnProxy *proxy, const void *desc);
uint8_t mn_proxy_video_memory_get(MnProxy *proxy, uint32_t node, uint32_t group, void *out_info, uint64_t *out_now);
void mn_proxy_video_memory_set(MnProxy *proxy, uint32_t group, const void *info, uint64_t now_val);
void mn_proxy_video_memory_invalidate(MnProxy *proxy);
void mn_proxy_set_mirror(MnProxy *proxy, uint64_t *mirror);
uint8_t mn_proxy_mirror_load(MnProxy *proxy, uint64_t *out_value);
void mn_proxy_mirror_store(MnProxy *proxy, uint64_t value);
void mn_proxy_set_latency(MnProxy *proxy, uint32_t latency);
uint32_t mn_proxy_get_latency(MnProxy *proxy);
void mn_proxy_set_pace(MnProxy *proxy, void *pace);
void *mn_proxy_get_pace(MnProxy *proxy);
void mn_proxy_bind_window(MnProxy *proxy, void *hwnd);
void *mn_proxy_window_of(MnProxy *proxy);
uint8_t mn_proxy_push_window(MnProxy *proxy, const struct mn_d3d_window *w, uint8_t only_if_changed);
int32_t mn_proxy_push_displays(const uint8_t *data, uint32_t len);
uint32_t mn_proxy_take_actions(struct mn_d3d_action *out_actions, uint32_t cap_count);
void mn_proxy_get_wsi_saved(MnProxy *proxy, void *out_state);
void mn_proxy_set_wsi_saved(MnProxy *proxy, const void *state);
void mn_proxy_set_wsi_saved_ptr(MnProxy *proxy, void *wsi_saved);
void *mn_proxy_get_wsi_saved_ptr(MnProxy *proxy);
int32_t mn_proxy_set_background(MnProxy *proxy, const float *rgba);
int32_t mn_proxy_get_background(MnProxy *proxy, float *rgba);
int32_t mn_proxy_set_source_size(MnProxy *proxy, uint32_t width, uint32_t height, uint32_t desc_width, uint32_t desc_height);
int32_t mn_proxy_get_source_size(MnProxy *proxy, uint32_t *width, uint32_t *height);
void mn_proxy_set_buffer_count(MnProxy *proxy, uint32_t count);
uint32_t mn_proxy_get_buffer_count(MnProxy *proxy);
void mn_proxy_resized(MnProxy *proxy, uint32_t count);
void mn_proxy_swapchain_presented(MnProxy *proxy, int32_t hr, uint32_t flags, uint8_t is_d3d12);
int32_t mn_proxy_last_present_count(MnProxy *proxy, uint32_t *count);
uint8_t mn_proxy_current_back_buffer_index(MnProxy *proxy, uint8_t is_d3d12, uint32_t *out_index);
void mn_proxy_clear_swapchain_buffers(MnProxy *proxy);
void *mn_proxy_take_cached_buffer(MnProxy *proxy, uint32_t index);
void mn_proxy_store_cached_buffer(MnProxy *proxy, uint32_t index, void *buf);
void mn_proxy_invalidate_fullscreen(MnProxy *proxy);
uint8_t mn_proxy_get_cached_fullscreen(MnProxy *proxy);
void mn_proxy_update_fullscreen_cache(MnProxy *proxy, uint8_t is_fullscreen);

#ifdef __cplusplus
}
#endif
