// SPDX-License-Identifier: GPL-3.0-or-later
// A little-endian single-IFD DNG. The contiguous Bayer payload is already in
// its final location, immediately after the header. No pixel conversion or
// second image allocation is needed before handing the data to Core Image.
typedef struct {
  uint8_t *header;
  unsigned count, next;
} OneIOSDng;

static void dng_short(uint8_t *p, uint16_t value) { memcpy(p, &value, 2); }
static void dng_long(uint8_t *p, uint32_t value) { memcpy(p, &value, 4); }

// The fixed tag list fits below byte 512. Keep out-of-line values aligned
// and all IFD entries sorted. Only the little-endian arm64 guest reads RAW1.
static bool dng_entry(OneIOSDng *d, unsigned tag, unsigned type, unsigned count, const void *data) {
  const unsigned sizes[] = {0,1,1,2,4,8,0,0,0,0,8};
  unsigned offset = 10 + 12*d->count;
  if (offset+16 > 512 || type > 10 || !sizes[type] || count > 4096/sizes[type]) return false;
  uint8_t *entry = d->header+offset;
  dng_short(entry,tag);
  dng_short(entry+2,type);
  dng_long(entry+4,count);
  unsigned bytes = count*sizes[type];
  if (bytes <= 4) {
    memcpy(entry+8,data,bytes);
  } else {
    if (bytes > 4096-d->next) return false;
    dng_long(entry+8,d->next);
    memcpy(d->header+d->next,data,bytes);
    d->next += (bytes+3)&~3u;
  }
  ++d->count;
  return true;
}

static void dng_multiply(const double a[9], const double b[9], double c[9]) {
  for (unsigned i=0; i<3; ++i) for (unsigned j=0; j<3; ++j) {
    c[3*i+j] = 0;
    for (unsigned k=0; k<3; ++k) c[3*i+j] += a[3*i+k]*b[3*k+j];
  }
}

// RAW1 carries a post-WB camera to linear sRGB matrix, or a static camera
// to D65 XYZ forward matrix. DNG ForwardMatrix1 targets D50 instead. Its
// companion ColorMatrix1 maps D65 XYZ back to the unbalanced sensor channels.
static bool dng_color(const uint8_t *meta, int32_t color[18], int32_t forward[18], uint32_t neutral[6]) {
  const double rgbToXYZ[] = {0.4124564,0.3575761,0.1804375,
                              0.2126729,0.7151522,0.0721750,
                              0.0193339,0.1191920,0.9503041};
  const double d65ToD50[] = {1.0479298,0.0229468,-0.0501922,
                             0.0296278,0.9904345,-0.0170738,
                            -0.0092430,0.0150552,0.7518743};
  const double d65[] = {0.95047,1,1.08883}, d50[] = {0.9642,1,0.8249};
  double gains[] = {raw_float(meta+28),raw_float(meta+32),raw_float(meta+36),raw_float(meta+40)};
  for (unsigned i=0; i<4; ++i) if (!(gains[i] >= 0.001 && gains[i] <= 64)) return false;
  // AsShotNeutral has a single green channel. Average the two measured
  // green responses, then normalize so the largest neutral component is one.
  double n[] = {1/gains[0], 0.5/gains[1]+0.5/gains[2], 1/gains[3]};
  double peak = fmax(n[0],fmax(n[1],n[2]));
  for (unsigned i=0; i<3; ++i) {
    n[i] /= peak;
    neutral[2*i] = (uint32_t)lround(n[i]*1000000);
    neutral[2*i+1] = 1000000;
  }
  double xyz[9], adapted[9];
  if ((raw_word(meta+116)&3) == 2) {
    for (unsigned i=0; i<9; ++i) xyz[i] = raw_float(meta+80+4*i);
  } else {
    double rgb[9];
    for (unsigned i=0; i<9; ++i) rgb[i] = raw_float(meta+44+4*i);
    dng_multiply(rgbToXYZ,rgb,xyz);
  }
  for (unsigned i=0; i<3; ++i) {
    double total = xyz[3*i]+xyz[3*i+1]+xyz[3*i+2];
    if (!isfinite(total) || total < 1e-6) return false;
    for (unsigned j=0; j<3; ++j) xyz[3*i+j] *= d65[i]/total;
  }
  dng_multiply(d65ToD50,xyz,adapted);
  double det = xyz[0]*(xyz[4]*xyz[8]-xyz[5]*xyz[7]) -
               xyz[1]*(xyz[3]*xyz[8]-xyz[5]*xyz[6]) +
               xyz[2]*(xyz[3]*xyz[7]-xyz[4]*xyz[6]);
  if (!isfinite(det) || fabs(det) < 1e-8) return false;
  for (unsigned i=0; i<3; ++i) {
    double total = adapted[3*i]+adapted[3*i+1]+adapted[3*i+2];
    for (unsigned j=0; j<3; ++j) {
      unsigned a = (j+1)%3, b = (j+2)%3, c = (i+1)%3, d = (i+2)%3;
      double inverse = n[i]*(xyz[3*a+c]*xyz[3*b+d]-xyz[3*a+d]*xyz[3*b+c])/det;
      double f = adapted[3*i+j]*d50[i]/total;
      if (!isfinite(inverse) || !isfinite(f) || fabs(inverse)>100 || fabs(f)>100) return false;
      unsigned k = 2*(3*i+j);
      color[k] = (int32_t)lround(inverse*1000000);
      forward[k] = (int32_t)lround(f*1000000);
      color[k+1] = forward[k+1] = 1000000;
    }
  }
  return true;
}

