/* Throwaway research spike: canonical mixyard-host engine inside a standard
 * Float32 pw_filter on a normal (distro) PipeWire session graph. Not product code.
 *
 * Inputs are dequeued manually so every chunk descriptor can be checked
 * (size/offset/stride/flags/data). Outputs use pw_filter_get_dsp_buffer.
 * SPIKE_NULL_MISSING=1 passes a missing input to the engine as NULL/0 (the ABI's
 * "source lost" form) instead of silence, to observe engine strictness (R2).
 * SPIKE_BUFFER_BYTES=N makes every port announce N-byte buffers plus a header
 * meta and 4 (2..8) buffers, like PR #90 did. On a session graph the size does
 * not shrink negotiated buffers (server audioconvert size wins, run 46655759485);
 * use quantum-limit for size. The count is the #4884-relevant part: the bug needs
 * >=3 packed buffer regions so a later one reuses an earlier multi-page mapping. */
#include <errno.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <pipewire/pipewire.h>
#include <pipewire/filter.h>
#include <spa/buffer/buffer.h>
#include <spa/buffer/meta.h>
#include <spa/param/audio/format-utils.h>
#include "mixyard_host.h"

#define MAXF 8192
struct port { int dummy; };
static struct pw_main_loop *loop;
static struct pw_filter *filter;
static struct port *in_ports[4], *out_ports[4];
static mx_host *_Atomic current, *_Atomic pending, *_Atomic retired;
/* RT-written counters, read by the timer thread */
static _Atomic uint64_t blocks, errors, last_error, first_error, first_error_block, last_n, min_n,
    max_n, oversize, swaps, in_missing, in_nodata, in_size_bad, in_offset_bad, in_stride_bad,
    in_corrupted, in_empty, in_ok, last_bad_size, last_bad_offset, out_null, out_short,
    in_maxsize_min, in_maxsize_max;
static uint64_t seq, frame, generation_rt; /* RT-owned */
static float scratch[2][MAXF * 2];
static int null_missing;

static const char *TEMPLATE =
"{\"config\":{\"schemaVersion\":2,\"revision\":%d,"
"\"sources\":[{\"id\":\"a\",\"selector\":{\"kind\":\"app\",\"applicationId\":\"app-a\"}},"
"{\"id\":\"b\",\"selector\":{\"kind\":\"app\",\"applicationId\":\"app-b\"}}],"
"\"mixes\":[{\"id\":\"m1\",\"name\":\"m1\",\"channels\":2,\"sampleRateHz\":48000,\"excludeGroups\":[]},"
"{\"id\":\"m2\",\"name\":\"m2\",\"channels\":2,\"sampleRateHz\":48000,\"excludeGroups\":[]}],"
"\"sends\":[{\"source\":\"a\",\"mix\":\"m1\",\"gain\":0.5},{\"source\":\"b\",\"mix\":\"m1\",\"gain\":%g},"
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

static char *ENDPOINTS, *LIMITS;

static char *slurp(const char *path) {
    if (!path) { fprintf(stderr, "missing SPIKE_ENDPOINTS/SPIKE_LIMITS\n"); exit(2); }
    FILE *f = fopen(path, "rb"); if (!f) { perror(path); exit(2); }
    fseek(f, 0, SEEK_END); long n = ftell(f); fseek(f, 0, SEEK_SET);
    char *b = malloc(n + 1); if (fread(b, 1, n, f) != (size_t)n) exit(2); b[n] = 0; fclose(f);
    while (n > 0 && (b[n - 1] == '\n' || b[n - 1] == '\r')) b[--n] = 0;
    return b;
}

