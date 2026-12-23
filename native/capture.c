/* The screen's pictures from PipeWire, over the connection the desktop
 * portal hands out. In C because PipeWire's API is mostly inline functions
 * and macros; libpipewire itself is loaded when a capture starts, so the app
 * runs without it. Built against 0.3.48 (Ubuntu 22.04) and later.
 *
 * Pictures come in memory the CPU can read: a linear dmabuf (niri gives only
 * dmabufs) or shared memory. The callbacks run on the capture's own thread,
 * never after noscat_capture_stop returns. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <pthread.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/types.h>
#include <unistd.h>

#include <linux/dma-buf.h>
#include <pipewire/pipewire.h>
#if __has_include(<spa/param/buffers.h>) /* in param.h before 0.3.49 */
#include <spa/param/buffers.h>
#else
#include <spa/param/param.h>
#endif
#include <spa/param/format-utils.h>
#include <spa/param/video/format-utils.h>
#include <spa/pod/builder.h>

#if defined(__x86_64__)
#include <smmintrin.h>
#endif

#define MAX_SIDE 8192
#define DRM_FORMAT_MOD_LINEAR 0

static struct {
    void (*init)(int *, char ***);
    struct pw_thread_loop *(*thread_loop_new)(const char *, const struct spa_dict *);
    void (*thread_loop_destroy)(struct pw_thread_loop *);
    int (*thread_loop_start)(struct pw_thread_loop *);
    void (*thread_loop_stop)(struct pw_thread_loop *);
    void (*thread_loop_lock)(struct pw_thread_loop *);
    void (*thread_loop_unlock)(struct pw_thread_loop *);
    struct pw_loop *(*thread_loop_get_loop)(struct pw_thread_loop *);
    struct pw_context *(*context_new)(struct pw_loop *, struct pw_properties *, size_t);
    void (*context_destroy)(struct pw_context *);
    struct pw_core *(*context_connect_fd)(struct pw_context *, int, struct pw_properties *, size_t);
    int (*core_disconnect)(struct pw_core *);
    struct pw_properties *(*properties_new)(const char *, ...);
    struct pw_stream *(*stream_new)(struct pw_core *, const char *, struct pw_properties *);
    void (*stream_destroy)(struct pw_stream *);
    void (*stream_add_listener)(struct pw_stream *, struct spa_hook *, const struct pw_stream_events *, void *);
    int (*stream_connect)(struct pw_stream *, enum pw_direction, uint32_t, enum pw_stream_flags,
                          const struct spa_pod **, uint32_t);
    int (*stream_update_params)(struct pw_stream *, const struct spa_pod **, uint32_t);
    struct pw_buffer *(*stream_dequeue_buffer)(struct pw_stream *);
    int (*stream_queue_buffer)(struct pw_stream *, struct pw_buffer *);
} pw;

static int pw_loaded;

