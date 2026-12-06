/* The marshaller (marshal.h): one walk over a slot's fields, depth first, on each side. The host reads every guest
 * value it checks from its own copy (params and regions), so nothing the guest changes in the ring afterwards reaches
 * a check; bulk bytes in the scratch blob are used in place. A special slot's own regions come right after the
 * params, before the generic ones. Every blob region a record names (how 3) gets exactly one MN_NOTIFY_REGION_FREE
 * from the host: when the Metal object made over it goes, or at once if the call fails. */
#include "marshal.h"
#include <stdatomic.h>
#include <stdio.h>
#include "cmdlist.h"
#include <stdlib.h>
#include <string.h>
#include "notify.h"
#include "winemetal_thunks.h"
#ifndef MN_WM_HOST
#include "../guest/transport.h"
#include "guest/galloc.h"
#endif
#ifndef MN_WM_GUEST
#include "../host/executor.h"
#endif

#define PAD8(n) (((n) + 7u) & ~(uint64_t)7)
#define NO_SLOT UINT32_MAX /* a call from another table (Direct3D forwarding's): no winemetal special */
#define MAX_DEPTH 4
#define STORAGE(options) ((uint64_t)(options) & 0xf0) /* MTLStorageMode << 4 */
#define STORAGE_PRIVATE 32u
#define STORAGE_MEMORYLESS 48u

static int is_ptr(uint8_t kind) {
    return kind == WMF_IN || kind == WMF_OUT || kind == WMF_INOUT || kind == WMF_STR_IN || kind == WMF_BLOB_PTR ||
           kind == WMF_WSTR_IN;
}

/* A guest wide string's bytes, its terminating unit included. */
static uint64_t wstr_len(const uint8_t *p) {
    uint64_t n = 0;
    for (;; n += MN_WM_GUEST_WCHAR) {
        uint32_t u = 0;
        memcpy(&u, p + n, MN_WM_GUEST_WCHAR);
        if (!u) return n + MN_WM_GUEST_WCHAR;
    }
}

static uint64_t read_count(const uint8_t *base, const struct mn_wm_field *f) {
    const uint8_t *at = base + f->count_offset;
    if (f->flags & WMF_DEREF) { /* the host's copy of it by now: the generator orders the count's field first */
        memcpy(&at, at, sizeof(const uint8_t *));
        if (!at) return 0;
    }
    switch (f->count_width) {
    case 1: return at[0];
    case 2: { uint16_t v; memcpy(&v, at, 2); return v; }
    case 4: { uint32_t v; memcpy(&v, at, 4); return v; }
    default: { uint64_t v; memcpy(&v, at, 8); return v; }
    }
}

/* The bytes a pointer field covers in base (a struct of this field's), or UINT64_MAX if it overflows. */
static uint64_t region_len(const uint8_t *base, const struct mn_wm_field *f, const void *ptr) {
    if (f->kind == WMF_STR_IN) return strlen(ptr) + 1;
    if (f->kind == WMF_WSTR_IN) return wstr_len(ptr);
    if (!(f->flags & WMF_ARRAY)) return f->size;
    uint64_t n = read_count(base, f);
    return f->size && n > UINT32_MAX / f->size ? UINT64_MAX : n * f->size;
}

static const struct mn_wm_nested *nested_of(const struct mn_wm_tables *t, const struct mn_wm_field *f) {
    if (!f->nested || f->kind == WMF_UNION) return NULL;
    return t ? &t->nested[f->nested - 1] : &mn_wm_nested[f->nested - 1];
}

/* A WMF_UNION's fields for the value its discriminant has in base, or NULL (a value without fields, or unknown). */
static const struct mn_wm_nested *variant_of(const struct mn_wm_tables *t, const struct mn_wm_field *f,
                                             const uint8_t *base) {
    if (!t || !t->unions || !f->nested) return NULL;
    const struct mn_wm_union *u = &t->unions[f->nested - 1];
    uint64_t d = read_count(base, f);
    for (unsigned i = 0; i < u->nvalues; i++)
        if (u->values[i] == d) return u->nested[i] ? &t->nested[u->nested[i] - 1] : NULL;
    return NULL;
}

/* ---- guest ---- */
#ifndef MN_WM_HOST /* macneutron-vm has no guest table */

uint32_t (*mn_wm_texture_format)(mn_handle texture);

/* A listener's notify queue, which the host's listener thread fills.
 * ponytail: it lives until the process ends (DXMT makes a couple per device). */
struct listener_queue { struct mn_blob blob; };

struct mn_notify *mn_wm_listener_queue(mn_handle h, uint64_t *blob_id) {
    uint64_t att = mn_gh_attached(h);
    if (MN_GH_TAG(att) != MN_GH_PTR) return NULL;
    struct listener_queue *l = (void *)(uintptr_t)MN_GH_VALUE(att);
    *blob_id = l->blob.blob_id;
    return l->blob.ptr;
}

/* The thread's scratch blob: a call's bulk data, reused once the call returns. A call that outgrows it keeps the old
 * one (its earlier regions are there) until it returns.
 * ponytail: a thread's scratch blob lives until the process ends. */
static _Thread_local struct { struct mn_blob cur, old; uint64_t used; } scr;

static void *scratch_alloc(uint64_t len, uint64_t *blob, uint64_t *off) {
    uint64_t at = (scr.used + 63) & ~63ull;
    if (!scr.cur.ptr || at > scr.cur.size || len > scr.cur.size - at) {
        uint64_t size = scr.cur.size * 2;
        if (size < len + 64) size = len + 64;
        if (size < (4u << 20)) size = 4u << 20;
        struct mn_blob b;
        if (mn_blob_alloc(size, &b)) return NULL;
        if (scr.used) {
            if (scr.old.ptr) mn_blob_free(&scr.old);
            scr.old = scr.cur;
        } else if (scr.cur.ptr) {
            mn_blob_free(&scr.cur);
        }
        scr.cur = b;
        at = 0;
    }
    scr.used = at + len;
    *blob = scr.cur.blob_id, *off = at;
    return (uint8_t *)scr.cur.ptr + at;
}

void mn_wm_forget(void) { memset(&scr, 0, sizeof scr); }

void mn_wm_scratch_done(void) {
    scr.used = 0;
    if (scr.old.ptr) {
        mn_blob_free(&scr.old);
        memset(&scr.old, 0, sizeof scr.old);
    }
}

NTSTATUS_T mn_wm_emit(struct mn_wm_out *o, const void *p, uint64_t n) {
    if (n > o->cap - o->len) return MN_STATUS_BUFFER_TOO_SMALL;
    memcpy(o->buf + o->len, p, n);
    memset(o->buf + o->len + n, 0, PAD8(n) - n);
    o->len += (uint32_t)PAD8(n);
    return 0;
}

