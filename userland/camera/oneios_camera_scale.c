/*
 * SPDX-License-Identifier: MIT
 *
 * The capture plug-in's scalers (OneiOSCamera.h): the kernel's NV12 frame (BT.601 full range) into the buffer of the
 * pool the capture graph gave an output, nearest pixel. Plain C, so the host tests (tests/test_formats.c) run them.
 * Uses 1:1 row copies, per-call stack LUTs, exact zero-division DDA stepping (sx == (x * src_w) / dst_w without
 * integer division or 32-bit overflow), and 16.16 fixed-point YUV->BGRA to avoid burning CPU during live preview.
 */
#include <errno.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>
#include "OneiOSCamera.h"

static inline uint8_t
clamp8(int v)
{
	return (uint8_t)(v < 0 ? 0 : v > 255 ? 255 : v);
}

static inline bool
src_valid(const struct oneios_camera_frame *h, const uint8_t *picture)
{
	return h != NULL && picture != NULL && h->width >= 2 && h->height >= 2 && h->stride >= h->width;
}

static inline void
store_le16(uint8_t *dst, uint16_t v)
{
	dst[0] = (uint8_t)v;
	dst[1] = (uint8_t)(v >> 8);
}

int
oneios_camera_scale_nv12(const struct oneios_camera_frame *h, const uint8_t *picture, uint8_t *y, size_t y_stride, uint8_t *cbcr,
    size_t cbcr_stride, uint32_t width, uint32_t height, bool video_range)
{
	const uint8_t *src_c;
	uint32_t src_w, src_h, src_cw, src_ch, dst_cw, dst_ch;

	if (!src_valid(h, picture) || y == NULL || cbcr == NULL || width < 2 || height < 2 || y_stride < width || cbcr_stride < width) {
		return -EINVAL;
	}
	src_w = h->width;
	src_h = h->height;
	src_c = picture + (size_t)h->stride * src_h;
	src_cw = src_w / 2;
	src_ch = src_h / 2;
	dst_cw = width / 2;
	dst_ch = height / 2;

	if (!video_range && width == src_w && height == src_h) {
		for (uint32_t row = 0; row < height; row++) {
			memcpy(y + (size_t)row * y_stride, picture + (size_t)row * h->stride, width);
		}
		for (uint32_t row = 0; row < dst_ch; row++) {
			memcpy(cbcr + (size_t)row * cbcr_stride, src_c + (size_t)row * h->stride, (size_t)dst_cw * 2);
		}
		return 0;
	}

	uint8_t y_lut[256], c_lut[256];
	if (video_range) {
		for (unsigned i = 0; i < 256; i++) {
			y_lut[i] = (uint8_t)(16u + (i * 219u) / 255u);
			c_lut[i] = (uint8_t)(16u + (i * 224u) / 255u);
		}
	}

	/* Luma plane */
	{
		uint32_t yq = src_h / height, yr = src_h % height, sy = 0, yerr = 0;
		uint32_t xq = src_w / width, xr = src_w % width;

		for (uint32_t row = 0; row < height; row++) {
			const uint8_t *src = picture + (size_t)sy * h->stride;
			uint8_t *dst = y + (size_t)row * y_stride;

			if (!video_range && width == src_w) {
				memcpy(dst, src, width);
			} else if (video_range && width == src_w) {
				for (uint32_t x = 0; x < width; x++) {
					dst[x] = y_lut[src[x]];
				}
			} else if (!video_range) {
				uint32_t sx = 0, xerr = 0;

				for (uint32_t x = 0; x < width; x++) {
					dst[x] = src[sx];
					sx += xq;
					xerr += xr;
					if (xerr >= width) {
						xerr -= width;
						sx++;
					}
				}
			} else {
				uint32_t sx = 0, xerr = 0;

				for (uint32_t x = 0; x < width; x++) {
					dst[x] = y_lut[src[sx]];
					sx += xq;
					xerr += xr;
					if (xerr >= width) {
						xerr -= width;
						sx++;
					}
				}
			}
			sy += yq;
			yerr += yr;
			if (yerr >= height) {
				yerr -= height;
				sy++;
			}
		}
	}

	/* Chroma plane (interleaved CbCr) */
	{
		uint32_t yq = src_ch / dst_ch, yr = src_ch % dst_ch, sy = 0, yerr = 0;
		uint32_t xq = src_cw / dst_cw, xr = src_cw % dst_cw;

		for (uint32_t row = 0; row < dst_ch; row++) {
			const uint8_t *src = src_c + (size_t)sy * h->stride;
			uint8_t *dst = cbcr + (size_t)row * cbcr_stride;

			if (!video_range && dst_cw == src_cw) {
				memcpy(dst, src, (size_t)dst_cw * 2);
			} else if (video_range && dst_cw == src_cw) {
				for (uint32_t x = 0; x < dst_cw * 2; x++) {
					dst[x] = c_lut[src[x]];
				}
			} else if (!video_range) {
				uint32_t sx = 0, xerr = 0;

				for (uint32_t x = 0; x < dst_cw; x++) {
					dst[2 * x] = src[2 * sx];
					dst[2 * x + 1] = src[2 * sx + 1];
					sx += xq;
					xerr += xr;
					if (xerr >= dst_cw) {
						xerr -= dst_cw;
						sx++;
					}
				}
			} else {
				uint32_t sx = 0, xerr = 0;

				for (uint32_t x = 0; x < dst_cw; x++) {
					dst[2 * x] = c_lut[src[2 * sx]];
					dst[2 * x + 1] = c_lut[src[2 * sx + 1]];
					sx += xq;
					xerr += xr;
					if (xerr >= dst_cw) {
						xerr -= dst_cw;
						sx++;
					}
				}
			}
			sy += yq;
			yerr += yr;
			if (yerr >= dst_ch) {
				yerr -= dst_ch;
				sy++;
			}
		}
	}
	return 0;
}

