// Self-check of rnnt.c against the numpy reference of export_cpu.py.
// Usage: test_rnnt cpu_parts.bin cpu_ref.bin
#include <math.h>
#include <stdio.h>
#include <string.h>

#include "rnnt.h"

static struct {
  float fbank[CHUNK][MELS], sub[ENC_FRAMES][DIM];
  int token;
  float state[STATE], dec[DIM], next[STATE], enc[DIM], dec_in[DIM], logprobs[LOGITS];
} ref;

// rms(a - b) / rms(b)
static double rel(const float *a, const float *b, int n) {
  double d = 0, r = 0;
  for (int i = 0; i < n; i++) d += (a[i] - b[i]) * (a[i] - b[i]), r += b[i] * b[i];
  return sqrt(d / (r > 0 ? r : 1));
}

int main(int argc, char **argv) {
  if (argc != 3) {
    fprintf(stderr, "usage: %s cpu_parts.bin cpu_ref.bin\n", argv[0]);
    return 2;
  }
  const char *err = rnnt_load(argv[1]);
  if (err) {
    fprintf(stderr, "%s\n", err);
    return 1;
  }
  FILE *f = fopen(argv[2], "rb");
  char magic[8];
  unsigned n;
  if (!f || fread(magic, 8, 1, f) != 1 || memcmp(magic, "ASRREF1", 8) || fread(&n, 4, 1, f) != 1) {
    fprintf(stderr, "bad %s\n", argv[2]);
    return 1;
  }
  double worst[4] = {0};
  int argmax_miss = 0;
  for (unsigned r = 0; r < n; r++) {
    if (fread(&ref, sizeof ref, 1, f) != 1) {
      fprintf(stderr, "short %s\n", argv[2]);
      return 1;
    }
    float sub[ENC_FRAMES][DIM], dec[DIM], next[STATE], lp, lps[LOGITS];
    rnnt_subsample(ref.fbank, sub);
    rnnt_decode(ref.token, ref.state, dec, next);
    int k = rnnt_joint(ref.enc, ref.dec_in, &lp, lps);
    double e[4] = {rel(&sub[0][0], &ref.sub[0][0], ENC_FRAMES * DIM), rel(dec, ref.dec, DIM),
                   rel(next, ref.next, STATE), rel(lps, ref.logprobs, LOGITS)};
    for (int i = 0; i < 4; i++) worst[i] = e[i] > worst[i] ? e[i] : worst[i];
    int best = 0;
    for (int i = 1; i < LOGITS; i++) best = ref.logprobs[i] > ref.logprobs[best] ? i : best;
    argmax_miss += k != best || fabsf(lp - ref.logprobs[best]) > 1e-3f;
  }
  printf("%u records; worst rms error: subsampler %.2g, decoder %.2g, state %.2g, joint %.2g; argmax misses %d\n",
         n, worst[0], worst[1], worst[2], worst[3], argmax_miss);
  int ok = worst[0] < 1e-5 && worst[1] < 1e-5 && worst[2] < 1e-5 && worst[3] < 1e-5 && !argmax_miss;
  puts(ok ? "ok" : "FAIL");
  return !ok;
}
