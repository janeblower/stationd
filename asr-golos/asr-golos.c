// asr-golos: offline speech recognition on the speaker for stationd's
// `websocket` STT provider (vosk-server protocol on 127.0.0.1).
//
// Runs the Golos RNN-T as maind's NNSDK backend does, without its
// libraries: Kaldi fbank, 52-frame chunks into the convolutional
// subsampler (CPU), the encoder with its KV cache on the NPU
// (encoder_npu.nb through 64-bit libnnsdk.so from /data/opt/stationd/lib64),
// greedy RNN-T decoding with the LSTM decoder and joint on the CPU, while
// audio arrives. One process serves every port given, a thread each; the
// NPU runs one chunk at a time.
//
// Usage: asr-golos [-s min_score] MODEL_DIR PORT...
//        asr-golos MODEL_DIR -f FILE.wav...
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <dlfcn.h>
#include <errno.h>
#include <math.h>
#include <netinet/in.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

#include "../npu/nnsdk.h"
#include "rnnt.h"

#define RATE 16000
#define WIN 320  // 20 ms
#define SHIFT 160
#define NFFT 512
#define LEFT 12  // CHUNK - 40 new frames per chunk
#define BLANK 1003
#define TOKEN_OFFSET 4  // logits 0..3 are specials
#define ROPE 75         // the encoder's position one-hots: min(chunk, 74)
#define MASK 9          // and min(chunk, 8)
#define KV (112 * 80 * 64)
#define MAX_SYM 5
#define MAX_TOKENS 512
#define VOCAB 999
#define MAX_PAYLOAD (1 << 20)
#define IO_TIMEOUT_S 10
#define MAX_PORTS 4

static void die(const char *what) {
  fprintf(stderr, "asr-golos: %s\n", what);
  exit(1);
}

static double clock_ms(clockid_t id) {
  struct timespec t;
  clock_gettime(id, &t);
  return t.tv_sec * 1e3 + t.tv_nsec / 1e6;
}

// The encoder NBG; its inputs and outputs in ONNX order: fbanks (the
// subsampler's output), rope, mask, kv in; logits, kv, joint_proj out.
// The outputs are int16 fixed point; read raw, they skip the library's
// slow conversion to float. The kv input is int16 with the kv output's
// fixed point, in our own buffer: the cache stays raw between chunks.
// libnnsdk's raw input types are unusable for it (BINARY copies only
// 1960 bytes, QTENSOR reads 4 bytes per value).
#define IN_KV 3
#define OUT_KV 1
#define OUT_JOINT 2
static struct {
  void *ctx;
  int (*input_set)(void *, nn_input *);
  nn_output *(*output_get)(void *, aml_output_config_t);
  int (*flush)(void *, int);
  int16_t *kv;
  float joint_scale;
  pthread_mutex_t lock;
} npu = {.lock = PTHREAD_MUTEX_INITIALIZER};

static void dequant(const nn_output *o, int k, float scale, float *out, int n) {
  const int16_t *q = (const int16_t *)o->out[k].buf;
  for (int i = 0; i < n; i++) out[i] = q[i] * scale;
}

