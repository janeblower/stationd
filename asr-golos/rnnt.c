#include "rnnt.h"

#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define K 5  // subsampler kernel, stride 2
#define T1 ((CHUNK - K) / 2 + 1)
#define T2 ((T1 - K) / 2 + 1)
#define C1 DIM        // first conv: 512 channels, GLU halves them
#define C2 (2 * DIM)  // second conv: 1024
#define GATES (4 * HIDDEN)  // i f g o
_Static_assert(T1 % 2 == 0 && T2 % 2 == 0, "conv_glu takes frames in pairs");

static struct {
  const float *sub1_w, *sub1_b, *sub2_w, *sub2_b, *emb;
  const float *l_wx[2], *l_wh[2], *l_b[2];
  const float *proj_w, *proj_b, *joint_w, *joint_b;
} w;

const char *rnnt_load(const char *path) {
  static const struct { const float **p; long n; } parts[] = {
      {&w.sub1_w, (long)C1 * K * MELS}, {&w.sub1_b, C1}, {&w.sub2_w, (long)C2 * K * (C1 / 2)}, {&w.sub2_b, C2},
      {&w.emb, (long)LOGITS * HIDDEN},
      {&w.l_wx[0], GATES * HIDDEN}, {&w.l_wh[0], GATES * HIDDEN}, {&w.l_b[0], GATES},
      {&w.l_wx[1], GATES * HIDDEN}, {&w.l_wh[1], GATES * HIDDEN}, {&w.l_b[1], GATES},
      {&w.proj_w, DIM * HIDDEN}, {&w.proj_b, DIM}, {&w.joint_w, (long)LOGITS * DIM}, {&w.joint_b, LOGITS}};
  long total = 0;
  for (size_t i = 0; i < sizeof parts / sizeof *parts; i++) total += parts[i].n;
  FILE *f = fopen(path, "rb");
  if (!f) return "cannot open cpu_parts.bin";
  char magic[8];
  unsigned head[2];
  float *data = malloc(total * sizeof(float));
  int ok = data && fread(magic, 8, 1, f) == 1 && !memcmp(magic, "ASRCPU1", 8) && fread(head, sizeof head, 1, f) == 1 &&
           head[0] == (unsigned)total && fread(data, sizeof(float), total, f) == (size_t)total && fgetc(f) == EOF;
  fclose(f);
  if (!ok) {
    free(data);
    return "cpu_parts.bin does not match this model";
  }
  for (size_t i = 0; i < sizeof parts / sizeof *parts; i++) *parts[i].p = data, data += parts[i].n;
  return NULL;
}

// n is a multiple of 16 everywhere here.
#ifdef __aarch64__
#include <arm_neon.h>

static float dot(const float *a, const float *b, int n) {
  float32x4_t s0 = vdupq_n_f32(0), s1 = s0, s2 = s0, s3 = s0;
  for (int i = 0; i < n; i += 16) {
    s0 = vfmaq_f32(s0, vld1q_f32(a + i), vld1q_f32(b + i));
    s1 = vfmaq_f32(s1, vld1q_f32(a + i + 4), vld1q_f32(b + i + 4));
    s2 = vfmaq_f32(s2, vld1q_f32(a + i + 8), vld1q_f32(b + i + 8));
    s3 = vfmaq_f32(s3, vld1q_f32(a + i + 12), vld1q_f32(b + i + 12));
  }
  return vaddvq_f32(vaddq_f32(vaddq_f32(s0, s1), vaddq_f32(s2, s3)));
}

// Two dot products with one vector: each load of w serves both.
static void dot2(const float *w, const float *a, const float *b, int n, float *ra, float *rb) {
  float32x4_t s0 = vdupq_n_f32(0), s1 = s0, t0 = s0, t1 = s0;
  for (int i = 0; i < n; i += 8) {
    float32x4_t w0 = vld1q_f32(w + i), w1 = vld1q_f32(w + i + 4);
    s0 = vfmaq_f32(s0, w0, vld1q_f32(a + i)), s1 = vfmaq_f32(s1, w1, vld1q_f32(a + i + 4));
    t0 = vfmaq_f32(t0, w0, vld1q_f32(b + i)), t1 = vfmaq_f32(t1, w1, vld1q_f32(b + i + 4));
  }
  *ra = vaddvq_f32(vaddq_f32(s0, s1)), *rb = vaddvq_f32(vaddq_f32(t0, t1));
}
#else
static float dot(const float *a, const float *b, int n) {
  float s = 0;
  for (int i = 0; i < n; i++) s += a[i] * b[i];
  return s;
}

