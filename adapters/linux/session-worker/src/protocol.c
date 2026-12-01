/* SPDX-License-Identifier: MIT */
#include "protocol.h"

#include <math.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "json.h"

static void setmsg(char *msg, size_t cap, const char *fmt, ...) {
    if (!cap) return;
    va_list ap;
    va_start(ap, fmt);
    vsnprintf(msg, cap, fmt, ap);
    va_end(ap);
}

void mxw_command_clear(struct mxw_command *cmd) {
    free(cmd->plan.host_json);
    cmd->plan.host_json = NULL;
    cmd->plan.host_len = 0;
    free(cmd->control.payload);
    cmd->control.payload = NULL;
    cmd->control.payload_len = 0;
}

bool mxw_safe_id(const char *s) {
    size_t n = strlen(s);
    if (n == 0 || n > 64) return false;
    for (size_t i = 0; i < n; i++) {
        char c = s[i];
        if (!((c >= 'A' && c <= 'Z') || (c >= 'a' && c <= 'z') || (c >= '0' && c <= '9') || c == '_' || c == '-'))
            return false;
    }
    return true;
}

/* Copies a JSON string into a fixed buffer: non-empty, no control chars. */
static bool copy_text(const struct mxj_value *v, char *dst, size_t cap) {
    if (!v || v->type != MXJ_STRING || v->string_len == 0 || v->string_len >= cap) return false;
    for (size_t i = 0; i < v->string_len; i++)
        if ((unsigned char)v->string[i] < 0x20 || v->string[i] == 0x7f) return false;
    memcpy(dst, v->string, v->string_len + 1);
    return true;
}

static bool valid_key(const char *key, const char *prefix) {
    return strncmp(key, prefix, strlen(prefix)) == 0 && key[strlen(prefix)] != 0;
}

static const char *parse_virtuals(const struct mxj_value *arr, const char *prefix, struct mxw_virtual *out,
                                  size_t *n, char *msg, size_t cap) {
    static const char *const keys[] = { "key", "name", "description", NULL };
    if (!arr || arr->type != MXJ_ARRAY) return "plan-invalid";
    if (arr->count > MXW_MAX_ENDPOINTS) { setmsg(msg, cap, "too many endpoints"); return "plan-invalid"; }
    for (const struct mxj_value *e = arr->child; e; e = e->next) {
        const char *unknown = NULL;
        if (e->type != MXJ_OBJECT || !mxj_only_keys(e, keys, &unknown)) {
            setmsg(msg, cap, "bad virtual endpoint%s%s", unknown ? ": unknown field " : "", unknown ? unknown : "");
            return "plan-invalid";
        }
        struct mxw_virtual *v = &out[(*n)++];
        if (!copy_text(mxj_get(e, "key"), v->key, sizeof v->key) || !valid_key(v->key, prefix)) {
            setmsg(msg, cap, "virtual endpoint key must be %s<id>", prefix);
            return "plan-invalid";
        }
        if (!copy_text(mxj_get(e, "name"), v->name, sizeof v->name) || !mxw_safe_id(v->name)) {
            setmsg(msg, cap, "name for %s must match [A-Za-z0-9_-]{1,64}", v->key);
            return "plan-invalid";
        }
        if (!copy_text(mxj_get(e, "description"), v->description, sizeof v->description)) {
            setmsg(msg, cap, "bad description for %s", v->key);
            return "plan-invalid";
        }
    }
    return NULL;
}

