// asr-golos: offline speech recognition on the speaker for stationd's
// `websocket` STT provider (vosk-server protocol on 127.0.0.1).
//
// Runs the Golos RNN-T bundle (rnnt_recognizer/*_fp32_opt_pc.tflite) through
// the speaker's own libtflite.so, as maind does: Kaldi fbank, 52-frame
// encoder chunks with a KV cache, greedy RNN-T decoding while audio arrives.
//
// Usage: asr-golos [-t threads] [-s min_score] MODEL_DIR PORT
//        asr-golos [-t threads] MODEL_DIR -f FILE.wav...
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <dlfcn.h>
#include <errno.h>
#include <math.h>
#include <netinet/in.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

#define TFLITE_LIB "/system/vendor/quasar/libs/libtflite.so"
// libtflite.so exports no op resolver (maind brings one), so we call the
// hidden BuiltinOpResolverWithoutDefaultDelegates constructor by offset.
// The offset is only valid for libtflite.so sha256 a288d60d...7203; the
// prologue check refuses any other build instead of crashing.
#define CTOR_OFFSET 0x381f4
static const unsigned char CTOR_PROLOGUE[16] = {0x70, 0x40, 0x2d, 0xe9, 0x58, 0xd0, 0x4d, 0xe2,
                                                0x00, 0x40, 0xa0, 0xe1, 0x50, 0x00, 0xc0, 0xf2};

#define RATE 16000
#define WIN 320  // 20 ms
#define SHIFT 160
#define NFFT 512
#define MELS 80
#define CHUNK 52
#define LEFT 12  // CHUNK - 40 new frames per chunk
#define ENC_FRAMES 10
#define DIM 512
#define LOGITS 1004
#define BLANK 1003
#define TOKEN_OFFSET 4  // logits 0..3 are specials
#define MAX_POS 74      // encoder position tables have 75 rows
#define MAX_SYM 5
#define MAX_TOKENS 512
#define VOCAB 999
#define MAX_PAYLOAD (1 << 20)
#define IO_TIMEOUT_S 10

typedef void *P;
static struct {
  P (*model)(const char *);
  P (*opts)(void);
  void (*threads)(P, int);
  void (*delegate)(P, P);
  P (*create)(P, P *, P);
  int (*alloc)(P);
  int (*invoke)(P);
  int (*nin)(P), (*nout)(P);
  P (*in)(P, int);
  P (*out)(P, int);
  P (*data)(const P);
  const char *(*name)(const P);
  int (*ndims)(const P);
} tf;

static void die(const char *what) {
  fprintf(stderr, "asr-golos: %s\n", what);
  exit(1);
}

static P lib;

static P sym(const char *n) {
  P p = dlsym(lib, n);
  if (!p) die(n);
  return p;
}

// Opaque: the library's version decides the layout; num_threads comes first.
typedef struct { int num_threads; char rest[1020]; } XnnOpts;
static long long resolver[512];
static P resolver_ref = resolver;
static int nthreads = 1;

static void load_tflite(void) {
  lib = dlopen(TFLITE_LIB, RTLD_NOW);
  if (!lib) die(dlerror());
  tf.model = sym("TfLiteModelCreateFromFile");
  tf.opts = sym("TfLiteInterpreterOptionsCreate");
  tf.threads = sym("TfLiteInterpreterOptionsSetNumThreads");
  tf.delegate = sym("TfLiteInterpreterOptionsAddDelegate");
  tf.create = sym("TfLiteInterpreterCreateWithCustomResolver");
  tf.alloc = sym("TfLiteInterpreterAllocateTensors");
  tf.invoke = sym("TfLiteInterpreterInvoke");
  tf.nin = sym("TfLiteInterpreterGetInputTensorCount");
  tf.nout = sym("TfLiteInterpreterGetOutputTensorCount");
  tf.in = sym("TfLiteInterpreterGetInputTensor");
  tf.out = sym("TfLiteInterpreterGetOutputTensor");
  tf.data = sym("TfLiteTensorData");
  tf.name = sym("TfLiteTensorName");
  tf.ndims = sym("TfLiteTensorNumDims");
  Dl_info info;
  if (!dladdr(tf.model, &info)) die("dladdr");
  char *ctor = (char *)info.dli_fbase + CTOR_OFFSET;
  if (memcmp(ctor, CTOR_PROLOGUE, sizeof CTOR_PROLOGUE)) die("unknown libtflite.so build");
  ((void (*)(P))ctor)(resolver);
}

