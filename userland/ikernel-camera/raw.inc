// SPDX-License-Identifier: GPL-3.0-or-later
// RAW1 is a 128-byte little-endian header followed by tightly packed RAW_SENSOR.
// Keep the Bayer grid in sensor coordinates through black subtraction, white
// balance and interpolation. Rotate and crop the reconstructed colors only.
#include <math.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#ifndef ONEIOS_RAW_HOST_TEST
#include <Accelerate/Accelerate.h>
#include <CoreVideo/CoreVideo.h>
#include <dispatch/dispatch.h>
#endif

enum { RawWorkers = 8, RawRows = 8, RawLevels = 4096 };
typedef struct {
  const uint8_t *sensor;
  unsigned sw, sh, width, height, cfa, rotation, workers;
  unsigned ow, oh;
  float black[4], scale[4], matrix[16], step;
  size_t yStride, uvStride;
  uint8_t *y, *uv;
  bool limited, estimate;
  uint8_t status[RawWorkers];
  uint8_t gamma[RawLevels + 1];
  double totals[RawWorkers][4];
#ifndef ONEIOS_RAW_HOST_TEST
  vImage_ARGBToYpCbCr conversion;
  bool native;
#endif
} OneIOSRaw;

static inline unsigned raw_word(const uint8_t *p) {
  uint32_t value;
  memcpy(&value, p, 4);
  return value;
}

static inline float raw_float(const uint8_t *p) {
  float value;
  memcpy(&value, p, 4);
  return value;
}

static inline float raw_level(const OneIOSRaw *r, unsigned x, unsigned y) {
  unsigned phase = (x & 1) | ((y & 1) << 1);
  uint16_t sample;
  memcpy(&sample, r->sensor + 2 * ((size_t)y * r->sw + x), 2);
  return fmaxf(0, sample - r->black[phase]) * r->scale[phase];
}

static inline uint8_t raw_byte(float x) {
  return (uint8_t)fminf(255, fmaxf(0, x + 0.5f));
}

static void raw_prepare(void *ctx, size_t worker) {
  OneIOSRaw *r = ctx;
  unsigned first = (RawLevels+1)*worker/r->workers, end = (RawLevels+1)*(worker+1)/r->workers;
  for (unsigned i = first; i < end; ++i) {
    float x = (float)i/RawLevels;
    r->gamma[i] = raw_byte(255 * (x <= 0.0031308f ? 12.92f*x : 1.055f*powf(x,1.f/2.4f)-0.055f));
  }
  // Sparse gray-world estimate only when Camera3 supplied neither gains nor a
  // neutral point. Reject clipped and near-black cells from every channel together.
  if (!r->estimate) return;
  for (unsigned y = 8 * worker; y < r->sh; y += 8 * r->workers) {
    for (unsigned x = 0; x < r->sw; x += 16) {
      float cell[] = { raw_level(r,x,y), raw_level(r,x+1,y),
                       raw_level(r,x,y+1), raw_level(r,x+1,y+1) };
      bool usable = true;
      for (unsigned i = 0; i < 4; ++i) usable &= cell[i] > 0.003f && cell[i] < 0.95f;
      if (usable) for (unsigned i = 0; i < 4; ++i) r->totals[worker][i] += cell[i];
    }
  }
}

// At a red or blue site, interpolate green along the less abrupt direction.
// Mirrored neighbors retain CFA parity at all four edges.
static inline void raw_rgb(const OneIOSRaw *r, unsigned x, unsigned y, float *pixel) {
  unsigned l = x ? x-1 : 1, h = x+1 == r->sw ? x-1 : x+1;
  unsigned t = y ? y-1 : 1, b = y+1 == r->sh ? y-1 : y+1;
  float center = raw_level(r,x,y);
  float west = raw_level(r,l,y), east = raw_level(r,h,y);
  float north = raw_level(r,x,t), south = raw_level(r,x,b);
  unsigned phase = ((x & 1) | ((y & 1) << 1)) ^ r->cfa;
  pixel[0] = 1;
  if (phase == 1 || phase == 2) {
    pixel[2] = center;
    pixel[phase == 1 ? 1 : 3] = (west + east) * 0.5f;
    pixel[phase == 1 ? 3 : 1] = (north + south) * 0.5f;
  } else {
    float dx = fabsf(west-east), dy = fabsf(north-south);
    pixel[phase == 0 ? 1 : 3] = center;
    pixel[2] = dx > 2*dy + 0.01f ? (north + south) * 0.5f :
               dy > 2*dx + 0.01f ? (west + east) * 0.5f :
               (north + south + west + east) * 0.25f;
    pixel[phase == 0 ? 3 : 1] = (raw_level(r,l,t) + raw_level(r,h,t) +
                                raw_level(r,l,b) + raw_level(r,h,b)) * 0.25f;
  }
}