static void dot2(const float *w, const float *a, const float *b, int n, float *ra, float *rb) {
  *ra = dot(w, a, n), *rb = dot(w, b, n);
}
#endif

static float sigmoid(float x) { return 1.0f / (1.0f + expf(-x)); }

// Conv1D (kernel K, stride 2, valid) and GLU. A window of K frames is
// contiguous in x, so each output is one dot product; looping over
// channels outside keeps each filter in cache across the frames.
// frames is even.
static void conv_glu(const float *x, int in, int frames, const float *wt, const float *b, int ch, float *y,
                     float *out) {
  for (int o = 0; o < ch; o++)
    for (int t = 0; t < frames; t += 2) {
      float ya, yb;
      dot2(wt + (long)o * K * in, x + 2 * t * in, x + 2 * (t + 1) * in, K * in, &ya, &yb);
      y[t * ch + o] = b[o] + ya, y[(t + 1) * ch + o] = b[o] + yb;
    }
  int h = ch / 2;
  for (int t = 0; t < frames; t++)
    for (int c = 0; c < h; c++) out[t * h + c] = y[t * ch + c] * sigmoid(y[t * ch + h + c]);
}

void rnnt_subsample(const float in[CHUNK][MELS], float out[ENC_FRAMES][DIM]) {
  float y1[T1 * C1], h1[T1 * C1 / 2], y2[T2 * C2];
  conv_glu(&in[0][0], MELS, T1, w.sub1_w, w.sub1_b, C1, y1, h1);
  conv_glu(h1, C1 / 2, T2, w.sub2_w, w.sub2_b, C2, y2, &out[0][0]);
}

void rnnt_decode(int token, const float state[STATE], float out[DIM], float next[STATE]) {
  const float *x = w.emb + (long)(token >= 0 && token < LOGITS ? token : LOGITS - 1) * HIDDEN;
  for (int l = 0; l < 2; l++) {
    const float *h = state + 2 * l * HIDDEN, *c = h + HIDDEN;
    float *h2 = next + 2 * l * HIDDEN, *c2 = h2 + HIDDEN, g[GATES];
    for (int o = 0; o < GATES; o++)
      g[o] = w.l_b[l][o] + dot(w.l_wx[l] + o * HIDDEN, x, HIDDEN) + dot(w.l_wh[l] + o * HIDDEN, h, HIDDEN);
    for (int k = 0; k < HIDDEN; k++) {
      c2[k] = sigmoid(g[HIDDEN + k]) * c[k] + sigmoid(g[k]) * tanhf(g[2 * HIDDEN + k]);
      h2[k] = sigmoid(g[3 * HIDDEN + k]) * tanhf(c2[k]);
    }
    x = h2;
  }
  for (int o = 0; o < DIM; o++) out[o] = w.proj_b[o] + dot(w.proj_w + o * HIDDEN, x, HIDDEN);
}

int rnnt_joint(const float enc[DIM], const float dec[DIM], float *logprob, float *logprobs) {
  float x[DIM], z[LOGITS];
  for (int i = 0; i < DIM; i++) x[i] = fmaxf(enc[i] + dec[i], 0.0f);
  int best = 0;
  for (int o = 0; o < LOGITS; o++) {
    z[o] = w.joint_b[o] + dot(w.joint_w + (long)o * DIM, x, DIM);
    if (z[o] > z[best]) best = o;
  }
  double sum = 0;
  for (int o = 0; o < LOGITS; o++) sum += expf(z[o] - z[best]);
  float lse = z[best] + (float)log(sum);
  *logprob = z[best] - lse;
  if (logprobs)
    for (int o = 0; o < LOGITS; o++) logprobs[o] = z[o] - lse;
  return best;
}
