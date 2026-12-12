// The part of Amlogic NNSDK (libnnsdk.so) that stationd's NPU helpers use.
//
// Two builds of the library, two layouts. 32-bit helpers load the
// speaker's own /usr/lib/libnnsdk.so (v2.3.0), laid out as maind calls it.
// 64-bit helpers load v1.9.4 from Khadas aml-npu 6.4.8.7.7.1.1 (fetched by
// stationd/deploy/fetch-lib64.sh into /data/opt/stationd/lib64), laid out
// as its nn_sdk.h; that header is not redistributable, so the fields are
// declared here.
#ifndef STATIOND_NNSDK_H
#define STATIOND_NNSDK_H

#define NN_NBG_MEMORY 1
#define TENSOR_RAW_DATA 1  // float32 input, quantized by the library
#define AML_OUTDATA_FLOAT32 0

#ifdef __aarch64__
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define LIB64 "/data/opt/stationd/lib64"
#define LIBNNSDK "libnnsdk.so"

// zig links only DT_RUNPATH, which does not reach libnnsdk's own
// dependencies, and the speaker's /usr/lib holds their 32-bit namesakes:
// run again with LD_LIBRARY_PATH, which does. By the real path, not
// /proc/self/exe, so that ps and pidof see the helper's name. Call first
// in main.
static void lib64_reexec(char **argv) {
  const char *p = getenv("LD_LIBRARY_PATH");
  char self[4096];
  ssize_t n = readlink("/proc/self/exe", self, sizeof self - 1);
  if ((p && !strcmp(p, LIB64)) || n <= 0) return;
  self[n] = 0;
  setenv("LD_LIBRARY_PATH", LIB64, 1);
  execv(self, argv);
}
typedef struct {
  int typeSize;
  const char *path, *pdata;
  int length, modelType, nbgType;
  struct { int io_type; unsigned char *in[16], *out[16]; } inOut;
} aml_config;
typedef struct {
  int typeSize, input_index, size;
  unsigned char *input;
  int input_type;
  struct { int valid; float mean[3], scale; int format, int16_type, debug; } info;
} nn_input;
typedef struct { int typeSize, mdType, perfMode, format; } aml_output_config_t;
typedef struct {
  unsigned size;
  unsigned char *buf;
  void *param;
  char name[64];
  int out_format;
} outBuf_t;
typedef struct {
  int typeSize;
  unsigned num;
  outBuf_t out[32];
} nn_output;
// aml_util_getOutputTensorInfo(nbg): `info` in nn_sdk.h.
#define AML_OUTDATA_RAW 1  // int16 as the NBG computes it, half the buffer
#define NN_BUFFER_FORMAT_INT16 5
#define NN_BUFFER_QUANTIZE_DYNAMIC_FIXED_POINT 1
#define AML_INPUT_TENSOR 0  // aml_util_flushTensorHandle: inputs given in inOut
typedef struct {
  unsigned dims, sizes[6], data_format, data_type, quant_format;
  int fixed_point_pos;
  float scale;
  int zero_point;
  char name[64];
} tensor_attr;
typedef struct {
  unsigned valid, num;
  tensor_attr *info;
} tensor_info;
#else
#define LIBNNSDK "/usr/lib/libnnsdk.so"
// Newer SDKs append fields, kept zero.
typedef struct {
  int typeSize, length;
  const char *path, *pdata;
  int modelType, nbgType;
  char rest[4096];
} aml_config;
typedef struct {
  int typeSize, input_index, size;
  unsigned char *input;
  int input_type;
  int info[8];
} nn_input;
typedef struct { int typeSize, mdType, perfMode, format, order; } aml_output_config_t;
typedef struct {
  unsigned size;
  char name[64];
  unsigned char *buf;
  void *param;
  int out_format;
} outBuf_t;
typedef struct {
  int typeSize;
  unsigned num;
  outBuf_t out[64];
} nn_output;
#endif

#endif