static void raw_line(const OneIOSRaw *r, unsigned y, float *line) {
  for (unsigned x = 0; x < r->ow; ++x) {
    unsigned sx = x, sy = y;
    switch (r->rotation) {
      case 90:  sx = y; sy = r->sh - 1 - x; break;
      case 180: sx = r->sw - 1 - x; sy = r->sh - 1 - y; break;
      case 270: sx = r->sw - 1 - y; sy = x; break;
    }
    raw_rgb(r, sx, sy, line + x*4);
  }
}

// BT.601 fallback, with a single chroma pair for all four samples of each cell.
static void raw_nv12(const OneIOSRaw *r, const uint8_t *argb, unsigned start, unsigned rows) {
  for (unsigned y = 0; y < rows; y += 2) {
    uint8_t *uv = r->uv + ((start+y)/2) * r->uvStride;
    for (unsigned x = 0; x < r->width; x += 2) {
      float u = 0, v = 0;
      for (unsigned i = 0; i < 4; ++i) {
        unsigned px = x + (i & 1), py = y + (i >> 1);
        const uint8_t *p = argb + (py*r->width + px)*4;
        float luma = 0.299f*p[1] + 0.587f*p[2] + 0.114f*p[3];
        r->y[(start+py)*r->yStride + px] = raw_byte(r->limited ? 16 + luma*(219.f/255) : luma);
        u += p[3] - luma;
        v += p[1] - luma;
      }
      float range = r->limited ? 224.f/255 : 1;
      uv[x] = raw_byte(128 + u * (0.25f/1.772f) * range);
      uv[x+1] = raw_byte(128 + v * (0.25f/1.402f) * range);
    }
  }
}

static bool raw_process(const OneIOSRaw *r, float *linear, uint8_t *argb, unsigned start, unsigned rows) {
  bool native = false;
#ifndef ONEIOS_RAW_HOST_TEST
  vImage_Buffer src = {linear, rows, r->width, r->width*4*sizeof(float)};
  native = r->native && vImageMatrixMultiply_ARGBFFFF(&src, &src, r->matrix, NULL, NULL,
                                                        kvImageDoNotTile) == kvImageNoError;
#endif
  for (unsigned i = 0; i < rows*r->width; ++i) {
    const float *p = linear + 4*i;
    argb[4*i] = 255;
    for (unsigned k = 1; k <= 3; ++k) {
      float v = native ? p[k] : p[1]*r->matrix[4+k] + p[2]*r->matrix[8+k] + p[3]*r->matrix[12+k];
      argb[4*i+k] = r->gamma[(unsigned)(fminf(1, fmaxf(0, v))*RawLevels + 0.5f)];
    }
  }
#ifndef ONEIOS_RAW_HOST_TEST
  if (native) {
    const uint8_t order[] = {0,1,2,3};
    vImage_Buffer input = {argb, rows, r->width, r->width*4};
    vImage_Buffer y = {r->y + start*r->yStride, rows, r->width, r->yStride};
    vImage_Buffer uv = {r->uv + (start/2)*r->uvStride, rows/2, r->width/2, r->uvStride};
    if (vImageConvert_ARGB8888To420Yp8_CbCr8(&input, &y, &uv, &r->conversion, order,
                                               kvImageDoNotTile) == kvImageNoError) return true;
  }
#endif
  raw_nv12(r, argb, start, rows);
  return false;
}