#define emit mn_wm_emit
static NTSTATUS_T emit_hdr(struct mn_wm_out *o, uint64_t len, uint32_t how) {
    struct mn_wm_rhdr h = {(uint32_t)len, how};
    return len > UINT32_MAX ? MN_STATUS_BUFFER_TOO_SMALL : emit(o, &h, sizeof h);
}

NTSTATUS_T mn_wm_emit_none(struct mn_wm_out *o) { return emit_hdr(o, 0, MN_RH_NONE); }

/* len bytes at ptr that the host reads (IN, INOUT, strings) or writes (OUT): inline, or through the scratch blob.
 * *copy (if asked): where the record's copy of them is, or NULL (none: OUT, or NULL data). */
static NTSTATUS_T emit_data_at(struct mn_wm_out *o, const void *ptr, uint64_t len, uint8_t kind, uint8_t **copy) {
    if (copy) *copy = NULL;
    if (!ptr) return emit_hdr(o, 0, MN_RH_NONE);
    int back = kind == WMF_OUT || kind == WMF_INOUT;
    const void *src = NULL;
    NTSTATUS_T s;
    if (back ? len > MN_WM_SCRATCH_OUT : len > MN_WM_SCRATCH_IN) {
        uint64_t v[2];
        uint8_t *sp = scratch_alloc(len, &v[0], &v[1]);
        if (!sp) return MN_STATUS_UNSUCCESSFUL;
        if (kind != WMF_OUT) memcpy(sp, ptr, len);
        o->sync = 1; /* the scratch blob is free again once the call returns */
        src = sp;
        if ((s = emit_hdr(o, len, MN_RH_SCRATCH)) || (s = emit(o, v, sizeof v))) return s;
        if (copy && kind != WMF_OUT) *copy = sp;
    } else {
        if ((s = emit_hdr(o, len, MN_RH_INLINE))) return s;
        uint32_t at = o->len;
        if (kind != WMF_OUT && (s = emit(o, ptr, len))) return s;
        if (copy && kind != WMF_OUT) *copy = o->buf + at;
    }
    if (back) {
        if (o->nregions == MN_WM_MAX_REGIONS) return MN_STATUS_BUFFER_TOO_SMALL;
        o->regions[o->nregions++] = (struct mn_wm_region){(void *)ptr, src, (uint32_t)len, kind};
    }
    return 0;
}

NTSTATUS_T mn_wm_emit_data(struct mn_wm_out *o, const void *ptr, uint64_t len, uint8_t kind) {
    return emit_data_at(o, ptr, len, kind, NULL);
}

int (*mn_wm_guest_handle)(uint64_t value, mn_handle *h);

/* Room for len bytes the host reads, written in place: in the record, or in the scratch blob. */
static NTSTATUS_T emit_reserve(struct mn_wm_out *o, uint64_t len, uint8_t **dst) {
    NTSTATUS_T s;
    if (len > MN_WM_SCRATCH_IN) {
        uint64_t v[2];
        if (!(*dst = scratch_alloc(len, &v[0], &v[1]))) return MN_STATUS_UNSUCCESSFUL;
        o->sync = 1;
        if ((s = emit_hdr(o, len, MN_RH_SCRATCH))) return s;
        return emit(o, v, sizeof v);
    }
    if ((s = emit_hdr(o, len, MN_RH_INLINE))) return s;
    if (PAD8(len) > o->cap - o->len) return MN_STATUS_BUFFER_TOO_SMALL;
    *dst = o->buf + o->len;
    memset(*dst + len, 0, PAD8(len) - len);
    o->len += (uint32_t)PAD8(len);
    return 0;
}

/* 36-38: the encoder's list, flat (cmdlist.h). At most MN_WM_MAX_NODES nodes of known types: a longer list, or one
 * that loops, is refused. */
static NTSTATUS_T emit_list(unsigned slot, const struct wmtcmd_base *head, struct mn_wm_out *o) {
    unsigned ntypes;
    const struct mn_wm_node *tab = mn_wm_nodes(slot, &ntypes);
    uint64_t count = 0, nodes = 0, payloads = 0;
    for (const struct wmtcmd_base *n = head; n; n = n->next.ptr) {
        if (++count > MN_WM_MAX_NODES || n->type >= ntypes || !tab[n->type].size) return MN_STATUS_INVALID_PARAMETER;
        nodes += PAD8(tab[n->type].size);
        payloads += PAD8(mn_wm_node_payload(&tab[n->type], (const uint8_t *)n));
    }
    if (!count) return emit_hdr(o, 0, MN_RH_NONE);
    uint64_t total = 8 + nodes + payloads, at = 8, pat = 8 + nodes;
    uint8_t *w;
    NTSTATUS_T s = emit_reserve(o, total, &w);
    if (s) return s;
    uint32_t c32 = (uint32_t)count, zero = 0;
    memcpy(w, &c32, 4);
    memcpy(w + 4, &zero, 4);
    for (const struct wmtcmd_base *n = head; n && count--; n = n->next.ptr) {
        const struct mn_wm_node *t = &tab[n->type];
        if (PAD8(t->size) > 8 + nodes - at) return MN_STATUS_INVALID_PARAMETER; /* the list changed under us */
        memcpy(w + at, n, t->size);
        memset(w + at + t->size, 0, PAD8(t->size) - t->size);
        memset(w + at + 8, 0, 8); /* next */
        if (t->payload) {
            uint64_t len = mn_wm_node_payload(t, (const uint8_t *)n), off = ~0ull;
            const void *src;
            memcpy(&src, (const uint8_t *)n + t->payload, sizeof src);
            if (len) {
                if (!src || PAD8(len) > total - pat) return MN_STATUS_INVALID_PARAMETER;
                memcpy(w + pat, src, len);
                memset(w + pat + len, 0, PAD8(len) - len);
                off = pat;
                pat += PAD8(len);
            }
            memcpy(w + at + t->payload, &off, 8);
        }
        at += PAD8(t->size);
    }
    return 0;
}

/* Blob memory the host maps in place (len 0: a holder of region with no memory of its own); held for the host. */
static NTSTATUS_T emit_hold(struct mn_wm_out *o, uint64_t len, uint64_t blob, uint64_t off, uint64_t region) {
    if (o->nholds == MN_WM_MAX_HOLDS) return MN_STATUS_INVALID_PARAMETER;
    uint64_t v[3] = {blob, off, region};
    NTSTATUS_T s = emit_hdr(o, len, MN_RH_BLOB);
    if (!s) s = emit(o, v, sizeof v);
    if (s) return s;
    mn_ghold(region);
    o->holds[o->nholds++] = region;
    return 0;
}