static mx_host *make_host(int revision, double b_gain, double o1_gain) {
    static char json[16384]; char err[1024] = "";
    int len = snprintf(json, sizeof json, TEMPLATE, revision, b_gain, o1_gain, ENDPOINTS,
                       revision, MAXF, LIMITS);
    if (len <= 0 || len >= (int)sizeof json) { fprintf(stderr, "request too long\n"); exit(3); }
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

static void count_max(_Atomic uint64_t *a, uint64_t v) { if (v > atomic_load(a)) atomic_store(a, v); }

/* Copy one input port into dst (n floats). Returns 1 if a buffer was present. */
static int read_input(struct port *p, float *dst, uint32_t n) {
    struct pw_buffer *b = pw_filter_dequeue_buffer(p);
    if (!b) { atomic_fetch_add(&in_missing, 1); memset(dst, 0, n * sizeof(float)); return 0; }
    struct spa_data *d = &b->buffer->datas[0];
    uint32_t off = d->chunk->offset, size = d->chunk->size, maxsize = d->maxsize;
    int32_t stride = d->chunk->stride;
    int bad = 0;
    if (atomic_load(&in_maxsize_min) == 0 || maxsize < atomic_load(&in_maxsize_min)) atomic_store(&in_maxsize_min, maxsize);
    count_max(&in_maxsize_max, maxsize);
    if (!d->data) { atomic_fetch_add(&in_nodata, 1); bad = 1; }
    if (d->chunk->flags & SPA_CHUNK_FLAG_CORRUPTED) { atomic_fetch_add(&in_corrupted, 1); bad = 1; }
#ifdef SPA_CHUNK_FLAG_EMPTY
    if (d->chunk->flags & SPA_CHUNK_FLAG_EMPTY) { atomic_fetch_add(&in_empty, 1); bad = 1; }
#endif
    if (size != n * sizeof(float)) {
        atomic_fetch_add(&in_size_bad, 1); atomic_store(&last_bad_size, size); bad = 1;
    }
    if (off > maxsize || size > maxsize - (off > maxsize ? maxsize : off)) {
        atomic_fetch_add(&in_offset_bad, 1); atomic_store(&last_bad_offset, off); bad = 1;
    }
    if (stride != 0 && stride != (int32_t)sizeof(float)) { atomic_fetch_add(&in_stride_bad, 1); bad = 1; }
    if (!bad) atomic_fetch_add(&in_ok, 1);
    /* Copy what is actually valid, bounded by maxsize; zero the rest. */
    uint32_t avail = 0;
    if (d->data && off <= maxsize) {
        uint32_t lim = maxsize - off; if (size < lim) lim = size;
        avail = lim / sizeof(float); if (avail > n) avail = n;
        memcpy(dst, SPA_PTROFF(d->data, off, void), avail * sizeof(float));
    }
    if (avail < n) memset(dst + avail, 0, (n - avail) * sizeof(float));
    pw_filter_queue_buffer(p, b);
    return 1;
}

static void on_process(void *data, struct spa_io_position *position) {
    (void)data;
    uint32_t n = position->clock.duration;
    mx_host *p = atomic_exchange(&pending, NULL);
    if (p) { /* hand over at a cycle boundary; old host destroyed on the control thread */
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
        else atomic_fetch_add(&out_null, 1);
    }
    if (n > MAXF) { atomic_fetch_add(&oversize, 1); return; }
    float lr[2][MAXF];
    int present[2];
    for (int s = 0; s < 2; s++) {
        int pl = read_input(in_ports[s * 2], lr[0], n);
        int pr = read_input(in_ports[s * 2 + 1], lr[1], n);
        present[s] = pl && pr;
        for (uint32_t f = 0; f < n; f++) {
            scratch[s][2 * f] = lr[0][f];
            scratch[s][2 * f + 1] = lr[1][f];
        }
    }
    if (!h) return;
    uint64_t now = now_ns();
    mx_stamp st = { .generation = generation_rt, .revision = generation_rt, .clock_id = 1,
                    .sequence = seq, .first_frame = frame, .captured_ns = now,
                    .deadline_ns = now + 1000000000ull };
    mx_input in[2];
    for (int s = 0; s < 2; s++) {
        int lost = null_missing && !present[s];
        in[s] = (mx_input){ .bytes = lost ? NULL : (const uint8_t *)scratch[s],
                            .byte_count = lost ? 0 : n * 2 * sizeof(float),
                            .encoding = MX_F32LE, .sample_rate_hz = 48000, .channels = 2, .stamp = st };
    }
    int rc = mx_host_process(h, now, st, n, in, 2);
    uint64_t blk = atomic_fetch_add(&blocks, 1);
    atomic_store(&last_n, n); count_max(&max_n, n);
    if (atomic_load(&min_n) == 0 || n < atomic_load(&min_n)) atomic_store(&min_n, n);
    if (rc != MX_OK) {
        if (atomic_fetch_add(&errors, 1) == 0) { atomic_store(&first_error, rc); atomic_store(&first_error_block, blk); }
        atomic_store(&last_error, rc);
        return;
    }
    seq++; frame += n;
    for (int o = 0; o < 2; o++) {
        const double *smp = NULL; size_t count = 0;
        int orc = mx_host_output(h, o, &smp, &count);
        if (orc != MX_OK || count != n * 2) {
            if (atomic_fetch_add(&errors, 1) == 0) { atomic_store(&first_error, 100 + o * 10 + orc); atomic_store(&first_error_block, blk); }
            atomic_store(&last_error, 100 + o * 10 + orc);
            atomic_fetch_add(&out_short, 1);
            continue;
        }
        for (uint32_t f = 0; f < n; f++) {
            if (outs[o * 2]) outs[o * 2][f] = (float)smp[2 * f];
            if (outs[o * 2 + 1]) outs[o * 2 + 1][f] = (float)smp[2 * f + 1];
        }
    }
}

/* Buffer layout check: #4884 hands out wrong pointers for reused mappings, so
 * distinct buffers of one port can alias. Logged once per buffer (setup only). */
#define MAXB 64
static struct { void *port; char *lo, *hi, *chunk; } seen[MAXB];
static int n_seen, overlaps;
static void on_add_buffer(void *data, void *port_data, struct pw_buffer *b) {
    (void)data;
    struct spa_data *d = &b->buffer->datas[0];
    char *lo = d->data, *hi = lo ? lo + d->maxsize : NULL, *ck = (char *)d->chunk;
    int pi = -1;
    for (int i = 0; i < 4; i++) {
        if (port_data == in_ports[i]) pi = i;
        if (port_data == out_ports[i]) pi = 4 + i;
    }
    int ov = 0;
    for (int i = 0; i < n_seen; i++) {
        if (seen[i].port != port_data) continue;
        if (lo && seen[i].lo && lo < seen[i].hi && seen[i].lo < hi) ov = 1;
        if (ck && ck == seen[i].chunk) ov = 1;
    }
    overlaps += ov;
    if (n_seen < MAXB) seen[n_seen++] = (typeof(seen[0])){ port_data, lo, hi, ck };
    fprintf(stderr, "add_buffer port=%d type=%u maxsize=%u mapoffset=%u data=%p chunk=%p datas=%u metas=%u%s\n",
            pi, d->type, d->maxsize, d->mapoffset, d->data, (void *)ck, b->buffer->n_datas,
            b->buffer->n_metas, ov ? " OVERLAP" : "");
}
static void on_remove_buffer(void *data, void *port_data, struct pw_buffer *b) {
    (void)data; (void)b;
    for (int i = 0; i < n_seen; i++)
        if (seen[i].port == port_data && seen[i].chunk == (char *)b->buffer->datas[0].chunk) {
            seen[i] = seen[--n_seen]; break;
        }
}

static const struct pw_filter_events filter_events = {
    PW_VERSION_FILTER_EVENTS, .process = on_process,
    .add_buffer = on_add_buffer, .remove_buffer = on_remove_buffer,
};

static void report(const char *tag) {
#define G(x) (unsigned long)atomic_load(&x)
    fprintf(stderr,
            "%s blocks=%lu errors=%lu first_error=%lu@%lu last_error=%lu n=%lu min_n=%lu max_n=%lu "
            "oversize=%lu swaps=%lu in_ok=%lu in_missing=%lu in_nodata=%lu in_size_bad=%lu(last=%lu) "
            "in_offset_bad=%lu(last=%lu) in_stride_bad=%lu in_corrupted=%lu in_empty=%lu out_null=%lu out_short=%lu "
            "in_maxsize=%lu..%lu\n",
            tag, G(blocks), G(errors), G(first_error), G(first_error_block), G(last_error), G(last_n),
            G(min_n), G(max_n), G(oversize), G(swaps), G(in_ok), G(in_missing), G(in_nodata),
            G(in_size_bad), G(last_bad_size), G(in_offset_bad), G(last_bad_offset), G(in_stride_bad),
            G(in_corrupted), G(in_empty), G(out_null), G(out_short),
            G(in_maxsize_min), G(in_maxsize_max));
#undef G
}

static int ticks;
static int swap_at_s;
static void on_timer(void *data, uint64_t expirations) {
    (void)data; (void)expirations;
    char tag[32];
    ticks++;
    mx_host *r = atomic_exchange(&retired, NULL);
    if (r) { mx_host_destroy(r); fprintf(stderr, "retired host destroyed\n"); }
    snprintf(tag, sizeof tag, "t=%ds", ticks);
    report(tag);
    if (swap_at_s > 0 && ticks == swap_at_s) {
        /* live level change: built off the RT thread, swapped at a cycle boundary */
        atomic_store(&pending, make_host(2, 0.5, 0.5));
        fprintf(stderr, "swap to rev2 requested\n");
    }
}

static void do_quit(void *u, int s) { (void)u; (void)s; pw_main_loop_quit(loop); }

int main(int argc, char **argv) {
    pw_init(&argc, &argv);
    fprintf(stderr, "libpipewire compiled=%s linked=%s\n", pw_get_headers_version(), pw_get_library_version());
    ENDPOINTS = slurp(getenv("SPIKE_ENDPOINTS"));
    LIMITS = slurp(getenv("SPIKE_LIMITS"));
    swap_at_s = getenv("SPIKE_SWAP_AT") ? atoi(getenv("SPIKE_SWAP_AT")) : 0;
    null_missing = getenv("SPIKE_NULL_MISSING") && atoi(getenv("SPIKE_NULL_MISSING"));
    fprintf(stderr, "null_missing=%d swap_at=%d\n", null_missing, swap_at_s);
    atomic_store(&current, make_host(1, 0.25, 1.0));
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
    int buffer_bytes = getenv("SPIKE_BUFFER_BYTES") ? atoi(getenv("SPIKE_BUFFER_BYTES")) : 0;
    uint8_t storage[1024];
    struct spa_pod_builder pb = SPA_POD_BUILDER_INIT(storage, sizeof(storage));
    const struct spa_pod *params[2];
    uint32_t n_params = 0;
    if (buffer_bytes > 0) {
        params[0] = spa_pod_builder_add_object(&pb, SPA_TYPE_OBJECT_ParamBuffers, SPA_PARAM_Buffers,
            SPA_PARAM_BUFFERS_buffers, SPA_POD_CHOICE_RANGE_Int(4, 2, 8),
            SPA_PARAM_BUFFERS_blocks, SPA_POD_Int(1),
            SPA_PARAM_BUFFERS_size, SPA_POD_Int(buffer_bytes),
            SPA_PARAM_BUFFERS_stride, SPA_POD_Int(sizeof(float)));
        params[1] = spa_pod_builder_add_object(&pb, SPA_TYPE_OBJECT_ParamMeta, SPA_PARAM_Meta,
            SPA_PARAM_META_type, SPA_POD_Id(SPA_META_Header),
            SPA_PARAM_META_size, SPA_POD_Int(sizeof(struct spa_meta_header)));
        n_params = 2;
    }
    fprintf(stderr, "buffer_bytes=%d\n", buffer_bytes);
    for (int i = 0; i < 4; i++) {
        in_ports[i] = pw_filter_add_port(filter, PW_DIRECTION_INPUT, PW_FILTER_PORT_FLAG_MAP_BUFFERS,
            sizeof(struct port), pw_properties_new(PW_KEY_FORMAT_DSP, "32 bit float mono audio",
            PW_KEY_PORT_NAME, in_names[i], NULL), n_params ? params : NULL, n_params);
        out_ports[i] = pw_filter_add_port(filter, PW_DIRECTION_OUTPUT, PW_FILTER_PORT_FLAG_MAP_BUFFERS,
            sizeof(struct port), pw_properties_new(PW_KEY_FORMAT_DSP, "32 bit float mono audio",
            PW_KEY_PORT_NAME, out_names[i], NULL), n_params ? params : NULL, n_params);
        if (!in_ports[i] || !out_ports[i]) { fprintf(stderr, "add_port failed\n"); return 1; }
    }
    if (pw_filter_connect(filter, PW_FILTER_FLAG_RT_PROCESS, NULL, 0) < 0) { fprintf(stderr, "connect failed\n"); return 1; }
    struct spa_source *t = pw_loop_add_timer(pw_main_loop_get_loop(loop), on_timer, NULL);
    struct timespec v = { 1, 0 };
    pw_loop_update_timer(pw_main_loop_get_loop(loop), t, &v, &v, false);
    pw_main_loop_run(loop);
    pw_filter_destroy(filter);
    report("final");
    fprintf(stderr, "buffer_overlaps=%d\n", overlaps);
    mx_host *h = atomic_exchange(&current, NULL); if (h) mx_host_destroy(h);
    h = atomic_exchange(&retired, NULL); if (h) mx_host_destroy(h);
    h = atomic_exchange(&pending, NULL); if (h) mx_host_destroy(h);
    pw_main_loop_destroy(loop);
    pw_deinit();
    return 0;
}
