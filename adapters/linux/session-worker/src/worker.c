/* SPDX-License-Identifier: MIT */
/* mixyard-pw-worker: hosts the Mixyard engine inside one synchronous Float32
 * DSP pw_filter on the user's session PipeWire and owns the Mixyard virtual
 * nodes and links. Contract: docs/linux-preview.md ("Owned objects",
 * "Allowed links", "Channel mapping", "Worker protocol v1", "Real-time rules").
 *
 * Threads: everything except on_process runs on the main loop (the control
 * thread). on_process runs on the PipeWire data thread and only touches the
 * graph it took over through atomics; it never allocates, locks or logs. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <math.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <time.h>
#include <unistd.h>

#include <pipewire/filter.h>
#include <pipewire/mem.h>
#include <pipewire/pipewire.h>
#include <spa/buffer/buffer.h>
#include <spa/utils/result.h>

#include "json.h"
#include "mixyard_host.h"
#include "protocol.h"

#define TICK_MS 10
#define CYCLE_WAIT_MS 2000 /* contract: apply/control ack within 2 s of dequeuing */
#define SYNC_WAIT_MS 2000
#define MAX_NODES 2048
#define MAX_PORTS 8192
#define MAX_LINKS 8192
#define MAX_VNODES (2 * MXW_MAX_ENDPOINTS)
#define MAX_OLINKS (4 * MXW_MAX_ENDPOINTS * MXW_MAX_CHANNELS)
#define MAX_SUSPECTS 4096
#define MAX_QUEUE 256
#define MAX_LINKS_WAITS 16
#define MAX_DEVICE_PAIRS 16
#define PORT_BUF_TRACK 8
#define PRIORITY_SESSION "-1000"
#define PRIORITY_DRIVER "1"

/* ---------------------------------------------------------------- graph -- */

/* One engine host bound to one filter's ports. Built and destroyed on the
 * control thread; used by the data thread between hand-over and release. */
#define MAX_BLOCKS 8 /* engine blocks per cycle */

struct graph {
    mx_host *host;
    uint64_t generation, revision, clock_id;
    uint32_t max_frames;   /* engine block cap (PLAN.host.maxFrames) */
    uint32_t cycle_frames; /* scratch capacity: the longest cycle the graph accepts */
    size_t n_sources, n_outputs;
    uint32_t src_channels[MXW_MAX_PORT_SPECS];
    uint32_t out_channels[MXW_MAX_PORT_SPECS];
    float *scratch[MXW_MAX_PORT_SPECS]; /* interleaved f32 per source, one cycle */
    bool complete[MXW_MAX_PORT_SPECS];
    mx_input inputs[MXW_MAX_PORT_SPECS];
    /* data-thread state */
    uint64_t seq, frame;
    uint64_t last_ns; /* last capture time given to the engine */
    float peak[MXW_MAX_PORT_SPECS];
    double sumsq[MXW_MAX_PORT_SPECS];
    uint64_t level_frames;
    /* published by the data thread */
    _Atomic uint64_t cycles;
    _Atomic int failed; /* mx_result of a failed process/output */
    float pub_peak[MXW_MAX_PORT_SPECS];
    double pub_sumsq[MXW_MAX_PORT_SPECS];
    uint64_t pub_frames;
};

struct efilter;
static void guards_to_filter(struct efilter *f);

static void graph_free(struct graph *g) {
    if (!g) return;
    if (g->host) mx_host_destroy(g->host);
    for (size_t i = 0; i < g->n_sources; i++) free(g->scratch[i]);
    free(g);
}

/* --------------------------------------------------------------- filter -- */

struct port_data {
    struct efilter *f;
    int n_buffers;
    struct { char *lo, *hi; } bufs[PORT_BUF_TRACK];
};

/* One pw_filter with a fixed port layout. Ports are never added to or removed
 * from a live filter: 1.0.5/1.4.2 change the port list on the main thread
 * while the data thread walks it. A layout change builds a new filter. */
struct efilter {
    struct worker *w;
    struct pw_filter *filter;
    struct spa_hook listener;
    uint32_t node_id;
    size_t n_in, n_out;
    struct mxw_port_spec in_specs[MXW_MAX_PORT_SPECS], out_specs[MXW_MAX_PORT_SPECS];
    struct port_data *in_ports[MXW_MAX_PORT_SPECS][MXW_MAX_CHANNELS];
    struct port_data *out_ports[MXW_MAX_PORT_SPECS][MXW_MAX_CHANNELS];
    char in_names[MXW_MAX_PORT_SPECS][MXW_MAX_CHANNELS][24];
    char out_names[MXW_MAX_PORT_SPECS][MXW_MAX_CHANNELS][24];
    /* hand-over: control stores pending; the data thread moves current to
     * retired and adopts pending at the start of a cycle */
    struct graph *_Atomic pending;
    struct graph *_Atomic current;
    struct graph *_Atomic retired;
    _Atomic uint32_t levels_req, levels_done;
    _Atomic int in_silenced[MXW_MAX_PORT_SPECS];  /* foreign-link guard */
    _Atomic int out_silenced[MXW_MAX_PORT_SPECS];
    _Atomic int outputs_held; /* a rebuilt filter is silent until the old one is destroyed */
    _Atomic uint64_t xruns;
    _Atomic uint64_t skipped_inputs; /* older queued input buffers recycled unread */
    _Atomic uint32_t rate;
    _Atomic int layout_bad;
    bool failed;            /* control thread: entered the error state */
    uint64_t next_position; /* data thread */
    bool have_position;     /* data thread */
};

/* ------------------------------------------------------- registry cache -- */

struct gnode { uint32_t id; uint64_t serial; char name[MXW_TEXT_MAX]; char media_class[64]; };
struct gport { uint32_t id, node_id; bool out, monitor; char name[128]; char channel[MXW_LABEL_MAX]; };
struct glink { uint32_t id; uint64_t serial; uint32_t out_node, out_port, in_node, in_port; };

/* --------------------------------------------------------- owned objects -- */

struct vnode {
    bool used, sink, keep, fresh, gone, failed, reported;
    char key[MXW_KEY_MAX];
    char name[MXW_TEXT_MAX];
    char description[MXW_TEXT_MAX];
    struct mxw_port_spec spec;
    struct pw_proxy *proxy;
    struct spa_hook hook;
    uint32_t id;
};

struct olink {
    bool used, keep, device, gone, failed;
    char key[MXW_KEY_MAX];
    uint64_t device_serial; /* device links only */
    uint64_t op_seq;        /* receipt number of the op that created it */
    struct efilter *filter;
    uint32_t out_port, in_port;
    struct pw_proxy *proxy;
    struct spa_hook hook;
    uint32_t id;
};

/* Real-device link set: from an apply's PLAN or the latest links op. */
struct devset {
    struct mxw_device captures[MXW_MAX_ENDPOINTS];
    size_t n_captures;
    struct mxw_device playbacks[MXW_MAX_ENDPOINTS];
    size_t n_playbacks;
};

struct suspect { uint32_t link_id; int seq; };

/* Port groups (contract, "Allowed links"): all ports of one endpoint key on
 * one node. */
enum group { G_FILTER_IN, G_FILTER_OUT, G_MIC_IN, G_MIC_OUT, G_SINK_IN };
#define GUARD_WINDOW_MS 10000
#define GUARD_QUIET_MS 1000
#define GUARD_HISTORY 8

/* Foreign-link recurrence per port group: 3 removals within 10 s latch it
 * until no foreign link existed there for 1 s. The latch is keyed by
 * endpoint key, so it survives a filter rebuild. */
struct guard {
    char key[MXW_KEY_MAX];
    enum group group;
    uint64_t removals[GUARD_HISTORY]; /* ms, ring */
    unsigned n;
    uint64_t last_seen;
    bool latched;
};
struct queued { char *line; size_t len; uint64_t seq; };
struct link_failure { char key[MXW_KEY_MAX]; char code[24]; };
struct links_wait {
    uint64_t id, op_seq;
    int seq;
    struct link_failure failed[2 * MXW_MAX_ENDPOINTS];
    size_t n_failed;
};

enum stage { IDLE, APPLY_WAIT_PORTS, APPLY_WAIT_CYCLE, APPLY_WAIT_SYNC, CONTROL_WAIT, LEVELS_WAIT, STOP_WAIT_SYNC };

struct worker {
    const char *instance;
    char filter_name[MXW_TEXT_MAX];
    struct pw_main_loop *main_loop;
    struct pw_loop *loop;
    struct pw_context *context;
    struct pw_core *core;
    struct spa_hook core_listener;
    struct pw_registry *registry;
    struct spa_hook registry_listener;
    struct spa_source *stdin_src, *timer;
    int startup_seq;
    bool ready;
    char server_version[64];
    uint32_t rate, quantum, quantum_limit;
    bool lib_mapping_bug;
    uint64_t clock_id; /* fixed by the first apply */

    struct gnode nodes[MAX_NODES];
    size_t n_nodes;
    struct gport ports[MAX_PORTS];
    size_t n_ports;
    struct glink links[MAX_LINKS];
    size_t n_links;

    struct vnode vnodes[MAX_VNODES];
    struct olink olinks[MAX_OLINKS];
    struct suspect suspects[MAX_SUSPECTS];
    size_t n_suspects;
    int last_done_seq;

    struct efilter *filter;     /* live filter */
    struct efilter *new_filter; /* filter being built by the pending apply */

    /* real-device links: only the links op sets them (empty at start) */
    struct devset links_set;
    struct links_wait links_waits[MAX_LINKS_WAITS];
    size_t n_links_waits;

    /* the op in progress (ops other than links run strictly in order) */
    enum stage stage;
    struct mxw_command *cmd;
    uint64_t cmd_seq;
    struct graph *new_graph;
    bool new_graph_published; /* handed to the running filter's `pending` */
    struct graph *control_graph;
    uint64_t control_seq;
    uint64_t op_deadline; /* contract: ack within 2 s of dequeuing the op */
    uint64_t stage_deadline; /* levels and sync waits */
    int wait_seq;

    /* stdin */
    char *inbuf;
    size_t inlen;
    bool discarding, eof;
    uint64_t rx_seq;
    struct queued queue[MAX_QUEUE];
    size_t n_queue;
    struct mxw_command *scratch_cmd;

    struct guard guards[2 * MXW_MAX_PORT_SPECS];
    size_t n_guards;
    uint64_t xrun_base; /* xruns of filters already destroyed */
    uint64_t logged_skips;
    uint64_t reported_xruns, last_xrun_report;
    uint32_t reported_rate;
};

static struct worker W;

/* ------------------------------------------------------------- utilities -- */

static uint64_t now_ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (uint64_t)t.tv_sec * 1000u + (uint64_t)t.tv_nsec / 1000000u;
}

static void emit(struct mxb *b) {
    if (b->failed) {
        fprintf(stderr, "mixyard-pw-worker: out of memory writing protocol line\n");
        _exit(70);
    }
    mxb_raw(b, "\n", 1);
    size_t off = 0;
    while (off < b->len) {
        ssize_t n = write(STDOUT_FILENO, b->data + off, b->len - off);
        if (n < 0 && errno == EINTR) continue;
        if (n <= 0) _exit(0); /* the runtime is gone; our PipeWire objects die with us */
        off += (size_t)n;
    }
    mxb_free(b);
}

static void reply_ok(uint64_t id) {
    struct mxb b;
    mxb_init(&b);
    mxb_str(&b, "{\"reply\":");
    mxb_u64(&b, id);
    mxb_str(&b, ",\"ok\":true}");
    emit(&b);
}

static void reply_error(bool has_id, uint64_t id, const char *code, const char *message) {
    struct mxb b;
    mxb_init(&b);
    mxb_str(&b, "{\"reply\":");
    if (has_id) mxb_u64(&b, id); else mxb_str(&b, "null");
    mxb_str(&b, ",\"ok\":false,\"code\":");
    mxb_json_string(&b, code, strlen(code));
    mxb_str(&b, ",\"message\":");
    mxb_json_string(&b, message ? message : "", message ? strlen(message) : 0);
    mxb_str(&b, "}");
    emit(&b);
}

static void event_endpoint(const char *key, const char *state) {
    struct mxb b;
    mxb_init(&b);
    mxb_str(&b, "{\"event\":\"endpoint\",\"key\":");
    mxb_json_string(&b, key, strlen(key));
    mxb_str(&b, ",\"state\":");
    mxb_json_string(&b, state, strlen(state));
    mxb_str(&b, "}");
    emit(&b);
}

static void cleanup_and_exit(int code);

static void fatal(const char *code, const char *message) {
    struct mxb b;
    mxb_init(&b);
    mxb_str(&b, "{\"event\":\"fatal\",\"code\":");
    mxb_json_string(&b, code, strlen(code));
    mxb_str(&b, ",\"message\":");
    mxb_json_string(&b, message, strlen(message));
    mxb_str(&b, "}");
    emit(&b);
    fprintf(stderr, "mixyard-pw-worker: fatal %s: %s\n", code, message);
    cleanup_and_exit(1);
}