/* copy: where base's bytes are in the record (or the scratch blob), for Direct3D's tables (t), whose handles are the
 * guest's proxies until mn_wm_guest_handle gives their handles there; NULL for none. */
static NTSTATUS_T pack_fields(struct mn_wm_out *o, const struct mn_wm_tables *t, const struct mn_wm_field *fields,
                              unsigned n, const uint8_t *base, uint8_t *copy, int depth) {
    if (depth > MAX_DEPTH) return MN_STATUS_INVALID_PARAMETER;
    for (unsigned i = 0; i < n; i++) {
        const struct mn_wm_field *f = &fields[i];
        if (f->kind == WMF_UNION) {
            const struct mn_wm_nested *v = variant_of(t, f, base);
            NTSTATUS_T s = v ? pack_fields(o, t, v->fields, v->nfields, base + f->offset, copy ? copy + f->offset : NULL,
                                           depth + 1)
                             : 0;
            if (s) return s;
            continue;
        }
        if (f->kind == WMF_HANDLE_IN && t && copy && mn_wm_guest_handle) {
            uint64_t v;
            mn_handle h;
            memcpy(&v, base + f->offset, sizeof v);
            if (mn_wm_guest_handle(v, &h)) return MN_STATUS_INVALID_HANDLE;
            memcpy(copy + f->offset, &h, sizeof h);
            continue;
        }
        if (!is_ptr(f->kind)) continue;
        const uint8_t *ptr;
        memcpy(&ptr, base + f->offset, sizeof ptr);
        NTSTATUS_T s;
        uint64_t len = ptr ? region_len(base, f, ptr) : 0;
        if (f->kind == WMF_BLOB_PTR) {
            uint64_t id, blob, off;
            if (!ptr) s = emit_hdr(o, 0, MN_RH_NONE);
            else if (mn_glookup(ptr, len ? len : 1, &id, &blob, &off) || off % MN_PAGE) s = MN_STATUS_INVALID_PARAMETER;
            else s = emit_hold(o, len, blob, off, id);
            if (s) return s;
            continue;
        }
        uint8_t *at;
        if ((s = emit_data_at(o, ptr, len, f->kind, &at))) return s;
        const struct mn_wm_nested *nest = ptr ? nested_of(t, f) : NULL;
        uint64_t elem = f->flags & WMF_ARRAY ? f->size : len;
        for (uint64_t e = 0; nest && elem && e < len / elem; e++)
            if ((s = pack_fields(o, t, nest->fields, nest->nfields, ptr + e * elem, at ? at + e * elem : NULL,
                                 depth + 1)))
                return s;
    }
    return 0;
}

/* A special's own regions, right after the params; and for 18, the memory a CPU-visible buffer gets. */
static NTSTATUS_T guest_special(unsigned slot, uint8_t *params, struct mn_wm_out *o) {
    switch (slot) {
    case 18: {
        struct unixcall_mtldevice_newbuffer *a = (void *)params;
        struct WMTBufferInfo *info = a->info.ptr;
        if (!info) return MN_STATUS_INVALID_PARAMETER;
        uint64_t st = STORAGE(info->options);
        if (info->memory.ptr || st == STORAGE_PRIVATE || st == STORAGE_MEMORYLESS) return 0;
        struct mn_region r; /* the buffer handle owns it */
        if (mn_galloc(info->length, &r)) return MN_STATUS_UNSUCCESSFUL;
        mn_gh_attach(o->outs[0], MN_GH_REGION | r.id);
        info->memory.ptr = r.ptr;
        return 0;
    }
    case 138: {
        struct unixcall_mtldevice_newheap *a = (void *)params;
        const struct WMTHeapInfo *info = a->info.ptr;
        if (!info) return MN_STATUS_INVALID_PARAMETER;
        uint64_t st = STORAGE(info->options);
        if (st == STORAGE_PRIVATE || st == STORAGE_MEMORYLESS) return emit_hdr(o, 0, MN_RH_NONE); /* a real heap */
        struct mn_region r; /* emulated over our memory: the heap handle owns it */
        uint64_t id, blob, off;
        if (mn_galloc(info->size, &r) || mn_glookup(r.ptr, 1, &id, &blob, &off)) return MN_STATUS_UNSUCCESSFUL;
        mn_gh_attach(o->outs[0], MN_GH_REGION | r.id);
        return emit_hold(o, r.len, blob, off, r.id);
    }
    case 141:
    case 142: {
        mn_handle heap;
        memcpy(&heap, params, sizeof heap); /* both structs start with it */
        uint64_t att = mn_gh_attached(heap);
        if (MN_GH_TAG(att) != MN_GH_REGION) return slot == 141 ? emit_hdr(o, 0, MN_RH_NONE) : 0;
        if (slot == 142) return MN_STATUS_NOT_SUPPORTED; /* D3D12 puts textures in default (Private) heaps */
        struct unixcall_mtlheap_newbuffer *a = (void *)params;
        struct WMTBufferInfo *info = a->info.ptr;
        uint8_t *base = mn_gptr(MN_GH_VALUE(att));
        if (!info || !base) return MN_STATUS_INVALID_PARAMETER;
        o->fix = &info->memory; /* the buffer's memory, once the host made it */
        o->fix_value = (uintptr_t)(base + a->offset);
        return emit_hold(o, 0, 0, 0, MN_GH_VALUE(att)); /* the buffer holds the heap's region */
    }
    case 36:
    case 37:
    case 38: return emit_list(slot, ((struct unixcall_generic_obj_cmd_noret *)params)->cmd_head.ptr, o);
    case 108: { /* its notify queue, whose blob id comes first */
        struct listener_queue *l = calloc(1, sizeof *l);
        if (!l || mn_blob_alloc(MN_NOTIFY_BYTES, &l->blob)) {
            free(l);
            return MN_STATUS_UNSUCCESSFUL;
        }
        memset(l->blob.ptr, 0, MN_NOTIFY_BYTES);
        mn_gh_attach(o->outs[0], MN_GH_PTR | (uintptr_t)l);
        uint64_t id = l->blob.blob_id;
        return mn_wm_emit_data(o, &id, sizeof id, WMF_IN);
    }
    case 98: return mn_wm_constants_emit(params, o);
    case 71: { /* the guest's own device value goes back in place of the host's (none comes) */
        struct WMTLayerProps *props = ((struct unixcall_generic_obj_ptr_noret *)params)->arg.ptr;
        if (!props) return MN_STATUS_INVALID_PARAMETER;
        o->fix = &props->device;
        o->fix_value = props->device;
        return 0;
    }
    case 73:  /* releasing a view (milestone 4c) */
    case 110: /* destroying it is its release: the host unbinds it too */
    case 160: { /* retiring an attached view: off the window, never parked on the VM */
        mn_handle h;
        memcpy(&h, params, sizeof h);
        return mn_gh_release(h) < 0 ? MN_STATUS_INVALID_HANDLE : 0;
    }
    case 45:
    case 145: {
        struct unixcall_mtltexture_replaceregion *a = (void *)params;
        uint32_t fmt = mn_wm_texture_format ? mn_wm_texture_format(a->texture) : 0;
        uint64_t ext = fmt ? mn_wm_region_extent(fmt, a->size.width, a->size.height, a->size.depth, a->bytes_per_row,
                                                 a->bytes_per_image)
                           : UINT64_MAX;
        if (ext == UINT64_MAX) return MN_STATUS_INVALID_PARAMETER;
        return mn_wm_emit_data(o, ext ? a->data.ptr : NULL, ext, slot == 45 ? WMF_IN : WMF_OUT);
    }
    default:
        return 0;
    }
}