static int npu_run(const float x[ENC_FRAMES][DIM], int chunk, int16_t *kv, float joint[ENC_FRAMES][DIM]) {
  float rope[ROPE] = {0}, mask[MASK] = {0};
  rope[chunk < ROPE - 1 ? chunk : ROPE - 1] = 1;
  mask[chunk < MASK - 1 ? chunk : MASK - 1] = 1;
  nn_input in[IN_KV] = {{sizeof *in, 0, ENC_FRAMES * DIM * sizeof(float), (unsigned char *)x, TENSOR_RAW_DATA},
                        {sizeof *in, 1, sizeof rope, (unsigned char *)rope, TENSOR_RAW_DATA},
                        {sizeof *in, 2, sizeof mask, (unsigned char *)mask, TENSOR_RAW_DATA}};
  aml_output_config_t oc = {sizeof oc, 0, 0, AML_OUTDATA_RAW};
  int rc = -1;
  pthread_mutex_lock(&npu.lock);
  int i = 0;
  while (i < IN_KV && !npu.input_set(npu.ctx, &in[i])) i++;
  memcpy(npu.kv, kv, KV * sizeof *kv);
  nn_output *o = i == IN_KV && !npu.flush(npu.ctx, AML_INPUT_TENSOR) ? npu.output_get(npu.ctx, oc) : NULL;
  if (o && o->num == 3 && o->out[OUT_KV].size >= KV * sizeof(int16_t) &&
      o->out[OUT_JOINT].size >= ENC_FRAMES * DIM * sizeof(int16_t)) {
    memcpy(kv, o->out[OUT_KV].buf, KV * sizeof *kv);
    dequant(o, OUT_JOINT, npu.joint_scale, &joint[0][0], ENC_FRAMES * DIM);
    rc = 0;
  }
  pthread_mutex_unlock(&npu.lock);
  return rc;
}

static void *read_file(const char *path, long *len) {
  FILE *f = fopen(path, "rb");
  if (!f) die(path);
  fseek(f, 0, SEEK_END);
  *len = ftell(f);
  fseek(f, 0, SEEK_SET);
  char *p = malloc(*len > 0 ? *len : 1);
  if (*len <= 0 || !p || fread(p, 1, *len, f) != (size_t)*len) die(path);
  fclose(f);
  return p;
}

static char vocab[VOCAB][32];

static void load_model(const char *dir) {
  char path[1024], line[256];
  snprintf(path, sizeof path, "%s/rnnt_recognizer/cpu_parts.bin", dir);
  const char *err = rnnt_load(path);
  if (err) die(err);
  snprintf(path, sizeof path, "%s/rnnt_recognizer/subword_dict.txt", dir);
  FILE *f = fopen(path, "r");
  if (!f) die(path);
  for (int i = 0; i < VOCAB; i++)
    if (!fgets(line, sizeof line, f) || sscanf(line, "%31s", vocab[i]) != 1) die("short subword_dict.txt");
  fclose(f);

  // libnnsdk.so calls libm without listing it as needed.
  dlopen("libm.so.6", RTLD_NOW | RTLD_GLOBAL);
  void *lib = dlopen(LIBNNSDK, RTLD_NOW);
  if (!lib) die(dlerror());
  void *(*create)(aml_config *) = dlsym(lib, "aml_module_create");
  npu.input_set = dlsym(lib, "aml_module_input_set");
  npu.output_get = dlsym(lib, "aml_module_output_get");
  npu.flush = dlsym(lib, "aml_util_flushTensorHandle");
  unsigned char *(*malloc_aligned)(int) = dlsym(lib, "aml_util_mallocAlignedBuffer");
  tensor_info *(*inputs)(const char *) = dlsym(lib, "aml_util_getInputTensorInfo");
  tensor_info *(*outputs)(const char *) = dlsym(lib, "aml_util_getOutputTensorInfo");
  if (!create || !npu.input_set || !npu.output_get || !npu.flush || !malloc_aligned || !inputs || !outputs)
    die("not an NNSDK library");
  snprintf(path, sizeof path, "%s/rnnt_recognizer/encoder_npu.nb", dir);
  static aml_config cfg;
  long len;
  cfg.typeSize = sizeof cfg, cfg.pdata = read_file(path, &len), cfg.length = (int)len, cfg.nbgType = NN_NBG_MEMORY;
  tensor_info *t = outputs(cfg.pdata);
  if (!t || t->num != 3) die("encoder_npu.nb does not match this model");
  for (int k = OUT_KV; k <= OUT_JOINT; k++)
    if (t->info[k].data_format != NN_BUFFER_FORMAT_INT16 || t->info[k].quant_format != NN_BUFFER_QUANTIZE_DYNAMIC_FIXED_POINT)
      die("encoder_npu.nb outputs are not int16 fixed point");
  tensor_info *ti = inputs(cfg.pdata);
  if (!ti || ti->num != 4 || ti->info[IN_KV].data_format != NN_BUFFER_FORMAT_INT16 ||
      ti->info[IN_KV].quant_format != NN_BUFFER_QUANTIZE_DYNAMIC_FIXED_POINT ||
      ti->info[IN_KV].fixed_point_pos != t->info[OUT_KV].fixed_point_pos)
    die("encoder_npu.nb kv input is not int16 like its kv output");
  npu.joint_scale = ldexpf(1, -t->info[OUT_JOINT].fixed_point_pos);
  npu.kv = (int16_t *)malloc_aligned(KV * sizeof *npu.kv);
  if (!npu.kv) die("out of memory");
  cfg.inOut.in[IN_KV] = (unsigned char *)npu.kv;
  npu.ctx = create(&cfg);
  if (!npu.ctx) die("aml_module_create failed");
  free((void *)cfg.pdata);  // the library keeps its own copy: 46 MB less
  // maind runs the graph once on zeros before any audio.
  static float x[ENC_FRAMES][DIM], joint[ENC_FRAMES][DIM];
  static int16_t kv[KV];
  if (npu_run(x, 0, kv, joint)) die("encoder_npu.nb does not match this model");
}

