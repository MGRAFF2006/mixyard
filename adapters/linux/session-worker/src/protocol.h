/* SPDX-License-Identifier: MIT */
/* Worker protocol v1 (docs/linux-preview.md): command parsing, PLAN
 * validation, owned node naming and engine port specs. Pure code without
 * PipeWire, unit-tested in tests/unit.c. */
#ifndef MXW_PROTOCOL_H
#define MXW_PROTOCOL_H
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#define MXW_PROTOCOL_VERSION 1
#define MXW_LINE_MAX (2u * 1024u * 1024u)  /* one protocol line, without '\n' */
#define MXW_HOST_MAX (1024u * 1024u)       /* PLAN.host, the mx_host_create limit */
#define MXW_MAX_ENDPOINTS 64               /* per PLAN list */
#define MXW_MAX_PORT_SPECS 64              /* engine sources or outputs */
#define MXW_MAX_CHANNELS 8
#define MXW_MAX_CONTROLS 256               /* per control list */
#define MXW_KEY_MAX 256                    /* bytes incl. NUL */
#define MXW_TEXT_MAX 512                   /* description / node.name incl. NUL */
#define MXW_LABEL_MAX 8

enum mxw_op { MXW_OP_APPLY, MXW_OP_CONTROL, MXW_OP_LINKS, MXW_OP_LEVELS, MXW_OP_STOP };

struct mxw_virtual {
    char key[MXW_KEY_MAX];
    char name[MXW_KEY_MAX]; /* node-name suffix, [A-Za-z0-9_-]{1,64} */
    char description[MXW_TEXT_MAX];
};

struct mxw_device {
    char key[MXW_KEY_MAX];
    uint64_t serial;
    char node_name[MXW_TEXT_MAX];
};

struct mxw_plan {
    struct mxw_virtual sinks[MXW_MAX_ENDPOINTS];
    size_t n_sinks;
    struct mxw_virtual mics[MXW_MAX_ENDPOINTS];
    size_t n_mics;
    struct mxw_device captures[MXW_MAX_ENDPOINTS];
    size_t n_captures;
    struct mxw_device playbacks[MXW_MAX_ENDPOINTS];
    size_t n_playbacks;
    char *host_json; /* malloc'd verbatim copy of PLAN.host */
    size_t host_len;
    /* Engine binding read from PLAN.host; the worker's stamps must match. */
    uint64_t host_generation, host_revision, host_clock_id, host_max_frames;
};

/* One gain/mute entry of a control op. `a` is the source/mix/output id,
 * `b` the mix id for sends. Both values are absolute and required. */
struct mxw_control_entry {
    char a[MXW_KEY_MAX];
    char b[MXW_KEY_MAX];
    double gain;
    bool mute;
};

struct mxw_control {
    struct mxw_control_entry sends[MXW_MAX_CONTROLS];
    size_t n_sends;
    struct mxw_control_entry mixes[MXW_MAX_CONTROLS];
    size_t n_mixes;
    struct mxw_control_entry outputs[MXW_MAX_CONTROLS];
    size_t n_outputs;
    char *payload; /* malloc'd {"sends":..,"mixes":..,"outputs":..} for mx_host_control_v1 */
    size_t payload_len;
};

struct mxw_command {
    enum mxw_op op;
    uint64_t id;
    uint64_t revision;     /* apply, control */
    struct mxw_plan plan;  /* apply: sinks/mics/host; links: captures/playbacks */
    struct mxw_control control; /* control */
};

/* Parses one line (without the newline). Returns NULL on success, else an
 * error code ("malformed-request", "unknown-op", "plan-invalid",
 * "control-invalid") with a message. *has_id tells whether `id` could be read
 * so the error can be answered. The command must be cleared with
 * mxw_command_clear in both cases. The struct is large; allocate it. */
const char *mxw_parse_command(const char *line, size_t len, struct mxw_command *cmd,
                              bool *has_id, char *msg, size_t msgcap);
void mxw_command_clear(struct mxw_command *cmd);

/* [A-Za-z0-9_-]{1,64}: the runtime instance and node-name suffixes. The
 * runtime derives suffixes (config id or "h" + 16 hex digits of its SHA-256). */
bool mxw_safe_id(const char *s);

/* Engine port layout of one host source or output, from mx_host_*_info. */
struct mxw_port_spec {
    char key[MXW_KEY_MAX];
    uint32_t channels;
    char labels[MXW_MAX_CHANNELS][MXW_LABEL_MAX];
};

/* Parses mx_host_source_info / mx_host_output_info JSON. Sources must be
 * f32-le. Both must run at `rate`. Returns 0 or -1 with a message. */
int mxw_parse_port_info(const char *json, size_t len, bool source, uint32_t rate,
                        struct mxw_port_spec *out, char *msg, size_t msgcap);

/* True when both layouts need exactly the same filter ports. */
bool mxw_same_ports(const struct mxw_port_spec *a, size_t na, const struct mxw_port_spec *b, size_t nb);

/* Checks that every PLAN virtual endpoint names an engine source/output of
 * the right direction, that no key or node name is listed twice, and that
 * virtual sinks are stereo FL/FR. Engine keys without virtual endpoints are
 * allowed (mic sources, device outputs). Returns NULL or a message. */
const char *mxw_check_plan(const struct mxw_plan *plan, const struct mxw_port_spec *sources, size_t n_sources,
                           const struct mxw_port_spec *outputs, size_t n_outputs);

/* Frames an input chunk can supply for this cycle, never reading outside
 * [offset, maxsize) or beyond the cycle (R2). The worker treats anything
 * short of `frames` as a missing input (NULL/0) and never passes a partial
 * chunk to the engine. */
uint32_t mxw_chunk_frames(bool has_data, bool empty_or_corrupted, uint32_t offset, uint32_t size,
                          uint32_t maxsize, uint32_t frames);

/* Cycles longer than the engine host's maxFrames run as consecutive engine
 * blocks of at most max_frames each. Returns the number of blocks written to
 * `out` (offsets ascending, together exactly `frames`), or 0 when frames is 0
 * or more than `cap` blocks would be needed. */
struct mxw_block { uint32_t offset, frames; };
size_t mxw_blocks(uint32_t frames, uint32_t max_frames, struct mxw_block *out, size_t cap);

/* Stamp times of a block at `offset` inside a cycle that started at cycle_ns
 * and lasts cycle_frames at `rate` Hz: captured = cycle start + offset, the
 * deadline is the end of the whole cycle (contract, "Real-time rules").
 * The engine needs capture times that never go backwards, but the graph
 * clock can (a driver change, catch-up cycles shorter than a block offset),
 * so captured is raised to *last_ns when needed and *last_ns advanced. */
void mxw_block_times(uint64_t cycle_ns, uint32_t cycle_frames, uint32_t rate, uint32_t offset,
                     uint64_t *last_ns, uint64_t *captured_ns, uint64_t *deadline_ns);

/* Version "a.b.c" comparison helper for the startup probe; unparsable → -1. */
int mxw_parse_version(const char *s, uint32_t out[3]);
int mxw_version_cmp(const uint32_t a[3], const uint32_t b[3]);
#endif