static const char *parse_devices(const struct mxj_value *arr, const char *prefix, struct mxw_device *out,
                                 size_t *n, char *msg, size_t cap) {
    static const char *const keys[] = { "key", "nodeSerial", "nodeName", NULL };
    if (!arr || arr->type != MXJ_ARRAY) return "plan-invalid";
    if (arr->count > MXW_MAX_ENDPOINTS) { setmsg(msg, cap, "too many endpoints"); return "plan-invalid"; }
    for (const struct mxj_value *e = arr->child; e; e = e->next) {
        const char *unknown = NULL;
        if (e->type != MXJ_OBJECT || !mxj_only_keys(e, keys, &unknown)) {
            setmsg(msg, cap, "bad device endpoint%s%s", unknown ? ": unknown field " : "", unknown ? unknown : "");
            return "plan-invalid";
        }
        struct mxw_device *d = &out[(*n)++];
        if (!copy_text(mxj_get(e, "key"), d->key, sizeof d->key) || !valid_key(d->key, prefix)) {
            setmsg(msg, cap, "device endpoint key must be %s<id>", prefix);
            return "plan-invalid";
        }
        if (!mxj_get_u64(mxj_get(e, "nodeSerial"), &d->serial)) {
            setmsg(msg, cap, "bad nodeSerial for %s", d->key);
            return "plan-invalid";
        }
        if (!copy_text(mxj_get(e, "nodeName"), d->node_name, sizeof d->node_name)) {
            setmsg(msg, cap, "bad nodeName for %s", d->key);
            return "plan-invalid";
        }
    }
    return NULL;
}

static const char *parse_plan(const struct mxj_value *v, const char *line, struct mxw_plan *plan,
                              char *msg, size_t cap) {
    static const char *const keys[] = { "virtualSinks", "virtualMics", "host", NULL };
    const char *unknown = NULL, *code;
    if (!v || v->type != MXJ_OBJECT) { setmsg(msg, cap, "plan must be an object"); return "plan-invalid"; }
    if (!mxj_only_keys(v, keys, &unknown)) { setmsg(msg, cap, "unknown plan field %s", unknown); return "plan-invalid"; }
    if ((code = parse_virtuals(mxj_get(v, "virtualSinks"), "source:", plan->sinks, &plan->n_sinks, msg, cap)) ||
        (code = parse_virtuals(mxj_get(v, "virtualMics"), "output:", plan->mics, &plan->n_mics, msg, cap))) {
        if (!msg[0]) setmsg(msg, cap, "plan lists must be arrays");
        return code;
    }
    const struct mxj_value *host = mxj_get(v, "host");
    if (!host || host->type != MXJ_OBJECT) { setmsg(msg, cap, "plan.host must be an object"); return "plan-invalid"; }
    size_t n = host->end - host->start;
    if (n > MXW_HOST_MAX) { setmsg(msg, cap, "plan.host exceeds 1 MiB"); return "plan-invalid"; }
    if (!mxj_get_u64(mxj_get(host, "generation"), &plan->host_generation) || !plan->host_generation ||
        !mxj_get_u64(mxj_get(host, "clockId"), &plan->host_clock_id) || !plan->host_clock_id ||
        !mxj_get_u64(mxj_get(mxj_get(host, "config"), "revision"), &plan->host_revision) || !plan->host_revision ||
        !mxj_get_u64(mxj_get(host, "maxFrames"), &plan->host_max_frames) || !plan->host_max_frames ||
        plan->host_max_frames > 65536) {
        setmsg(msg, cap, "plan.host needs positive generation, clockId, config.revision and maxFrames <= 65536");
        return "plan-invalid";
    }
    const struct mxj_value *missing = mxj_get(host, "missingInput");
    if (!missing || missing->type != MXJ_STRING || strcmp(missing->string, "silence") != 0) {
        /* without it a missing input (R2) would terminally close the source */
        setmsg(msg, cap, "plan.host must set missingInput to silence");
        return "plan-invalid";
    }
    plan->host_json = malloc(n);
    if (!plan->host_json) { setmsg(msg, cap, "out of memory"); return "plan-invalid"; }
    memcpy(plan->host_json, line + host->start, n);
    plan->host_len = n;
    return NULL;
}

static bool finite_nonneg(const struct mxj_value *v, double *out) {
    if (!v || v->type != MXJ_NUMBER || !isfinite(v->number) || v->number < 0) return false;
    *out = v->number;
    return true;
}