static const char *dict_get(const struct spa_dict *d, const char *key) {
    return d ? spa_dict_lookup(d, key) : NULL;
}

static bool parse_u64(const char *s, uint64_t *out) {
    if (!s || !*s) return false;
    char *end;
    errno = 0;
    unsigned long long v = strtoull(s, &end, 10);
    if (errno || *end) return false;
    *out = v;
    return true;
}

static bool owned_name(const char *name) { return name && strncmp(name, "mixyard.", 8) == 0; }

/* --------------------------------------------------------- registry cache -- */

static struct gnode *node_by_id(uint32_t id) {
    for (size_t i = 0; i < W.n_nodes; i++)
        if (W.nodes[i].id == id) return &W.nodes[i];
    return NULL;
}

static struct gnode *node_by_serial(uint64_t serial) {
    for (size_t i = 0; i < W.n_nodes; i++)
        if (W.nodes[i].serial == serial) return &W.nodes[i];
    return NULL;
}

static struct glink *glink_by_id(uint32_t id) {
    for (size_t i = 0; i < W.n_links; i++)
        if (W.links[i].id == id) return &W.links[i];
    return NULL;
}

static struct vnode *vnode_by_name(const char *name) {
    for (size_t i = 0; i < MAX_VNODES; i++)
        if (W.vnodes[i].used && strcmp(W.vnodes[i].name, name) == 0) return &W.vnodes[i];
    return NULL;
}

/* Allowed links (contract): only the worker links into the filter or a
 * virtual mic, out of the filter, or from a Mixyard node into a Mixyard sink.
 * Classified by node name so links made before a proxy is bound are seen. */
static bool policed_link(const struct glink *l) {
    struct gnode *out = node_by_id(l->out_node), *in = node_by_id(l->in_node);
    if (!out || !in) return false;
    if (strcmp(in->name, W.filter_name) == 0 || strcmp(out->name, W.filter_name) == 0) return true;
    struct vnode *v = vnode_by_name(in->name);
    if (v && !v->sink) return true;
    /* a virtual mic straight into a sink would play a mix unarmed */
    v = vnode_by_name(out->name);
    if (v && !v->sink && strcmp(in->media_class, "Audio/Sink") == 0) return true;
    return owned_name(out->name) && owned_name(in->name) && strcmp(in->media_class, "Audio/Sink") == 0;
}

static void registry_global(void *data, uint32_t id, uint32_t permissions, const char *type, uint32_t version,
                            const struct spa_dict *props) {
    (void)data; (void)permissions; (void)version;
    if (strcmp(type, PW_TYPE_INTERFACE_Node) == 0) {
        if (W.n_nodes == MAX_NODES) { fprintf(stderr, "registry: node table full\n"); return; }
        struct gnode *n = &W.nodes[W.n_nodes++];
        memset(n, 0, sizeof *n);
        n->id = id;
        if (!parse_u64(dict_get(props, PW_KEY_OBJECT_SERIAL), &n->serial)) n->serial = UINT64_MAX;
        snprintf(n->name, sizeof n->name, "%s", dict_get(props, PW_KEY_NODE_NAME) ? dict_get(props, PW_KEY_NODE_NAME) : "");
        snprintf(n->media_class, sizeof n->media_class, "%s",
                 dict_get(props, PW_KEY_MEDIA_CLASS) ? dict_get(props, PW_KEY_MEDIA_CLASS) : "");
    } else if (strcmp(type, PW_TYPE_INTERFACE_Port) == 0) {
        uint64_t node;
        const char *dir = dict_get(props, PW_KEY_PORT_DIRECTION);
        if (!dir || !parse_u64(dict_get(props, PW_KEY_NODE_ID), &node)) return;
        if (W.n_ports == MAX_PORTS) { fprintf(stderr, "registry: port table full\n"); return; }
        struct gport *p = &W.ports[W.n_ports++];
        memset(p, 0, sizeof *p);
        p->id = id;
        p->node_id = (uint32_t)node;
        p->out = strcmp(dir, "out") == 0;
        snprintf(p->name, sizeof p->name, "%s", dict_get(props, PW_KEY_PORT_NAME) ? dict_get(props, PW_KEY_PORT_NAME) : "");
        /* port.monitor is not always in the registry props (1.4.2 sink
         * monitors announce only their name), so also go by the name. */
        const char *mon = dict_get(props, PW_KEY_PORT_MONITOR);
        p->monitor = (mon && strcmp(mon, "true") == 0) || (p->out && strncmp(p->name, "monitor_", 8) == 0);
        snprintf(p->channel, sizeof p->channel, "%s",
                 dict_get(props, PW_KEY_AUDIO_CHANNEL) ? dict_get(props, PW_KEY_AUDIO_CHANNEL) : "");
    } else if (strcmp(type, PW_TYPE_INTERFACE_Link) == 0) {
        uint64_t on, op, in, ip;
        if (!parse_u64(dict_get(props, PW_KEY_LINK_OUTPUT_NODE), &on) ||
            !parse_u64(dict_get(props, PW_KEY_LINK_OUTPUT_PORT), &op) ||
            !parse_u64(dict_get(props, PW_KEY_LINK_INPUT_NODE), &in) ||
            !parse_u64(dict_get(props, PW_KEY_LINK_INPUT_PORT), &ip))
            return;
        if (W.n_links == MAX_LINKS) { fprintf(stderr, "registry: link table full\n"); return; }
        struct glink *l = &W.links[W.n_links++];
        l->id = id;
        if (!parse_u64(dict_get(props, PW_KEY_OBJECT_SERIAL), &l->serial)) l->serial = 0;
        l->out_node = (uint32_t)on;
        l->out_port = (uint32_t)op;
        l->in_node = (uint32_t)in;
        l->in_port = (uint32_t)ip;
        /* Our own link's bound event may arrive after its global: decide
         * after a core round trip. */
        if (policed_link(l)) {
            if (W.n_suspects == MAX_SUSPECTS) {
                pw_registry_destroy(W.registry, id); /* cannot track it: fail closed */
                return;
            }
            W.suspects[W.n_suspects].link_id = id;
            W.suspects[W.n_suspects].seq = pw_core_sync(W.core, PW_ID_CORE, 0);
            W.n_suspects++;
        }
    }
}

static void registry_global_remove(void *data, uint32_t id) {
    (void)data;
    for (size_t i = 0; i < W.n_nodes; i++)
        if (W.nodes[i].id == id) { W.nodes[i] = W.nodes[--W.n_nodes]; return; }
    for (size_t i = 0; i < W.n_ports; i++)
        if (W.ports[i].id == id) { W.ports[i] = W.ports[--W.n_ports]; return; }
    for (size_t i = 0; i < W.n_links; i++)
        if (W.links[i].id == id) { W.links[i] = W.links[--W.n_links]; return; }
}

static const struct pw_registry_events registry_events = {
    PW_VERSION_REGISTRY_EVENTS,
    .global = registry_global,
    .global_remove = registry_global_remove,
};

static uint32_t port_by_name(uint32_t node_id, const char *name) {
    for (size_t i = 0; i < W.n_ports; i++)
        if (W.ports[i].node_id == node_id && strcmp(W.ports[i].name, name) == 0) return W.ports[i].id;
    return SPA_ID_INVALID;
}

/* Non-monitor port of a node by direction and audio.channel. */
static uint32_t port_by_channel(uint32_t node_id, bool out, bool monitor, const char *label) {
    for (size_t i = 0; i < W.n_ports; i++) {
        const struct gport *p = &W.ports[i];
        if (p->node_id == node_id && p->out == out && p->monitor == monitor && strcmp(p->channel, label) == 0)
            return p->id;
    }
    return SPA_ID_INVALID;
}

static size_t port_count(uint32_t node_id, bool out, bool monitor) {
    size_t n = 0;
    for (size_t i = 0; i < W.n_ports; i++)
        if (W.ports[i].node_id == node_id && W.ports[i].out == out && W.ports[i].monitor == monitor) n++;
    return n;
}

/* ------------------------------------------------------------ data thread -- */

/* Newest input buffer of a port; older queued ones are recycled. Normally a
 * synchronous DSP port holds one, but if more queued up (cycles the filter
 * did not process, e.g. during startup) taking only the oldest would leave
 * that port, and only that channel, behind for good (seen on 1.4.11 as a
 * permanent 2-quantum skew between FL and FR). */
static struct pw_buffer *newest_input(struct port_data *port) {
    struct pw_buffer *b = NULL, *next;
    while ((next = pw_filter_dequeue_buffer(port)) != NULL) {
        if (b) {
            pw_filter_queue_buffer(port, b);
            atomic_fetch_add_explicit(&port->f->skipped_inputs, 1, memory_order_relaxed);
        }
        b = next;
    }
    return b;
}

/* Returns true when the port delivered a complete chunk for this cycle. */
static bool read_port(struct port_data *port, float *dst, uint32_t stride, uint32_t frames) {
    struct pw_buffer *b = newest_input(port);
    if (!b) return false;
    struct spa_data *d = &b->buffer->datas[0];
    uint32_t flags = d->chunk->flags;
    bool bad = (flags & SPA_CHUNK_FLAG_CORRUPTED) != 0;
#ifdef SPA_CHUNK_FLAG_EMPTY
    bad = bad || (flags & SPA_CHUNK_FLAG_EMPTY) != 0;
#endif
    uint32_t offset = d->chunk->offset;
    uint32_t got = mxw_chunk_frames(d->data != NULL, bad, offset, d->chunk->size, d->maxsize, frames);
    if (got == frames) {
        const float *src = SPA_PTROFF(d->data, offset, const float);
        for (uint32_t f = 0; f < frames; f++) {
            float v = src[f];
            dst[f * stride] = isfinite(v) ? v : 0.0f; /* the engine revokes on non-finite input */
        }
    }
    pw_filter_queue_buffer(port, b);
    return got == frames;
}

/* One output port's buffer for the current cycle. */
struct out_buf {
    struct pw_buffer *b;
    float *dst;
    uint32_t frames; /* writable frames: min(cycle, maxsize) */
};

static void out_begin(struct port_data *port, uint32_t frames, struct out_buf *o) {
    o->b = pw_filter_dequeue_buffer(port);
    o->dst = NULL;
    o->frames = 0;
    if (!o->b) return;
    struct spa_data *d = &o->b->buffer->datas[0];
    if (!d->data) return;
    uint32_t cap = d->maxsize / (uint32_t)sizeof(float);
    o->dst = d->data;
    o->frames = frames < cap ? frames : cap;
    memset(o->dst, 0, o->frames * sizeof(float));
}

static void out_end(struct port_data *port, struct out_buf *o) {
    if (!o->b) return;
    struct spa_data *d = &o->b->buffer->datas[0];
    if (o->dst) {
        d->chunk->offset = 0;
        d->chunk->size = o->frames * (uint32_t)sizeof(float);
        d->chunk->stride = sizeof(float);
        d->chunk->flags = 0;
    }
    pw_filter_queue_buffer(port, o->b);
}

static void silence_outputs(struct efilter *f, uint32_t frames) {
    for (size_t o = 0; o < f->n_out; o++)
        for (uint32_t c = 0; c < f->out_specs[o].channels; c++) {
            struct out_buf ob;
            out_begin(f->out_ports[o][c], frames, &ob);
            out_end(f->out_ports[o][c], &ob);
        }
}

static void drain_inputs(struct efilter *f) {
    for (size_t s = 0; s < f->n_in; s++)
        for (uint32_t c = 0; c < f->in_specs[s].channels; c++) {
            struct pw_buffer *b = newest_input(f->in_ports[s][c]);
            if (b) pw_filter_queue_buffer(f->in_ports[s][c], b);
        }
}

/* Runs the engine over one cycle as blocks of at most g->max_frames, writing
 * each block's output at its offset. Returns false when the host failed. */