void mn_wm_unwind(const struct mn_wm_out *out, int reached_host) {
    for (unsigned i = 0; i < out->nouts; i++) {
        mn_gh_drop(out->outs[i]);
        if (out->out_at[i]) memset(out->out_at[i], 0, sizeof(mn_handle)); /* the caller sees no handle */
    }
    mn_wm_enumerate_unwind(); /* slot 91's handles aren't outs: the host binds as many as it reads */
    if (!reached_host) /* else the host frees each region the record named */
        for (unsigned i = 0; i < out->nholds; i++) mn_gunhold(out->holds[i]);
    mn_wm_scratch_done();
}

static NTSTATUS_T pack(const struct mn_wm_call *c, unsigned slot, void *params, struct mn_wm_out *out);

NTSTATUS_T mn_wm_pack(unsigned slot, void *params, struct mn_wm_out *out) {
    if (slot >= MN_WM_SLOTS) return MN_STATUS_INVALID_PARAMETER;
    return pack(&mn_wm_calls[slot], slot, params, out);
}

NTSTATUS_T mn_wm_pack_call(const struct mn_wm_call *c, void *params, struct mn_wm_out *out) {
    return pack(c, NO_SLOT, params, out);
}

static NTSTATUS_T pack(const struct mn_wm_call *c, unsigned slot, void *params, struct mn_wm_out *out) {
    out->len = 0, out->nouts = 0, out->nregions = 0, out->nholds = 0, out->fix = NULL;
    out->sync = c->mode == MN_WM_SYNC;
    if (c->mode == MN_WM_REFUSED || c->mode == MN_WM_LOCAL) return c->refuse_status;
    if (c->special == MN_SP_RETAIN || c->special == MN_SP_RELEASE) {
        mn_handle h;
        memcpy(&h, params, sizeof h);
        if ((c->special == MN_SP_RETAIN ? mn_gh_retain(h) : mn_gh_release(h)) < 0) return MN_STATUS_INVALID_HANDLE;
        return emit(out, &h, sizeof h);
    }
    if (c->special == MN_SP_SM50) return mn_wm_sm50_pack(slot, params, out);
    if (c->special == MN_SP_ENUMERATE) return mn_wm_enumerate_pack(params, out);
    for (unsigned i = 0; i < c->nfields; i++) {
        const struct mn_wm_field *f = &c->fields[i];
        if (f->kind != WMF_HANDLE_OUT) continue;
        mn_handle h = out->nouts < MN_WM_MAX_OUTS ? mn_gh_alloc((enum mn_own)f->own) : 0;
        if (!h) {
            mn_wm_unwind(out, 0);
            return MN_STATUS_UNSUCCESSFUL;
        }
        if (f->hkind == MN_HK_POOL) mn_gh_pool_push(h);
        out->out_at[out->nouts] = (uint8_t *)params + f->offset;
        out->outs[out->nouts++] = h;
        memcpy((uint8_t *)params + f->offset, &h, sizeof h);
    }
    uint32_t at = out->len;
    NTSTATUS_T s = emit(out, params, c->params_size);
    if (!s && slot != NO_SLOT) s = guest_special(slot, params, out);
    if (!s) s = pack_fields(out, c->tables, c->fields, c->nfields, params, out->buf + at, 0);
    if (s) mn_wm_unwind(out, 0);
    return s;
}

NTSTATUS_T mn_wm_unpack(unsigned slot, void *params, const struct mn_wm_out *out, const void *reply, uint32_t len) {
    const struct mn_wm_call *c = &mn_wm_calls[slot];
    if (c->special == MN_SP_SM50) return mn_wm_sm50_unpack(slot, params, out, reply, len);
    if (c->special == MN_SP_ENUMERATE) return mn_wm_enumerate_unpack(params, out, reply, len);
    return mn_wm_unpack_call(c, params, out, reply, len);
}

NTSTATUS_T mn_wm_unpack_call(const struct mn_wm_call *c, void *params, const struct mn_wm_out *out, const void *reply,
                             uint32_t len) {
    const uint8_t *r = reply;
    uint64_t pos = PAD8(c->params_size);
    if (len < pos) {
        mn_wm_unwind(out, 1);
        return MN_STATUS_UNSUCCESSFUL;
    }
    memcpy(params, r, c->params_size);
    mn_handle first = 0;
    for (unsigned i = 0, k = 0; i < c->nfields; i++) {
        const struct mn_wm_field *f = &c->fields[i];
        if (f->kind != WMF_HANDLE_OUT) continue;
        mn_handle h;
        memcpy(&h, (uint8_t *)params + f->offset, sizeof h);
        if (!h) mn_gh_drop(out->outs[k]);
        if (!k++) first = h;
    }
    NTSTATUS_T s = mn_wm_copy_back(out, r, len, pos);
    if (out->fix && (first || c->special == MN_SP_LAYER)) memcpy(out->fix, &out->fix_value, sizeof out->fix_value);
    mn_wm_scratch_done();
    return s;
}

/* The regions a reply carries, from pos, back to the memory they came from. */
NTSTATUS_T mn_wm_copy_back(const struct mn_wm_out *out, const uint8_t *r, uint32_t len, uint64_t pos) {
    for (unsigned i = 0; i < out->nregions; i++) {
        struct mn_wm_rhdr h;
        if (len < pos || len - pos < sizeof h) return MN_STATUS_UNSUCCESSFUL;
        memcpy(&h, r + pos, sizeof h);
        pos += sizeof h;
        uint32_t n = h.len < out->regions[i].len ? h.len : out->regions[i].len;
        if (h.how == MN_RH_INLINE) {
            if (h.len > len - pos) return MN_STATUS_UNSUCCESSFUL;
            memcpy(out->regions[i].ptr, r + pos, n);
            pos += PAD8(h.len);
        } else if (h.how == MN_RH_SCRATCH && out->regions[i].scratch) {
            memcpy(out->regions[i].ptr, out->regions[i].scratch, n);
        }
    }
    return 0;
}