static const char *parse_controls(const struct mxj_value *arr, const char *a, const char *b,
                                  struct mxw_control_entry *out, size_t *n, char *msg, size_t cap) {
    const char *const keys[] = { a, b ? b : "gain", "gain", "mute", NULL };
    if (!arr) return NULL; /* every list is optional */
    if (arr->type != MXJ_ARRAY || arr->count > MXW_MAX_CONTROLS) {
        setmsg(msg, cap, "control list must be an array of at most %d", MXW_MAX_CONTROLS);
        return "control-invalid";
    }
    for (const struct mxj_value *e = arr->child; e; e = e->next) {
        const char *unknown = NULL;
        if (e->type != MXJ_OBJECT || !mxj_only_keys(e, keys, &unknown)) {
            setmsg(msg, cap, "bad control entry%s%s", unknown ? ": unknown field " : "", unknown ? unknown : "");
            return "control-invalid";
        }
        struct mxw_control_entry *c = &out[(*n)++];
        if (!copy_text(mxj_get(e, a), c->a, sizeof c->a) || (b && !copy_text(mxj_get(e, b), c->b, sizeof c->b))) {
            setmsg(msg, cap, "control entry needs %s%s%s", a, b ? " and " : "", b ? b : "");
            return "control-invalid";
        }
        const struct mxj_value *g = mxj_get(e, "gain"), *m = mxj_get(e, "mute");
        if (!finite_nonneg(g, &c->gain)) { setmsg(msg, cap, "gain must be finite and >= 0"); return "control-invalid"; }
        if (!m || m->type != MXJ_BOOL) { setmsg(msg, cap, "mute must be a boolean"); return "control-invalid"; }
        c->mute = m->boolean;
    }
    return NULL;
}

/* The engine takes the control lists verbatim; rebuild the object from the
 * validated raw spans so nothing but the three lists reaches it. */
static const char *build_control_payload(const struct mxj_value *v, const char *line, struct mxw_control *c,
                                         char *msg, size_t cap) {
    static const char *const lists[] = { "sends", "mixes", "outputs" };
    struct mxb b;
    mxb_init(&b);
    mxb_str(&b, "{");
    bool first = true;
    for (int i = 0; i < 3; i++) {
        const struct mxj_value *l = mxj_get(v, lists[i]);
        if (!l) continue;
        if (!first) mxb_str(&b, ",");
        first = false;
        mxb_json_string(&b, lists[i], strlen(lists[i]));
        mxb_str(&b, ":");
        mxb_raw(&b, line + l->start, l->end - l->start);
    }
    mxb_str(&b, "}");
    if (b.failed) { mxb_free(&b); setmsg(msg, cap, "out of memory"); return "control-invalid"; }
    c->payload = b.data;
    c->payload_len = b.len;
    return NULL;
}

