// The CPU side of the Golos RNN-T around the NPU encoder: the convolutional
// subsampler in front of it, the LSTM decoder and the joint after it, in
// float32 with the weights of cpu_parts.bin (asr-distill
// tools/npu/export_cpu.py documents the layout).
#ifndef ASR_GOLOS_RNNT_H
#define ASR_GOLOS_RNNT_H

#define CHUNK 52  // fbank frames into the subsampler
#define MELS 80
#define ENC_FRAMES 10  // subsampler and encoder frames out
#define DIM 512
#define HIDDEN 192
#define LOGITS 1004
#define STATE (4 * HIDDEN)  // h1 c1 h2 c2

// Reads cpu_parts.bin; NULL on success, else what went wrong.
const char *rnnt_load(const char *path);
void rnnt_subsample(const float in[CHUNK][MELS], float out[ENC_FRAMES][DIM]);
// One decoder step: token and state in, its 512-d output and the next state out.
void rnnt_decode(int token, const float state[STATE], float out[DIM], float next[STATE]);
// The joint's argmax and its log-probability; logprobs (may be NULL) gets all.
int rnnt_joint(const float enc[DIM], const float dec[DIM], float *logprob, float *logprobs);

#endif