#endif

/* ---- host ---- */
#ifndef MN_WM_GUEST /* the guest's winemetal.so has no host table and no winemetal to call */

static int is_string(uint8_t kind) { return kind == WMF_STR_IN || kind == WMF_WSTR_IN; }

/* The specials each side has code for so far (Tasks 6-8 add the rest). */
static inline int ready(uint8_t sp) { return sp != MN_SP_RETAIN && sp != MN_SP_RELEASE; } /* every special has its code */

/* The marshaller's memory per ring (ring_state word 1): chunks, so that pointers into it stay valid for a call, and
 * the scratch blobs the call uses, held until the next call (a blob the guest frees meanwhile stays mapped). */
struct chunk { struct chunk *next; size_t cap, used; _Alignas(16) uint8_t data[]; };
#define ARENA_HOLDS 4
struct arena { struct chunk *head; unsigned nholds; uint64_t held[ARENA_HOLDS]; void *holds[ARENA_HOLDS]; };
#define CHUNK_BYTES (1u << 20)

static struct arena *arena_of(void *ring) {
    struct arena **slot = (struct arena **)ring + 1;
    if (!*slot) *slot = calloc(1, sizeof **slot);
    return *slot;
}

static void arena_reset(struct arena *a) {
    while (a->nholds) mn_executor_blob_release(a->holds[--a->nholds]);
    while (a->head && a->head->next) { /* the oldest chunk stays */
        struct chunk *c = a->head;
        a->head = c->next;
        free(c);
    }
    if (a->head) a->head->used = 0;
}

static void *arena_alloc(struct arena *a, size_t n) {
    struct chunk *c = a->head;
    size_t at = c ? (c->used + 15) & ~(size_t)15 : 0;
    if (!c || at > c->cap || n > c->cap - at) {
        size_t cap = n + 16 > CHUNK_BYTES ? n + 16 : CHUNK_BYTES;
        if (!(c = malloc(sizeof *c + cap))) return NULL;
        *c = (struct chunk){a->head, cap, 0};
        a->head = c;
        at = 0;
    }
    c->used = at + n;
    return c->data + at;
}

void *mn_wm_alloc(struct mn_wm_state *k, size_t n) { return arena_alloc(k->arena, n); }

/* [offset, offset + len) of a scratch blob, which the call's arena holds; a call names a few blobs at most. */
static uint8_t *scratch_of(struct mn_wm_state *k, uint64_t blob, uint64_t offset, uint64_t len) {
    struct arena *a = k->arena;
    unsigned i = 0;
    while (i < a->nholds && a->held[i] != blob) i++;
    if (i == ARENA_HOLDS) return NULL;
    void *hold, *p = mn_executor_blob_hold(k->c->ctx_id, blob, offset, len, &hold);
    if (!p) return NULL;
    if (i < a->nholds) {
        mn_executor_blob_release(hold); /* already held for this call */
    } else {
        a->held[i] = blob, a->holds[i] = hold;
        a->nholds++;
    }
    return p;
}

void mn_wm_ring_end(void *ring) {
    struct arena **slot = (struct arena **)ring + 1;
    if (*slot) {
        arena_reset(*slot);
        free((*slot)->head);
        free(*slot);
    }
    *slot = NULL;
}

/* The record's next region as host memory (*host NULL for a NULL pointer), and its length. want: the length the
 * struct's own fields give (UINT64_MAX: any). copy: the host reads values out of it, so it gets its own copy; bulk
 * bytes in the scratch blob are otherwise used in place. */
static NTSTATUS_T take_data(struct mn_wm_state *k, const struct mn_wm_field *f, uint8_t kind, uint64_t want, int copy,
                            uint8_t **host, uint32_t *len) {
    struct mn_wm_rhdr h;
    *host = NULL, *len = 0;
    if (k->len - k->pos < sizeof h) return MN_STATUS_INVALID_PARAMETER;
    memcpy(&h, k->rec + k->pos, sizeof h);
    k->pos += sizeof h;
    if (h.how == MN_RH_NONE) return 0;
    if ((want != UINT64_MAX && h.len != want) || (is_string(kind) && !h.len)) return MN_STATUS_INVALID_PARAMETER;
    const uint8_t *src = NULL;
    uint8_t *scratch = NULL;
    if (h.how == MN_RH_INLINE) {
        if (kind != WMF_OUT) {
            if (h.len > k->len - k->pos) return MN_STATUS_INVALID_PARAMETER;
            src = k->rec + k->pos;
            k->pos += (uint32_t)PAD8(h.len);
        } else if (h.len > MN_REPLY_BYTES - 1024 - k->out_bytes) { /* the params come first */
            return MN_STATUS_BUFFER_TOO_SMALL;
        }
    } else if (h.how == MN_RH_SCRATCH) {
        uint64_t v[2];
        if (k->len - k->pos < sizeof v) return MN_STATUS_INVALID_PARAMETER;
        memcpy(v, k->rec + k->pos, sizeof v);
        k->pos += sizeof v;
        if (!(scratch = scratch_of(k, v[0], v[1], h.len))) return MN_STATUS_INVALID_PARAMETER;
        src = scratch;
    } else {
        return MN_STATUS_INVALID_PARAMETER;
    }
    const int inline_ro = !copy && kind == WMF_IN && src != NULL && h.len > 0 && ((uintptr_t)src & 7) == 0;
    uint8_t *dst = scratch && !copy ? scratch : inline_ro ? (uint8_t *)src : arena_alloc(k->arena, h.len ? h.len : 1);
    if (!dst) return MN_STATUS_UNSUCCESSFUL;
    if (dst != scratch && !inline_ro) {
        if (src && kind != WMF_OUT) memcpy(dst, src, h.len);
        else memset(dst, 0, h.len);
    }
    if (kind == WMF_STR_IN && dst[h.len - 1]) return MN_STATUS_INVALID_PARAMETER;
    if (kind == WMF_WSTR_IN) { /* the guest's units, NUL-terminated, as the host's wchar_t */
        uint32_t units = h.len / MN_WM_GUEST_WCHAR, last = 0;
        if (h.len % MN_WM_GUEST_WCHAR) return MN_STATUS_INVALID_PARAMETER;
        memcpy(&last, dst + h.len - MN_WM_GUEST_WCHAR, MN_WM_GUEST_WCHAR);
        if (last) return MN_STATUS_INVALID_PARAMETER;
        uint32_t *w = arena_alloc(k->arena, units * sizeof *w);
        if (!w) return MN_STATUS_UNSUCCESSFUL;
        uint32_t n = 0;
        for (uint32_t i = 0; i < units; i++) {
            uint32_t c = 0, d = 0;
            memcpy(&c, dst + i * MN_WM_GUEST_WCHAR, MN_WM_GUEST_WCHAR);
            if (MN_WM_GUEST_WCHAR == 2 && c >= 0xd800 && c < 0xdc00 && i + 1 < units) {
                memcpy(&d, dst + (i + 1) * MN_WM_GUEST_WCHAR, 2);
                if (d >= 0xdc00 && d < 0xe000) c = 0x10000 + ((c - 0xd800) << 10) + (d - 0xdc00), i++;
            }
            w[n++] = c;
        }
        dst = (uint8_t *)w;
    }
    if (kind == WMF_OUT || kind == WMF_INOUT) {
        if (k->nregions == MN_WM_MAX_REGIONS) return MN_STATUS_INVALID_PARAMETER;
        k->regions[k->nregions++] = (struct mn_wm_hregion){dst, src, scratch, h.len, kind, (uint8_t)h.how, f};
        k->out_bytes += sizeof h + (h.how == MN_RH_INLINE ? (uint32_t)PAD8(h.len) : 0);
    }
    *host = dst, *len = h.len;
    return 0;
}