const char *mxw_parse_command(const char *line, size_t len, struct mxw_command *cmd,
                              bool *has_id, char *msg, size_t cap) {
    memset(cmd, 0, sizeof *cmd);
    *has_id = false;
    if (cap) msg[0] = 0;
    if (len > MXW_LINE_MAX) { setmsg(msg, cap, "line exceeds 2 MiB"); return "malformed-request"; }
    char err[160];
    struct mxj_value *v = mxj_parse(line, len, err, sizeof err);
    if (!v) { setmsg(msg, cap, "%s", err); return "malformed-request"; }
    const char *code = NULL;
    if (v->type != MXJ_OBJECT) { setmsg(msg, cap, "request must be an object"); code = "malformed-request"; goto out; }
    if (mxj_get_u64(mxj_get(v, "id"), &cmd->id)) *has_id = true;
    const struct mxj_value *op = mxj_get(v, "op");
    if (!*has_id) { setmsg(msg, cap, "id must be a non-negative integer"); code = "malformed-request"; goto out; }
    if (!op || op->type != MXJ_STRING) { setmsg(msg, cap, "op must be a string"); code = "malformed-request"; goto out; }
    const char *unknown = NULL;
    if (strcmp(op->string, "apply") == 0) {
        static const char *const keys[] = { "op", "id", "revision", "plan", NULL };
        cmd->op = MXW_OP_APPLY;
        if (!mxj_only_keys(v, keys, &unknown)) goto unknown_field;
        if (!mxj_get_u64(mxj_get(v, "revision"), &cmd->revision)) {
            setmsg(msg, cap, "revision must be a non-negative integer");
            code = "malformed-request";
            goto out;
        }
        code = parse_plan(mxj_get(v, "plan"), line, &cmd->plan, msg, cap);
    } else if (strcmp(op->string, "control") == 0) {
        static const char *const keys[] = { "op", "id", "revision", "sends", "mixes", "outputs", NULL };
        cmd->op = MXW_OP_CONTROL;
        if (!mxj_only_keys(v, keys, &unknown)) goto unknown_field;
        if (!mxj_get_u64(mxj_get(v, "revision"), &cmd->revision)) {
            setmsg(msg, cap, "revision must be a non-negative integer");
            code = "malformed-request";
            goto out;
        }
        struct mxw_control *c = &cmd->control;
        if ((code = parse_controls(mxj_get(v, "sends"), "source", "mix", c->sends, &c->n_sends, msg, cap)) ||
            (code = parse_controls(mxj_get(v, "mixes"), "mix", NULL, c->mixes, &c->n_mixes, msg, cap)) ||
            (code = parse_controls(mxj_get(v, "outputs"), "output", NULL, c->outputs, &c->n_outputs, msg, cap)))
            goto out;
        if (c->n_sends + c->n_mixes + c->n_outputs == 0) {
            setmsg(msg, cap, "control changes nothing");
            code = "control-invalid";
            goto out;
        }
        code = build_control_payload(v, line, c, msg, cap);
    } else if (strcmp(op->string, "links") == 0) {
        static const char *const keys[] = { "op", "id", "captures", "playbacks", NULL };
        cmd->op = MXW_OP_LINKS;
        if (!mxj_only_keys(v, keys, &unknown)) goto unknown_field;
        struct mxw_plan *p = &cmd->plan;
        if ((code = parse_devices(mxj_get(v, "captures"), "source:", p->captures, &p->n_captures, msg, cap)) ||
            (code = parse_devices(mxj_get(v, "playbacks"), "output:", p->playbacks, &p->n_playbacks, msg, cap))) {
            if (!msg[0]) setmsg(msg, cap, "captures and playbacks must be arrays");
            code = "malformed-request";
            goto out;
        }
        /* one real device per key: two entries would feed one engine port */
        for (size_t i = 0; i < p->n_captures; i++)
            for (size_t j = i + 1; j < p->n_captures; j++)
                if (strcmp(p->captures[i].key, p->captures[j].key) == 0) {
                    setmsg(msg, cap, "capture key %s listed twice", p->captures[i].key);
                    code = "malformed-request";
                    goto out;
                }
        for (size_t i = 0; i < p->n_playbacks; i++)
            for (size_t j = i + 1; j < p->n_playbacks; j++)
                if (strcmp(p->playbacks[i].key, p->playbacks[j].key) == 0) {
                    setmsg(msg, cap, "playback key %s listed twice", p->playbacks[i].key);
                    code = "malformed-request";
                    goto out;
                }
    } else if (strcmp(op->string, "levels") == 0 || strcmp(op->string, "stop") == 0) {
        static const char *const keys[] = { "op", "id", NULL };
        cmd->op = op->string[0] == 'l' ? MXW_OP_LEVELS : MXW_OP_STOP;
        if (!mxj_only_keys(v, keys, &unknown)) goto unknown_field;
    } else {
        setmsg(msg, cap, "unknown op");
        code = "unknown-op";
    }
    goto out;
unknown_field:
    setmsg(msg, cap, "unknown field %s", unknown);
    code = "malformed-request";
out:
    mxj_free(v);
    return code;
}