static bool run_blocks(struct efilter *f, struct graph *g, struct spa_io_position *position, uint32_t frames,
                       struct out_buf (*ob)[MXW_MAX_CHANNELS]) {
    struct mxw_block blocks[MAX_BLOCKS];
    size_t n = mxw_blocks(frames, g->max_frames, blocks, MAX_BLOCKS);
    uint32_t rate = position->clock.rate.denom;
    for (size_t k = 0; k < n; k++) {
        uint32_t off = blocks[k].offset, m = blocks[k].frames;
        uint64_t captured, deadline;
        mxw_block_times(position->clock.nsec, frames, rate, off, &g->last_ns, &captured, &deadline);
        mx_stamp st = { .generation = g->generation, .revision = g->revision, .clock_id = g->clock_id,
                        .sequence = g->seq, .first_frame = g->frame, .captured_ns = captured,
                        .deadline_ns = deadline };
        for (size_t s = 0; s < g->n_sources; s++) {
            uint32_t ch = g->src_channels[s];
            /* R2: an incomplete input is NULL/0 (silence for this cycle in
             * missingInput:"silence"); never a partial chunk */
            g->inputs[s].bytes = g->complete[s] ? (const uint8_t *)(g->scratch[s] + (size_t)off * ch) : NULL;
            g->inputs[s].byte_count = g->complete[s] ? (size_t)m * ch * sizeof(float) : 0;
            g->inputs[s].stamp = st;
        }
        int rc = mx_host_process(g->host, captured, st, m, g->inputs, g->n_sources);
        if (rc != MX_OK) {
            atomic_store_explicit(&g->failed, rc, memory_order_release);
            return false;
        }
        g->seq++;
        g->frame += m;
        for (size_t o = 0; o < g->n_outputs; o++) {
            const double *smp = NULL;
            size_t count = 0;
            uint32_t ch = g->out_channels[o];
            rc = mx_host_output(g->host, o, &smp, &count);
            if (rc != MX_OK || count != (size_t)m * ch) {
                atomic_store_explicit(&g->failed, rc != MX_OK ? rc : MX_BUFFER, memory_order_release);
                return false;
            }
            for (size_t i = 0; i < count; i++) {
                double a = fabs(smp[i]);
                if (a > g->peak[o]) g->peak[o] = (float)a;
                g->sumsq[o] += smp[i] * smp[i];
            }
            if (atomic_load_explicit(&f->out_silenced[o], memory_order_relaxed) ||
                atomic_load_explicit(&f->outputs_held, memory_order_relaxed))
                continue;
            for (uint32_t c = 0; c < ch; c++) {
                struct out_buf *b = &ob[o][c];
                for (uint32_t i = 0; i < m && off + i < b->frames; i++) b->dst[off + i] = (float)smp[(size_t)i * ch + c];
            }
        }
        g->level_frames += m;
    }
    return n > 0;
}

static void on_process(void *data, struct spa_io_position *position) {
    struct efilter *f = data;
    uint32_t frames = position->clock.duration;
    uint32_t rate = position->clock.rate.denom;
    atomic_store_explicit(&f->rate, rate, memory_order_relaxed);
    /* A cycle that skipped graph clock positions is an xrun as seen here. */
    if (f->have_position && position->clock.position != f->next_position)
        atomic_fetch_add_explicit(&f->xruns, 1, memory_order_relaxed);
    f->next_position = position->clock.position + frames;
    f->have_position = true;

    struct graph *p = atomic_exchange_explicit(&f->pending, NULL, memory_order_acq_rel);
    if (p) {
        struct graph *old = atomic_exchange_explicit(&f->current, p, memory_order_acq_rel);
        atomic_store_explicit(&f->retired, old, memory_order_release);
    }
    struct graph *g = atomic_load_explicit(&f->current, memory_order_acquire);
    if (!g || atomic_load_explicit(&g->failed, memory_order_relaxed) || frames == 0 || frames > g->cycle_frames ||
        rate == 0) {
        drain_inputs(f);
        silence_outputs(f, frames);
        return;
    }
    for (size_t s = 0; s < g->n_sources; s++) {
        uint32_t ch = g->src_channels[s];
        bool complete = true;
        for (uint32_t c = 0; c < ch; c++)
            complete = read_port(f->in_ports[s][c], g->scratch[s] + c, ch, frames) && complete;
        g->complete[s] = complete && !atomic_load_explicit(&f->in_silenced[s], memory_order_relaxed);
    }
    struct out_buf ob[MXW_MAX_PORT_SPECS][MXW_MAX_CHANNELS];
    for (size_t o = 0; o < g->n_outputs; o++)
        for (uint32_t c = 0; c < g->out_channels[o]; c++) out_begin(f->out_ports[o][c], frames, &ob[o][c]);
    bool ok = run_blocks(f, g, position, frames, ob);
    for (size_t o = 0; o < g->n_outputs; o++)
        for (uint32_t c = 0; c < g->out_channels[o]; c++) {
            if (!ok && ob[o][c].dst) memset(ob[o][c].dst, 0, ob[o][c].frames * sizeof(float));
            out_end(f->out_ports[o][c], &ob[o][c]);
        }
    if (!ok) return;
    uint32_t req = atomic_load_explicit(&f->levels_req, memory_order_acquire);
    if (req != atomic_load_explicit(&f->levels_done, memory_order_relaxed)) {
        for (size_t o = 0; o < g->n_outputs; o++) {
            g->pub_peak[o] = g->peak[o];
            g->pub_sumsq[o] = g->sumsq[o];
            g->peak[o] = 0;
            g->sumsq[o] = 0;
        }
        g->pub_frames = g->level_frames;
        g->level_frames = 0;
        atomic_store_explicit(&f->levels_done, req, memory_order_release);
    }
    atomic_fetch_add_explicit(&g->cycles, 1, memory_order_release);
}

/* #4884 needs a third buffer packed into an earlier multi-page mapping of the
 * same port. Only consulted when the startup self-test found the library bug. */
static void on_add_buffer(void *data, void *port_data, struct pw_buffer *b) {
    struct efilter *f = data;
    struct port_data *p = port_data;
    if (!f->w->lib_mapping_bug) return;
    struct spa_data *d = &b->buffer->datas[0];
    char *lo = d->data, *hi = lo ? lo + d->maxsize : NULL;
    bool overlap = false;
    for (int i = 0; i < p->n_buffers && i < PORT_BUF_TRACK; i++)
        if (lo && p->bufs[i].lo && lo < p->bufs[i].hi && p->bufs[i].lo < hi) overlap = true;
    if (p->n_buffers < PORT_BUF_TRACK) {
        p->bufs[p->n_buffers].lo = lo;
        p->bufs[p->n_buffers].hi = hi;
    }
    p->n_buffers++;
    if (overlap || p->n_buffers >= 3) atomic_store(&f->layout_bad, 1);
}

static void on_remove_buffer(void *data, void *port_data, struct pw_buffer *b) {
    (void)data; (void)b;
    struct port_data *p = port_data;
    if (p->n_buffers > 0) p->n_buffers--;
    if (p->n_buffers == 0) memset(p->bufs, 0, sizeof p->bufs);
}

static void on_filter_state(void *data, enum pw_filter_state old, enum pw_filter_state state, const char *error) {
    struct efilter *f = data;
    (void)old;
    if (state == PW_FILTER_STATE_ERROR) {
        fprintf(stderr, "filter error: %s\n", error ? error : "?");
        if (f == W.filter) fatal("filter-failed", error ? error : "filter error");
        if (f == W.new_filter) f->failed = true;
    }
    if (f->node_id == SPA_ID_INVALID) f->node_id = pw_filter_get_node_id(f->filter);
}

static const struct pw_filter_events filter_events = {
    PW_VERSION_FILTER_EVENTS,
    .state_changed = on_filter_state,
    .add_buffer = on_add_buffer,
    .remove_buffer = on_remove_buffer,
    .process = on_process,
};

/* `held`: outputs stay silent until released, so a rebuilt filter never plays
 * on top of the filter it replaces (PipeWire sums both into a shared input). */
static struct efilter *filter_new(const struct mxw_port_spec *in, size_t n_in, const struct mxw_port_spec *out,
                                  size_t n_out, struct graph *initial, bool held) {
    struct efilter *f = calloc(1, sizeof *f);
    if (!f) return NULL;
    f->w = &W;
    f->node_id = SPA_ID_INVALID;
    f->n_in = n_in;
    f->n_out = n_out;
    memcpy(f->in_specs, in, n_in * sizeof *in);
    memcpy(f->out_specs, out, n_out * sizeof *out);
    atomic_store(&f->current, initial);
    atomic_store(&f->outputs_held, held);
    guards_to_filter(f);
    f->filter = pw_filter_new(W.core, W.filter_name,
        pw_properties_new(PW_KEY_MEDIA_TYPE, "Audio", PW_KEY_MEDIA_CATEGORY, "Filter", PW_KEY_MEDIA_ROLE, "DSP",
                          PW_KEY_NODE_NAME, W.filter_name, PW_KEY_NODE_DESCRIPTION, "Mixyard engine",
                          PW_KEY_NODE_AUTOCONNECT, "false", "node.always-process", "true",
                          PW_KEY_PRIORITY_SESSION, PRIORITY_SESSION, PW_KEY_PRIORITY_DRIVER, PRIORITY_DRIVER,
                          PW_KEY_OBJECT_LINGER, "false", "mixyard.owner", W.instance, NULL));
    if (!f->filter) { free(f); return NULL; }
    pw_filter_add_listener(f->filter, &f->listener, &filter_events, f);
    for (int dir = 0; dir < 2; dir++) {
        bool input = dir == 0;
        size_t n = input ? n_in : n_out;
        for (size_t i = 0; i < n; i++) {
            const struct mxw_port_spec *s = input ? &in[i] : &out[i];
            for (uint32_t c = 0; c < s->channels; c++) {
                char *pname = input ? f->in_names[i][c] : f->out_names[i][c];
                snprintf(pname, 24, "%s_%zu_%s", input ? "in" : "out", i, s->labels[c]);
                struct port_data *pd = pw_filter_add_port(f->filter,
                    input ? PW_DIRECTION_INPUT : PW_DIRECTION_OUTPUT, PW_FILTER_PORT_FLAG_MAP_BUFFERS,
                    sizeof(struct port_data),
                    pw_properties_new(PW_KEY_FORMAT_DSP, "32 bit float mono audio", PW_KEY_PORT_NAME, pname,
                                      PW_KEY_AUDIO_CHANNEL, s->labels[c], NULL),
                    NULL, 0);
                if (!pd) {
                    atomic_store(&f->current, NULL); /* the caller still owns `initial` */
                    spa_hook_remove(&f->listener);
                    pw_filter_destroy(f->filter);
                    free(f);
                    return NULL;
                }
                pd->f = f;
                if (input) f->in_ports[i][c] = pd; else f->out_ports[i][c] = pd;
            }
        }
    }
    if (pw_filter_connect(f->filter, PW_FILTER_FLAG_RT_PROCESS, NULL, 0) < 0) {
        atomic_store(&f->current, NULL);
        spa_hook_remove(&f->listener);
        pw_filter_destroy(f->filter);
        free(f);
        return NULL;
    }
    return f;
}

static void olink_release(struct olink *l);

/* A latched filter output or virtual mic output writes silence on the filter
 * output (which silences the mic too); a latched filter input or virtual sink
 * input makes its source a missing input. A virtual mic input cannot be
 * silenced (server-side node); it only reports the error. */
static void endpoint_reason(const char *key, const char *state, const char *reason);

static bool guard_latched(const char *key) {
    for (size_t i = 0; i < W.n_guards; i++)
        if (W.guards[i].latched && strcmp(W.guards[i].key, key) == 0) return true;
    return false;
}

static bool guard_silences(const char *key, bool input) {
    for (size_t i = 0; i < W.n_guards; i++) {
        const struct guard *g = &W.guards[i];
        if (!g->latched || strcmp(g->key, key) != 0) continue;
        if (input ? (g->group == G_FILTER_IN || g->group == G_SINK_IN)
                  : (g->group == G_FILTER_OUT || g->group == G_MIC_OUT))
            return true;
    }
    return false;
}

static void guards_to_filter(struct efilter *f) {
    if (!f) return;
    for (size_t s = 0; s < f->n_in; s++) atomic_store(&f->in_silenced[s], guard_silences(f->in_specs[s].key, true));
    for (size_t o = 0; o < f->n_out; o++)
        atomic_store(&f->out_silenced[o], guard_silences(f->out_specs[o].key, false));
}

/* Destroys the filter and its links, then every graph it could still
 * reference: after pw_filter_destroy returns, on_process is not called. */
static void filter_free(struct efilter *f) {
    if (!f) return;
    for (size_t i = 0; i < MAX_OLINKS; i++)
        if (W.olinks[i].used && W.olinks[i].filter == f) olink_release(&W.olinks[i]);
    spa_hook_remove(&f->listener);
    pw_filter_destroy(f->filter);
    graph_free(atomic_exchange(&f->pending, NULL));
    graph_free(atomic_exchange(&f->retired, NULL));
    graph_free(atomic_exchange(&f->current, NULL));
    free(f);
}

static bool filter_ports_known(const struct efilter *f) {
    if (!f || f->node_id == SPA_ID_INVALID) return false;
    for (size_t s = 0; s < f->n_in; s++)
        for (uint32_t c = 0; c < f->in_specs[s].channels; c++)
            if (port_by_name(f->node_id, f->in_names[s][c]) == SPA_ID_INVALID) return false;
    for (size_t o = 0; o < f->n_out; o++)
        for (uint32_t c = 0; c < f->out_specs[o].channels; c++)
            if (port_by_name(f->node_id, f->out_names[o][c]) == SPA_ID_INVALID) return false;
    return true;
}

static int spec_index(const struct mxw_port_spec *specs, size_t n, const char *key) {
    for (size_t i = 0; i < n; i++)
        if (strcmp(specs[i].key, key) == 0) return (int)i;
    return -1;
}

