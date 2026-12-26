// vqe-capture: the echo-cancelled microphone for stationd when maind is not
// running. Reads LOOPBACK-A (hw:0,2: S16, 96 kHz, 8 channels, microphones
// 0-3 then speaker references 4-7) or a WAV of the same layout, runs it
// through the speaker's own libyandex_evil.so with maind's preset and serves
// `vqe_gain` on 127.0.0.1:PORT in maind's :9850 framing.
//
// Usage: vqe-capture [-P PRESET] [-d DEVICE | -f FILE.wav|-] [-p PORT] [-c CH_TYPE]
//   -P  VQE preset ("cucumber" or "yandexmicro"; auto-detected if omitted)
//   -c  VQE output channel type enum (default: auto, tries vqe_gain=9 then 1..8)
//   -f  read a file instead of ALSA: waits for the first client, then sends
//       as fast as the clients take it and exits at the end of the file.
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <dlfcn.h>
#include <errno.h>
#include <netinet/in.h>
#include <poll.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

#define LIBS "/system/vendor/quasar/libs/"
#define MODELS "/system/vendor/quasar/vqe_models"
// Verified from libyandex_evil.so jump table (0x1be7ac):
//   1 = RAW_MIC, 2 = RAW_MAIN_MIC_SYNC (no AEC!), 4 = RAW_SPEAKER,
//   6 = VQE_OMNI (vqe_0, 0 dB AEC+postfilter), 8 = VQE_BNR,
//   9 = VQE_OMNI_WITH_GAIN (vqe_gain, +34 dB).
#define OUT_VQE_0 6
#define OUT_VQE_GAIN 9
#define TYPE_IO_AUDIO_CHANNELS_DATA 158
#define MAX_CLIENTS 8
#define MAX_BLOCK 4096
// ~1 s of failed Process calls in a row: start the library over.
#define MAX_ERRORS 30

// alsa/pcm.h values
#define SND_PCM_STREAM_CAPTURE 1
#define SND_PCM_FORMAT_S16_LE 2
#define SND_PCM_ACCESS_RW_INTERLEAVED 3

typedef void *P;
static struct {
  P (*cfg_preset)(const char *, P *);
  void (*cfg_free)(P);
  uint32_t (*mics)(P), (*spks)(P), (*in_rate)(P), (*out_rate)(P), (*chunk)(P);
  P (*out_ch_count)(P, unsigned, uint32_t *);
  P (*create)(P, const char *, size_t, const void *, P *);
  void (*free)(P);
  P (*process)(P, const float *, size_t, const float *, size_t);
  P (*output)(P, unsigned, unsigned, const float **, size_t *);
  P (*set_logger)(void (*)(char, const char *));
  const char *(*message)(P);
  void (*error_free)(P);
} vqe;

static struct {
  int (*open)(P *, const char *, int, int);
  int (*set_params)(P, int, int, unsigned, unsigned, int, unsigned);
  long (*readi)(P, void *, unsigned long);
  int (*recover)(P, int, int);
  int (*start)(P);
  int (*close)(P);
  const char *(*strerror)(int);
} alsa;

static uint32_t mics, spks, in_rate, out_rate, chunk;
static const char *preset = NULL;
static const char *device = NULL;
static unsigned out_ch_type = 0;
static FILE *file;
static P pcm;
static int listener = -1, clients[MAX_CLIENTS], nclients;

static const char *detect_preset(void) {
  if (access("/sys/class/leds/micro:red:ring1", F_OK) == 0) return "yandexmicro";
  FILE *f = fopen("/proc/device-tree/compatible", "rb");
  if (f) {
    char buf[256];
    size_t n = fread(buf, 1, sizeof(buf) - 1, f);
    fclose(f);
    buf[n] = '\0';
    for (size_t i = 0; i < n; i++)
      if (buf[i] == '\0') buf[i] = ' ';
    if (strstr(buf, "yandexmicro") || strstr(buf, "station-micro")) return "yandexmicro";
    if (strstr(buf, "cucumber")) return "cucumber";
  }
  fprintf(stderr, "vqe-capture: unknown model, running as cucumber; choose a preset with -P\n");
  return "cucumber";
}