static bool copy_label(const struct mxj_value *v, char *dst) {
    if (!v || v->type != MXJ_STRING || v->string_len == 0 || v->string_len >= MXW_LABEL_MAX) return false;
    for (size_t i = 0; i < v->string_len; i++) {
        char c = v->string[i];
        if (!((c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9'))) return false;
    }
    memcpy(dst, v->string, v->string_len + 1);
    return true;
}

int mxw_parse_port_info(const char *json, size_t len, bool source, uint32_t rate,
                        struct mxw_port_spec *out, char *msg, size_t cap) {
    char err[160];
    memset(out, 0, sizeof *out);
    struct mxj_value *v = mxj_parse(json, len, err, sizeof err);
    if (!v) { setmsg(msg, cap, "engine info: %s", err); return -1; }
    int rc = -1;
    uint64_t hz = 0;
    const struct mxj_value *ch = mxj_get(v, "channels");
    if (!copy_text(mxj_get(v, "observedId"), out->key, sizeof out->key) ||
        !valid_key(out->key, source ? "source:" : "output:")) {
        setmsg(msg, cap, "engine %s observedId must be %s<id>", source ? "source" : "output", source ? "source:" : "output:");
        goto out;
    }
    if (source) {
        const struct mxj_value *enc = mxj_get(v, "encoding");
        if (!enc || enc->type != MXJ_STRING || strcmp(enc->string, "f32-le") != 0) {
            setmsg(msg, cap, "%s: worker feeds f32-le only", out->key);
            goto out;
        }
    }
    if (!mxj_get_u64(mxj_get(v, "sampleRateHz"), &hz) || hz != rate) {
        setmsg(msg, cap, "%s: rate %llu does not match graph rate %u", out->key, (unsigned long long)hz, rate);
        goto out;
    }
    if (!ch || ch->type != MXJ_ARRAY || ch->count == 0 || ch->count > MXW_MAX_CHANNELS) {
        setmsg(msg, cap, "%s: bad channel list", out->key);
        goto out;
    }
    for (const struct mxj_value *c = ch->child; c; c = c->next) {
        if (!copy_label(c, out->labels[out->channels])) {
            setmsg(msg, cap, "%s: bad channel label", out->key);
            goto out;
        }
        for (uint32_t i = 0; i < out->channels; i++) {
            if (strcmp(out->labels[i], out->labels[out->channels]) == 0) {
                setmsg(msg, cap, "%s: duplicate channel label", out->key);
                goto out;
            }
        }
        out->channels++;
    }
    rc = 0;
out:
    mxj_free(v);
    return rc;
}

bool mxw_same_ports(const struct mxw_port_spec *a, size_t na, const struct mxw_port_spec *b, size_t nb) {
    if (na != nb) return false;
    for (size_t i = 0; i < na; i++) {
        if (strcmp(a[i].key, b[i].key) != 0 || a[i].channels != b[i].channels) return false;
        for (uint32_t c = 0; c < a[i].channels; c++)
            if (strcmp(a[i].labels[c], b[i].labels[c]) != 0) return false;
    }
    return true;
}

static const struct mxw_port_spec *find_spec(const struct mxw_port_spec *s, size_t n, const char *key) {
    for (size_t i = 0; i < n; i++)
        if (strcmp(s[i].key, key) == 0) return &s[i];
    return NULL;
}

static bool has_spec(const struct mxw_port_spec *s, size_t n, const char *key) { return find_spec(s, n, key) != NULL; }

static bool duplicate_names(const struct mxw_virtual *v, size_t n) {
    for (size_t i = 0; i < n; i++)
        for (size_t j = i + 1; j < n; j++)
            if (strcmp(v[i].name, v[j].name) == 0) return true;
    return false;
}

const char *mxw_check_plan(const struct mxw_plan *plan, const struct mxw_port_spec *sources, size_t n_sources,
                           const struct mxw_port_spec *outputs, size_t n_outputs) {
    const char *keys[2 * MXW_MAX_ENDPOINTS];
    size_t n = 0;
    for (size_t i = 0; i < n_sources; i++)
        for (size_t j = i + 1; j < n_sources; j++)
            if (strcmp(sources[i].key, sources[j].key) == 0) return "engine lists a source key twice";
    for (size_t i = 0; i < n_outputs; i++)
        for (size_t j = i + 1; j < n_outputs; j++)
            if (strcmp(outputs[i].key, outputs[j].key) == 0) return "engine lists an output key twice";
    for (size_t i = 0; i < plan->n_sinks; i++) {
        const struct mxw_port_spec *s = find_spec(sources, n_sources, plan->sinks[i].key);
        if (!s) return "virtual sink without engine source";
        if (s->channels != 2 || strcmp(s->labels[0], "FL") != 0 || strcmp(s->labels[1], "FR") != 0)
            return "virtual sink source must be stereo FL/FR";
        keys[n++] = plan->sinks[i].key;
    }
    if (duplicate_names(plan->sinks, plan->n_sinks) || duplicate_names(plan->mics, plan->n_mics))
        return "duplicate-endpoint: node name listed twice";
    for (size_t i = 0; i < plan->n_mics; i++) {
        if (!has_spec(outputs, n_outputs, plan->mics[i].key)) return "virtual mic without engine output";
        keys[n++] = plan->mics[i].key;
    }
    for (size_t i = 0; i < n; i++)
        for (size_t j = i + 1; j < n; j++)
            if (strcmp(keys[i], keys[j]) == 0) return "endpoint key listed twice";
    return NULL;
}

uint32_t mxw_chunk_frames(bool has_data, bool empty_or_corrupted, uint32_t offset, uint32_t size,
                          uint32_t maxsize, uint32_t frames) {
    if (!has_data || empty_or_corrupted || offset > maxsize) return 0;
    uint32_t bytes = maxsize - offset;
    if (size < bytes) bytes = size;
    uint32_t n = bytes / (uint32_t)sizeof(float);
    return n < frames ? n : frames;
}

int mxw_parse_version(const char *s, uint32_t out[3]) {
    unsigned a, b, c;
    int consumed = 0;
    if (!s || sscanf(s, "%u.%u.%u%n", &a, &b, &c, &consumed) != 3 || consumed == 0) return -1;
    out[0] = a;
    out[1] = b;
    out[2] = c;
    return 0;
}

int mxw_version_cmp(const uint32_t a[3], const uint32_t b[3]) {
    for (int i = 0; i < 3; i++) {
        if (a[i] != b[i]) return a[i] < b[i] ? -1 : 1;
    }
    return 0;
}

size_t mxw_blocks(uint32_t frames, uint32_t max_frames, struct mxw_block *out, size_t cap) {
    if (frames == 0 || max_frames == 0) return 0;
    size_t n = (frames + max_frames - 1) / max_frames;
    if (n > cap) return 0;
    for (size_t i = 0; i < n; i++) {
        out[i].offset = (uint32_t)(i * max_frames);
        out[i].frames = frames - out[i].offset < max_frames ? frames - out[i].offset : max_frames;
    }
    return n;
}

void mxw_block_times(uint64_t cycle_ns, uint32_t cycle_frames, uint32_t rate, uint32_t offset,
                     uint64_t *last_ns, uint64_t *captured_ns, uint64_t *deadline_ns) {
    uint64_t captured = cycle_ns + (uint64_t)offset * 1000000000ull / rate;
    uint64_t deadline = cycle_ns + (uint64_t)cycle_frames * 1000000000ull / rate;
    if (captured < *last_ns) captured = *last_ns;
    if (deadline < captured) deadline = captured;
    *last_ns = captured;
    *captured_ns = captured;
    *deadline_ns = deadline;
}