/* ---------------------------------------------------------- owned proxies -- */

static void vnode_bound(void *data, uint32_t id) { ((struct vnode *)data)->id = id; }
static void vnode_removed(void *data) { ((struct vnode *)data)->gone = true; }
static void vnode_error(void *data, int seq, int res, const char *message) {
    struct vnode *v = data;
    (void)seq;
    fprintf(stderr, "virtual node %s: %s (%s)\n", v->name, message, spa_strerror(res));
    v->failed = true;
}
static void vnode_destroy(void *data) {
    struct vnode *v = data;
    spa_hook_remove(&v->hook);
    v->proxy = NULL;
}
static const struct pw_proxy_events vnode_events = {
    PW_VERSION_PROXY_EVENTS,
    .destroy = vnode_destroy,
    .bound = vnode_bound,
    .removed = vnode_removed,
    .error = vnode_error,
};

static void olink_bound(void *data, uint32_t id) { ((struct olink *)data)->id = id; }
static void olink_removed(void *data) { ((struct olink *)data)->gone = true; }
static void olink_error(void *data, int seq, int res, const char *message) {
    struct olink *l = data;
    (void)seq;
    fprintf(stderr, "link for %s: %s (%s)\n", l->key, message, spa_strerror(res));
    l->failed = true;
}
static void olink_destroy(void *data) {
    struct olink *l = data;
    spa_hook_remove(&l->hook);
    l->proxy = NULL;
}
static const struct pw_proxy_events olink_events = {
    PW_VERSION_PROXY_EVENTS,
    .destroy = olink_destroy,
    .bound = olink_bound,
    .removed = olink_removed,
    .error = olink_error,
};

static void vnode_release(struct vnode *v) {
    if (v->proxy) pw_proxy_destroy(v->proxy); /* not lingering: the server destroys the node */
    memset(v, 0, sizeof *v);
}

static void olink_release(struct olink *l) {
    if (l->proxy) pw_proxy_destroy(l->proxy);
    memset(l, 0, sizeof *l);
}

/* During an apply a key can have two nodes: the running one (keep=false,
 * released at commit) and its replacement (keep=true). Prefer the kept one. */
static struct vnode *vnode_find(const char *key) {
    struct vnode *any = NULL;
    for (size_t i = 0; i < MAX_VNODES; i++) {
        struct vnode *v = &W.vnodes[i];
        if (!v->used || strcmp(v->key, key) != 0) continue;
        if (v->keep) return v;
        if (!any) any = v;
    }
    return any;
}

static bool any_vnode_with_key(const char *key) {
    for (size_t i = 0; i < MAX_VNODES; i++)
        if (W.vnodes[i].used && strcmp(W.vnodes[i].key, key) == 0) return true;
    return false;
}

static struct vnode *vnode_create(const struct mxw_virtual *e, bool sink, const struct mxw_port_spec *spec) {
    struct vnode *v = NULL;
    for (size_t i = 0; i < MAX_VNODES && !v; i++)
        if (!W.vnodes[i].used) v = &W.vnodes[i];
    if (!v) return NULL;
    memset(v, 0, sizeof *v);
    v->sink = sink;
    v->id = SPA_ID_INVALID;
    v->spec = *spec;
    snprintf(v->key, sizeof v->key, "%s", e->key);
    snprintf(v->name, sizeof v->name, "mixyard.%s.%s.%s", W.instance, sink ? "sink" : "mic", e->name);
    snprintf(v->description, sizeof v->description, "%s", e->description);
    char position[MXW_MAX_CHANNELS * (MXW_LABEL_MAX + 1) + 4] = "[";
    for (uint32_t c = 0; c < spec->channels; c++) {
        strcat(position, " ");
        strcat(position, spec->labels[c]);
    }
    strcat(position, " ]");
    struct pw_properties *props = pw_properties_new(
        PW_KEY_FACTORY_NAME, "support.null-audio-sink", PW_KEY_NODE_NAME, v->name,
        PW_KEY_NODE_DESCRIPTION, e->description, PW_KEY_MEDIA_CLASS, sink ? "Audio/Sink" : "Audio/Source/Virtual",
        "audio.position", position, PW_KEY_PRIORITY_SESSION, PRIORITY_SESSION,
        PW_KEY_PRIORITY_DRIVER, PRIORITY_DRIVER, PW_KEY_OBJECT_LINGER, "false", "mixyard.owner", W.instance,
        "monitor.channel-volumes", "true", NULL);
    pw_properties_setf(props, PW_KEY_AUDIO_CHANNELS, "%u", spec->channels);
    pw_properties_setf(props, PW_KEY_AUDIO_RATE, "%u", W.rate);
    v->proxy = pw_core_create_object(W.core, "adapter", PW_TYPE_INTERFACE_Node, PW_VERSION_NODE, &props->dict, 0);
    pw_properties_free(props);
    if (!v->proxy) return NULL;
    pw_proxy_add_listener(v->proxy, &v->hook, &vnode_events, v);
    v->used = true;
    return v;
}

static struct olink *olink_find(uint32_t out_port, uint32_t in_port) {
    for (size_t i = 0; i < MAX_OLINKS; i++)
        if (W.olinks[i].used && W.olinks[i].out_port == out_port && W.olinks[i].in_port == in_port) return &W.olinks[i];
    return NULL;
}

static struct olink *olink_create(struct efilter *f, const char *key, uint64_t op_seq, uint32_t out_node,
                                  uint32_t out_port, uint32_t in_node, uint32_t in_port) {
    struct olink *l = NULL;
    for (size_t i = 0; i < MAX_OLINKS && !l; i++)
        if (!W.olinks[i].used) l = &W.olinks[i];
    if (!l) return NULL;
    memset(l, 0, sizeof *l);
    l->id = SPA_ID_INVALID;
    l->filter = f;
    l->op_seq = op_seq;
    snprintf(l->key, sizeof l->key, "%s", key);
    l->out_port = out_port;
    l->in_port = in_port;
    struct pw_properties *props = pw_properties_new(PW_KEY_OBJECT_LINGER, "false", "mixyard.owner", W.instance, NULL);
    pw_properties_setf(props, PW_KEY_LINK_OUTPUT_NODE, "%u", out_node);
    pw_properties_setf(props, PW_KEY_LINK_OUTPUT_PORT, "%u", out_port);
    pw_properties_setf(props, PW_KEY_LINK_INPUT_NODE, "%u", in_node);
    pw_properties_setf(props, PW_KEY_LINK_INPUT_PORT, "%u", in_port);
    l->proxy = pw_core_create_object(W.core, "link-factory", PW_TYPE_INTERFACE_Link, PW_VERSION_LINK, &props->dict, 0);
    pw_properties_free(props);
    if (!l->proxy) return NULL;
    pw_proxy_add_listener(l->proxy, &l->hook, &olink_events, l);
    l->used = true;
    l->keep = true;
    return l;
}

/* Links out_port→in_port unless it exists; marks it kept either way. */
static bool ensure_link(struct efilter *f, const char *key, uint64_t op_seq, bool device, uint64_t serial,
                        uint32_t out_node, uint32_t out_port, uint32_t in_node, uint32_t in_port) {
    struct olink *l = olink_find(out_port, in_port);
    if (l && (l->failed || l->gone)) {
        olink_release(l); /* a dead entry is re-created, under this op */
        l = NULL;
    }
    if (!l) l = olink_create(f, key, op_seq, out_node, out_port, in_node, in_port);
    if (!l) return false;
    l->keep = true;
    l->device = device;
    l->device_serial = serial;
    return true;
}

static bool owns_link(uint32_t id) {
    for (size_t i = 0; i < MAX_OLINKS; i++)
        if (W.olinks[i].used && W.olinks[i].id == id) return true;
    return false;
}

/* ------------------------------------------------------- device bindings -- */

/* Binding (contract): the node with this serial must still have the name and
 * media class, and must not be a Mixyard node. */
static const char *device_binding(const struct mxw_device *d, bool capture, struct gnode **out) {
    struct gnode *n = node_by_serial(d->serial);
    *out = NULL;
    if (!n) return "missing"; /* the device is gone; a replugged one has a new serial */
    if (strcmp(n->name, d->node_name) != 0 || owned_name(n->name) ||
        strcmp(n->media_class, capture ? "Audio/Source" : "Audio/Sink") != 0)
        return "binding-mismatch";
    *out = n;
    return "ready";
}

struct pair { uint32_t channel; uint32_t port; };

/* Channel mapping (contract). Capture: MONO mic → FL and FR, FL/FR mic →
 * FL/FR, others unsupported. Playback: mono output → every front port
 * (FL, FR, MONO); stereo → FL/FR, or FL only into a MONO-only sink. Returns
 * the number of pairs; 0 means unsupported-layout. */
static size_t map_device(uint32_t node, bool capture, const struct mxw_port_spec *spec, struct pair *pairs) {
    size_t n = 0;
    if (capture) {
        size_t count = port_count(node, true, false);
        uint32_t mono = port_by_channel(node, true, false, "MONO");
        uint32_t fl = port_by_channel(node, true, false, "FL"), fr = port_by_channel(node, true, false, "FR");
        bool is_mono = count == 1 && mono != SPA_ID_INVALID;
        bool is_stereo = count == 2 && fl != SPA_ID_INVALID && fr != SPA_ID_INVALID;
        if (!is_mono && !is_stereo) return 0;
        for (uint32_t c = 0; c < spec->channels; c++) {
            const char *label = spec->labels[c];
            uint32_t p = is_mono ? mono : strcmp(label, "FL") == 0 ? fl : strcmp(label, "FR") == 0 ? fr : SPA_ID_INVALID;
            if (p == SPA_ID_INVALID) return 0;
            pairs[n++] = (struct pair){ c, p };
        }
        return n;
    }
    uint32_t fl = port_by_channel(node, false, false, "FL"), fr = port_by_channel(node, false, false, "FR");
    uint32_t mono = port_by_channel(node, false, false, "MONO");
    if (spec->channels == 1) {
        uint32_t targets[3] = { fl, fr, mono };
        for (int i = 0; i < 3; i++)
            if (targets[i] != SPA_ID_INVALID) pairs[n++] = (struct pair){ 0, targets[i] };
        return n;
    }
    for (uint32_t c = 0; c < spec->channels; c++) {
        const char *label = spec->labels[c];
        if (strcmp(label, "FL") == 0 && fl != SPA_ID_INVALID) pairs[n++] = (struct pair){ c, fl };
        else if (strcmp(label, "FR") == 0 && fr != SPA_ID_INVALID) pairs[n++] = (struct pair){ c, fr };
    }
    if (n == 0 && fl == SPA_ID_INVALID && fr == SPA_ID_INVALID && mono != SPA_ID_INVALID) {
        for (uint32_t c = 0; c < spec->channels; c++)
            if (strcmp(spec->labels[c], "FL") == 0) pairs[n++] = (struct pair){ c, mono };
    }
    return n;
}

static bool devset_has(const struct devset *d, bool capture, const char *key, uint64_t serial) {
    const struct mxw_device *list = capture ? d->captures : d->playbacks;
    size_t n = capture ? d->n_captures : d->n_playbacks;
    for (size_t i = 0; i < n; i++)
        if (strcmp(list[i].key, key) == 0 && list[i].serial == serial) return true;
    return false;
}

/* Creates (when `create`) the device links of `set` on filter f and writes
 * one state per entry into `states` (captures first). */
static void device_links(struct efilter *f, const struct devset *set, bool create, uint64_t op_seq,
                         char states[][24]) {
    size_t idx = 0;
    for (int pass = 0; pass < 2; pass++) {
        bool capture = pass == 0;
        const struct mxw_device *list = capture ? set->captures : set->playbacks;
        size_t n = capture ? set->n_captures : set->n_playbacks;
        for (size_t i = 0; i < n; i++, idx++) {
            struct gnode *dn;
            const char *state = device_binding(&list[i], capture, &dn);
            int si = capture ? spec_index(f->in_specs, f->n_in, list[i].key)
                             : spec_index(f->out_specs, f->n_out, list[i].key);
            struct pair pairs[MAX_DEVICE_PAIRS];
            size_t np = 0;
            if (strcmp(state, "ready") == 0) {
                if (si < 0) state = "error";
                else if ((np = map_device(dn->id, capture, capture ? &f->in_specs[si] : &f->out_specs[si], pairs)) == 0)
                    state = "unsupported-layout";
            }
            for (size_t k = 0; create && k < np; k++) {
                const char *fport = capture ? f->in_names[si][pairs[k].channel] : f->out_names[si][pairs[k].channel];
                uint32_t fp = port_by_name(f->node_id, fport);
                bool ok = fp != SPA_ID_INVALID &&
                          (capture ? ensure_link(f, list[i].key, op_seq, true, list[i].serial, dn->id, pairs[k].port,
                                                 f->node_id, fp)
                                   : ensure_link(f, list[i].key, op_seq, true, list[i].serial, f->node_id, fp, dn->id,
                                                 pairs[k].port));
                if (!ok) state = "error";
            }
            snprintf(states[idx], 24, "%s", state);
        }
    }
}

