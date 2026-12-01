/* Throwaway research spike: canonical mixyard-host engine inside a standard
 * pw_filter on a normal (distro) PipeWire session graph. Not product code. */
#include <errno.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <pipewire/pipewire.h>
#include <pipewire/filter.h>
#include <spa/pod/builder.h>
#include <spa/param/latency-utils.h>
#include "mixyard_host.h"

#define MAXF 2048
struct port { int dummy; };
static struct pw_main_loop *loop;
static struct pw_filter *filter;
static struct port *in_ports[4], *out_ports[4];
static mx_host *_Atomic current, *_Atomic pending, *_Atomic retired;
static _Atomic uint64_t blocks, errors, last_error, last_n, max_n, null_in, swaps;
static uint64_t seq, frame; /* RT-owned, reset per host */
static uint64_t generation_rt;
static float scratch[2][MAXF * 2];

static const char *TEMPLATE =
"{\"config\":{\"schemaVersion\":2,\"revision\":%d,"
"\"sources\":[{\"id\":\"a\",\"selector\":{\"kind\":\"app\",\"applicationId\":\"app-a\"}},"
"{\"id\":\"b\",\"selector\":{\"kind\":\"app\",\"applicationId\":\"app-b\"}}],"
"\"mixes\":[{\"id\":\"m1\",\"name\":\"m1\",\"channels\":2,\"sampleRateHz\":48000,\"excludeGroups\":[]},"
"{\"id\":\"m2\",\"name\":\"m2\",\"channels\":2,\"sampleRateHz\":48000,\"excludeGroups\":[]}],"
"\"sends\":[{\"source\":\"a\",\"mix\":\"m1\",\"gain\":1.0},{\"source\":\"b\",\"mix\":\"m1\",\"gain\":%g},"
"{\"source\":\"a\",\"mix\":\"m2\",\"gain\":0.25}],"
"\"outputs\":[{\"id\":\"o1\",\"mix\":\"m1\",\"target\":{\"kind\":\"virtual-input\",\"endpointId\":\"v1\"},\"gain\":%g},"
"{\"id\":\"o2\",\"mix\":\"m2\",\"target\":{\"kind\":\"virtual-input\",\"endpointId\":\"v2\"},\"gain\":0.8}]},"
"\"inventory\":{\"schemaVersion\":2,\"revision\":1,\"platform\":\"linux\",\"evidence\":\"simulated\","
"\"sources\":[{\"observedId\":\"src-a\",\"selector\":{\"kind\":\"app\",\"applicationId\":\"app-a\"},\"origin\":\"external\",\"format\":{\"channels\":2,\"sampleRateHz\":48000}},"
"{\"observedId\":\"src-b\",\"selector\":{\"kind\":\"app\",\"applicationId\":\"app-b\"},\"origin\":\"external\",\"format\":{\"channels\":2,\"sampleRateHz\":48000}}],"
"\"outputs\":%s},"
"\"generation\":%d,\"clockId\":1,\"maxFrames\":%d,"
"\"limits\":%s,"
"\"sources\":[{\"observedId\":\"src-a\",\"encoding\":\"f32-le\",\"sampleRateHz\":48000,\"channels\":[\"FL\",\"FR\"],\"mapping\":[\"FL\",\"FR\"]},"
"{\"observedId\":\"src-b\",\"encoding\":\"f32-le\",\"sampleRateHz\":48000,\"channels\":[\"FL\",\"FR\"],\"mapping\":[\"FL\",\"FR\"]}],"
"\"outputs\":[{\"observedId\":\"v1\",\"sampleRateHz\":48000,\"channels\":[\"FL\",\"FR\"],\"mapping\":[\"FL\",\"FR\"]},"
"{\"observedId\":\"v2\",\"sampleRateHz\":48000,\"channels\":[\"FL\",\"FR\"],\"mapping\":[\"FL\",\"FR\"]}]}";

static const char *ENDPOINTS = NULL; /* filled from env-provided file */
static const char *LIMITS = NULL;