static void die(const char *what) {
  fprintf(stderr, "vqe-capture: %s\n", what);
  exit(1);
}

static void *sym(void *lib, const char *name) {
  void *p = dlsym(lib, name);
  if (!p) die(dlerror());
  return p;
}

// Every library call returns an error object, NULL on success.
static int failed(const char *what, P err) {
  if (!err) return 0;
  fprintf(stderr, "vqe-capture: %s: %s\n", what, vqe.message(err));
  vqe.error_free(err);
  return 1;
}

// The library's own log; priority is one of 'E', 'W', 'I', 'T'.
static void lib_log(char priority, const char *msg) {
  size_t n = strlen(msg);
  while (n && msg[n - 1] == '\n') n--;
  fprintf(stderr, "vqe-capture: lib %c: %.*s\n", priority, (int)n, msg);
}

static void load_vqe(void) {
  if (!dlopen(LIBS "libtflite.so", RTLD_NOW | RTLD_GLOBAL)) die(dlerror());
  void *l = dlopen(LIBS "libyandex_evil.so", RTLD_NOW);
  if (!l) die(dlerror());
  *(P *)&vqe.cfg_preset = sym(l, "YandexVqeC_Config_CreateFromPreset");
  *(P *)&vqe.cfg_free = sym(l, "YandexVqeC_Config_Free");
  *(P *)&vqe.mics = sym(l, "YandexVqeC_Config_GetMicsCount");
  *(P *)&vqe.spks = sym(l, "YandexVqeC_Config_GetSpeakersCount");
  *(P *)&vqe.in_rate = sym(l, "YandexVqeC_Config_GetInputSamplingRate");
  *(P *)&vqe.out_rate = sym(l, "YandexVqeC_Config_GetOutputSamplingRate");
  *(P *)&vqe.chunk = sym(l, "YandexVqeC_Config_GetInputChunkSize");
  *(P *)&vqe.out_ch_count = dlsym(l, "YandexVqeC_Config_GetOutputChannelCount");
  *(P *)&vqe.create = sym(l, "YandexVqeC_Create");
  *(P *)&vqe.free = sym(l, "YandexVqeC_Free");
  *(P *)&vqe.process = sym(l, "YandexVqeC_Process");
  *(P *)&vqe.output = sym(l, "YandexVqeC_GetOutputChannelData");
  *(P *)&vqe.message = sym(l, "YandexVqeC_Error_GetMessage");
  *(P *)&vqe.error_free = sym(l, "YandexVqeC_Error_Free");
  *(P *)&vqe.set_logger = sym(l, "YandexVqeC_SetLoggerHandler");
  failed("SetLoggerHandler", vqe.set_logger(lib_log));
}

static uint32_t query_out_ch_count(P cfg, unsigned ch_type) {
  if (!vqe.out_ch_count) return 0;
  uint32_t n = 0;
  P err = vqe.out_ch_count(cfg, ch_type, &n);
  if (err) {
    vqe.error_free(err);
    return 0;
  }
  return n;
}