/* Removes device links not in `set` from every filter. */
static void prune_device_links(const struct devset *set) {
    for (size_t i = 0; i < MAX_OLINKS; i++) {
        struct olink *l = &W.olinks[i];
        if (!l->used || !l->device) continue;
        bool capture = strncmp(l->key, "source:", 7) == 0;
        if (!devset_has(set, capture, l->key, l->device_serial)) olink_release(l);
    }
}

static void links_fail(struct links_wait *w, const char *key, const char *code);

/* Second guard (contract, "Voiding happens before apply"): against the plan
 * on filter f, a capture must be a source that is not a virtual sink and a
 * playback an output that is not a virtual mic; other entries are dropped
 * (and reported when `w` is given). */
static void devset_check(struct devset *d, const struct efilter *f, struct links_wait *w) {
    for (int pass = 0; pass < 2; pass++) {
        bool capture = pass == 0;
        struct mxw_device *list = capture ? d->captures : d->playbacks;
        size_t *n = capture ? &d->n_captures : &d->n_playbacks;
        for (size_t i = 0; i < *n;) {
            const char *key = list[i].key;
            /* fail closed: a key that is virtual in the running or the
             * pending plan never gets a real-device link */
            bool ok = f && !any_vnode_with_key(key) &&
                      spec_index(capture ? f->in_specs : f->out_specs, capture ? f->n_in : f->n_out, key) >= 0;
            if (ok) { i++; continue; }
            if (w) links_fail(w, key, "error");
            memmove(&list[i], &list[i + 1], (*n - i - 1) * sizeof *list);
            (*n)--;
        }
    }
}

static void devset_from(struct devset *d, const struct mxw_plan *p) {
    memcpy(d->captures, p->captures, p->n_captures * sizeof *p->captures);
    d->n_captures = p->n_captures;
    memcpy(d->playbacks, p->playbacks, p->n_playbacks * sizeof *p->playbacks);
    d->n_playbacks = p->n_playbacks;
}

/* --------------------------------------------------------- op lifecycle -- */

static void pump_queue(void);
static void police_all(void);

static void finish_op(void) {
    if (W.cmd) {
        mxw_command_clear(W.cmd);
        free(W.cmd);
        W.cmd = NULL;
    }
    W.stage = IDLE;
    pump_queue();
}

static void start_sync(enum stage next) {
    W.wait_seq = pw_core_sync(W.core, PW_ID_CORE, 0);
    W.stage = next;
    W.stage_deadline = now_ms() + SYNC_WAIT_MS;
}

static struct efilter *apply_filter(void) { return W.new_filter ? W.new_filter : W.filter; }

/* Virtual endpoint links: sink monitor → filter input, filter output → mic
 * input. Returns false while a node or port is not in the registry yet. */
static bool virtual_links(struct efilter *f, bool create, bool *failed) {
    const struct mxw_plan *p = &W.cmd->plan;
    *failed = false;
    for (int pass = 0; pass < 2; pass++) {
        bool sink = pass == 0;
        size_t n = sink ? p->n_sinks : p->n_mics;
        for (size_t i = 0; i < n; i++) {
            const struct mxw_virtual *e = sink ? &p->sinks[i] : &p->mics[i];
            struct vnode *v = vnode_find(e->key);
            if (!v || v->id == SPA_ID_INVALID) return false;
            int si = sink ? spec_index(f->in_specs, f->n_in, e->key) : spec_index(f->out_specs, f->n_out, e->key);
            const struct mxw_port_spec *spec = sink ? &f->in_specs[si] : &f->out_specs[si];
            for (uint32_t c = 0; c < spec->channels; c++) {
                /* sink: its monitor output feeds the filter; mic: its input is fed */
                uint32_t vp = port_by_channel(v->id, sink, sink, spec->labels[c]);
                uint32_t fp = port_by_name(f->node_id, sink ? f->in_names[si][c] : f->out_names[si][c]);
                if (vp == SPA_ID_INVALID || fp == SPA_ID_INVALID) return false; /* WirePlumber still configuring */
                if (!create) continue;
                bool ok = sink ? ensure_link(f, e->key, W.cmd_seq, false, 0, v->id, vp, f->node_id, fp)
                               : ensure_link(f, e->key, W.cmd_seq, false, 0, f->node_id, fp, v->id, vp);
                if (!ok) { *failed = true; return true; }
            }
        }
    }
    return true;
}

static void rollback_apply(void) {
    for (size_t i = 0; i < MAX_OLINKS; i++)
        if (W.olinks[i].used && W.olinks[i].op_seq == W.cmd_seq) olink_release(&W.olinks[i]);
    for (size_t i = 0; i < MAX_OLINKS; i++) W.olinks[i].keep = W.olinks[i].used;
    for (size_t i = 0; i < MAX_VNODES; i++) {
        if (W.vnodes[i].used && W.vnodes[i].fresh) vnode_release(&W.vnodes[i]);
        else if (W.vnodes[i].used) W.vnodes[i].keep = true;
    }
    if (W.new_filter) {
        filter_free(W.new_filter); /* frees new_graph too */
        W.new_filter = NULL;
    } else if (W.new_graph && !W.new_graph_published) {
        graph_free(W.new_graph); /* never reached the audio thread */
    } else if (W.new_graph) {
        /* Take the graph back unless the data thread already adopted it. */
        struct graph *g = atomic_exchange(&W.filter->pending, NULL);
        if (g) graph_free(g);
        /* else the data thread adopted it this instant: the new host keeps
         * running (the runtime restarts the worker after apply-timeout) and
         * the old one, already retired, is no longer used */
        else graph_free(atomic_exchange(&W.filter->retired, NULL));
    }
    W.new_graph = NULL;
}

static void fail_apply(const char *code, const char *message) {
    reply_error(true, W.cmd->id, code, message);
    rollback_apply();
    finish_op();
}

static void apply_commit(void) {
    /* Everything new is live; remove what the plan no longer has. */
    for (size_t i = 0; i < MAX_OLINKS; i++)
        if (W.olinks[i].used && !W.olinks[i].keep && W.olinks[i].filter == apply_filter()) olink_release(&W.olinks[i]);
    if (W.new_filter) {
        if (W.filter) W.xrun_base += atomic_load(&W.filter->xruns);
        filter_free(W.filter); /* the old filter's links die with it */
        W.filter = W.new_filter;
        W.new_filter = NULL;
        atomic_store(&W.filter->outputs_held, 0);
    } else {
        graph_free(atomic_exchange(&W.filter->retired, NULL));
    }
    W.new_graph = NULL;
    for (size_t i = 0; i < MAX_VNODES; i++) {
        struct vnode *v = &W.vnodes[i];
        if (!v->used) continue;
        if (!v->keep) vnode_release(v);
        else v->fresh = false;
    }
    devset_check(&W.links_set, W.filter, NULL);
    prune_device_links(&W.links_set);
    police_all();
    start_sync(APPLY_WAIT_SYNC);
}

static void apply_done(void) {
    const struct mxw_plan *p = &W.cmd->plan;
    /* a foreign-link latch survives a rebuild, and so does its error */
    for (size_t i = 0; i < p->n_sinks + p->n_mics; i++) {
        const char *key = i < p->n_sinks ? p->sinks[i].key : p->mics[i - p->n_sinks].key;
        if (guard_latched(key)) endpoint_reason(key, "error", "foreign-link");
        else event_endpoint(key, "ready");
    }
    const struct devset *d = &W.links_set;
    static char states[2 * MXW_MAX_ENDPOINTS][24];
    device_links(W.filter, d, false, W.cmd_seq, states);
    for (size_t i = 0; i < MAX_OLINKS; i++) {
        const struct olink *l = &W.olinks[i];
        if (!l->used || !l->device || !(l->failed || l->gone)) continue;
        for (size_t k = 0; k < d->n_captures + d->n_playbacks; k++) {
            const char *key = k < d->n_captures ? d->captures[k].key : d->playbacks[k - d->n_captures].key;
            if (strcmp(key, l->key) == 0) snprintf(states[k], 24, "%s", l->failed ? "error" : "missing");
        }
    }
    for (size_t i = 0; i < d->n_captures; i++) event_endpoint(d->captures[i].key, states[i]);
    for (size_t i = 0; i < d->n_playbacks; i++) event_endpoint(d->playbacks[i].key, states[d->n_captures + i]);
    struct mxb b;
    mxb_init(&b);
    mxb_str(&b, "{\"reply\":");
    mxb_u64(&b, W.cmd->id);
    mxb_str(&b, ",\"ok\":true,\"revision\":");
    mxb_u64(&b, W.cmd->revision);
    /* engine frame of the first block with the change: a new host starts at 0 */
    mxb_str(&b, ",\"frame\":0}");
    emit(&b);
    finish_op();
}

static struct graph *graph_new(mx_host *h, const struct mxw_plan *p, const struct mxw_port_spec *in, size_t n_in,
                               const struct mxw_port_spec *out, size_t n_out) {
    struct graph *g = calloc(1, sizeof *g);
    if (!g) return NULL;
    g->generation = p->host_generation;
    g->revision = p->host_revision;
    g->clock_id = p->host_clock_id;
    g->max_frames = (uint32_t)p->host_max_frames;
    /* A cycle may exceed the engine cap (quantum-limit above maxFrames); it
     * then runs as several engine blocks, at most MAX_BLOCKS. */
    uint64_t cycle = W.quantum_limit > g->max_frames ? W.quantum_limit : g->max_frames;
    if (cycle > (uint64_t)g->max_frames * MAX_BLOCKS) cycle = (uint64_t)g->max_frames * MAX_BLOCKS;
    g->cycle_frames = (uint32_t)cycle;
    g->n_sources = n_in;
    g->n_outputs = n_out;
    for (size_t s = 0; s < n_in; s++) {
        g->src_channels[s] = in[s].channels;
        g->scratch[s] = calloc((size_t)g->cycle_frames * in[s].channels, sizeof(float));
        if (!g->scratch[s]) { graph_free(g); return NULL; }
        g->inputs[s] = (mx_input){ .encoding = MX_F32LE, .sample_rate_hz = W.rate, .channels = in[s].channels };
    }
    for (size_t o = 0; o < n_out; o++) g->out_channels[o] = out[o].channels;
    g->host = h; /* last: from here graph_free destroys it */
    return g;
}

static int read_specs(mx_host *h, bool source, struct mxw_port_spec *specs, size_t *n, char *msg, size_t cap) {
    size_t count = source ? mx_host_source_count(h) : mx_host_output_count(h);
    if (count > MXW_MAX_PORT_SPECS) {
        snprintf(msg, cap, "engine has more than %d %s", MXW_MAX_PORT_SPECS, source ? "sources" : "outputs");
        return -1;
    }
    for (size_t i = 0; i < count; i++) {
        size_t needed = 0;
        int rc = source ? mx_host_source_info(h, i, NULL, 0, &needed) : mx_host_output_info(h, i, NULL, 0, &needed);
        if (rc != MX_BUFFER && rc != MX_OK) { snprintf(msg, cap, "engine info failed (%d)", rc); return -1; }
        char *json = malloc(needed ? needed : 1);
        if (!json) { snprintf(msg, cap, "out of memory"); return -1; }
        rc = source ? mx_host_source_info(h, i, (uint8_t *)json, needed, &needed)
                    : mx_host_output_info(h, i, (uint8_t *)json, needed, &needed);
        int prc = rc == MX_OK ? mxw_parse_port_info(json, needed, source, W.rate, &specs[i], msg, cap) : -1;
        free(json);
        if (prc < 0) return -1;
    }
    *n = count;
    return 0;
}