int
oneios_camera_scale_10bit_range(const struct oneios_camera_frame *h, const uint8_t *picture, uint8_t *y, size_t y_stride, uint8_t *cbcr,
    size_t cbcr_stride, uint32_t width, uint32_t height, bool chroma_422, bool video_range)
{
	const uint8_t *src_c;
	uint32_t src_w, src_h, src_cw, src_ch, dst_cw, chroma_rows;
	uint16_t y_lut[256], c_lut[256];

	if (!src_valid(h, picture) || y == NULL || cbcr == NULL || width < 2 || height < 2 || y_stride < (size_t)width * 2 ||
	    cbcr_stride < (size_t)width * 2) {
		return -EINVAL;
	}
	src_w = h->width;
	src_h = h->height;
	src_c = picture + (size_t)h->stride * src_h;
	src_cw = src_w / 2;
	src_ch = src_h / 2;
	dst_cw = width / 2;
	chroma_rows = chroma_422 ? height : height / 2;

	/* Top 10 bits of a little-endian 16-bit word: video range Y 64-940, CbCr 64-960; full range 0-1023. */
	for (unsigned i = 0; i < 256; i++) {
		if (video_range) {
			y_lut[i] = (uint16_t)((64u + (i * 876u) / 255u) << 6);
			c_lut[i] = (uint16_t)((64u + (i * 896u) / 255u) << 6);
		} else {
			uint16_t full = (uint16_t)(((i * 1023u) / 255u) << 6);

			y_lut[i] = full;
			c_lut[i] = full;
		}
	}

	/* Luma plane */
	{
		uint32_t yq = src_h / height, yr = src_h % height, sy = 0, yerr = 0;
		uint32_t xq = src_w / width, xr = src_w % width;

		for (uint32_t row = 0; row < height; row++) {
			const uint8_t *src = picture + (size_t)sy * h->stride;
			uint8_t *dst = y + (size_t)row * y_stride;

			if (width == src_w) {
				for (uint32_t x = 0; x < width; x++) {
					store_le16(dst + 2 * x, y_lut[src[x]]);
				}
			} else {
				uint32_t sx = 0, xerr = 0;

				for (uint32_t x = 0; x < width; x++) {
					store_le16(dst + 2 * x, y_lut[src[sx]]);
					sx += xq;
					xerr += xr;
					if (xerr >= width) {
						xerr -= width;
						sx++;
					}
				}
			}
			sy += yq;
			yerr += yr;
			if (yerr >= height) {
				yerr -= height;
				sy++;
			}
		}
	}

	/* Chroma plane */
	{
		uint32_t yq = src_ch / chroma_rows, yr = src_ch % chroma_rows, sy = 0, yerr = 0;
		uint32_t xq = src_cw / dst_cw, xr = src_cw % dst_cw;

		for (uint32_t row = 0; row < chroma_rows; row++) {
			const uint8_t *src = src_c + (size_t)sy * h->stride;
			uint8_t *dst = cbcr + (size_t)row * cbcr_stride;

			if (dst_cw == src_cw) {
				for (uint32_t x = 0; x < dst_cw; x++) {
					store_le16(dst + 4 * x, c_lut[src[2 * x]]);
					store_le16(dst + 4 * x + 2, c_lut[src[2 * x + 1]]);
				}
			} else {
				uint32_t sx = 0, xerr = 0;

				for (uint32_t x = 0; x < dst_cw; x++) {
					store_le16(dst + 4 * x, c_lut[src[2 * sx]]);
					store_le16(dst + 4 * x + 2, c_lut[src[2 * sx + 1]]);
					sx += xq;
					xerr += xr;
					if (xerr >= dst_cw) {
						xerr -= dst_cw;
						sx++;
					}
				}
			}
			sy += yq;
			yerr += yr;
			if (yerr >= chroma_rows) {
				yerr -= chroma_rows;
				sy++;
			}
		}
	}
	return 0;
}