static P create_vqe(void) {
  P cfg = NULL, h = NULL;
  if (failed("Config_CreateFromPreset", vqe.cfg_preset(preset, &cfg))) exit(1);
  mics = vqe.mics(cfg), spks = vqe.spks(cfg), in_rate = vqe.in_rate(cfg);
  out_rate = vqe.out_rate(cfg), chunk = vqe.chunk(cfg);
  if (!out_ch_type) {
    // Stock yandexmicro quasar.cfg uses mainChannel=spotterChannelName="vqe_0" (type 6, 0 dB);
    // ch_type 9 (vqe_gain) applies +34 dB (50x) on yandexmicro and clips speech.
    unsigned preferred = (strcmp(preset, "yandexmicro") == 0) ? OUT_VQE_0 : OUT_VQE_GAIN;
    out_ch_type = preferred;
    if (vqe.out_ch_count && query_out_ch_count(cfg, preferred) == 0) {
      static const unsigned order[] = {6, 9, 8, 1, 2, 3, 5, 7, 4};
      for (size_t i = 0; i < sizeof(order) / sizeof(order[0]); i++) {
        if (query_out_ch_count(cfg, order[i]) > 0) {
          out_ch_type = order[i];
          break;
        }
      }
    }
  }
  fprintf(stderr, "vqe-capture: preset=%s mics=%u spks=%u in=%u out=%u chunk=%u ch_type=%u\n",
          preset, mics, spks, in_rate, out_rate, chunk, out_ch_type);
  P err = vqe.create(cfg, MODELS, 0, NULL, &h);
  vqe.cfg_free(cfg);
  if (failed("Create", err)) exit(1);
  return h;
}

static void load_alsa(void) {
  void *l = dlopen("libasound.so.2", RTLD_NOW);
  if (!l) die(dlerror());
  *(P *)&alsa.open = sym(l, "snd_pcm_open");
  *(P *)&alsa.set_params = sym(l, "snd_pcm_set_params");
  *(P *)&alsa.readi = sym(l, "snd_pcm_readi");
  *(P *)&alsa.recover = sym(l, "snd_pcm_recover");
  *(P *)&alsa.start = sym(l, "snd_pcm_start");
  *(P *)&alsa.close = sym(l, "snd_pcm_close");
  *(P *)&alsa.strerror = sym(l, "snd_strerror");
}

// Retries until the device opens: it stays busy while maind holds it.
static void open_pcm(void) {
  unsigned latency_us = (in_rate == 48000) ? 160000 : 170667;
  for (int tries = 0;; tries++) {
    int err = alsa.open(&pcm, device, SND_PCM_STREAM_CAPTURE, 0);
    if (!err) {
      err = alsa.set_params(pcm, SND_PCM_FORMAT_S16_LE, SND_PCM_ACCESS_RW_INTERLEAVED, mics + spks, in_rate, 0,
                            latency_us);
      // set_params puts the capture start threshold at the whole buffer,
      // more than one chunk: readi alone would never start the stream.
      if (!err) err = alsa.start(pcm);
      if (!err) return;
      alsa.close(pcm);
    }
    if (tries % 60 == 0) fprintf(stderr, "vqe-capture: %s: %s\n", device, alsa.strerror(err));
    sleep(1);
  }
}

// Fills buf with one chunk; 0 at the end of a file. An xrun drops the
// partial chunk: microphones and references share the frames, so they stay
// aligned and the library keeps its state, as in maind.
static int read_chunk(int16_t *buf) {
  if (file) return fread(buf, sizeof(int16_t) * (mics + spks), chunk, file) == chunk;
  for (uint32_t got = 0; got < chunk;) {
    long n = alsa.readi(pcm, buf + got * (mics + spks), chunk - got);
    if (n >= 0) {
      got += n;
      continue;
    }
    fprintf(stderr, "vqe-capture: read: %s\n", alsa.strerror(n));
    got = 0;
    if (alsa.recover(pcm, n, 1) < 0 || alsa.start(pcm) < 0) {
      alsa.close(pcm);
      open_pcm();
    }
  }
  return 1;
}