static void start_apply(void) {
    struct mxw_plan *p = &W.cmd->plan;
    char msg[512] = "";
    if (W.clock_id && p->host_clock_id != W.clock_id) {
        reply_error(true, W.cmd->id, "plan-invalid", "plan.host clockId differs from this worker's clock");
        finish_op();
        return;
    }
    mx_host *h = NULL;
    int rc = mx_host_create((const uint8_t *)p->host_json, p->host_len, &h, msg, sizeof msg);
    if (rc != MX_OK) {
        reply_error(true, W.cmd->id, "host-rejected", msg[0] ? msg : "mx_host_create failed");
        finish_op();
        return;
    }
    static struct mxw_port_spec in[MXW_MAX_PORT_SPECS], out[MXW_MAX_PORT_SPECS];
    size_t n_in = 0, n_out = 0;
    const char *bad = NULL;
    if (read_specs(h, true, in, &n_in, msg, sizeof msg) < 0 || read_specs(h, false, out, &n_out, msg, sizeof msg) < 0 ||
        (bad = mxw_check_plan(p, in, n_in, out, n_out)) != NULL) {
        mx_host_destroy(h);
        reply_error(true, W.cmd->id, "plan-invalid", bad ? bad : msg);
        finish_op();
        return;
    }
    W.clock_id = p->host_clock_id;
    struct graph *g = graph_new(h, p, in, n_in, out, n_out);
    if (!g) {
        mx_host_destroy(h);
        reply_error(true, W.cmd->id, "apply-failed", "out of memory");
        finish_op();
        return;
    }
    W.new_graph = g;
    W.new_graph_published = false;
    bool rebuild = !W.filter || !mxw_same_ports(W.filter->in_specs, W.filter->n_in, in, n_in) ||
                   !mxw_same_ports(W.filter->out_specs, W.filter->n_out, out, n_out);
    if (rebuild) {
        W.new_filter = filter_new(in, n_in, out, n_out, g, W.filter != NULL);
        if (!W.new_filter) {
            graph_free(g);
            W.new_graph = NULL;
            reply_error(true, W.cmd->id, "apply-failed", "could not create filter");
            finish_op();
            return;
        }
    }
    /* Virtual nodes with unchanged key, name and layout survive. */
    for (size_t i = 0; i < MAX_VNODES; i++) W.vnodes[i].keep = false;
    for (size_t i = 0; i < MAX_OLINKS; i++) W.olinks[i].keep = false;
    for (int pass = 0; pass < 2; pass++) {
        bool sink = pass == 0;
        size_t n = sink ? p->n_sinks : p->n_mics;
        for (size_t i = 0; i < n; i++) {
            const struct mxw_virtual *e = sink ? &p->sinks[i] : &p->mics[i];
            const struct mxw_port_spec *spec = sink ? &in[spec_index(in, n_in, e->key)] : &out[spec_index(out, n_out, e->key)];
            char name[MXW_TEXT_MAX];
            snprintf(name, sizeof name, "mixyard.%s.%s.%s", W.instance, sink ? "sink" : "mic", e->name);
            struct vnode *v = vnode_find(e->key);
            /* survives only with the same key, node name, description and
             * layout; anything else is a different node (retargeted mic) */
            if (v && !v->gone && !v->failed && v->sink == sink && strcmp(v->name, name) == 0 &&
                strcmp(v->description, e->description) == 0 && mxw_same_ports(&v->spec, 1, spec, 1)) {
                v->keep = true;
                continue;
            }
            /* the replaced node stays until commit (keep=false releases it
             * there; a rollback keeps it) */
            v = vnode_create(e, sink, spec);
            if (!v) { fail_apply("apply-failed", "could not create virtual node"); return; }
            v->keep = true;
            v->fresh = true;
        }
    }
    W.stage = APPLY_WAIT_PORTS;
}

static void step_apply_ports(void) {
    for (size_t i = 0; i < MAX_VNODES; i++) {
        if (W.vnodes[i].used && W.vnodes[i].keep && W.vnodes[i].failed) {
            fail_apply("apply-failed", "virtual node creation failed");
            return;
        }
    }
    struct efilter *f = apply_filter();
    bool failed = false;
    if (W.new_filter && W.new_filter->failed) { fail_apply("apply-failed", "the new filter failed"); return; }
    if (!filter_ports_known(f) || !virtual_links(f, false, &failed)) {
        if (now_ms() > W.op_deadline) {
            fprintf(stderr, "apply wait: filter node %u ports %s;", f ? f->node_id : SPA_ID_INVALID,
                    filter_ports_known(f) ? "known" : "missing");
            for (size_t i = 0; i < MAX_VNODES; i++)
                if (W.vnodes[i].used && W.vnodes[i].keep)
                    fprintf(stderr, " %s id %u ports %zu;", W.vnodes[i].name, W.vnodes[i].id,
                            W.vnodes[i].id == SPA_ID_INVALID ? 0 : port_count(W.vnodes[i].id, W.vnodes[i].sink, W.vnodes[i].sink));
            fprintf(stderr, " registry: %zu nodes %zu ports\n", W.n_nodes, W.n_ports);
            fail_apply("apply-timeout", "nodes or ports did not appear");
        }
        return;
    }
    virtual_links(f, true, &failed);
    if (failed) { fail_apply("apply-failed", "could not create links"); return; }
    static char states[2 * MXW_MAX_ENDPOINTS][24];
    /* the current links set persists across applies and moves to a new
     * filter, minus entries the new plan does not allow; the set itself is
     * only pruned at commit, so a failed apply keeps it */
    static struct devset allowed;
    allowed = W.links_set;
    devset_check(&allowed, f, NULL);
    device_links(f, &allowed, true, W.cmd_seq, states);
    if (!W.new_filter) {
        atomic_store(&W.filter->pending, W.new_graph);
        W.new_graph_published = true;
    }
    W.stage = APPLY_WAIT_CYCLE;
}

static void step_apply_cycle(void) {
    bool links_ready = true;
    if (W.new_filter && W.new_filter->failed) { fail_apply("apply-failed", "the new filter failed"); return; }
    for (size_t i = 0; i < MAX_OLINKS; i++) {
        struct olink *l = &W.olinks[i];
        if (!l->used || l->op_seq != W.cmd_seq) continue;
        /* a real device's link failing is that key's problem (reported in
         * its endpoint event), not the apply's */
        if (!l->device && (l->failed || l->gone)) { fail_apply("apply-failed", "link creation failed"); return; }
        if (l->id == SPA_ID_INVALID && !l->gone && !l->failed) links_ready = false;
    }
    if (links_ready && atomic_load(&W.new_graph->cycles) > 0) {
        apply_commit();
        return;
    }
    if (now_ms() > W.op_deadline) fail_apply("apply-timeout", "no audio cycle processed the change within 2 s");
}

/* ------------------------------------------------------------------ links -- */

/* Runs immediately, ahead of queued ops (contract): replaces the real-device
 * link set on every filter, then replies after a core round trip confirmed
 * the removals. */
static void links_fail(struct links_wait *w, const char *key, const char *code) {
    for (size_t k = 0; k < w->n_failed; k++)
        if (strcmp(w->failed[k].key, key) == 0) return;
    if (w->n_failed == 2 * MXW_MAX_ENDPOINTS) return;
    snprintf(w->failed[w->n_failed].key, MXW_KEY_MAX, "%s", key);
    snprintf(w->failed[w->n_failed].code, 24, "%s", code);
    w->n_failed++;
}

static void run_links(const struct mxw_command *c, uint64_t seq) {
    if (W.n_links_waits == MAX_LINKS_WAITS) {
        reply_error(true, c->id, "busy", "too many links ops in flight");
        return;
    }
    struct links_wait *w = &W.links_waits[W.n_links_waits++];
    memset(w, 0, sizeof *w);
    w->id = c->id;
    w->op_seq = seq;
    devset_from(&W.links_set, &c->plan);
    devset_check(&W.links_set, W.filter, w);
    prune_device_links(&W.links_set);
    static char states[2 * MXW_MAX_ENDPOINTS][24];
    for (size_t i = 0; i < 2 * MXW_MAX_ENDPOINTS; i++) snprintf(states[i], 24, "ready");
    struct efilter *filters[2] = { W.filter, W.new_filter };
    for (int i = 0; i < 2; i++) {
        struct efilter *f = filters[i];
        /* a new filter whose ports are not known yet links the set in its apply */
        if (f && filter_ports_known(f)) device_links(f, &W.links_set, true, seq, states);
    }
    police_all();
    const struct devset *d = &W.links_set;
    for (size_t i = 0; i < d->n_captures + d->n_playbacks; i++) {
        const char *key = i < d->n_captures ? d->captures[i].key : d->playbacks[i - d->n_captures].key;
        if (strcmp(states[i], "ready") != 0) links_fail(w, key, states[i]);
    }
    w->seq = pw_core_sync(W.core, PW_ID_CORE, 0);
}

/* After the server confirmed the op: links it could not create are failures
 * too; the rest of the set applies. */
static void links_done(struct links_wait *w) {
    for (size_t i = 0; i < MAX_OLINKS; i++) {
        struct olink *l = &W.olinks[i];
        if (!l->used || l->op_seq != w->op_seq || !(l->failed || l->gone)) continue;
        /* gone: the device left between linking and the server's confirmation */
        links_fail(w, l->key, l->gone && !l->failed ? "missing" : "error");
    }
    struct mxb b;
    mxb_init(&b);
    mxb_str(&b, "{\"reply\":");
    mxb_u64(&b, w->id);
    mxb_str(&b, ",\"ok\":true,\"failed\":[");
    for (size_t k = 0; k < w->n_failed; k++) {
        if (k) mxb_str(&b, ",");
        mxb_str(&b, "{\"key\":");
        mxb_json_string(&b, w->failed[k].key, strlen(w->failed[k].key));
        mxb_str(&b, ",\"code\":");
        mxb_json_string(&b, w->failed[k].code, strlen(w->failed[k].code));
        mxb_str(&b, "}");
    }
    mxb_str(&b, "]}");
    emit(&b);
}

/* ---------------------------------------------------------------- control -- */

/* Live gain/mute (W2): the engine validates the batch all-or-nothing on the
 * control thread; the reply waits until the audio thread used it. */
static void start_control(void) {
    struct graph *g = W.filter ? atomic_load(&W.filter->current) : NULL;
    if (!g) {
        reply_error(true, W.cmd->id, "not-applied", "no engine host is running");
        finish_op();
        return;
    }
    char err[256] = "";
    uint64_t seq = 0;
    const struct mxw_control *c = &W.cmd->control;
    int rc = mx_host_control_v1(g->host, (const uint8_t *)c->payload, c->payload_len, &seq, err, sizeof err);
    if (rc != MX_OK) {
        const char *code = rc == MX_POLICY ? "control-policy" : rc == MX_INACTIVE ? "engine-inactive" : "control-invalid";
        reply_error(true, W.cmd->id, code, err[0] ? err : "mx_host_control_v1 failed");
        finish_op();
        return;
    }
    W.control_graph = g;
    W.control_seq = seq;
    W.stage = CONTROL_WAIT;
}

static void step_control(void) {
    uint64_t applied = 0, first_frame = 0;
    if (mx_host_control_applied_v1(W.control_graph->host, &applied, &first_frame) == MX_OK &&
        applied >= W.control_seq) {
        struct mxb b;
        mxb_init(&b);
        mxb_str(&b, "{\"reply\":");
        mxb_u64(&b, W.cmd->id);
        mxb_str(&b, ",\"ok\":true,\"revision\":");
        mxb_u64(&b, W.cmd->revision);
        mxb_str(&b, ",\"frame\":");
        mxb_u64(&b, first_frame);
        mxb_str(&b, "}");
        emit(&b);
        finish_op();
    } else if (now_ms() > W.op_deadline) {
        /* The runtime kills and restarts the worker on any timeout (contract). */
        reply_error(true, W.cmd->id, "apply-timeout", "no audio cycle used the control change within 2 s");
        finish_op();
    }
}

/* ----------------------------------------------------------------- levels -- */

static void levels_reply(bool published) {
    struct mxb b;
    mxb_init(&b);
    mxb_str(&b, "{\"reply\":");
    mxb_u64(&b, W.cmd->id);
    mxb_str(&b, ",\"ok\":true,\"levels\":[");
    struct efilter *f = W.filter;
    struct graph *g = f ? atomic_load(&f->current) : NULL;
    for (size_t o = 0; g && o < g->n_outputs; o++) {
        double samples = published ? (double)g->pub_frames * g->out_channels[o] : 0;
        if (o) mxb_str(&b, ",");
        mxb_str(&b, "{\"key\":");
        mxb_json_string(&b, f->out_specs[o].key, strlen(f->out_specs[o].key));
        mxb_str(&b, ",\"peak\":");
        mxb_double(&b, published ? g->pub_peak[o] : 0.0);
        mxb_str(&b, ",\"rms\":");
        mxb_double(&b, samples > 0 ? sqrt(g->pub_sumsq[o] / samples) : 0.0);
        mxb_str(&b, "}");
    }
    mxb_str(&b, "]}");
    emit(&b);
    finish_op();
}

static void start_levels(void) {
    if (!W.filter || !atomic_load(&W.filter->current)) {
        levels_reply(false);
        return;
    }
    atomic_fetch_add(&W.filter->levels_req, 1);
    W.stage = LEVELS_WAIT;
    W.stage_deadline = now_ms() + 200;
}

static void step_levels(void) {
    struct efilter *f = W.filter;
    if (atomic_load_explicit(&f->levels_done, memory_order_acquire) == atomic_load(&f->levels_req))
        levels_reply(true);
    else if (now_ms() > W.stage_deadline)
        levels_reply(false); /* the graph is not processing: nothing was heard */
}

/* ------------------------------------------------------------------- stop -- */