static bool oneios_dng_header(uint8_t *header, const uint8_t *metadata, unsigned sw, unsigned sh) {
  if (!header || !metadata || memcmp(metadata,"RAW1",4) || sw < 2 || sh < 2 ||
      ((sw|sh)&1) || sw > 4096 || sh > 4096 || sw*sh > 4096*3072) return false;
  unsigned cfa = raw_word(metadata+4), white = raw_word(metadata+8), rotation = raw_word(metadata+124);
  if (cfa > 3 || !white || white > 65535 || rotation > 270 || rotation%90) return false;
  uint16_t black[4];
  uint8_t pattern[4];
  for (unsigned i=0; i<4; ++i) {
    unsigned value = raw_word(metadata+12+4*i);
    if (value >= white) return false;
    black[i] = value;
    pattern[i] = i == cfa ? 0 : i == (cfa^3) ? 2 : 1;
  }
  int32_t color[18], forward[18];
  uint32_t neutral[6];
  if (!dng_color(metadata,color,forward,neutral)) return false;

  // All metadata has been consumed. It may have occupied the last 128 bytes
  // of this same header until now. The sample data at offset 4096 is untouched.
  memset(header,0,4096);
  memcpy(header,"II",2);
  dng_short(header+2,42);
  dng_long(header+4,8);
  OneIOSDng d = {header,0,512};
  const uint16_t orientation[] = {1,6,3,8};
  const char model[] = "OneiOS Camera3 Bayer";
  const uint8_t version[] = {1,4,0,0}, backward[] = {1,2,0,0}, channels[] = {0,1,2};
  const uint16_t repeat[] = {2,2};
  const uint32_t scale[] = {1,1,1,1}, origin[] = {0,0}, size[] = {sw,sh}, active[] = {0,0,sh,sw};
#define DNG_FIELD(tag,type,count,data) do { if (!dng_entry(&d,tag,type,count,data)) return false; } while (0)
#define DNG_SHORT(tag,value) DNG_FIELD(tag,3,1,&(uint16_t){value})
#define DNG_LONG(tag,value) DNG_FIELD(tag,4,1,&(uint32_t){value})
  DNG_LONG(254,0);
  DNG_LONG(256,sw);
  DNG_LONG(257,sh);
  DNG_SHORT(258,16);
  DNG_SHORT(259,1);             // uncompressed, one strip
  DNG_SHORT(262,32803);         // CFA
  DNG_FIELD(271,2,7,"OneiOS");
  DNG_FIELD(272,2,sizeof model,model);
  DNG_LONG(273,4096);
  DNG_SHORT(274,orientation[rotation/90]);
  DNG_SHORT(277,1);
  DNG_LONG(278,sh);
  DNG_LONG(279,sw*sh*2);
  DNG_SHORT(284,1);
  DNG_FIELD(33421,3,2,repeat);
  DNG_FIELD(33422,1,4,pattern);
  DNG_FIELD(50706,1,4,version);
  DNG_FIELD(50707,1,4,backward);
  DNG_FIELD(50708,2,sizeof model,model);
  DNG_FIELD(50710,1,3,channels);
  DNG_SHORT(50711,1);
  DNG_FIELD(50713,3,2,repeat);
  DNG_FIELD(50714,3,4,black);
  DNG_LONG(50717,white);
  DNG_FIELD(50718,5,2,scale);
  DNG_FIELD(50719,4,2,origin);
  DNG_FIELD(50720,4,2,size);
  DNG_FIELD(50721,10,9,color);
  DNG_FIELD(50728,5,3,neutral);
  DNG_SHORT(50778,21);          // D65
  DNG_FIELD(50829,4,4,active);
  DNG_FIELD(50964,10,9,forward);
#undef DNG_LONG
#undef DNG_SHORT
#undef DNG_FIELD
  dng_short(header+8,d.count);
  return true;
}