// Kaldi fbank as torchaudio.compliance.kaldi.fbank computes it with the
// bundle's features_config.json (hamming, preemphasis 0.97, power, log mel),
// without dither, as the Python reference does.
static float window[WIN], mel[MELS][NFFT / 2], cosv[NFFT / 2], sinv[NFFT / 2];

static double mel_scale(double f) { return 1127.0 * log(1.0 + f / 700.0); }

static void init_fbank(void) {
  for (int i = 0; i < WIN; i++) window[i] = 0.54 - 0.46 * cos(2 * M_PI * i / (WIN - 1));
  for (int i = 0; i < NFFT / 2; i++) cosv[i] = cos(2 * M_PI * i / NFFT), sinv[i] = -sin(2 * M_PI * i / NFFT);
  double lo = mel_scale(0), delta = (mel_scale(RATE / 2.0) - lo) / (MELS + 1);
  for (int b = 0; b < MELS; b++) {
    double left = lo + b * delta, center = left + delta, right = center + delta;
    for (int i = 0; i < NFFT / 2; i++) {
      double m = mel_scale((double)RATE / NFFT * i);
      double w = fmin((m - left) / (center - left), (right - m) / (right - center));
      mel[b][i] = w > 0 ? w : 0;
    }
  }
}

static void fft(float *re, float *im) {
  for (int i = 1, j = 0; i < NFFT; i++) {
    int bit = NFFT >> 1;
    for (; j & bit; bit >>= 1) j ^= bit;
    j ^= bit;
    if (i < j) {
      float t = re[i]; re[i] = re[j]; re[j] = t;
      t = im[i]; im[i] = im[j]; im[j] = t;
    }
  }
  for (int len = 2; len <= NFFT; len <<= 1)
    for (int i = 0; i < NFFT; i += len)
      for (int k = 0; k < len / 2; k++) {
        float c = cosv[k * (NFFT / len)], s = sinv[k * (NFFT / len)];
        int a = i + k, b = a + len / 2;
        float xr = re[b] * c - im[b] * s, xi = re[b] * s + im[b] * c;
        re[b] = re[a] - xr, im[b] = im[a] - xi;
        re[a] += xr, im[a] += xi;
      }
}

static void fbank_frame(const float *x, float *out) {
  float re[NFFT] = {0}, im[NFFT] = {0};
  double mean = 0;
  for (int i = 0; i < WIN; i++) mean += x[i];
  mean /= WIN;
  for (int i = 0; i < WIN; i++) re[i] = x[i] - mean;
  for (int i = WIN - 1; i > 0; i--) re[i] -= 0.97f * re[i - 1];
  re[0] -= 0.97f * re[0];
  for (int i = 0; i < WIN; i++) re[i] *= window[i];
  fft(re, im);
  float power[NFFT / 2];
  for (int i = 0; i < NFFT / 2; i++) power[i] = re[i] * re[i] + im[i] * im[i];
  for (int b = 0; b < MELS; b++) {
    double e = 0;
    for (int i = 0; i < NFFT / 2; i++) e += mel[b][i] * power[i];
    out[b] = logf(fmaxf((float)e, 1.1920929e-07f));
  }
}