static P interpreter(const char *dir, const char *file, int threads) {
  char path[1024];
  snprintf(path, sizeof path, "%s/rnnt_recognizer/%s", dir, file);
  P model = tf.model(path);
  if (!model) die(path);
  P opts = tf.opts();
  tf.threads(opts, threads);
  XnnOpts (*xdef)(void) = dlsym(lib, "TfLiteXNNPackDelegateOptionsDefault");
  P (*xcreate)(const XnnOpts *) = dlsym(lib, "TfLiteXNNPackDelegateCreate");
  if (xdef && xcreate) {
    XnnOpts o = xdef();
    o.num_threads = threads;
    tf.delegate(opts, xcreate(&o));
  }
  P it = tf.create(model, &resolver_ref, opts);
  if (!it || tf.alloc(it)) die(path);
  return it;
}

static float *input(P it, const char *key) {
  for (int i = 0; i < tf.nin(it); i++)
    if (strstr(tf.name(tf.in(it, i)), key)) return tf.data(tf.in(it, i));
  die(key);
  return NULL;
}

// An output by its signature name, or by rank when name is NULL.
static const float *output(P it, const char *name, int rank) {
  for (int i = 0; i < tf.nout(it); i++) {
    const P t = tf.out(it, i);
    if (name ? !strcmp(tf.name(t), name) : tf.ndims(t) == rank) return tf.data(t);
  }
  die(name ? name : "output");
  return NULL;
}

static P enc, dec, joint;
static char vocab[VOCAB][32];