static char *slurp(const char *path) {
    FILE *f = fopen(path, "rb"); if (!f) { perror(path); exit(2); }
    fseek(f, 0, SEEK_END); long n = ftell(f); fseek(f, 0, SEEK_SET);
    char *b = malloc(n + 1); if (fread(b, 1, n, f) != (size_t)n) exit(2); b[n] = 0; fclose(f);
    return b;
}

static mx_host *make_host(int revision, double b_gain, double o1_gain) {
    static char json[16384]; char err[1024];
    int len = snprintf(json, sizeof json, TEMPLATE, revision, b_gain, o1_gain, ENDPOINTS,
                       revision, MAXF, LIMITS);
    mx_host *h = NULL;
    int rc = mx_host_create((const uint8_t *)json, (size_t)len, &h, err, sizeof err);
    if (rc != MX_OK) { fprintf(stderr, "mx_host_create rc=%d: %s\n", rc, err); exit(3); }
    fprintf(stderr, "host rev%d created: %zu sources %zu outputs\n", revision,
            mx_host_source_count(h), mx_host_output_count(h));
    return h;
}

static uint64_t now_ns(void) {
    struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t);
    return (uint64_t)t.tv_sec * 1000000000ull + t.tv_nsec;
}

static void on_process(void *data, struct spa_io_position *position) {
    uint32_t n = position->clock.duration;
    mx_host *p = atomic_exchange(&pending, NULL);
    if (p) { /* hand over: old host retired to control thread for destruction */
        mx_host *old = atomic_exchange(&current, p);
        atomic_store(&retired, old);
        seq = 0; frame = 0; generation_rt++;
        atomic_fetch_add(&swaps, 1);
    }
    mx_host *h = atomic_load(&current);
    float *outs[4];
    for (int i = 0; i < 4; i++) {
        outs[i] = pw_filter_get_dsp_buffer(out_ports[i], n);
        if (outs[i]) memset(outs[i], 0, n * sizeof(float));
    }
    if (n > MAXF || !h) return;
    for (int s = 0; s < 2; s++) {
        float *l = pw_filter_get_dsp_buffer(in_ports[s * 2], n);
        float *r = pw_filter_get_dsp_buffer(in_ports[s * 2 + 1], n);
        if (!l || !r) atomic_fetch_add(&null_in, 1);
        for (uint32_t f = 0; f < n; f++) {
            scratch[s][2 * f] = l ? l[f] : 0.0f;
            scratch[s][2 * f + 1] = r ? r[f] : 0.0f;
        }
    }
    uint64_t now = now_ns();
    mx_stamp st = { .generation = generation_rt, .revision = generation_rt, .clock_id = 1,
                    .sequence = seq, .first_frame = frame, .captured_ns = now,
                    .deadline_ns = now + 1000000000ull };
    mx_input in[2];
    for (int s = 0; s < 2; s++) {
        in[s] = (mx_input){ .bytes = (const uint8_t *)scratch[s], .byte_count = n * 2 * sizeof(float),
                            .encoding = MX_F32LE, .sample_rate_hz = 48000, .channels = 2, .stamp = st };
    }
    int rc = mx_host_process(h, now, st, n, in, 2);
    atomic_fetch_add(&blocks, 1); atomic_store(&last_n, n);
    if (n > atomic_load(&max_n)) atomic_store(&max_n, n);
    if (rc != MX_OK) { atomic_fetch_add(&errors, 1); atomic_store(&last_error, rc); return; }
    seq++; frame += n;
    for (int o = 0; o < 2; o++) {
        const double *smp = NULL; size_t count = 0;
        if (mx_host_output(h, o, &smp, &count) != MX_OK || count != n * 2) {
            atomic_fetch_add(&errors, 1); atomic_store(&last_error, 100 + o); continue;
        }
        for (uint32_t f = 0; f < n; f++) {
            if (outs[o * 2]) outs[o * 2][f] = (float)smp[2 * f];
            if (outs[o * 2 + 1]) outs[o * 2 + 1][f] = (float)smp[2 * f + 1];
        }
    }
}

static const struct pw_filter_events filter_events = {
    PW_VERSION_FILTER_EVENTS, .process = on_process,
};