// One connection and its utterance, recognized while the audio arrives.
typedef struct {
  int fd, pos, len;
  unsigned char buf[8192];
  float wave[WIN];
  int nwave;
  float feats[CHUNK][MELS];
  int nfeats, chunk;
  int16_t kv[KV];
  float state[STATE], dec[DIM];
  int tokens[MAX_TOKENS], ntokens;
  double score, npu_ms;
  long samples;
} Stream;

static void dec_step(Stream *s, int token) {
  float next[STATE];
  rnnt_decode(token, s->state, s->dec, next);
  memcpy(s->state, next, sizeof next);
}

static void rec_reset(Stream *s) {
  s->nwave = s->chunk = s->ntokens = 0;
  s->score = s->npu_ms = 0;
  s->samples = 0;
  memset(s->feats, 0, sizeof s->feats);
  s->nfeats = LEFT;  // zero left context, as the reference pads
  memset(s->kv, 0, sizeof s->kv);
  memset(s->state, 0, sizeof s->state);
  dec_step(s, BLANK);  // start of sequence
}

static void run_chunk(Stream *s) {
  float x[ENC_FRAMES][DIM], frames[ENC_FRAMES][DIM];
  rnnt_subsample(s->feats, x);
  double t0 = clock_ms(CLOCK_MONOTONIC);
  if (npu_run(x, s->chunk, s->kv, frames)) die("encoder failed");
  s->npu_ms += clock_ms(CLOCK_MONOTONIC) - t0;
  s->chunk++;
  for (int f = 0; f < ENC_FRAMES; f++)
    for (int n = 0; n < MAX_SYM; n++) {
      float lp;
      int k = rnnt_joint(frames[f], s->dec, &lp, NULL);
      s->score += lp;
      if (k == BLANK) break;
      if (s->ntokens < MAX_TOKENS) s->tokens[s->ntokens++] = k;
      dec_step(s, k);
    }
  memmove(s->feats, s->feats[CHUNK - LEFT], LEFT * sizeof s->feats[0]);
  s->nfeats = LEFT;
}

static void rec_feed(Stream *s, const int16_t *pcm, int n) {
  s->samples += n;
  for (int i = 0; i < n; i++) {
    s->wave[s->nwave++] = pcm[i];
    if (s->nwave < WIN) continue;
    fbank_frame(s->wave, s->feats[s->nfeats++]);
    memmove(s->wave, s->wave + SHIFT, (WIN - SHIFT) * sizeof(float));
    s->nwave = WIN - SHIFT;
    if (s->nfeats == CHUNK) run_chunk(s);
  }
}

// The text, written as a JSON string body into out.
static void rec_finish(Stream *s, char *out, size_t cap) {
  if (s->nfeats > LEFT) {
    memset(s->feats[s->nfeats], 0, (CHUNK - s->nfeats) * sizeof s->feats[0]);
    run_chunk(s);
  }
  size_t n = 0;
  for (int i = 0; i < s->ntokens; i++) {
    int v = s->tokens[i] - TOKEN_OFFSET;
    if (v < 0 || v >= VOCAB) continue;
    for (const char *p = vocab[v]; *p && n + 8 < cap;) {
      if (!strncmp(p, "\xe2\x96\x81", 3)) {  // U+2581 word start
        if (n) out[n++] = ' ';
        p += 3;
      } else {
        if (*p == '"' || *p == '\\') out[n++] = '\\';
        out[n++] = *p++;
      }
    }
  }
  out[n] = 0;
}

static Stream *stream_new(void) {
  Stream *s = calloc(1, sizeof *s);
  if (!s) die("out of memory");
  return s;
}