static void raw_worker(void *ctx, size_t worker) {
  OneIOSRaw *r = ctx;
  const unsigned first = (r->height/2 * worker / r->workers)*2;
  const unsigned end = (r->height/2 * (worker+1) / r->workers)*2;
  size_t count = RawRows * r->width * 4;
  float *memory = malloc((count + 8*r->ow)*sizeof(float) + count);
  if (!memory) return;
  float *cache[] = { memory, memory + 4*r->ow };
  unsigned cached[] = { UINT32_MAX, UINT32_MAX };
  float *linear = memory + 8*r->ow;
  uint8_t *argb = (uint8_t *)(linear + count);
  bool native = true;
  for (unsigned begin = first; begin < end; begin += RawRows) {
    unsigned rows = end - begin < RawRows ? end - begin : RawRows;
    for (unsigned y = begin; y < begin+rows; ++y) {
      float *line = linear + (y-begin)*r->width*4;
      if (r->step == 1.f && r->ow == r->width && r->oh == r->height) {
        raw_line(r, y, line);
        continue;
      }
      // Pixel centers in the cropped, oriented source. Keep two demosaiced
      // source rows for bilinear resizing, including noninteger zoom ratios.
      float fy = (r->oh-1)*0.5f + (y+0.5f - r->height*0.5f)*r->step;
      fy = fminf(r->oh-1, fmaxf(0, fy));
      unsigned y0 = (unsigned)fy, y1 = y0+1 < r->oh ? y0+1 : y0;
      for (unsigned row = y0; row <= y1; ++row) {
        if (cached[row&1] != row) {
          raw_line(r, row, cache[row&1]);
          cached[row&1] = row;
        }
      }
      const float *a = cache[y0&1], *b = cache[y1&1];
      for (unsigned x = 0; x < r->width; ++x) {
        float fx = (r->ow-1)*0.5f + (x+0.5f - r->width*0.5f)*r->step;
        fx = fminf(r->ow-1, fmaxf(0, fx));
        unsigned x0 = (unsigned)fx, x1 = x0+1 < r->ow ? x0+1 : x0;
        for (unsigned k = 0; k < 4; ++k) {
          float above = a[4*x0+k] + (fx-x0)*(a[4*x1+k]-a[4*x0+k]);
          float below = b[4*x0+k] + (fx-x0)*(b[4*x1+k]-b[4*x0+k]);
          line[4*x+k] = above + (fy-y0)*(below-above);
        }
      }
    }
    native &= raw_process(r, linear, argb, begin, rows);
  }
  free(memory);
  r->status[worker] = native ? 1 : 2;
}