static void release_all(void) {
    for (size_t i = 0; i < MAX_OLINKS; i++)
        if (W.olinks[i].used) olink_release(&W.olinks[i]);
    for (size_t i = 0; i < MAX_VNODES; i++)
        if (W.vnodes[i].used) vnode_release(&W.vnodes[i]);
    if (W.new_filter) { filter_free(W.new_filter); W.new_filter = NULL; }
    if (W.filter) { filter_free(W.filter); W.filter = NULL; }
    W.new_graph = NULL;
}

static void start_stop(void) {
    release_all();
    start_sync(STOP_WAIT_SYNC);
}

static void stop_done(void) {
    if (W.cmd) reply_ok(W.cmd->id);
    cleanup_and_exit(0);
}

/* ---------------------------------------------------------------- input -- */

static void run_command(struct mxw_command *cmd, uint64_t seq) {
    W.cmd = cmd;
    W.cmd_seq = seq;
    W.op_deadline = now_ms() + CYCLE_WAIT_MS;
    switch (cmd->op) {
    case MXW_OP_APPLY: start_apply(); break;
    case MXW_OP_CONTROL: start_control(); break;
    case MXW_OP_LEVELS: start_levels(); break;
    case MXW_OP_STOP: start_stop(); break;
    case MXW_OP_LINKS: finish_op(); break; /* handled on receipt */
    }
}

/* Starts queued ops while nothing is pending; stdin EOF then means stop. */
static void pump_queue(void) {
    while (W.stage == IDLE && W.ready) {
        if (W.n_queue == 0) {
            if (W.eof) {
                W.cmd = NULL;
                start_stop();
            }
            return;
        }
        struct queued q = W.queue[0];
        memmove(W.queue, W.queue + 1, (W.n_queue - 1) * sizeof *W.queue);
        W.n_queue--;
        struct mxw_command *cmd = calloc(1, sizeof *cmd);
        if (!cmd) fatal("out-of-memory", "command allocation failed");
        bool has_id;
        char msg[256];
        const char *code = mxw_parse_command(q.line, q.len, cmd, &has_id, msg, sizeof msg);
        free(q.line);
        if (code) { /* parsed fine on receipt, so this is not expected */
            reply_error(has_id, cmd->id, code, msg);
            mxw_command_clear(cmd);
            free(cmd);
            continue;
        }
        run_command(cmd, q.seq);
    }
}

/* Every line is checked on receipt: malformed lines are answered at once,
 * links ops run at once, everything else waits its turn. */
static void receive_line(const char *line, size_t len) {
    uint64_t seq = ++W.rx_seq;
    bool has_id;
    char msg[256];
    const char *code = mxw_parse_command(line, len, W.scratch_cmd, &has_id, msg, sizeof msg);
    if (code) {
        reply_error(has_id, W.scratch_cmd->id, code, msg);
    } else if (W.scratch_cmd->op == MXW_OP_LINKS) {
        run_links(W.scratch_cmd, seq);
    } else if (W.n_queue == MAX_QUEUE) {
        reply_error(true, W.scratch_cmd->id, "busy", "too many queued ops");
    } else {
        char *copy = malloc(len);
        if (!copy) fatal("out-of-memory", "queue allocation failed");
        memcpy(copy, line, len);
        W.queue[W.n_queue++] = (struct queued){ copy, len, seq };
    }
    mxw_command_clear(W.scratch_cmd);
}

static void on_stdin(void *data, int fd, uint32_t mask) {
    (void)data; (void)mask;
    for (;;) {
        if (W.inlen == MXW_LINE_MAX + 1) {
            /* Oversized line: answer once and drop it up to its newline. */
            if (!W.discarding) reply_error(false, 0, "malformed-request", "line exceeds 2 MiB");
            W.discarding = true;
            W.inlen = 0;
        }
        ssize_t n = read(fd, W.inbuf + W.inlen, MXW_LINE_MAX + 1 - W.inlen);
        if (n < 0 && errno == EINTR) continue;
        if (n < 0 && errno == EAGAIN) break;
        if (n <= 0) {
            /* stdin closed: the runtime is gone, so nobody reads replies to
             * queued ops; drop them and stop */
            W.eof = true;
            for (size_t i = 0; i < W.n_queue; i++) free(W.queue[i].line);
            W.n_queue = 0;
            pw_loop_update_io(W.loop, W.stdin_src, 0);
            break;
        }
        size_t start = W.inlen;
        W.inlen += (size_t)n;
        char *nl;
        while ((nl = memchr(W.inbuf + start, '\n', W.inlen - start)) != NULL) {
            size_t len = (size_t)(nl - W.inbuf);
            if (W.discarding) {
                W.discarding = false;
            } else {
                size_t l = len && W.inbuf[len - 1] == '\r' ? len - 1 : len;
                if (l) receive_line(W.inbuf, l);
            }
            memmove(W.inbuf, nl + 1, W.inlen - len - 1);
            W.inlen -= len + 1;
            start = 0;
        }
    }
    pump_queue();
}

/* ------------------------------------------------------------ monitoring -- */

static void check_owned_objects(void) {
    if (W.stage != IDLE) return;
    for (size_t i = 0; i < MAX_VNODES; i++) {
        struct vnode *v = &W.vnodes[i];
        if (v->used && v->gone && !v->reported) {
            v->reported = true; /* removed by someone else; the next apply replaces it */
            event_endpoint(v->key, "error");
        }
    }
    /* A bound device that left the graph: its links went with its ports. */
    for (size_t i = 0; i < MAX_OLINKS; i++) {
        struct olink *l = &W.olinks[i];
        if (!l->used || !l->gone) continue;
        char key[MXW_KEY_MAX];
        bool device = l->device;
        snprintf(key, sizeof key, "%s", l->key);
        for (size_t j = 0; j < MAX_OLINKS; j++)
            if (W.olinks[j].used && W.olinks[j].gone && strcmp(W.olinks[j].key, key) == 0) olink_release(&W.olinks[j]);
        event_endpoint(key, device ? "missing" : "error");
    }
}

struct hit { const char *key; enum group group; };

/* Port groups a policed foreign link touches: at most one where it ends at a
 * Mixyard input (filter input, virtual mic input, virtual sink input) and
 * one where it starts at a Mixyard output (filter output, virtual mic
 * output). Counted at both (contract). */
static size_t foreign_groups(const struct glink *l, struct hit hits[2]) {
    struct gnode *out = node_by_id(l->out_node), *in = node_by_id(l->in_node);
    struct efilter *filters[2] = { W.filter, W.new_filter };
    struct hit in_hit = { NULL, G_FILTER_IN }, out_hit = { NULL, G_FILTER_OUT };
    for (int i = 0; i < 2; i++) {
        struct efilter *f = filters[i];
        if (!f || f->node_id == SPA_ID_INVALID) continue;
        for (size_t s = 0; !in_hit.key && f->node_id == l->in_node && s < f->n_in; s++)
            for (uint32_t c = 0; c < f->in_specs[s].channels; c++)
                if (port_by_name(f->node_id, f->in_names[s][c]) == l->in_port) in_hit.key = f->in_specs[s].key;
        for (size_t o = 0; !out_hit.key && f->node_id == l->out_node && o < f->n_out; o++)
            for (uint32_t c = 0; c < f->out_specs[o].channels; c++)
                if (port_by_name(f->node_id, f->out_names[o][c]) == l->out_port) out_hit.key = f->out_specs[o].key;
    }
    struct vnode *v = in ? vnode_by_name(in->name) : NULL;
    if (!in_hit.key && v) in_hit = (struct hit){ v->key, v->sink ? G_SINK_IN : G_MIC_IN };
    v = out ? vnode_by_name(out->name) : NULL;
    if (!out_hit.key && v && !v->sink) out_hit = (struct hit){ v->key, G_MIC_OUT };
    size_t n = 0;
    if (in_hit.key) hits[n++] = in_hit;
    if (out_hit.key) hits[n++] = out_hit;
    return n;
}

static unsigned guard_window(const struct guard *g, uint64_t now) {
    unsigned n = 0;
    for (unsigned i = 0; i < GUARD_HISTORY && i < g->n; i++)
        if (now - g->removals[i] <= GUARD_WINDOW_MS) n++;
    return n;
}

static void endpoint_reason(const char *key, const char *state, const char *reason) {
    struct mxb b;
    mxb_init(&b);
    mxb_str(&b, "{\"event\":\"endpoint\",\"key\":");
    mxb_json_string(&b, key, strlen(key));
    mxb_str(&b, ",\"state\":");
    mxb_json_string(&b, state, strlen(state));
    mxb_str(&b, ",\"reason\":");
    mxb_json_string(&b, reason, strlen(reason));
    mxb_str(&b, "}");
    emit(&b);
}

static struct guard *guard_removal(const char *key, enum group group) {
    uint64_t now = now_ms();
    struct guard *g = NULL;
    for (size_t i = 0; i < W.n_guards && !g; i++)
        if (W.guards[i].group == group && strcmp(W.guards[i].key, key) == 0) g = &W.guards[i];
    if (!g) {
        if (W.n_guards == sizeof W.guards / sizeof W.guards[0]) return NULL;
        g = &W.guards[W.n_guards++];
        memset(g, 0, sizeof *g);
        snprintf(g->key, sizeof g->key, "%s", key);
        g->group = group;
    }
    g->removals[g->n++ % GUARD_HISTORY] = now;
    g->last_seen = now;
    if (!g->latched && guard_window(g, now) >= 3) {
        g->latched = true;
        guards_to_filter(W.filter);
        guards_to_filter(W.new_filter);
        endpoint_reason(key, "error", "foreign-link");
    }
    return g;
}

static void check_guards(void) {
    uint64_t now = now_ms();
    for (size_t i = 0; i < W.n_guards; i++) {
        struct guard *g = &W.guards[i];
        if (!g->latched || now - g->last_seen < GUARD_QUIET_MS) continue;
        g->latched = false;
        guards_to_filter(W.filter);
        guards_to_filter(W.new_filter);
        event_endpoint(g->key, "ready");
    }
}

static void check_suspects(void) {
    size_t i = 0;
    while (i < W.n_suspects) {
        struct suspect *s = &W.suspects[i];
        if (W.last_done_seq < s->seq) { i++; continue; }
        struct glink *l = glink_by_id(s->link_id);
        if (l && !owns_link(l->id) && policed_link(l)) {
            struct gnode *on = node_by_id(l->out_node), *in = node_by_id(l->in_node);
            fprintf(stderr, "foreign link %llu: %s -> %s destroyed\n", (unsigned long long)l->serial,
                    on ? on->name : "?", in ? in->name : "?");
            struct hit hits[2];
            size_t n = foreign_groups(l, hits);
            for (size_t h = 0; h < n; h++) {
                struct guard *g = guard_removal(hits[h].key, hits[h].group);
                /* one event per key; a link between two groups of one key
                 * reports once, at its input */
                if (h == 1 && strcmp(hits[0].key, hits[1].key) == 0) continue;
                bool input = hits[h].group != G_FILTER_OUT && hits[h].group != G_MIC_OUT;
                struct mxb b;
                mxb_init(&b);
                mxb_str(&b, "{\"event\":\"foreign-link\",\"key\":");
                mxb_json_string(&b, hits[h].key, strlen(hits[h].key));
                mxb_str(&b, ",\"side\":");
                mxb_str(&b, input ? "\"input\"" : "\"output\"");
                mxb_str(&b, ",\"removals\":");
                mxb_u64(&b, g ? guard_window(g, now_ms()) : 1);
                mxb_str(&b, ",\"silenced\":");
                mxb_str(&b, g && g->latched && g->group != G_MIC_IN ? "true" : "false");
                mxb_str(&b, "}");
                emit(&b);
            }
            pw_registry_destroy(W.registry, l->id);
        }
        W.suspects[i] = W.suspects[--W.n_suspects];
    }
}

/* Allowed-set rule: after every change, every link touching Mixyard objects
 * that the worker does not own is checked again. */
static void police_all(void) {
    int seq = pw_core_sync(W.core, PW_ID_CORE, 0);
    for (size_t i = 0; i < W.n_links && W.n_suspects < MAX_SUSPECTS; i++) {
        if (!policed_link(&W.links[i]) || owns_link(W.links[i].id)) continue;
        bool queued = false;
        for (size_t k = 0; k < W.n_suspects; k++)
            if (W.suspects[k].link_id == W.links[i].id) queued = true;
        if (queued) continue;
        W.suspects[W.n_suspects].link_id = W.links[i].id;
        W.suspects[W.n_suspects].seq = seq;
        W.n_suspects++;
    }
}