// Per file: name, seconds of audio, ms, ms of CPU, ms on the NPU, chunks, score, text.
static int run_files(char **files, int n) {
  Stream *s = stream_new();
  for (int i = 0; i < n; i++) {
    FILE *f = fopen(files[i], "rb");
    if (!f) die(files[i]);
    double t0 = clock_ms(CLOCK_MONOTONIC), c0 = clock_ms(CLOCK_PROCESS_CPUTIME_ID);
    rec_reset(s);
    int16_t buf[3200];
    size_t got;
    fseek(f, 44, SEEK_SET);  // 16 kHz mono s16 WAV header
    while ((got = fread(buf, 2, 3200, f)) > 0) rec_feed(s, buf, (int)got);
    fclose(f);
    char text[4096];
    rec_finish(s, text, sizeof text);
    printf("%s\t%.2f\t%.0f\t%.0f\t%.0f\t%d\t%.3f\t%s\n", files[i], s->samples / (double)RATE,
           clock_ms(CLOCK_MONOTONIC) - t0, clock_ms(CLOCK_PROCESS_CPUTIME_ID) - c0, s->npu_ms, s->chunk, s->score,
           text);
  }
  free(s);
  return 0;
}

// WebSocket server: the client side of stationd's speech/websocket.rs with
// "protocol": "vosk". One connection at a time per port.
static int read_byte(Stream *s) {
  if (s->pos == s->len) {
    ssize_t r = recv(s->fd, s->buf, sizeof s->buf, 0);
    if (r <= 0) return -1;
    s->pos = 0, s->len = (int)r;
  }
  return s->buf[s->pos++];
}

static int read_n(Stream *s, unsigned char *p, size_t n) {
  for (size_t i = 0; i < n; i++) {
    int c = read_byte(s);
    if (c < 0) return -1;
    p[i] = (unsigned char)c;
  }
  return 0;
}

static int send_all(Stream *s, const void *p, size_t n) {
  while (n) {
    ssize_t w = send(s->fd, p, n, MSG_NOSIGNAL);
    if (w <= 0) return -1;
    p = (const char *)p + w, n -= (size_t)w;
  }
  return 0;
}

static int send_frame(Stream *s, int opcode, const char *p, size_t n) {
  unsigned char h[4] = {0x80 | opcode, (unsigned char)n};
  size_t hn = 2;
  if (n >= 126) h[1] = 126, h[2] = n >> 8, h[3] = n & 0xff, hn = 4;
  return send_all(s, h, hn) || send_all(s, p, n);
}

static void sha1(const unsigned char *msg, size_t len, unsigned char out[20]) {
  uint32_t h[5] = {0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0};
  size_t total = (len + 9 + 63) / 64 * 64;
  unsigned char block[64];
  for (size_t off = 0; off < total; off += 64) {
    for (int i = 0; i < 64; i++) {
      size_t k = off + i;
      block[i] = k < len ? msg[k] : k == len ? 0x80 : 0;
      if (k >= total - 8) block[i] = (unsigned char)((uint64_t)len * 8 >> (8 * (total - 1 - k)));
    }
    uint32_t w[80], a = h[0], b = h[1], c = h[2], d = h[3], e = h[4];
    for (int i = 0; i < 16; i++)
      w[i] = (uint32_t)block[4 * i] << 24 | block[4 * i + 1] << 16 | block[4 * i + 2] << 8 | block[4 * i + 3];
    for (int i = 16; i < 80; i++) {
      uint32_t x = w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16];
      w[i] = x << 1 | x >> 31;
    }
    for (int i = 0; i < 80; i++) {
      uint32_t f = i < 20 ? (b & c) | (~b & d) : i < 40 ? b ^ c ^ d : i < 60 ? (b & c) | (b & d) | (c & d) : b ^ c ^ d;
      uint32_t k = i < 20 ? 0x5A827999 : i < 40 ? 0x6ED9EBA1 : i < 60 ? 0x8F1BBCDC : 0xCA62C1D6;
      uint32_t t = (a << 5 | a >> 27) + f + e + k + w[i];
      e = d, d = c, c = b << 30 | b >> 2, b = a, a = t;
    }
    h[0] += a, h[1] += b, h[2] += c, h[3] += d, h[4] += e;
  }
  for (int i = 0; i < 20; i++) out[i] = (unsigned char)(h[i / 4] >> (24 - 8 * (i % 4)));
}