// The caller checks packet lengths and holds the destination's CoreVideo lock.
// Return 1 only when both Accelerate operations completed on every strip,
// 2 for a completed software fallback, 0 for invalid input or resource failure.
static uint8_t oneios_raw_render(const uint8_t *meta, const uint8_t *samples,
                                 unsigned sw, unsigned sh, CVPixelBufferRef dest) {
  if (!meta || !samples || !dest || memcmp(meta,"RAW1",4) || sw < 2 || sh < 2 ||
      ((sw|sh)&1) || sw > 4096 || sh > 4096 || sw*sh > 4096*3072 ||
      CVPixelBufferGetPlaneCount(dest) != 2) return 0;
  size_t w = CVPixelBufferGetWidthOfPlane(dest,0), h = CVPixelBufferGetHeightOfPlane(dest,0);
  if (w < 2 || h < 2 || w > 4096 || h > 4096 || w*h > 4096*3072 || ((w|h)&1) ||
      CVPixelBufferGetWidthOfPlane(dest,1) != w/2 || CVPixelBufferGetHeightOfPlane(dest,1) != h/2) return 0;
  uint32_t fmt = CVPixelBufferGetPixelFormatType(dest);
  if (fmt != kCVPixelFormatType_420YpCbCr8BiPlanarFullRange &&
      fmt != kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange) return 0;
  OneIOSRaw r = { .sensor=samples, .sw=sw, .sh=sh, .width=(unsigned)w, .height=(unsigned)h,
                  .cfa=raw_word(meta+4), .rotation=raw_word(meta+124),
                  .limited=fmt == kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
                  .y=CVPixelBufferGetBaseAddressOfPlane(dest,0), .uv=CVPixelBufferGetBaseAddressOfPlane(dest,1),
                  .yStride=CVPixelBufferGetBytesPerRowOfPlane(dest,0), .uvStride=CVPixelBufferGetBytesPerRowOfPlane(dest,1) };
  unsigned white = raw_word(meta+8), flags = raw_word(meta+116);
  if (!r.y || !r.uv || r.yStride < w || r.uvStride < w || r.yStride > SIZE_MAX/h || r.uvStride > SIZE_MAX/h ||
      r.cfa > 3 || !white || white > 65535 || r.rotation > 270 || r.rotation%90) return 0;
  r.ow = r.rotation%180 ? sh : sw;
  r.oh = r.rotation%180 ? sw : sh;
  float zoom = raw_float(meta+120);
  if (!isfinite(zoom) || zoom < 1 || zoom > 100) return 0;
  r.step = fminf((float)r.ow/w, (float)r.oh/h) / zoom;
  r.workers = h/2 < RawWorkers ? (unsigned)(h/2) : RawWorkers;
  for (unsigned i = 0; i < 4; ++i) {
    unsigned channel = i == r.cfa ? 0 : i == (r.cfa^3) ? 3 : 1 + (i>>1);
    float gain = raw_float(meta + 28 + channel*4);
    r.black[i] = raw_word(meta + 12 + i*4);
    if (r.black[i] >= white || !(gain > 0 && gain <= 64)) return 0;
    r.scale[i] = gain / (white-r.black[i]);
  }
  // Android matrices multiply column vectors. vImage uses row vectors.
  // The static forward matrix in RAW1 is already adapted to D65.
  const float xyz[] = {3.2404542f,-1.5371385f,-0.4985314f,
                      -0.9692660f,1.8760108f,0.0415560f,
                       0.0556434f,-0.2040259f,1.0572252f};
  r.matrix[0] = 1;
  for (unsigned i = 0; i < 3; ++i) for (unsigned j = 0; j < 3; ++j) {
    float a = raw_float(meta + 44 + 4*(3*i+j));
    if ((flags&3) == 2) {
      a = 0;
      for (unsigned k = 0; k < 3; ++k) a += xyz[3*i+k] * raw_float(meta + 80 + 4*(3*k+j));
    }
    if (!isfinite(a) || fabsf(a) > 64) return 0;
    r.matrix[4*(j+1)+i+1] = a;
  }
  dispatch_queue_t queue = dispatch_get_global_queue(DISPATCH_QUEUE_PRIORITY_DEFAULT,0);
  r.estimate = !(flags&4);
  dispatch_apply_f(r.workers, queue, &r, raw_prepare);
  if (r.estimate) {
    double sums[4] = {0};
    for (unsigned i = 0; i < r.workers; ++i)
      for (unsigned j = 0; j < 4; ++j) sums[j] += r.totals[i][j];
    double green = 0.5*(sums[r.cfa^1] + sums[r.cfa^2]);
    for (unsigned i = 0; i < 4; ++i) if (sums[i] > 0)
      r.scale[i] *= (float)fmin(4, fmax(0.5, green/sums[i]));
  }
#ifndef ONEIOS_RAW_HOST_TEST
  const vImage_YpCbCrPixelRange range = r.limited ?
      (vImage_YpCbCrPixelRange){16,128,235,240,235,16,240,16} :
      (vImage_YpCbCrPixelRange){0,128,255,255,255,0,255,1};
  r.native = vImageConvert_ARGBToYpCbCr_GenerateConversion(kvImage_ARGBToYpCbCrMatrix_ITU_R_601_4,
      &range, &r.conversion, kvImageARGB8888, kvImage420Yp8_CbCr8, kvImageNoFlags) == kvImageNoError;
#endif
  dispatch_apply_f(r.workers, queue, &r, raw_worker);
  uint8_t result = 1;
  for (unsigned i = 0; i < r.workers; ++i) {
    if (!r.status[i]) return 0;
    if (r.status[i] == 2) result = 2;
  }
  return result;
}
