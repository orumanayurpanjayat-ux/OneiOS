// SPDX-License-Identifier: GPL-3.0-or-later
// Host fixture for the same strip functions compiled into ISP.mediacapture.
#include <assert.h>
#include <stddef.h>
#include <stdint.h>
#define ONEIOS_RAW_HOST_TEST 1
typedef int dispatch_queue_t;
#define DISPATCH_QUEUE_PRIORITY_DEFAULT 0
#define dispatch_get_global_queue(priority, flags) 0
static size_t strips;
static void dispatch_apply_f(size_t count, dispatch_queue_t queue, void *context, void (*fn)(void *, size_t)) {
  (void)queue;
  strips = count;
  // Reverse execution catches dependencies on previous strips.
  while (count) fn(context, --count);
}
enum { kCVPixelFormatType_420YpCbCr8BiPlanarFullRange = 1, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange = 2 };
typedef struct {
  unsigned width, height, stride, format;
  uint8_t y[48*80], uv[48*40];
} Pixel, *CVPixelBufferRef;
#define CVPixelBufferGetPlaneCount(p) 2
#define CVPixelBufferGetWidthOfPlane(p,i) ((p)->width >> (i))
#define CVPixelBufferGetHeightOfPlane(p,i) ((p)->height >> (i))
#define CVPixelBufferGetBaseAddressOfPlane(p,i) ((i) ? (p)->uv : (p)->y)
#define CVPixelBufferGetBytesPerRowOfPlane(p,i) ((p)->stride)
#define CVPixelBufferGetPixelFormatType(p) ((p)->format)
#include "raw.inc"
#include "dng.inc"

static void word(uint8_t *meta, unsigned offset, uint32_t value) { memcpy(meta+offset, &value, 4); }
static void real(uint8_t *meta, unsigned offset, float value) { memcpy(meta+offset, &value, 4); }
static void init(uint8_t *m, unsigned cfa) {
  memset(m,0,128);
  memcpy(m,"RAW1",4);
  word(m,4,cfa);
  word(m,8,1023);
  for (unsigned i = 0; i < 4; ++i) {
    word(m,12+4*i,31+12*i);
    real(m,28+4*i,1.f);
  }
  real(m,44,1.f); real(m,60,1.f); real(m,76,1.f);
  word(m,116,5);
  real(m,120,1.f);
}

static const uint8_t *dng_field(const uint8_t *h, unsigned tag, unsigned type, unsigned count) {
  const unsigned width[] = {0,1,1,2,4,8,0,0,0,0,8};
  unsigned entries = raw_word(h+8)&65535;
  assert(entries == 32 && !raw_word(h+10+12*entries));
  unsigned previous = 0;
  const uint8_t *value = NULL;
  for (unsigned i=0; i<entries; ++i) {
    const uint8_t *p = h+10+12*i;
    unsigned field = raw_word(p)&65535;
    assert(field > previous);
    previous = field;
    if (field != tag) continue;
    assert(raw_word(p)>>16 == type && raw_word(p+4) == count);
    if (count*width[type] <= 4) value = p+8;
    else {
      unsigned offset = raw_word(p+8);
      assert(offset >= 512 && offset+count*width[type] <= 4096);
      value = h+offset;
    }
  }
  assert(value);
  return value;
}

static void dng_test(void) {
  uint8_t bytes[4096+16], *m = bytes+4096-128;
  const unsigned orientation[] = {1,6,3,8};
  for (unsigned cfa=0; cfa<4; ++cfa) {
    init(m,cfa);
    word(m,124,90*cfa);
    real(m,120,3.f);
    real(m,28,2); real(m,40,4);
    memset(bytes+4096,0x5a,16);
    assert(oneios_dng_header(bytes,m,4080,3060));
    assert(raw_word(bytes) == 0x002a4949 && raw_word(bytes+4) == 8);
    assert(raw_word(dng_field(bytes,273,4,1)) == 4096);
    assert(raw_word(dng_field(bytes,274,3,1)) == orientation[cfa]);
    assert(raw_word(dng_field(bytes,279,4,1)) == 4080*3060*2);
    const uint8_t *pattern = dng_field(bytes,33422,1,4);
    assert(!pattern[cfa] && pattern[cfa^3] == 2 && pattern[cfa^1] == 1 && pattern[cfa^2] == 1);
    assert(raw_word(dng_field(bytes,50714,3,4)) == (31u | (43u<<16)));
    assert(raw_word(dng_field(bytes,50717,4,1)) == 1023);
    const uint8_t *size = dng_field(bytes,50720,4,2);
    assert(raw_word(size) == 4080 && raw_word(size+4) == 3060);
    const uint8_t *wb = dng_field(bytes,50728,5,3);
    const uint8_t *color = dng_field(bytes,50721,10,9);
    const uint8_t *forward = dng_field(bytes,50964,10,9);
    const double n[] = {0.5,1,0.25}, d50[] = {0.9642,1,0.8249}, d65[] = {0.95047,1,1.08883};
    for (unsigned i=0; i<3; ++i) {
      assert(raw_word(wb+i*8) == n[i]*1000000 && raw_word(wb+i*8+4)==1000000);
      double white = 0, neutral = 0;
      for (unsigned j=0; j<3; ++j) {
        unsigned offset = (3*i+j)*8;
        white += (int32_t)raw_word(forward+offset)/1000000.;
        neutral += (int32_t)raw_word(color+offset)/1000000.*d65[j];
      }
      assert(fabs(white-d50[i]) < 0.00001 && fabs(neutral-n[i]) < 0.00001);
    }
    for (unsigned i=0; i<16; ++i) assert(bytes[4096+i] == 0x5a);
  }
  init(m,0);
  assert(!oneios_dng_header(bytes,m,4081,3060));
  real(m,44,0);
  assert(!oneios_dng_header(bytes,m,4080,3060));
  init(m,0);
  word(m,116,6);
  real(m,80,0.95f); real(m,96,1.f); real(m,112,1.09f);
  assert(oneios_dng_header(bytes,m,4000,3000));
}