static void load_once(void) {
    void *lib = dlopen("libpipewire-0.3.so.0", RTLD_NOW | RTLD_LOCAL);
    if (!lib) return;
#define GET(name)                                      \
    *(void **)&pw.name = dlsym(lib, "pw_" #name);      \
    if (!pw.name) return;
    GET(init)
    GET(thread_loop_new)
    GET(thread_loop_destroy)
    GET(thread_loop_start)
    GET(thread_loop_stop)
    GET(thread_loop_lock)
    GET(thread_loop_unlock)
    GET(thread_loop_get_loop)
    GET(context_new)
    GET(context_destroy)
    GET(context_connect_fd)
    GET(core_disconnect)
    GET(properties_new)
    GET(stream_new)
    GET(stream_destroy)
    GET(stream_add_listener)
    GET(stream_connect)
    GET(stream_update_params)
    GET(stream_dequeue_buffer)
    GET(stream_queue_buffer)
#undef GET
    pw.init(NULL, NULL);
    pw_loaded = 1;
}

/* Whether this computer has PipeWire's library. */
int noscat_capture_available(void) {
    static pthread_once_t once = PTHREAD_ONCE_INIT;
    pthread_once(&once, load_once);
    return pw_loaded;
}

typedef void (*frame_fn)(void *user, const uint8_t *pixels, size_t len, uint32_t stride, uint32_t width,
                         uint32_t height, int red_first, int uncached);
typedef void (*ended_fn)(void *user);

struct noscat_capture {
    struct pw_thread_loop *loop;
    struct pw_context *context;
    struct pw_core *core;
    struct pw_stream *stream;
    struct spa_hook listener;
    struct spa_video_info_raw format;
    int formatted;
    frame_fn on_frame;
    ended_fn on_ended;
    void *user;
};

struct mapping {
    uint8_t *base;
    size_t len;
};

/* Copy out of memory the CPU does not cache (a dmabuf on most GPUs), where
 * plain reads take some 50 ms a picture and these 3. */
#if defined(__x86_64__)
__attribute__((target("sse4.1"))) static void copy_uncached_sse(uint8_t *dst, const uint8_t *src, size_t n) {
    size_t head = (16 - ((uintptr_t)src & 15)) & 15;
    if (head > n) head = n;
    memcpy(dst, src, head);
    size_t i = head;
    _mm_mfence();
    for (; i + 64 <= n; i += 64) {
        __m128i a = _mm_stream_load_si128((__m128i *)(src + i));
        __m128i b = _mm_stream_load_si128((__m128i *)(src + i + 16));
        __m128i c = _mm_stream_load_si128((__m128i *)(src + i + 32));
        __m128i d = _mm_stream_load_si128((__m128i *)(src + i + 48));
        _mm_storeu_si128((__m128i *)(dst + i), a);
        _mm_storeu_si128((__m128i *)(dst + i + 16), b);
        _mm_storeu_si128((__m128i *)(dst + i + 32), c);
        _mm_storeu_si128((__m128i *)(dst + i + 48), d);
    }
    memcpy(dst + i, src + i, n - i);
}
#endif

void noscat_copy(uint8_t *dst, const uint8_t *src, size_t n, int uncached) {
#if defined(__x86_64__)
    if (uncached && __builtin_cpu_supports("sse4.1")) {
        copy_uncached_sse(dst, src, n);
        return;
    }
#endif
    (void)uncached;
    memcpy(dst, src, n);
}

static void dmabuf_sync(int fd, uint64_t flags) {
    struct dma_buf_sync s = {.flags = flags};
    int r;
    do {
        r = ioctl(fd, DMA_BUF_IOCTL_SYNC, &s);
    } while (r < 0 && (errno == EINTR || errno == EAGAIN));
}

static void on_state(void *data, enum pw_stream_state old, enum pw_stream_state state, const char *error) {
    struct noscat_capture *c = data;
    (void)old;
    (void)error;
    if (state == PW_STREAM_STATE_ERROR || state == PW_STREAM_STATE_UNCONNECTED) c->on_ended(c->user);
}

static void on_param(void *data, uint32_t id, const struct spa_pod *param) {
    struct noscat_capture *c = data;
    uint32_t type, subtype;
    if (id != SPA_PARAM_Format || !param) return;
    c->formatted = 0;
    memset(&c->format, 0, sizeof c->format);
    if (spa_format_parse(param, &type, &subtype) < 0 || type != SPA_MEDIA_TYPE_video ||
        subtype != SPA_MEDIA_SUBTYPE_raw || spa_format_video_raw_parse(param, &c->format) < 0)
        return;
    if (!c->format.size.width || !c->format.size.height || c->format.size.width > MAX_SIDE ||
        c->format.size.height > MAX_SIDE)
        return;
    c->formatted = 1;

    int dmabuf = spa_pod_find_prop(param, NULL, SPA_FORMAT_VIDEO_modifier) != NULL;
    int types = dmabuf ? (1 << SPA_DATA_DmaBuf) : ((1 << SPA_DATA_MemFd) | (1 << SPA_DATA_MemPtr));
    uint8_t buf[512];
    struct spa_pod_builder b = SPA_POD_BUILDER_INIT(buf, sizeof buf);
    const struct spa_pod *params[1] = {
        spa_pod_builder_add_object(&b, SPA_TYPE_OBJECT_ParamBuffers, SPA_PARAM_Buffers, SPA_PARAM_BUFFERS_buffers,
                                   SPA_POD_CHOICE_RANGE_Int(4, 2, 8), SPA_PARAM_BUFFERS_dataType,
                                   SPA_POD_CHOICE_FLAGS_Int(types)),
    };
    pw.stream_update_params(c->stream, params, 1);
}

static void on_add_buffer(void *data, struct pw_buffer *b) {
    struct spa_data *d = &b->buffer->datas[0];
    (void)data;
    b->user_data = NULL;
    if (b->buffer->n_datas < 1 || (d->type != SPA_DATA_DmaBuf && d->type != SPA_DATA_MemFd) || d->fd < 0) return;
    /* The file's own size, not what the message says it is. */
    off_t size = lseek((int)d->fd, 0, SEEK_END);
    if (size <= 0) return;
    void *p = mmap(NULL, (size_t)size, PROT_READ, MAP_SHARED, (int)d->fd, 0);
    if (p == MAP_FAILED) return;
    struct mapping *m = malloc(sizeof *m);
    if (!m) {
        munmap(p, (size_t)size);
        return;
    }
    m->base = p;
    m->len = (size_t)size;
    b->user_data = m;
}

static void on_remove_buffer(void *data, struct pw_buffer *b) {
    struct mapping *m = b->user_data;
    (void)data;
    if (!m) return;
    munmap(m->base, m->len);
    free(m);
    b->user_data = NULL;
}

static void picture(struct noscat_capture *c, struct pw_buffer *b) {
    if (!c->formatted || b->buffer->n_datas < 1) return;
    struct spa_data *d = &b->buffer->datas[0];
    if (!d->chunk || (d->chunk->flags & SPA_CHUNK_FLAG_CORRUPTED) || d->chunk->stride <= 0) return;
    const struct mapping *m = b->user_data;
    const uint8_t *base = m ? m->base : d->data;
    size_t have = m ? m->len : d->maxsize;
    if (!base) return;
    if (!m && d->type != SPA_DATA_MemPtr) return;
    /* Shared memory may start inside its file. */
    size_t start = (size_t)d->chunk->offset + (d->type == SPA_DATA_MemFd && m ? d->mapoffset : 0);
    size_t stride = (size_t)d->chunk->stride, w = c->format.size.width, h = c->format.size.height;
    size_t need = stride * (h - 1) + w * 4;
    if (stride < w * 4 || start > have || need > have - start) return;
    /* Metadata only (the cursor moved, say): no new picture. */
    if (d->type != SPA_DATA_DmaBuf && d->chunk->size == 0) return;

    int red_first = c->format.format == SPA_VIDEO_FORMAT_RGBx || c->format.format == SPA_VIDEO_FORMAT_RGBA;
    int dmabuf = d->type == SPA_DATA_DmaBuf;
    if (dmabuf) dmabuf_sync((int)d->fd, DMA_BUF_SYNC_START | DMA_BUF_SYNC_READ);
    c->on_frame(c->user, base + start, need, (uint32_t)stride, (uint32_t)w, (uint32_t)h, red_first, dmabuf);
    if (dmabuf) dmabuf_sync((int)d->fd, DMA_BUF_SYNC_END | DMA_BUF_SYNC_READ);
}

static void on_process(void *data) {
    struct noscat_capture *c = data;
    struct pw_buffer *b, *newest = NULL;
    while ((b = pw.stream_dequeue_buffer(c->stream))) {
        if (newest) pw.stream_queue_buffer(c->stream, newest);
        newest = b;
    }
    if (!newest) return;
    picture(c, newest);
    pw.stream_queue_buffer(c->stream, newest);
}

static const struct pw_stream_events events = {
    PW_VERSION_STREAM_EVENTS,
    .state_changed = on_state,
    .param_changed = on_param,
    .add_buffer = on_add_buffer,
    .remove_buffer = on_remove_buffer,
    .process = on_process,
};

static const struct spa_pod *offer(struct spa_pod_builder *b, int dmabuf, uint32_t fps) {
    struct spa_pod_frame f;
    spa_pod_builder_push_object(b, &f, SPA_TYPE_OBJECT_Format, SPA_PARAM_EnumFormat);
    spa_pod_builder_add(b, SPA_FORMAT_mediaType, SPA_POD_Id(SPA_MEDIA_TYPE_video), SPA_FORMAT_mediaSubtype,
                        SPA_POD_Id(SPA_MEDIA_SUBTYPE_raw), SPA_FORMAT_VIDEO_format,
                        SPA_POD_CHOICE_ENUM_Id(5, SPA_VIDEO_FORMAT_BGRx, SPA_VIDEO_FORMAT_BGRx, SPA_VIDEO_FORMAT_BGRA,
                                               SPA_VIDEO_FORMAT_RGBx, SPA_VIDEO_FORMAT_RGBA),
                        0);
    if (dmabuf) {
        spa_pod_builder_prop(b, SPA_FORMAT_VIDEO_modifier, SPA_POD_PROP_FLAG_MANDATORY);
        spa_pod_builder_long(b, DRM_FORMAT_MOD_LINEAR);
    }
    spa_pod_builder_add(b, SPA_FORMAT_VIDEO_size,
                        SPA_POD_CHOICE_RANGE_Rectangle(&SPA_RECTANGLE(1920, 1080), &SPA_RECTANGLE(1, 1),
                                                       &SPA_RECTANGLE(MAX_SIDE, MAX_SIDE)),
                        SPA_FORMAT_VIDEO_framerate,
                        SPA_POD_CHOICE_RANGE_Fraction(&SPA_FRACTION(fps, 1), &SPA_FRACTION(0, 1),
                                                      &SPA_FRACTION(fps, 1)),
                        SPA_FORMAT_VIDEO_maxFramerate,
                        SPA_POD_CHOICE_RANGE_Fraction(&SPA_FRACTION(fps, 1), &SPA_FRACTION(1, 1),
                                                      &SPA_FRACTION(fps, 1)),
                        0);
    return spa_pod_builder_pop(b, &f);
}

static void ignore(void *user) { (void)user; }

void noscat_capture_stop(struct noscat_capture *c) {
    if (!c) return;
    if (c->loop) pw.thread_loop_stop(c->loop);
    if (c->stream) {
        /* The listener stays: on_remove_buffer unmaps each buffer, and
         * destroying the stream removes it. The app is told nothing more. */
        c->on_ended = ignore;
        pw.stream_destroy(c->stream);
    }
    if (c->core) pw.core_disconnect(c->core);
    if (c->context) pw.context_destroy(c->context);
    if (c->loop) pw.thread_loop_destroy(c->loop);
    free(c);
}

/* Takes `fd` over, whatever comes of it. NULL when it cannot start. */
struct noscat_capture *noscat_capture_start(int fd, uint32_t node, uint32_t fps, frame_fn on_frame,
                                            ended_fn on_ended, void *user) {
    struct noscat_capture *c = noscat_capture_available() ? calloc(1, sizeof *c) : NULL;
    if (!c) {
        close(fd);
        return NULL;
    }
    c->on_frame = on_frame;
    c->on_ended = on_ended;
    c->user = user;
    c->loop = pw.thread_loop_new("noscat-capture", NULL);
    if (c->loop) c->context = pw.context_new(pw.thread_loop_get_loop(c->loop), NULL, 0);
    if (!c->context || pw.thread_loop_start(c->loop) < 0) {
        close(fd);
        noscat_capture_stop(c);
        return NULL;
    }
    pw.thread_loop_lock(c->loop);
    int r = -1;
    c->core = pw.context_connect_fd(c->context, fd, NULL, 0); /* closes fd, also when it fails */
    if (c->core)
        c->stream = pw.stream_new(c->core, "Noscat screen sharing",
                                  pw.properties_new(PW_KEY_MEDIA_TYPE, "Video", PW_KEY_MEDIA_CATEGORY, "Capture",
                                                    PW_KEY_MEDIA_ROLE, "Screen", NULL));
    if (c->stream) {
        pw.stream_add_listener(c->stream, &c->listener, &events, c);
        uint8_t buf[2048];
        struct spa_pod_builder b = SPA_POD_BUILDER_INIT(buf, sizeof buf);
        const struct spa_pod *params[2];
        params[0] = offer(&b, 1, fps);
        params[1] = offer(&b, 0, fps);
        r = pw.stream_connect(c->stream, PW_DIRECTION_INPUT, node, PW_STREAM_FLAG_AUTOCONNECT, params, 2);
    }
    pw.thread_loop_unlock(c->loop);
    if (r < 0) {
        noscat_capture_stop(c);
        return NULL;
    }
    return c;
}