int
oneios_camera_scale_10bit(const struct oneios_camera_frame *h, const uint8_t *picture, uint8_t *y, size_t y_stride, uint8_t *cbcr,
    size_t cbcr_stride, uint32_t width, uint32_t height, bool chroma_422)
{
	return oneios_camera_scale_10bit_range(h, picture, y, y_stride, cbcr, cbcr_stride, width, height, chroma_422, true);
}

int
oneios_camera_scale_bgra(const struct oneios_camera_frame *h, const uint8_t *picture, uint8_t *bgra, size_t stride, uint32_t width,
    uint32_t height)
{
	const uint8_t *src_c;
	uint32_t src_w, src_h, yq, yr, sy = 0, yerr = 0, xq, xr;

	if (!src_valid(h, picture) || bgra == NULL || width < 1 || height < 1 || stride < (size_t)width * 4) {
		return -EINVAL;
	}
	src_w = h->width;
	src_h = h->height;
	src_c = picture + (size_t)h->stride * src_h;
	yq = src_h / height;
	yr = src_h % height;
	xq = src_w / width;
	xr = src_w % width;

	for (uint32_t row = 0; row < height; row++) {
		const uint8_t *ys = picture + (size_t)sy * h->stride;
		const uint8_t *cs = src_c + (size_t)(sy / 2) * h->stride;
		uint8_t *dst = bgra + (size_t)row * stride;
		uint32_t sx = 0, xerr = 0;

		for (uint32_t x = 0; x < width; x++) {
			int Y = ys[sx];
			int cb = (int)cs[sx & ~1u] - 128;
			int cr = (int)cs[(sx & ~1u) + 1] - 128;

			/* BT.601 full range in 16.16 fixed point (matching runtime/bridges/camera/convert.rs). */
			dst[4 * x + 0] = clamp8(Y + ((116130 * cb + 32768) >> 16));
			dst[4 * x + 1] = clamp8(Y - ((22554 * cb + 46802 * cr + 32768) >> 16));
			dst[4 * x + 2] = clamp8(Y + ((91881 * cr + 32768) >> 16));
			dst[4 * x + 3] = 255;

			sx += xq;
			xerr += xr;
			if (xerr >= width) {
				xerr -= width;
				sx++;
			}
		}
		sy += yq;
		yerr += yr;
		if (yerr >= height) {
			yerr -= height;
			sy++;
		}
	}
	return 0;
}