int main(void) {
  dng_test();
  enum { W=32, H=80, S=48 };
  uint8_t m[128], samples[W*H*2 + 1];
  Pixel p = {.width=W,.height=H,.stride=S,.format=1};
  memset(p.y, 42, sizeof p.y);
  memset(p.uv, 42, sizeof p.uv);
  // Unaligned Bayer data with a red-only signal tests phase and per-site
  // black level at the image borders, stride padding and strip boundaries.
  for (unsigned cfa = 0; cfa < 4; ++cfa) {
    init(m,cfa);
    for (unsigned i = 0; i < W*H; ++i) {
      unsigned phase = (i&1) + ((i/W)&1)*2;
      uint16_t v = phase == cfa ? 1023 : raw_word(m+12+phase*4);
      memcpy(samples + 1 + 2*i, &v, 2);
    }
    assert(oneios_raw_render(m,samples+1,W,H,&p) == 2 && strips == 8);
    for (unsigned y = 0; y < H; ++y) for (unsigned x = 0; x < S; ++x)
      assert(p.y[y*S+x] == (x<W ? 76 : 42));
    for (unsigned y = 0; y < H/2; ++y) for (unsigned x = 0; x < S; ++x)
      assert(p.uv[y*S+x] == (x>=W ? 42 : (x&1) ? 255 : 85));
    // One column of the row-major Camera3 transform moves red to blue.
    real(m,44,0); real(m,68,1);
    assert(oneios_raw_render(m,samples+1,W,H,&p) == 2);
    assert(p.y[0] == 29 && p.uv[0] == 255 && p.uv[1] == 107);
    // D65-adapted XYZ matrix with the linear sRGB red primary.
    real(m,80,0.4124564f); real(m,92,0.2126729f); real(m,104,0.0193339f);
    word(m,116,6);
    assert(oneios_raw_render(m,samples+1,W,H,&p) == 2);
    assert(p.y[0] == 76 && p.uv[1] == 255);
  }
  init(m,1);
  uint16_t scene[W*H];
  for (unsigned i = 0; i < W*H; ++i) scene[i] = i%W < W/4 ? 1023 : 0;
  p.format = 2;
  p.width = W/2;
  p.height = H/2;
  assert(oneios_raw_render(m,(uint8_t *)scene,W,H,&p) == 2);
  assert(p.y[0] == 235 && p.y[p.width-1] == 16);
  word(m,124,180);
  assert(oneios_raw_render(m,(uint8_t *)scene,W,H,&p) == 2);
  assert(p.y[0] == 16 && p.y[p.width-1] == 235);
  p.width = H/2; p.height = W/2;
  word(m,124,90);
  assert(oneios_raw_render(m,(uint8_t *)scene,W,H,&p) == 2);
  assert(p.y[0] == 235 && p.y[S*(p.height-1)] == 16);
  word(m,124,270);
  assert(oneios_raw_render(m,(uint8_t *)scene,W,H,&p) == 2);
  assert(p.y[0] == 16 && p.y[S*(p.height-1)] == 235);
  real(m,120,4.f);
  assert(oneios_raw_render(m,(uint8_t *)scene,W,H,&p) == 2);
  assert(p.y[0] == 16 && p.y[S*(p.height-1)] == 16);
  // Neutral patch with half-strength red and blue and different green gains.
  init(m,2);
  p.format=1;
  p.width=W; p.height=H;
  for (unsigned i=0;i<4;++i) word(m,12+4*i,23);
  real(m,28,2); real(m,32,1); real(m,36,0.5f); real(m,40,2);
  for (unsigned i=0;i<W*H;++i) {
    const uint16_t levels[4] = {273,148,148,523};
    scene[i] = levels[(i&1)+2*((i/W)&1)];
  }
  assert(oneios_raw_render(m,(uint8_t *)scene,W,H,&p) == 2);
  assert(p.y[0] == 137 && p.uv[0] == 128 && p.uv[1] == 128);
  for (unsigned i=0;i<4;++i) real(m,28+4*i,1);
  word(m,116,0);
  assert(oneios_raw_render(m,(uint8_t *)scene,W,H,&p) == 2);
  assert(p.uv[0] == 128 && p.uv[1] == 128);
  assert(!oneios_raw_render(m,samples,W-1,H,&p));
  assert(!oneios_raw_render(m,samples,W,UINT32_MAX,&p));
  word(m,124,15);
  assert(!oneios_raw_render(m,samples,W,H,&p));
  init(m,4);
  assert(!oneios_raw_render(m,samples,W,H,&p));
  init(m,0);
  word(m,12,1023);
  assert(!oneios_raw_render(m,samples,W,H,&p));
  init(m,0);
  real(m,44,NAN);
  assert(!oneios_raw_render(m,samples,W,H,&p));
  init(m,0);
  p.stride = W-1;
  assert(!oneios_raw_render(m,samples,W,H,&p));
  return 0;
}
