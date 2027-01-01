// Guest only: parent verifies stories15M or stories42M before staging.
#include <stdio.h>
// Suppress fatal loader diagnostics and avoid musl's vfprintf runtime dependencies.
#define fprintf(...) ((void)0)
#include "transformer.h"
#undef fprintf

static int expect_line(const char *line) {
    while (*line) {
        if (getchar() != *line++) return 0;
    }
    return 1;
}

static int send_line(const char *line) {
    return puts(line) >= 0 && fflush(stdout) == 0 && !ferror(stdout);
}

static int serve(Transformer *t) {
    if (t->config.seq_len < 4 || t->config.vocab_size <= 17) return 1;
    if (!send_line("READY") || !expect_line("REQUEST\n")) return 1;

    // Consume BOS and 17, then feed back only the first two predictions.
    char result[3 * 8 + 1] = {0};
    int token = 1;
    for (int pos = 0; pos <= 3; pos++) {
        const float *logits = forward(t, token, pos);
        int best = 0;
        for (int i = 0; i < t->config.vocab_size; i++) {
            if (!isfinite(logits[i])) return 1;
            if (logits[i] > logits[best]) best = i;
        }
        if (pos == 0) {
            // A private progress marker permits interruption between real passes.
            if (!send_line("INFER")) return 1;
            token = 17;
            continue;
        }
        token = best;
        for (int j = 0; j < 8; j++) {
            unsigned digit = ((unsigned)best >> (28 - 4 * j)) & 15;
            result[8 * (pos - 1) + j] = "0123456789abcdef"[digit];
        }
    }
    if (!send_line(result) || !expect_line("STOP\n")) return 1;
    return send_line("STOPPED") ? 0 : 1;
}

int main(void) {
    Transformer t = {0};
    build_transformer(&t, "/input/model.bin");
    int status = serve(&t);
    free_transformer(&t);
    return status;
}