NTSTATUS_T mn_wm_take(struct mn_wm_state *k, uint8_t kind, uint64_t want, int copy, uint8_t **host, uint32_t *len) {
    return take_data(k, NULL, kind, want, copy, host, len);
}

mn_handle mn_wm_bind_out(struct mn_wm_state *k, mn_handle h, enum mn_hkind kind, void *obj, enum mn_own own) {
    if (!obj) return 0;
    if (own == MN_OWN_AUTORELEASED || own == MN_OWN_BORROWED) mn_wm_invoke(0, &obj);
    if (!mn_ht_bind(k->c->ht, k->ring, h, kind, obj, own)) return h;
    mn_wm_release_object(kind, obj);
    return 0;
}

/* The record's next region as blob memory (how 3), held; *x NULL for none. want: its length, or UINT64_MAX. */
static NTSTATUS_T take_blob(struct mn_wm_state *k, uint64_t want, struct mn_wm_hold **x) {
    struct mn_wm_rhdr h;
    uint64_t v[3];
    *x = NULL;
    if (k->len - k->pos < sizeof h) return MN_STATUS_INVALID_PARAMETER;
    memcpy(&h, k->rec + k->pos, sizeof h);
    k->pos += sizeof h;
    if (h.how == MN_RH_NONE) return 0;
    if (h.how != MN_RH_BLOB || k->len - k->pos < sizeof v || k->nholds == MN_WM_MAX_HOLDS)
        return MN_STATUS_INVALID_PARAMETER;
    memcpy(v, k->rec + k->pos, sizeof v);
    k->pos += sizeof v;
    /* Recorded before anything can fail: its region gets its MN_NOTIFY_REGION_FREE whatever happens next. */
    struct mn_wm_hold *d = &k->holds[k->nholds++];
    *d = (struct mn_wm_hold){.blob = v[0], .offset = v[1], .len = h.len, .region = v[2]};
    *x = d;
    if (want != UINT64_MAX && h.len != want) return MN_STATUS_INVALID_PARAMETER;
    if (!h.len) return 0;
    if (v[1] % MN_PAGE) return MN_STATUS_INVALID_PARAMETER;
    uint64_t span = ((uint64_t)h.len + MN_PAGE - 1) / MN_PAGE * MN_PAGE;
    d->ptr = mn_executor_blob_hold(k->c->ctx_id, v[0], v[1], span, &d->hold);
    return d->ptr ? 0 : MN_STATUS_INVALID_PARAMETER;
}

/* Translates and copies one struct's fields in place (base is the host's copy); regions come from the record. A
 * handle that doesn't translate fails the call, but only after every region was read: so is each blob region's. */
/* A handle field the table refuses: which, for the first 32 of the context (the executor's own line names only the
 * slot). */
static void bad_field(const struct mn_wm_state *k, const struct mn_wm_field *f, mn_handle h) {
    if (atomic_fetch_add(&k->c->refused_said, 1) >= 32) return;
    fprintf(stderr, "mn-wm: context %u slot %u (%s) field at %u: handle %#llx is not bound (released, never bound, or "
            "another kind)\n", k->c->ctx_id, k->slot, k->call->name ? k->call->name : "?", f->offset,
            (unsigned long long)h);
}

static NTSTATUS_T unpack_fields(struct mn_wm_state *k, const struct mn_wm_field *fields, unsigned n, uint8_t *base,
                                int depth) {
    if (depth > MAX_DEPTH) return MN_STATUS_INVALID_PARAMETER;
    const struct mn_wm_tables *t = k->call->tables;
    for (unsigned i = 0; i < n; i++) {
        const struct mn_wm_field *f = &fields[i];
        NTSTATUS_T s;
        if (f->kind == WMF_UNION) {
            const struct mn_wm_nested *v = variant_of(t, f, base);
            if (v && (s = unpack_fields(k, v->fields, v->nfields, base + f->offset, depth + 1))) return s;
            continue;
        }
        if (f->kind == WMF_HANDLE_IN) {
            mn_handle h;
            memcpy(&h, base + f->offset, sizeof h);
            if (!h) continue;
            int ok;
            void *obj = mn_ht_get(k->c->ht, h, (enum mn_hkind)f->hkind, &ok);
            if (!ok && !k->status) {
                k->status = MN_STATUS_INVALID_HANDLE;
                bad_field(k, f, h);
            }
            memcpy(base + f->offset, &obj, sizeof obj);
            continue;
        }
        if (f->kind == WMF_BLOB_PTR) {
            struct mn_wm_hold *x;
            if ((s = take_blob(k, region_len(base, f, NULL), &x))) return s;
            void *p = x ? x->ptr : NULL;
            memcpy(base + f->offset, &p, sizeof p);
            continue;
        }
        if (!is_ptr(f->kind)) continue;
        uint8_t *host;
        uint32_t len;
        uint64_t want = is_string(f->kind) ? UINT64_MAX : region_len(base, f, NULL);
        int copy = f->nested || is_string(f->kind) || !(f->flags & WMF_ARRAY);
        if ((s = take_data(k, f, f->kind, want, copy, &host, &len))) return s;
        memcpy(base + f->offset, &host, sizeof host);
        const struct mn_wm_nested *nest = host ? nested_of(t, f) : NULL;
        uint64_t elem = f->flags & WMF_ARRAY ? f->size : len;
        for (uint64_t e = 0; nest && elem && e < len / elem; e++)
            if ((s = unpack_fields(k, nest->fields, nest->nfields, host + e * elem, depth + 1))) return s;
    }
    return 0;
}