static void check_filter_health(void) {
    struct efilter *f = W.filter;
    if ((f && atomic_load(&f->layout_bad)) || (W.new_filter && atomic_load(&W.new_filter->layout_bad)))
        fatal("buggy-libpipewire", "libpipewire has the #4884 mapping bug and a port got >=3 or overlapping buffers");
    if (!f) return;
    struct graph *g = atomic_load(&f->current);
    if (g && atomic_load(&g->failed)) {
        char m[64];
        snprintf(m, sizeof m, "engine process failed (%d)", atomic_load(&g->failed));
        fatal("engine-failed", m);
    }
    uint64_t skips = atomic_load_explicit(&f->skipped_inputs, memory_order_relaxed);
    if (skips != W.logged_skips) {
        fprintf(stderr, "input backlog: %llu older input buffer(s) skipped so far\n", (unsigned long long)skips);
        W.logged_skips = skips;
    }
    uint64_t x = W.xrun_base + atomic_load_explicit(&f->xruns, memory_order_relaxed);
    uint64_t now = now_ms();
    if (x != W.reported_xruns && now - W.last_xrun_report >= 1000) {
        struct mxb b;
        mxb_init(&b);
        mxb_str(&b, "{\"event\":\"xruns\",\"count\":");
        mxb_u64(&b, x);
        mxb_str(&b, "}");
        emit(&b);
        W.reported_xruns = x;
        W.last_xrun_report = now;
    }
    uint32_t rate = atomic_load_explicit(&f->rate, memory_order_relaxed);
    if (rate && rate != W.rate && rate != W.reported_rate) {
        struct mxb b;
        mxb_init(&b);
        mxb_str(&b, "{\"event\":\"rate\",\"rate\":");
        mxb_u64(&b, rate);
        mxb_str(&b, "}");
        emit(&b);
        W.reported_rate = rate;
        W.rate = rate; /* later applies must match the running graph rate */
    }
}

static void on_tick(void *data, uint64_t expirations) {
    (void)data; (void)expirations;
    if (!W.ready) return;
    check_filter_health();
    check_suspects();
    check_guards();
    switch (W.stage) {
    case APPLY_WAIT_PORTS: step_apply_ports(); break;
    case APPLY_WAIT_CYCLE: step_apply_cycle(); break;
    case LEVELS_WAIT: step_levels(); break;
    case CONTROL_WAIT: step_control(); break;
    case APPLY_WAIT_SYNC:
        if (now_ms() > W.op_deadline) {
            /* committed: the new state stays (never roll back after commit);
             * the runtime kills and restarts the worker on any timeout */
            reply_error(true, W.cmd->id, "apply-timeout", "PipeWire did not confirm the changes within 2 s");
            finish_op();
        }
        break;
    case STOP_WAIT_SYNC:
        if (now_ms() > W.stage_deadline) stop_done(); /* our objects die with the connection anyway */
        break;
    case IDLE: check_owned_objects(); break;
    }
}

/* ----------------------------------------------------------- core events -- */

/* What the probe proves and does not: see README.md, "Startup probe". */
static bool startup_probe(char *msg, size_t cap) {
    uint32_t lib[3], floor_v[3] = { 1, 0, 5 }, fixed[3] = { 1, 4, 8 };
    const char *v = pw_get_library_version();
    if (mxw_parse_version(v, lib) < 0) {
        snprintf(msg, cap, "unparsable libpipewire version %s", v);
        return false;
    }
    if (mxw_version_cmp(lib, floor_v) < 0) {
        snprintf(msg, cap, "libpipewire %s is below the qualified floor 1.0.5", v);
        return false;
    }
    if (mxw_version_cmp(lib, fixed) >= 0) return true;
    /* Before 1.4.8: run upstream's #4884 regression check against this
     * library. If it shows the bug, the per-port buffer guard stays armed. */
    long page = sysconf(_SC_PAGESIZE);
    struct pw_mempool *pool = pw_mempool_new(NULL);
    struct pw_memblock *blk = pool ? pw_mempool_alloc(pool, PW_MEMBLOCK_FLAG_READWRITE, SPA_DATA_MemFd, 2 * page) : NULL;
    struct pw_memmap *m1 = blk ? pw_mempool_map_id(pool, blk->id, PW_MEMMAP_FLAG_READWRITE, page / 2, page, NULL) : NULL;
    struct pw_memmap *m2 = blk ? pw_mempool_map_id(pool, blk->id, PW_MEMMAP_FLAG_READWRITE, 3 * page / 2, page / 2, NULL)
                               : NULL;
    bool ok = m1 && m2;
    if (ok) W.lib_mapping_bug = (char *)m2->ptr - (char *)m1->ptr != page;
    if (pool) pw_mempool_destroy(pool);
    if (!ok) {
        snprintf(msg, cap, "mapping self-test could not run");
        return false;
    }
    fprintf(stderr, "probe: libpipewire %s mapping self-test %s\n", v, W.lib_mapping_bug ? "BUGGY (guard armed)" : "ok");
    return true;
}

static void on_core_info(void *data, const struct pw_core_info *info) {
    (void)data;
    if (info->version) snprintf(W.server_version, sizeof W.server_version, "%s", info->version);
    uint64_t v;
    if (parse_u64(dict_get(info->props, "default.clock.rate"), &v)) W.rate = (uint32_t)v;
    if (parse_u64(dict_get(info->props, "default.clock.quantum"), &v)) W.quantum = (uint32_t)v;
    if (parse_u64(dict_get(info->props, "default.clock.quantum-limit"), &v)) W.quantum_limit = (uint32_t)v;
}

static void on_core_done(void *data, uint32_t id, int seq) {
    (void)data;
    if (id != PW_ID_CORE) return;
    W.last_done_seq = seq;
    if (!W.ready && seq == W.startup_seq) {
        char msg[256];
        if (!startup_probe(msg, sizeof msg)) fatal("buggy-libpipewire", msg);
        if (W.rate != 44100 && W.rate != 48000) {
            snprintf(msg, sizeof msg, "graph rate %u Hz; 0.1 supports 44100 and 48000", W.rate);
            fatal("unsupported-rate", msg);
        }
        if (!W.quantum_limit) W.quantum_limit = 8192;
        W.ready = true;
        struct mxb b;
        mxb_init(&b);
        mxb_str(&b, "{\"event\":\"ready\",\"protocol\":1,\"libpipewire\":");
        mxb_json_string(&b, pw_get_library_version(), strlen(pw_get_library_version()));
        mxb_str(&b, ",\"server\":");
        mxb_json_string(&b, W.server_version, strlen(W.server_version));
        mxb_str(&b, ",\"rate\":");
        mxb_u64(&b, W.rate);
        mxb_str(&b, ",\"quantum\":");
        mxb_u64(&b, W.quantum);
        mxb_str(&b, ",\"quantumLimit\":");
        mxb_u64(&b, W.quantum_limit);
        mxb_str(&b, "}");
        emit(&b);
        pw_loop_update_io(W.loop, W.stdin_src, SPA_IO_IN | SPA_IO_HUP | SPA_IO_ERR);
        return;
    }
    size_t i = 0;
    while (i < W.n_links_waits) {
        if (W.links_waits[i].seq <= seq) {
            links_done(&W.links_waits[i]);
            memmove(&W.links_waits[i], &W.links_waits[i + 1], (W.n_links_waits - i - 1) * sizeof *W.links_waits);
            W.n_links_waits--;
        } else {
            i++;
        }
    }
    if ((W.stage == APPLY_WAIT_SYNC || W.stage == STOP_WAIT_SYNC) && seq >= W.wait_seq) {
        if (W.stage == APPLY_WAIT_SYNC) apply_done();
        else stop_done();
    }
}

static void on_core_error(void *data, uint32_t id, int seq, int res, const char *message) {
    (void)data; (void)seq;
    fprintf(stderr, "core error id=%u: %s (%s)\n", id, message, spa_strerror(res));
    if (id == PW_ID_CORE && res == -EPIPE) fatal("no-session", "lost the PipeWire connection");
}

static const struct pw_core_events core_events = {
    PW_VERSION_CORE_EVENTS,
    .info = on_core_info,
    .done = on_core_done,
    .error = on_core_error,
};

/* ------------------------------------------------------------------ main -- */

static void cleanup_and_exit(int code) {
    release_all();
    if (W.core) {
        /* Disconnecting flushes the destroys; non-lingering objects go too. */
        pw_core_disconnect(W.core);
        W.core = NULL;
    }
    exit(code);
}

/* pw_filter sizes its DSP port buffers from its own context's quantum-limit
 * (filter.c: context->settings.clock_quantum_limit), not the server's. A
 * short first connection reads the server's limit so the worker's context
 * can match it; otherwise cycles above 8192 frames could never arrive
 * complete. */
struct pre_connect {
    int seq;
    uint32_t limit;
    bool done;
};

static void pre_info(void *data, const struct pw_core_info *info) {
    struct pre_connect *pc = data;
    uint64_t v;
    if (parse_u64(dict_get(info->props, "default.clock.quantum-limit"), &v) && v <= 1u << 20) pc->limit = (uint32_t)v;
}

static void pre_done(void *data, uint32_t id, int seq) {
    struct pre_connect *pc = data;
    if (id == PW_ID_CORE && seq == pc->seq) {
        pc->done = true;
        pw_main_loop_quit(W.main_loop);
    }
}

static void pre_timeout(void *data, uint64_t expirations) {
    (void)data; (void)expirations;
    pw_main_loop_quit(W.main_loop);
}

static uint32_t server_quantum_limit(void) {
    static const struct pw_core_events events = { PW_VERSION_CORE_EVENTS, .info = pre_info, .done = pre_done };
    struct pre_connect pc = { 0 };
    struct pw_context *ctx = pw_context_new(W.loop, NULL, 0);
    struct pw_core *core = ctx ? pw_context_connect(ctx, NULL, 0) : NULL;
    if (!core) fatal("no-session", "cannot connect to the session PipeWire");
    struct spa_hook hook;
    pw_core_add_listener(core, &hook, &events, &pc);
    pc.seq = pw_core_sync(core, PW_ID_CORE, 0);
    struct spa_source *t = pw_loop_add_timer(W.loop, pre_timeout, NULL);
    struct timespec five = { 5, 0 };
    pw_loop_update_timer(W.loop, t, &five, NULL, false);
    pw_main_loop_run(W.main_loop);
    pw_loop_destroy_source(W.loop, t);
    spa_hook_remove(&hook);
    pw_core_disconnect(core);
    pw_context_destroy(ctx);
    if (!pc.done) fatal("no-session", "the session PipeWire did not answer");
    return pc.limit;
}

static void on_signal(void *data, int sig) {
    (void)data; (void)sig;
    cleanup_and_exit(0);
}

static void usage(void) {
    fprintf(stderr, "usage: mixyard-pw-worker [--instance <[A-Za-z0-9_-]{1,64}>]\n");
    exit(2);
}

int main(int argc, char **argv) {
    W.instance = "default";
    if (argc == 3 && strcmp(argv[1], "--instance") == 0) W.instance = argv[2];
    else if (argc != 1) usage();
    if (!mxw_safe_id(W.instance)) usage();
    snprintf(W.filter_name, sizeof W.filter_name, "mixyard.%s.filter", W.instance);
    pid_t parent = getppid();
    prctl(PR_SET_PDEATHSIG, SIGTERM);
    if (getppid() != parent) return 0; /* the parent died before prctl */
    signal(SIGPIPE, SIG_IGN);
    W.inbuf = malloc(MXW_LINE_MAX + 1);
    W.scratch_cmd = calloc(1, sizeof *W.scratch_cmd);
    if (!W.inbuf || !W.scratch_cmd) return 70;
    fcntl(STDIN_FILENO, F_SETFL, fcntl(STDIN_FILENO, F_GETFL) | O_NONBLOCK);

    pw_init(&argc, &argv);
    W.main_loop = pw_main_loop_new(NULL);
    W.loop = pw_main_loop_get_loop(W.main_loop);
    pw_loop_add_signal(W.loop, SIGTERM, on_signal, NULL);
    pw_loop_add_signal(W.loop, SIGINT, on_signal, NULL);
    uint32_t limit = server_quantum_limit();
    struct pw_properties *ctx_props = pw_properties_new(NULL, NULL);
    pw_properties_setf(ctx_props, "default.clock.quantum-limit", "%u", limit > 8192 ? limit : 8192);
    W.context = pw_context_new(W.loop, ctx_props, 0);
    W.core = W.context ? pw_context_connect(W.context, NULL, 0) : NULL;
    if (!W.core) fatal("no-session", "cannot connect to the session PipeWire");
    pw_core_add_listener(W.core, &W.core_listener, &core_events, NULL);
    W.registry = pw_core_get_registry(W.core, PW_VERSION_REGISTRY, 0);
    pw_registry_add_listener(W.registry, &W.registry_listener, &registry_events, NULL);
    W.startup_seq = pw_core_sync(W.core, PW_ID_CORE, 0);

    W.stdin_src = pw_loop_add_io(W.loop, STDIN_FILENO, 0, false, on_stdin, NULL); /* enabled once ready */
    W.timer = pw_loop_add_timer(W.loop, on_tick, NULL);
    struct timespec tick = { 0, TICK_MS * 1000000L };
    pw_loop_update_timer(W.loop, W.timer, &tick, &tick, false);
    pw_main_loop_run(W.main_loop);
    cleanup_and_exit(0);
}
