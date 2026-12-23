/* The VP8 encoder as screen sharing uses it: libvpx in real time mode, one
 * packet out for each picture in, keyframes only when asked. In C because
 * libvpx's calls are macros that carry its ABI version. */
#include <stdint.h>
#include <stdlib.h>

#include <vpx/vp8cx.h>
#include <vpx/vpx_encoder.h>

struct noscat_encoder {
    vpx_codec_ctx_t codec;
    vpx_codec_enc_cfg_t cfg;
    unsigned int width, height;
};

void noscat_encoder_free(struct noscat_encoder *e) {
    if (!e) return;
    vpx_codec_destroy(&e->codec);
    free(e);
}

struct noscat_encoder *noscat_encoder_new(unsigned int width, unsigned int height, unsigned int kbps,
                                          unsigned int threads) {
    struct noscat_encoder *e = calloc(1, sizeof *e);
    if (!e) return NULL;
    vpx_codec_iface_t *vp8 = vpx_codec_vp8_cx();
    if (vpx_codec_enc_config_default(vp8, &e->cfg, 0)) {
        free(e);
        return NULL;
    }
    e->width = width;
    e->height = height;
    e->cfg.g_w = width;
    e->cfg.g_h = height;
    e->cfg.g_timebase.num = 1;
    e->cfg.g_timebase.den = 1000;
    e->cfg.g_threads = threads;
    e->cfg.g_lag_in_frames = 0;
    e->cfg.g_error_resilient = 0;
    e->cfg.rc_end_usage = VPX_CBR;
    e->cfg.rc_target_bitrate = kbps;
    e->cfg.rc_dropframe_thresh = 0;
    e->cfg.rc_min_quantizer = 4;
    e->cfg.rc_max_quantizer = 63;
    e->cfg.rc_buf_sz = 500;
    e->cfg.rc_buf_initial_sz = 300;
    e->cfg.rc_buf_optimal_sz = 400;
    e->cfg.kf_mode = VPX_KF_DISABLED;
    if (vpx_codec_enc_init(&e->codec, vp8, &e->cfg, 0)) {
        free(e);
        return NULL;
    }
    if (vpx_codec_control(&e->codec, VP8E_SET_CPUUSED, -12) ||
        vpx_codec_control(&e->codec, VP8E_SET_SCREEN_CONTENT_MODE, 1) ||
        vpx_codec_control(&e->codec, VP8E_SET_TOKEN_PARTITIONS, VP8_FOUR_TOKENPARTITION) ||
        vpx_codec_control(&e->codec, VP8E_SET_STATIC_THRESHOLD, 1)) {
        noscat_encoder_free(e);
        return NULL;
    }
    return e;
}

int noscat_encoder_rate(struct noscat_encoder *e, unsigned int kbps) {
    e->cfg.rc_target_bitrate = kbps;
    return vpx_codec_enc_config_set(&e->codec, &e->cfg);
}

/* Encode one I420 picture. The packet stays valid until the next call. */
int noscat_encoder_encode(struct noscat_encoder *e, const uint8_t *y, const uint8_t *u, const uint8_t *v,
                          int y_stride, int uv_stride, int64_t pts_ms, unsigned long duration_ms, int keyframe,
                          const uint8_t **data, size_t *len, int *is_key) {
    vpx_image_t im;
    if (!vpx_img_wrap(&im, VPX_IMG_FMT_I420, e->width, e->height, 1, (unsigned char *)y)) return -1;
    im.planes[VPX_PLANE_Y] = (unsigned char *)y;
    im.planes[VPX_PLANE_U] = (unsigned char *)u;
    im.planes[VPX_PLANE_V] = (unsigned char *)v;
    im.stride[VPX_PLANE_Y] = y_stride;
    im.stride[VPX_PLANE_U] = im.stride[VPX_PLANE_V] = uv_stride;
    if (vpx_codec_encode(&e->codec, &im, pts_ms, duration_ms, keyframe ? VPX_EFLAG_FORCE_KF : 0, VPX_DL_REALTIME))
        return -1;
    *data = NULL;
    *len = 0;
    vpx_codec_iter_t it = NULL;
    const vpx_codec_cx_pkt_t *p;
    while ((p = vpx_codec_get_cx_data(&e->codec, &it))) {
        if (p->kind != VPX_CODEC_CX_FRAME_PKT) continue;
        if (*data) return -1; /* VP8 without output partitions: one packet */
        *data = p->data.frame.buf;
        *len = p->data.frame.sz;
        *is_key = (p->data.frame.flags & VPX_FRAME_IS_KEY) != 0;
    }
    return *data ? 0 : -1;
}