/* One element's handle and pointer fields back to the guest's values (a union's: its variant's). */
static void restore_fields(const struct mn_wm_tables *t, const struct mn_wm_nested *nest, uint8_t *dst,
                           const uint8_t *guest, int depth) {
    for (unsigned i = 0; nest && depth <= MAX_DEPTH && i < nest->nfields; i++) {
        const struct mn_wm_field *g = &nest->fields[i];
        if (g->kind == WMF_UNION)
            restore_fields(t, variant_of(t, g, guest), dst + g->offset, guest + g->offset, depth + 1);
        else if (g->kind == WMF_HANDLE_IN || is_ptr(g->kind))
            memcpy(dst + g->offset, guest + g->offset, 8);
    }
}

/* A region the host wrote, with the guest's own values back in its handle and pointer fields. */
static void restore(const struct mn_wm_tables *t, uint8_t *dst, const uint8_t *guest, const struct mn_wm_field *f,
                    uint32_t len) {
    const struct mn_wm_nested *nest = f ? nested_of(t, f) : NULL;
    uint32_t elem = f && f->flags & WMF_ARRAY ? f->size : len;
    if (!guest || !nest || !elem) return;
    for (uint64_t e = 0; e < len / elem; e++) restore_fields(t, nest, dst + e * elem, guest + e * elem, 0);
}

static int32_t failed(struct mn_wm_ctx *c, int sync, uint32_t status) {
    if (!sync) atomic_fetch_add(&c->failures, 1);
    return (int32_t)status;
}

/* Every handle the call would have returned, bound to nil, so that later calls on them are no-ops, not waits. */
static void bind_nil(struct mn_wm_ctx *c, void *ring, const struct mn_wm_call *call, const uint8_t *rec) {
    for (unsigned i = 0; i < call->nfields; i++) {
        const struct mn_wm_field *f = &call->fields[i];
        if (f->kind != WMF_HANDLE_OUT) continue;
        mn_handle h;
        memcpy(&h, rec + f->offset, sizeof h);
        mn_ht_bind(c->ht, ring, h, (enum mn_hkind)f->hkind, NULL, (enum mn_own)f->own);
    }
}

/* The regions a special reads first, right after the params. */
static NTSTATUS_T take_prefix(struct mn_wm_state *k) {
    switch (k->slot) {
    case 138:
    case 141: return take_blob(k, UINT64_MAX, &k->prefix_hold);
    case 36:
    case 37:
    case 38:
    case 45:
    case 108: return take_data(k, NULL, WMF_IN, UINT64_MAX, 0, &k->data, &k->data_len);
    case 145: return take_data(k, NULL, WMF_OUT, UINT64_MAX, 0, &k->data, &k->data_len);
    default: return 0;
    }
}

static int32_t host_call(struct mn_wm_ctx *c, void *ring, unsigned slot, const struct mn_wm_call *call,
                         NTSTATUS_T (*invoke)(void *params), const void *rec, uint32_t len, void *reply, uint32_t cap,
                         uint32_t *reply_len);

static int32_t wm_call(struct mn_wm_ctx *c, void *ring, unsigned slot, const void *rec, uint32_t len, void *reply,
                       uint32_t cap, uint32_t *reply_len) {
    int sync = reply != NULL;
    *reply_len = 0;
    if (slot == MN_WM_STATS) {
        if (!sync || cap < sizeof(struct mn_wm_stats)) return MN_EINVAL;
        mn_ht_sweep(c->ht, ring);
        struct mn_wm_stats st = {mn_ht_live(c->ht), mn_ht_deferred(c->ht), atomic_load(&c->failures)};
        memcpy(reply, &st, sizeof st);
        *reply_len = sizeof st;
        return 0;
    }
    if (slot == MN_WM_NOTIFY_ATTACH) {
        struct mn_wm_notify_attach a;
        if (len < sizeof a) return MN_EINVAL;
        memcpy(&a, rec, sizeof a);
        return (int32_t)mn_wm_notify_attach(c, a.blob_id, a.listener);
    }
    if (slot >= MN_WM_SLOTS) return failed(c, sync, MN_STATUS_INVALID_PARAMETER);
    const struct mn_wm_call *call = &mn_wm_calls[slot];
    if (call->mode == MN_WM_REFUSED || call->mode == MN_WM_LOCAL) return failed(c, sync, call->refuse_status);
    uint32_t psz = (uint32_t)PAD8(call->params_size);
    if (len < psz) return failed(c, sync, MN_STATUS_INVALID_PARAMETER);
    if (call->special == MN_SP_RETAIN || call->special == MN_SP_RELEASE) {
        mn_handle h;
        memcpy(&h, rec, sizeof h);
        int r = call->special == MN_SP_RETAIN ? mn_ht_retain(c->ht, h) : mn_ht_release(c->ht, ring, h);
        return r ? failed(c, sync, MN_STATUS_INVALID_HANDLE) : 0;
    }
    if (!ready(call->special)) {
        if (!sync) bind_nil(c, ring, call, rec);
        return failed(c, sync, MN_STATUS_NOT_IMPLEMENTED); /* Tasks 6-8 */
    }
    return host_call(c, ring, slot, call, NULL, rec, len, reply, cap, reply_len);
}

static _Thread_local int mn_wm_pool_depth;

int mn_wm_in_batch_pool(void) { return mn_wm_pool_depth > 0; }

void *mn_wm_batch_pool_push(void) {
    mn_wm_pool_depth++;
    return mn_wm_autorelease_push();
}

void mn_wm_batch_pool_pop(void *pool) {
    mn_wm_autorelease_pop(pool);
    mn_wm_pool_depth--;
}

/* Each call in a host autorelease pool of its own when not already inside a batched drain pool (see invoke.m). */
int32_t mn_wm_host_call(struct mn_wm_ctx *c, void *ring, unsigned slot, const void *rec, uint32_t len, void *reply,
                        uint32_t cap, uint32_t *reply_len) {
    int need_pool = mn_wm_pool_depth == 0;
    void *pool = need_pool ? mn_wm_autorelease_push() : NULL;
    int32_t r = wm_call(c, ring, slot, rec, len, reply, cap, reply_len);
    if (need_pool) mn_wm_autorelease_pop(pool);
    return r;
}