static void base64(const unsigned char *in, int n, char *out) {
  static const char t[] = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  for (int i = 0; i < n; i += 3) {
    uint32_t v = in[i] << 16 | (i + 1 < n ? in[i + 1] << 8 : 0) | (i + 2 < n ? in[i + 2] : 0);
    *out++ = t[v >> 18], *out++ = t[v >> 12 & 63];
    *out++ = i + 1 < n ? t[v >> 6 & 63] : '=';
    *out++ = i + 2 < n ? t[v & 63] : '=';
  }
  *out = 0;
}

static int handshake(Stream *s) {
  char req[4096];
  size_t n = 0;
  while (n < 4 || memcmp(req + n - 4, "\r\n\r\n", 4)) {
    int c = read_byte(s);
    if (c < 0 || n == sizeof req - 1) return -1;
    req[n++] = (char)c;
  }
  req[n] = 0;
  char *key = NULL, *save;
  for (char *line = strtok_r(req, "\r\n", &save); line; line = strtok_r(NULL, "\r\n", &save))
    if (!strncasecmp(line, "Sec-WebSocket-Key:", 18)) key = line + 18;
  if (!key) return -1;
  while (*key == ' ') key++;
  char cat[128];
  unsigned char digest[20];
  char accept[32], resp[256];
  snprintf(cat, sizeof cat, "%.60s258EAFA5-E914-47DA-95CA-C5AB0DC85B11", key);
  sha1((unsigned char *)cat, strlen(cat), digest);
  base64(digest, 20, accept);
  int len = snprintf(resp, sizeof resp,
                     "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n"
                     "Connection: Upgrade\r\nSec-WebSocket-Accept: %s\r\n\r\n", accept);
  return send_all(s, resp, (size_t)len);
}

static float min_score = -INFINITY;

static void serve(Stream *s, unsigned char *payload, int16_t *pcm) {
  char text[4096];
  int odd = -1;  // a PCM byte split across frames
  int text_op = 0;
  size_t text_len = 0;
  if (handshake(s)) return;
  rec_reset(s);
  for (;;) {
    unsigned char h[2], ext[8], mask[4];
    if (read_n(s, h, 2)) return;
    int op = h[0] & 15;
    uint64_t len = h[1] & 127;
    if (len == 126 || len == 127) {
      int k = len == 126 ? 2 : 8;
      if (read_n(s, ext, k)) return;
      len = 0;
      for (int i = 0; i < k; i++) len = len << 8 | ext[i];
    }
    if (len > MAX_PAYLOAD || ((h[1] & 128) && read_n(s, mask, 4)) || read_n(s, payload, len)) return;
    if (h[1] & 128)
      for (uint64_t i = 0; i < len; i++) payload[i] ^= mask[i & 3];
    if (op == 0) op = text_op ? 1 : 2;
    if (op == 8) {
      send_frame(s, 8, "", 0);
      return;
    }
    if (op == 9) {
      send_frame(s, 10, (char *)payload, len);
      continue;
    }
    if (op == 2) {
      unsigned char *p = payload;
      if (odd >= 0 && len) {
        int16_t one = (int16_t)(odd | p[0] << 8);
        rec_feed(s, &one, 1);
        p++, len--, odd = -1;
      }
      memcpy(pcm, p, len & ~1ULL);  // the speaker is little-endian, as the PCM is
      rec_feed(s, pcm, (int)(len / 2));
      if (len & 1) odd = p[len - 1];
      continue;
    }
    if (op != 1) continue;
    if (text_len + len > sizeof text - 1) return;
    memcpy(text + text_len, payload, len);
    text_len += len, text_op = !(h[0] & 128);
    if (text_op) continue;
    text[text_len] = 0, text_len = 0;
    char *rate = strstr(text, "\"sample_rate\"");
    if (rate && atof(strchr(rate, ':') ? strchr(rate, ':') + 1 : "0") != RATE) {
      fprintf(stderr, "asr-golos: only %d Hz audio is supported\n", RATE);
      send_frame(s, 8, "\x03\xeb", 2);  // 1003: unsupported data
      return;
    }
    if (!strstr(text, "\"eof\"")) continue;
    double t0 = clock_ms(CLOCK_MONOTONIC);
    char words[2048], reply[2100];
    rec_finish(s, words, sizeof words);
    // Below min_score the reply is empty, so stationd asks the next route;
    // the score lets stationd judge the rest by its local_asr thresholds.
    int confident = s->score >= min_score;
    snprintf(reply, sizeof reply, "{\"text\": \"%s\", \"score\": %.3f}", confident ? words : "", s->score);
    send_frame(s, 1, reply, strlen(reply));
    send_frame(s, 8, "\x03\xe8", 2);
    fprintf(stderr, "asr-golos: %.2f s audio, %.0f ms after eof, %d chunks, %.0f ms NPU, score %.2f%s\n",
            s->samples / (double)RATE, clock_ms(CLOCK_MONOTONIC) - t0, s->chunk, s->npu_ms, s->score,
            confident ? "" : ", below min_score");
    shutdown(s->fd, SHUT_WR);
    while (read_byte(s) >= 0) {}
    return;
  }
}