static void load_model(const char *dir) {
  load_tflite();
  enc = interpreter(dir, "encoder_fp32_opt_pc.tflite", nthreads);
  dec = interpreter(dir, "decoder_fp32_opt_pc.tflite", 1);
  joint = interpreter(dir, "joint_fp32_opt_pc.tflite", 1);
  char path[1024], line[256];
  snprintf(path, sizeof path, "%s/rnnt_recognizer/subword_dict.txt", dir);
  FILE *f = fopen(path, "r");
  if (!f) die(path);
  for (int i = 0; i < VOCAB; i++)
    if (!fgets(line, sizeof line, f) || sscanf(line, "%31s", vocab[i]) != 1) die("short subword_dict.txt");
  fclose(f);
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

// One utterance, recognized while its audio arrives.
static struct {
  float wave[WIN];
  int nwave;
  float feats[CHUNK][MELS];
  int nfeats, chunk;
  int tokens[MAX_TOKENS], ntokens;
  double score;
  long samples;
} rec;

static void dec_step(int token) {
  *(int *)input(dec, "token") = token;
  tf.invoke(dec);
  memcpy(input(dec, "state"), output(dec, NULL, 3), 4 * 192 * sizeof(float));
  memcpy(input(joint, "decoder_out"), output(dec, NULL, 2), DIM * sizeof(float));
}

static void rec_reset(void) {
  memset(&rec, 0, sizeof rec);
  rec.nfeats = LEFT;  // zero left context, as the reference pads
  memset(input(enc, "kv_cache"), 0, 14 * 8 * 80 * 64 * sizeof(float));
  memset(input(dec, "state"), 0, 4 * 192 * sizeof(float));
  dec_step(BLANK);  // start of sequence
}

static void run_chunk(void) {
  memcpy(input(enc, "fbanks"), rec.feats, sizeof rec.feats);
  *(int *)input(enc, "chunk_pos") = rec.chunk < MAX_POS ? rec.chunk : MAX_POS;
  rec.chunk++;
  if (tf.invoke(enc)) die("encoder failed");
  memcpy(input(enc, "kv_cache"), output(enc, NULL, 5), 14 * 8 * 80 * 64 * sizeof(float));
  const float *frames = output(enc, "StatefulPartitionedCall:2", 0);
  float *enc_in = input(joint, "encoder_out");
  for (int f = 0; f < ENC_FRAMES; f++) {
    memcpy(enc_in, frames + f * DIM, DIM * sizeof(float));
    for (int s = 0; s < MAX_SYM; s++) {
      if (tf.invoke(joint)) die("joint failed");
      const float *lp = output(joint, NULL, 2);
      int k = 0;
      for (int i = 1; i < LOGITS; i++)
        if (lp[i] > lp[k]) k = i;
      rec.score += lp[k];
      if (k == BLANK) break;
      if (rec.ntokens < MAX_TOKENS) rec.tokens[rec.ntokens++] = k;
      dec_step(k);
    }
  }
  memmove(rec.feats, rec.feats[CHUNK - LEFT], LEFT * sizeof rec.feats[0]);
  rec.nfeats = LEFT;
}

static void rec_feed(const int16_t *pcm, int n) {
  rec.samples += n;
  for (int i = 0; i < n; i++) {
    rec.wave[rec.nwave++] = pcm[i];
    if (rec.nwave < WIN) continue;
    fbank_frame(rec.wave, rec.feats[rec.nfeats++]);
    memmove(rec.wave, rec.wave + SHIFT, (WIN - SHIFT) * sizeof(float));
    rec.nwave = WIN - SHIFT;
    if (rec.nfeats == CHUNK) run_chunk();
  }
}

// The text, written as a JSON string body into out.
static void rec_finish(char *out, size_t cap) {
  if (rec.nfeats > LEFT) {
    memset(rec.feats[rec.nfeats], 0, (CHUNK - rec.nfeats) * sizeof rec.feats[0]);
    run_chunk();
  }
  size_t n = 0;
  for (int i = 0; i < rec.ntokens; i++) {
    int v = rec.tokens[i] - TOKEN_OFFSET;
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

static double clock_ms(clockid_t id) {
  struct timespec t;
  clock_gettime(id, &t);
  return t.tv_sec * 1e3 + t.tv_nsec / 1e6;
}

static int run_files(char **files, int n) {
  for (int i = 0; i < n; i++) {
    FILE *f = fopen(files[i], "rb");
    if (!f) die(files[i]);
    double t0 = clock_ms(CLOCK_MONOTONIC), c0 = clock_ms(CLOCK_PROCESS_CPUTIME_ID);
    rec_reset();
    int16_t buf[3200];
    size_t got;
    fseek(f, 44, SEEK_SET);  // 16 kHz mono s16 WAV header
    while ((got = fread(buf, 2, 3200, f)) > 0) rec_feed(buf, (int)got);
    fclose(f);
    char text[4096];
    rec_finish(text, sizeof text);
    printf("%s\t%.2f\t%.0f\t%.0f\t%.3f\t%s\n", files[i], rec.samples / (double)RATE,
           clock_ms(CLOCK_MONOTONIC) - t0, clock_ms(CLOCK_PROCESS_CPUTIME_ID) - c0, rec.score, text);
  }
  return 0;
}

// WebSocket server: the client side of stationd's speech/websocket.rs with
// "protocol": "vosk". One connection at a time.
static struct { int fd, pos, len; unsigned char buf[8192]; } conn;

static int read_byte(void) {
  if (conn.pos == conn.len) {
    ssize_t r = recv(conn.fd, conn.buf, sizeof conn.buf, 0);
    if (r <= 0) return -1;
    conn.pos = 0, conn.len = (int)r;
  }
  return conn.buf[conn.pos++];
}

static int read_n(unsigned char *p, size_t n) {
  for (size_t i = 0; i < n; i++) {
    int c = read_byte();
    if (c < 0) return -1;
    p[i] = (unsigned char)c;
  }
  return 0;
}

static int send_all(const void *p, size_t n) {
  while (n) {
    ssize_t w = send(conn.fd, p, n, MSG_NOSIGNAL);
    if (w <= 0) return -1;
    p = (const char *)p + w, n -= (size_t)w;
  }
  return 0;
}

static int send_frame(int opcode, const char *p, size_t n) {
  unsigned char h[4] = {0x80 | opcode, (unsigned char)n};
  size_t hn = 2;
  if (n >= 126) h[1] = 126, h[2] = n >> 8, h[3] = n & 0xff, hn = 4;
  return send_all(h, hn) || send_all(p, n);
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

static int handshake(void) {
  char req[4096];
  size_t n = 0;
  while (n < 4 || memcmp(req + n - 4, "\r\n\r\n", 4)) {
    int c = read_byte();
    if (c < 0 || n == sizeof req - 1) return -1;
    req[n++] = (char)c;
  }
  req[n] = 0;
  char *key = NULL;
  for (char *line = strtok(req, "\r\n"); line; line = strtok(NULL, "\r\n"))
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
  return send_all(resp, (size_t)len);
}

static float min_score = -INFINITY;

static void serve(void) {
  static unsigned char payload[MAX_PAYLOAD + 1];
  char text[4096];
  int odd = -1;  // a PCM byte split across frames
  int text_op = 0;
  size_t text_len = 0;
  if (handshake()) return;
  rec_reset();
  for (;;) {
    unsigned char h[2], ext[8], mask[4];
    if (read_n(h, 2)) return;
    int op = h[0] & 15;
    uint64_t len = h[1] & 127;
    if (len == 126 || len == 127) {
      int k = len == 126 ? 2 : 8;
      if (read_n(ext, k)) return;
      len = 0;
      for (int i = 0; i < k; i++) len = len << 8 | ext[i];
    }
    if (len > MAX_PAYLOAD || ((h[1] & 128) && read_n(mask, 4)) || read_n(payload, len)) return;
    if (h[1] & 128)
      for (uint64_t i = 0; i < len; i++) payload[i] ^= mask[i & 3];
    if (op == 0) op = text_op ? 1 : 2;
    if (op == 8) {
      send_frame(8, "", 0);
      return;
    }
    if (op == 9) {
      send_frame(10, (char *)payload, len);
      continue;
    }
    if (op == 2) {
      unsigned char *p = payload;
      if (odd >= 0 && len) {
        int16_t s = (int16_t)(odd | p[0] << 8);
        rec_feed(&s, 1);
        p++, len--, odd = -1;
      }
      static int16_t pcm[MAX_PAYLOAD / 2];
      memcpy(pcm, p, len & ~1ULL);  // the speaker is little-endian, as the PCM is
      rec_feed(pcm, (int)(len / 2));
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
      send_frame(8, "\x03\xeb", 2);  // 1003: unsupported data
      return;
    }
    if (!strstr(text, "\"eof\"")) continue;
    double t0 = clock_ms(CLOCK_MONOTONIC);
    char words[2048], reply[2100];
    rec_finish(words, sizeof words);
    // Below min_score the reply is empty, so stationd asks the next route;
    // the score lets stationd judge the rest by its local_asr thresholds.
    int confident = rec.score >= min_score;
    snprintf(reply, sizeof reply, "{\"text\": \"%s\", \"score\": %.3f}", confident ? words : "", rec.score);
    send_frame(1, reply, strlen(reply));
    send_frame(8, "\x03\xe8", 2);
    fprintf(stderr, "asr-golos: %.2f s audio, %.0f ms after eof, score %.2f%s\n", rec.samples / (double)RATE,
            clock_ms(CLOCK_MONOTONIC) - t0, rec.score, confident ? "" : ", below min_score");
    shutdown(conn.fd, SHUT_WR);
    while (read_byte() >= 0) {}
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

int main(int argc, char **argv) {
  int opt;
  while ((opt = getopt(argc, argv, "+t:s:")) != -1) {
    if (opt == 't') nthreads = atoi(optarg);
    else if (opt == 's') min_score = strtof(optarg, NULL);
    else return 2;
  }
  if (argc - optind < 2 || nthreads < 1) {
    fprintf(stderr, "usage: %s [-t threads] [-s min_score] MODEL_DIR PORT | MODEL_DIR -f FILE.wav...\n", argv[0]);
    return 2;
  }
  init_fbank();
  load_model(argv[optind]);
  if (!strcmp(argv[optind + 1], "-f")) return run_files(argv + optind + 2, argc - optind - 2);
  int port = atoi(argv[optind + 1]);
  if (port <= 0 || port > 65535) die("bad port");
  signal(SIGPIPE, SIG_IGN);
  int s = listen_on(port);
  fprintf(stderr, "asr-golos: listening on 127.0.0.1:%d\n", port);
  for (;;) {
    int fd = accept(s, NULL, NULL);
    if (fd < 0) continue;
    struct timeval tv = {IO_TIMEOUT_S, 0};
    setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
    setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof tv);
    conn.fd = fd, conn.pos = conn.len = 0;
    serve();
    close(fd);
  }
}
