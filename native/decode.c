/* The VP8 decoder behind the window that shows a member's screen. What it
 * reads comes from another device: libvpx checks it, and errors are only
 * reported. */
#include <stdint.h>
#include <stdlib.h>

#include <vpx/vp8dx.h>
#include <vpx/vpx_decoder.h>

struct noscat_decoder {
    vpx_codec_ctx_t codec;
};

struct noscat_decoder *noscat_decoder_new(unsigned int threads) {
    struct noscat_decoder *d = calloc(1, sizeof *d);
    if (!d) return NULL;
    vpx_codec_dec_cfg_t cfg = {.threads = threads};
    if (vpx_codec_dec_init(&d->codec, vpx_codec_vp8_dx(), &cfg, 0)) {
        free(d);
        return NULL;
    }
    return d;
}

void noscat_decoder_free(struct noscat_decoder *d) {
    if (!d) return;
    vpx_codec_destroy(&d->codec);
    free(d);
}

/* Decode one picture: 1 with the planes set (valid until the next call), 0
 * when it shows nothing, -1 when it cannot be decoded. */
int noscat_decoder_decode(struct noscat_decoder *d, const uint8_t *data, unsigned int len, const uint8_t *planes[3],
                          int strides[2], unsigned int size[2]) {
    if (vpx_codec_decode(&d->codec, data, len, NULL, 0)) return -1;
    vpx_codec_iter_t it = NULL;
    const vpx_image_t *im = vpx_codec_get_frame(&d->codec, &it);
    if (!im) return 0;
    if (im->fmt != VPX_IMG_FMT_I420 || im->stride[VPX_PLANE_U] != im->stride[VPX_PLANE_V]) return -1;
    if (im->stride[VPX_PLANE_Y] <= 0 || im->stride[VPX_PLANE_U] <= 0) return -1;
    planes[0] = im->planes[VPX_PLANE_Y];
    planes[1] = im->planes[VPX_PLANE_U];
    planes[2] = im->planes[VPX_PLANE_V];
    strides[0] = im->stride[VPX_PLANE_Y];
    strides[1] = im->stride[VPX_PLANE_U];
    size[0] = im->d_w;
    size[1] = im->d_h;
    return 1;
}