static int listen_on(int port) {
  int s = socket(AF_INET, SOCK_STREAM, 0), one = 1;
  struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(port)};
  a.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
  setsockopt(s, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
  if (s < 0 || bind(s, (struct sockaddr *)&a, sizeof a) || listen(s, 4)) die(strerror(errno));
  return s;
}

static void *accept_loop(void *arg) {
  int ls = (int)(intptr_t)arg;
  Stream *s = stream_new();
  unsigned char *payload = malloc(MAX_PAYLOAD + 1);
  int16_t *pcm = malloc(MAX_PAYLOAD);
  if (!payload || !pcm) die("out of memory");
  for (;;) {
    int fd = accept(ls, NULL, NULL);
    if (fd < 0) continue;
    struct timeval tv = {IO_TIMEOUT_S, 0};
    setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
    setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof tv);
    s->fd = fd, s->pos = s->len = 0;
    serve(s, payload, pcm);
    close(fd);
  }
  return NULL;
}

int main(int argc, char **argv) {
  lib64_reexec(argv);
  int opt;
  while ((opt = getopt(argc, argv, "+s:")) != -1) {
    if (opt == 's') min_score = strtof(optarg, NULL);
    else return 2;
  }
  if (argc - optind < 2) {
    fprintf(stderr, "usage: %s [-s min_score] MODEL_DIR PORT... | MODEL_DIR -f FILE.wav...\n", argv[0]);
    return 2;
  }
  init_fbank();
  load_model(argv[optind]);
  if (!strcmp(argv[optind + 1], "-f")) return run_files(argv + optind + 2, argc - optind - 2);
  signal(SIGPIPE, SIG_IGN);
  int nports = argc - optind - 1;
  if (nports > MAX_PORTS) die("too many ports");
  int fds[MAX_PORTS];
  for (int i = 0; i < nports; i++) {
    int port = atoi(argv[optind + 1 + i]);
    if (port <= 0 || port > 65535) die("bad port");
    fds[i] = listen_on(port);
    fprintf(stderr, "asr-golos: listening on 127.0.0.1:%d\n", port);
  }
  for (int i = 1; i < nports; i++) {
    pthread_t t;
    if (pthread_create(&t, NULL, accept_loop, (void *)(intptr_t)fds[i])) die("pthread_create");
  }
  accept_loop((void *)(intptr_t)fds[0]);
}