int32_t mn_wm_host_call_table(struct mn_wm_ctx *c, void *ring, const struct mn_wm_call *call,
                              NTSTATUS_T (*invoke)(void *params), const void *rec, uint32_t len, void *reply,
                              uint32_t cap, uint32_t *reply_len) {
    int sync = reply != NULL;
    *reply_len = 0;
    if (call->mode == MN_WM_REFUSED || call->mode == MN_WM_LOCAL) return failed(c, sync, call->refuse_status);
    if (len < (uint32_t)PAD8(call->params_size)) return failed(c, sync, MN_STATUS_INVALID_PARAMETER);
    int need_pool = mn_wm_pool_depth == 0;
    void *pool = need_pool ? mn_wm_autorelease_push() : NULL;
    int32_t r = host_call(c, ring, NO_SLOT, call, invoke, rec, len, reply, cap, reply_len);
    if (need_pool) mn_wm_autorelease_pop(pool);
    return r;
}

/* A call whose record checked out so far: its params translated, run (invoke, a winemetal slot, or its special), its
 * handles bound, and a synchronous call's reply written. */
static int32_t host_call(struct mn_wm_ctx *c, void *ring, unsigned slot, const struct mn_wm_call *call,
                         NTSTATUS_T (*invoke)(void *params), const void *rec, uint32_t len, void *reply, uint32_t cap,
                         uint32_t *reply_len) {
    int sync = reply != NULL;
    uint32_t psz = (uint32_t)PAD8(call->params_size);
    struct arena *a = arena_of(ring);
    if (a) arena_reset(a);
    struct mn_wm_state *k = a ? arena_alloc(a, sizeof *k) : NULL;
    uint8_t *p = k ? arena_alloc(a, psz) : NULL;
    if (!p) {
        if (!sync) bind_nil(c, ring, call, rec);
        return failed(c, sync, MN_STATUS_UNSUCCESSFUL);
    }
    k->c = c;
    k->ring = ring;
    k->slot = slot;
    k->call = call;
    k->sync = sync;
    k->rec = rec;
    k->len = len;
    k->pos = psz;
    k->p = p;
    k->status = 0;
    k->nholds = 0;
    k->prefix_hold = NULL;
    k->data = NULL;
    k->data_len = 0;
    k->nregions = 0;
    k->out_bytes = 0;
    k->arena = a;
    memcpy(p, rec, call->params_size);
    mn_handle outs[MN_WM_MAX_OUTS];
    unsigned nouts = 0;
    for (unsigned i = 0; i < call->nfields && nouts < MN_WM_MAX_OUTS; i++)
        if (call->fields[i].kind == WMF_HANDLE_OUT) {
            k->out_kind[nouts] = call->fields[i].hkind;
            memcpy(&outs[nouts++], p + call->fields[i].offset, sizeof(mn_handle));
            memset(p + call->fields[i].offset, 0, sizeof(mn_handle));
        }
    NTSTATUS_T s = take_prefix(k);
    if (!s) s = unpack_fields(k, call->fields, call->nfields, p, 0);
    if (!s) s = k->status;
    if (!s && sync && psz + k->out_bytes > cap) s = MN_STATUS_BUFFER_TOO_SMALL;
    if (!s) {
        if (invoke) {
            s = invoke(p);
        } else if (call->special == MN_SP_NONE) {
            int do_invoke = 1;
            if (slot == 33) {
                mn_handle eh = 0;
                memcpy(&eh, rec, sizeof eh);
                do_invoke = mn_ht_try_close_encoder(c->ht, eh);
            }
            if (do_invoke) s = mn_wm_invoke(slot, p);
        } else {
            s = mn_wm_special(k);
        }
    }
    for (unsigned i = 0; i < k->nholds; i++) /* blob memory nothing took: its region is the guest's again */
        if (!k->holds[i].taken) mn_wm_drop_hold(c, &k->holds[i]);
    if (s) {
        if (!sync) bind_nil(c, ring, call, rec);
        return failed(c, sync, s);
    }

    /* Bind what came back. A nil handle is no binding in a reply (the guest frees it), and a nil binding when queued. */
    int lost = 0;
    for (unsigned i = 0, n = 0; i < call->nfields; i++) {
        const struct mn_wm_field *f = &call->fields[i];
        if (f->kind != WMF_HANDLE_OUT) continue;
        mn_handle h = outs[n];
        enum mn_hkind kind = (enum mn_hkind)k->out_kind[n++];
        void *obj;
        memcpy(&obj, p + f->offset, sizeof obj);
        if (!obj && sync) {
            memset(p + f->offset, 0, sizeof(mn_handle));
            continue;
        }
        if (obj && (f->own == MN_OWN_AUTORELEASED || f->own == MN_OWN_BORROWED)) mn_wm_invoke(0, &obj);
        int bind_err = (obj && (slot == 30 || slot == 31 || slot == 32 || slot == 129 || slot == 147))
                           ? mn_ht_bind_encoder(c->ht, h, (uint8_t)kind, obj, ring, 1)
                           : mn_ht_bind(c->ht, ring, h, kind, obj, (enum mn_own)f->own);
        if (bind_err) {
            if (obj) mn_wm_release_object(kind, obj);
            if (sync) memset(p + f->offset, 0, sizeof(mn_handle));
            lost = 1;
            continue;
        }
        if (kind == MN_HK_POOL) mn_ht_pool_push(c->ht, ring, h);
        if (!obj) lost = 1; /* a queued creation that failed */
        memcpy(p + f->offset, &h, sizeof h);
    }
    if (lost) s = sync ? MN_STATUS_INVALID_HANDLE : MN_STATUS_UNSUCCESSFUL;
    if (!sync) return s ? failed(c, 0, s) : 0;

    /* The reply: params with the guest's pointers and handles in, then the regions the host wrote. */
    uint8_t *r = reply;
    memcpy(r, p, call->params_size);
    for (unsigned i = 0; i < call->nfields; i++) {
        const struct mn_wm_field *f = &call->fields[i];
        if (f->kind == WMF_HANDLE_IN || is_ptr(f->kind)) memcpy(r + f->offset, (const uint8_t *)rec + f->offset, 8);
    }
    uint32_t pos = psz;
    for (unsigned i = 0; i < k->nregions; i++) {
        struct mn_wm_hregion *g = &k->regions[i];
        restore(call->tables, g->host, g->guest, g->f, g->len);
        struct mn_wm_rhdr h = {g->len, g->how};
        memcpy(r + pos, &h, sizeof h);
        pos += sizeof h;
        if (g->how == MN_RH_INLINE) {
            memcpy(r + pos, g->host, g->len);
            memset(r + pos + g->len, 0, PAD8(g->len) - g->len);
            pos += (uint32_t)PAD8(g->len);
        } else if (g->host != g->scratch) {
            memcpy(g->scratch, g->host, g->len); /* back through the scratch blob */
        }
    }
    *reply_len = pos;
    return (int32_t)s;
}

#endif
