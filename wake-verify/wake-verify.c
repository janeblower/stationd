// wake-verify: the stock second stage of the «алиса» spotter on the NPU,
// for stationd without maind.
//
// Loads the spotter's verifier-model/model.nb (VeriSilicon NBG) through
// libnnsdk.so: the speaker's own when built for 32-bit ARM, as maind does,
// or the 64-bit one from /data/opt/stationd/lib64 when built for aarch64.
// Each request on stdin is float32 log-mel fbank [208][40] (the hit
// -1.94 s .. +0.16 s, 40 mel, 25/10 ms frames, no CMN); each answer on
// stdout is the float32 logits[1] - logits[0], which maind accepts above
// the model's threshold.
//
// Usage: wake-verify MODEL.nb [LIBNNSDK]
// The 64-bit build ignores LIBNNSDK: stationd passes the spotter's
// verifier-lib, the speaker's 32-bit library.
#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "../npu/nnsdk.h"

#define FRAMES 208
#define MELS 40
static void *(*create)(aml_config *);
static int (*input_set)(void *, nn_input *);
static nn_output *(*output_get)(void *, aml_output_config_t);

static void die(const char *what) {
  fprintf(stderr, "wake-verify: %s\n", what);
  exit(1);
}

static void *sym(void *lib, const char *name) {
  void *p = dlsym(lib, name);
  if (!p) die(name);
  return p;
}

static int run(void *ctx, float *feats, float *score) {
  nn_input in = {sizeof in, 0, FRAMES * MELS * sizeof(float), (unsigned char *)feats, TENSOR_RAW_DATA};
  aml_output_config_t oc = {sizeof oc, 0, 0, AML_OUTDATA_FLOAT32};
  if (input_set(ctx, &in)) return -1;
  nn_output *o = output_get(ctx, oc);
  if (!o || o->num != 1 || o->out[0].size != 2 * sizeof(float)) return -1;
  const float *l = (const float *)o->out[0].buf;
  *score = l[1] - l[0];
  return 0;
}

int main(int argc, char **argv) {
#ifdef __aarch64__
  lib64_reexec(argv);
#endif
  if (argc < 2 || argc > 3) {
    fprintf(stderr, "usage: %s MODEL.nb [LIBNNSDK]\n", argv[0]);
    return 2;
  }
  FILE *f = fopen(argv[1], "rb");
  if (!f) die(argv[1]);
  fseek(f, 0, SEEK_END);
  long n = ftell(f);
  fseek(f, 0, SEEK_SET);
  char *nb = malloc(n > 0 ? n : 1);
  if (n <= 0 || !nb || fread(nb, 1, n, f) != (size_t)n) die(argv[1]);
  fclose(f);
  // libnnsdk.so calls libm without listing it as needed.
  dlopen("libm.so.6", RTLD_NOW | RTLD_GLOBAL);
#ifdef __aarch64__
  void *lib = dlopen(LIBNNSDK, RTLD_NOW);
#else
  void *lib = dlopen(argc > 2 ? argv[2] : LIBNNSDK, RTLD_NOW);
#endif
  if (!lib) die(dlerror());
  create = sym(lib, "aml_module_create");
  input_set = sym(lib, "aml_module_input_set");
  output_get = sym(lib, "aml_module_output_get");
  static aml_config cfg;
  cfg.length = (int)n, cfg.pdata = nb, cfg.nbgType = NN_NBG_MEMORY;
#ifdef __aarch64__
  cfg.typeSize = sizeof cfg;
#endif
  void *ctx = create(&cfg);
  if (!ctx) die("aml_module_create failed");
  static float feats[FRAMES * MELS];
  float score;
  // maind runs the graph once on zeros before any audio.
  if (run(ctx, feats, &score)) die("unexpected model outputs");
  fprintf(stderr, "wake-verify: ready\n");
  while (fread(feats, sizeof feats, 1, stdin) == 1) {
    if (run(ctx, feats, &score)) die("inference failed");
    if (fwrite(&score, sizeof score, 1, stdout) != 1 || fflush(stdout)) return 1;
  }
  return 0;
}