static int ticks;
static double swap_at_s;
static void on_timer(void *data, uint64_t expirations) {
    ticks++;
    mx_host *r = atomic_exchange(&retired, NULL);
    if (r) { mx_host_destroy(r); fprintf(stderr, "retired host destroyed\n"); }
    fprintf(stderr, "t=%ds blocks=%lu errors=%lu last_error=%lu n=%lu max_n=%lu null_in=%lu swaps=%lu\n",
            ticks, (unsigned long)blocks, (unsigned long)errors, (unsigned long)last_error,
            (unsigned long)last_n, (unsigned long)max_n, (unsigned long)null_in, (unsigned long)swaps);
    if (swap_at_s > 0 && ticks == (int)swap_at_s) {
        /* live level change: built off the RT thread, swapped at a cycle boundary */
        atomic_store(&pending, make_host(2, 0.5, 0.5));
    }
}

static void do_quit(void *u, int s) { pw_main_loop_quit(loop); }

int main(int argc, char **argv) {
    pw_init(&argc, &argv);
    ENDPOINTS = slurp(getenv("SPIKE_ENDPOINTS"));
    LIMITS = slurp(getenv("SPIKE_LIMITS"));
    swap_at_s = getenv("SPIKE_SWAP_AT") ? atof(getenv("SPIKE_SWAP_AT")) : 0;
    atomic_store(&current, make_host(1, 0.5, 1.0));
    generation_rt = 1;
    loop = pw_main_loop_new(NULL);
    pw_loop_add_signal(pw_main_loop_get_loop(loop), SIGINT, do_quit, NULL);
    pw_loop_add_signal(pw_main_loop_get_loop(loop), SIGTERM, do_quit, NULL);
    filter = pw_filter_new_simple(pw_main_loop_get_loop(loop), "mixyard-spike",
        pw_properties_new(PW_KEY_MEDIA_TYPE, "Audio", PW_KEY_MEDIA_CATEGORY, "Filter",
                          PW_KEY_MEDIA_ROLE, "DSP", PW_KEY_NODE_NAME, "mixyard-spike",
                          PW_KEY_NODE_AUTOCONNECT, "false", NULL),
        &filter_events, NULL);
    const char *in_names[4] = { "in_a_FL", "in_a_FR", "in_b_FL", "in_b_FR" };
    const char *out_names[4] = { "out_1_FL", "out_1_FR", "out_2_FL", "out_2_FR" };
    for (int i = 0; i < 4; i++) {
        in_ports[i] = pw_filter_add_port(filter, PW_DIRECTION_INPUT, PW_FILTER_PORT_FLAG_MAP_BUFFERS,
            sizeof(struct port), pw_properties_new(PW_KEY_FORMAT_DSP, "32 bit float mono audio",
            PW_KEY_PORT_NAME, in_names[i], NULL), NULL, 0);
        out_ports[i] = pw_filter_add_port(filter, PW_DIRECTION_OUTPUT, PW_FILTER_PORT_FLAG_MAP_BUFFERS,
            sizeof(struct port), pw_properties_new(PW_KEY_FORMAT_DSP, "32 bit float mono audio",
            PW_KEY_PORT_NAME, out_names[i], NULL), NULL, 0);
    }
    if (pw_filter_connect(filter, PW_FILTER_FLAG_RT_PROCESS, NULL, 0) < 0) { fprintf(stderr, "connect failed\n"); return 1; }
    struct spa_source *t = pw_loop_add_timer(pw_main_loop_get_loop(loop), on_timer, NULL);
    struct timespec v = { 1, 0 };
    pw_loop_update_timer(pw_main_loop_get_loop(loop), t, &v, &v, false);
    pw_main_loop_run(loop);
    pw_filter_destroy(filter);
    mx_host *h = atomic_exchange(&current, NULL); if (h) mx_host_destroy(h);
    h = atomic_exchange(&retired, NULL); if (h) mx_host_destroy(h);
    pw_main_loop_destroy(loop);
    pw_deinit();
    fprintf(stderr, "final blocks=%lu errors=%lu last_error=%lu\n", (unsigned long)blocks,
            (unsigned long)errors, (unsigned long)last_error);
    return 0;
}