// Leaves the file at the samples; they must be what the library takes.
static void read_wav_header(void) {
  char h[12], id[4];
  uint32_t len;
  int ok = 0;
  if (fread(h, 1, 12, file) != 12 || memcmp(h, "RIFF", 4) || memcmp(h + 8, "WAVE", 4)) die("not a WAV");
  while (fread(id, 1, 4, file) == 4 && fread(&len, 4, 1, file) == 1) {
    if (!memcmp(id, "data", 4)) {
      if (!ok) die("need a PCM S16 WAV of the library's channels and rate");
      return;
    }
    uint8_t b[16] = {0};
    for (uint32_t i = 0; i < len + (len & 1); i++) {
      int c = fgetc(file);
      if (c < 0) die("truncated WAV");
      if (i < sizeof b) b[i] = c;
    }
    if (!memcmp(id, "fmt ", 4)) {
      uint16_t fmt, chans, bits;
      uint32_t rate;
      memcpy(&fmt, b, 2), memcpy(&chans, b + 2, 2), memcpy(&rate, b + 4, 4), memcpy(&bits, b + 14, 2);
      ok = fmt == 1 && bits == 16 && chans == mics + spks && rate == in_rate;
    }
  }
  die("no data chunk");
}

static int listen_on(int port) {
  struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(port), .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
  int s = socket(AF_INET, SOCK_STREAM, 0), one = 1;
  if (s < 0) die(strerror(errno));
  setsockopt(s, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
  if (bind(s, (struct sockaddr *)&a, sizeof a) || listen(s, 4)) die(strerror(errno));
  return s;
}

static void drop(int i) {
  close(clients[i]);
  clients[i] = clients[--nclients];
}

// Accepts new clients and discards what they send (the channel request);
// waits up to timeout_ms for something to happen.
static void poll_clients(int timeout_ms) {
  struct pollfd p[MAX_CLIENTS + 1] = {{.fd = listener, .events = POLLIN}};
  for (int i = 0; i < nclients; i++) p[i + 1] = (struct pollfd){.fd = clients[i], .events = POLLIN};
  if (poll(p, nclients + 1, timeout_ms) <= 0) return;
  for (int i = nclients - 1; i >= 0; i--) {
    if (!p[i + 1].revents) continue;
    char b[256];
    ssize_t n = recv(clients[i], b, sizeof b, MSG_DONTWAIT);
    if (n == 0 || (n < 0 && errno != EAGAIN && errno != EINTR)) drop(i);
  }
  if (p[0].revents & POLLIN) {
    int fd = accept(listener, NULL, NULL);
    if (fd >= 0 && nclients < MAX_CLIENTS) clients[nclients++] = fd;
    else if (fd >= 0) close(fd);
  }
}

// A client that cannot take a whole frame at once is dropped: a partial
// frame would break its stream, and waiting would stall the capture.
// Reading a file there is no capture to stall, so it waits.
static void send_all(const uint8_t *frame, size_t len) {
  for (int i = nclients - 1; i >= 0; i--)
    if (send(clients[i], frame, len, MSG_NOSIGNAL | (file ? 0 : MSG_DONTWAIT)) != (ssize_t)len) drop(i);
}

static uint8_t *put_varint(uint8_t *p, uint32_t v) {
  for (; v > 0x7f; v >>= 7) *p++ = (v & 0x7f) | 0x80;
  *p++ = v;
  return p;
}

static uint8_t *put_bytes(uint8_t *p, const uint8_t *tag, size_t ntag, const void *data, size_t n) {
  memcpy(p, tag, ntag);
  p = put_varint(p + ntag, n);
  memcpy(p, data, n);
  return p + n;
}

// u32 LE length + QuasarMessage{payload: IOAudioChannelsData{channels:
// [ChannelData{type, name, data, sample_rate, format}]}, type}, as maind.
static size_t encode_block(uint8_t *out, const int16_t *pcm16, size_t n) {
  static const char name[] = "vqe_gain";
  uint8_t ch[MAX_BLOCK * 2 + 64], chs[sizeof ch + 8], *p = ch;
  *p++ = 0x08, *p++ = OUT_VQE_GAIN;
  p = put_bytes(p, (const uint8_t *)"\x12", 1, name, sizeof name - 1);
  p = put_bytes(p, (const uint8_t *)"\x1a", 1, pcm16, n * 2);
  *p++ = 0x38, p = put_varint(p, out_rate);
  *p++ = 0x40, *p++ = 1;
  uint8_t *q = put_bytes(chs, (const uint8_t *)"\x0a", 1, ch, p - ch);
  p = put_bytes(out + 4, (const uint8_t *)"\xe2\x0f", 2, chs, q - chs);
  *p++ = 0xe8, *p++ = 0x0f, p = put_varint(p, TYPE_IO_AUDIO_CHANNELS_DATA);
  uint32_t len = p - out - 4;
  memcpy(out, &len, 4);
  return p - out;
}

int main(int argc, char **argv) {
  const char *path = NULL;
  int port = 9850, opt;
  while ((opt = getopt(argc, argv, "P:d:f:p:c:")) != -1) {
    if (opt == 'P') preset = optarg;
    else if (opt == 'd') device = optarg;
    else if (opt == 'f') path = optarg;
    else if (opt == 'p') port = atoi(optarg);
    else if (opt == 'c') out_ch_type = (unsigned)atoi(optarg);
    else {
      fprintf(stderr, "usage: %s [-P preset] [-d device | -f file.wav|-] [-p port] [-c ch_type]\n", argv[0]);
      return 2;
    }
  }
  if (!preset) preset = detect_preset();
  if (!device) device = strcmp(preset, "yandexmicro") == 0 ? "default" : "hw:0,2";
  if (port <= 0 || port > 65535) die("bad port");
  signal(SIGPIPE, SIG_IGN);
  load_vqe();
  P h = create_vqe();
  uint32_t ch = mics + spks;
  float *mic = malloc(sizeof(float) * mics * chunk), *spk = malloc(sizeof(float) * spks * chunk);
  int16_t *in = malloc(sizeof(int16_t) * ch * chunk), out[MAX_BLOCK];
  static uint8_t frame[MAX_BLOCK * 2 + 128];
  if (!mic || !spk || !in) die("out of memory");

  listener = listen_on(port);
  if (path) {
    file = strcmp(path, "-") ? fopen(path, "rb") : stdin;
    if (!file) die(strerror(errno));
    read_wav_header();
    fprintf(stderr, "vqe-capture: %s, waiting on 127.0.0.1:%d\n", path, port);
    while (!nclients) poll_clients(-1);
  } else {
    load_alsa();
    open_pcm();
    fprintf(stderr, "vqe-capture: %s, listening on 127.0.0.1:%d\n", device, port);
  }

  for (int errors = 0; read_chunk(in);) {
    for (uint32_t i = 0; i < chunk; i++) {
      for (uint32_t c = 0; c < mics; c++) mic[i * mics + c] = in[i * ch + c] / 32768.0f;
      for (uint32_t c = 0; c < spks; c++) spk[i * spks + c] = in[i * ch + mics + c] / 32768.0f;
    }
    const float *y = NULL;
    size_t n = 0;
    if (failed("Process", vqe.process(h, mic, mics * chunk, spk, spks * chunk)) ||
        failed("GetOutputChannelData", vqe.output(h, out_ch_type, 0, &y, &n)) || !y || n > MAX_BLOCK) {
      if (++errors >= MAX_ERRORS) {
        fprintf(stderr, "vqe-capture: %d errors in a row, starting the library over\n", errors);
        vqe.free(h);
        h = create_vqe();
        errors = 0;
      }
      continue;
    }
    errors = 0;
    for (size_t k = 0; k < n; k++) {
      float x = y[k] * 32768.0f;
      out[k] = x > 32767 ? 32767 : x < -32768 ? -32768 : (int16_t)x;
    }
    poll_clients(0);
    send_all(frame, encode_block(frame, out, n));
  }
  vqe.free(h);
  return 0;
}
