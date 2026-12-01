/* SPDX-License-Identifier: MIT */
/* Unit tests for the worker's pure parts: strict JSON, protocol parsing,
 * PLAN validation, owned node names and the R2 chunk clamp. Built and run by
 * `make check` without PipeWire. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "../src/json.h"
#include "../src/protocol.h"

static int failures;
#define CHECK(cond)                                                              \
    do {                                                                         \
        if (!(cond)) {                                                           \
            fprintf(stderr, "%s:%d: CHECK failed: %s\n", __FILE__, __LINE__, #cond); \
            failures++;                                                          \
        }                                                                        \
    } while (0)

static struct mxw_command *cmd;

static const char *parse(const char *line, bool *has_id, char *msg) {
    mxw_command_clear(cmd);
    return mxw_parse_command(line, strlen(line), cmd, has_id, msg, 256);
}

/* Foreign input must fail closed: the runtime and worker share one strict
 * grammar, so lenient parsing could hide a desynchronised protocol. */
static void test_json_strictness(void) {
    char err[160];
    const char *bad[] = {
        "{\"a\":1,\"a\":2}",       /* duplicate key */
        "{\"a\":1}x",              /* trailing data */
        "{a:1}",                   /* unquoted key */
        "[1,]",                    /* trailing comma */
        "\"\\ud800\"",             /* lone surrogate */
        "\"\xc0\xaf\"",            /* overlong UTF-8 */
        "\"a\tb\"",                /* raw control character */
        "01",                      /* leading zero */
        "1e999",                   /* not finite */
        "\"\\u0000\"",             /* NUL would truncate C strings */
    };
    for (size_t i = 0; i < sizeof bad / sizeof bad[0]; i++) {
        struct mxj_value *v = mxj_parse(bad[i], strlen(bad[i]), err, sizeof err);
        if (v) fprintf(stderr, "accepted: %s\n", bad[i]);
        CHECK(v == NULL);
        mxj_free(v);
    }
    char deep[200];
    memset(deep, '[', 100);
    memset(deep + 100, ']', 100);
    CHECK(mxj_parse(deep, sizeof deep, err, sizeof err) == NULL);

    const char *ok = " {\"s\":\"\\u00e9\\ud83d\\ude00\",\"n\":-1.5e2,\"a\":[true,false,null]} ";
    struct mxj_value *v = mxj_parse(ok, strlen(ok), err, sizeof err);
    CHECK(v != NULL);
    if (v) {
        CHECK(strcmp(mxj_get(v, "s")->string, "\xc3\xa9\xf0\x9f\x98\x80") == 0);
        CHECK(mxj_get(v, "n")->number == -150.0 && !mxj_get(v, "n")->is_integer);
        CHECK(mxj_get(v, "a")->count == 3);
        mxj_free(v);
    }
}

static const char *APPLY_OK =
    "{\"op\":\"apply\",\"id\":7,\"revision\":3,\"plan\":{"
    "\"virtualSinks\":[{\"key\":\"source:music\",\"name\":\"music\",\"description\":\"Mixyard: Music\"}],"
    "\"virtualMics\":[{\"key\":\"output:call\",\"name\":\"call-mic\",\"description\":\"Mixyard Mic: Call\"}],"
    "\"host\":{\"config\":{\"revision\":3},\"generation\":5,\"clockId\":1,\"maxFrames\":8192,"
    "\"missingInput\":\"silence\"}}}";

/* PLAN.host is handed to mx_host_create byte for byte, so the copy must be the
 * exact span of the host object, not a re-serialisation. */
static void test_apply_parse(void) {
    bool has_id;
    char msg[256];
    CHECK(parse(APPLY_OK, &has_id, msg) == NULL);
    CHECK(has_id && cmd->id == 7 && cmd->revision == 3 && cmd->op == MXW_OP_APPLY);
    CHECK(cmd->plan.n_sinks == 1 && strcmp(cmd->plan.sinks[0].description, "Mixyard: Music") == 0);
    CHECK(cmd->plan.n_mics == 1 && cmd->plan.n_captures == 0);
    const char *host = "{\"config\":{\"revision\":3},\"generation\":5,\"clockId\":1,\"maxFrames\":8192,"
                       "\"missingInput\":\"silence\"}";
    CHECK(cmd->plan.host_len == strlen(host) && memcmp(cmd->plan.host_json, host, cmd->plan.host_len) == 0);
    /* stamps must match the host's binding, so these come from PLAN.host */
    CHECK(cmd->plan.host_generation == 5 && cmd->plan.host_revision == 3 && cmd->plan.host_clock_id == 1);
    CHECK(cmd->plan.host_max_frames == 8192);
    CHECK(strcmp(cmd->plan.mics[0].name, "call-mic") == 0);
    bool hid;
    char m2[256];
    CHECK(strcmp(parse("{\"op\":\"apply\",\"id\":1,\"revision\":1,\"plan\":{\"virtualSinks\":[],\"virtualMics\":[],"
                       "\"host\":{\"config\":{\"revision\":3},\"generation\":5,"
                       "\"clockId\":1,\"missingInput\":\"silence\"}}}", &hid, m2), "plan-invalid") == 0); /* no maxFrames */
    /* R2 needs silence-on-missing; the engine default would close the source */
    CHECK(strcmp(parse("{\"op\":\"apply\",\"id\":1,\"revision\":1,\"plan\":{\"virtualSinks\":[],\"virtualMics\":[],"
                       "\"host\":{\"config\":{\"revision\":3},\"generation\":5,"
                       "\"clockId\":1,\"maxFrames\":8192}}}", &hid, m2), "plan-invalid") == 0);
    /* the node-name suffix becomes part of node.name and must be safe */
    CHECK(strcmp(parse("{\"op\":\"apply\",\"id\":1,\"revision\":1,\"plan\":{\"virtualSinks\":[{\"key\":\"source:a\","
                       "\"name\":\"a.b\",\"description\":\"A\"}],\"virtualMics\":[],"
                       "\"host\":{}}}", &hid, m2), "plan-invalid") == 0);
}

/* links replaces the real-device link set; it shares the device entry shape. */
static void test_links_parse(void) {
    bool has_id;
    char msg[256];
    CHECK(parse("{\"op\":\"links\",\"id\":11,\"captures\":[],\"playbacks\":[{\"key\":\"output:spk\","
                "\"nodeSerial\":77,\"nodeName\":\"alsa_output.pci\"}]}", &has_id, msg) == NULL);
    CHECK(cmd->op == MXW_OP_LINKS && cmd->id == 11 && cmd->plan.n_captures == 0 && cmd->plan.n_playbacks == 1);
    CHECK(cmd->plan.playbacks[0].serial == 77);
    CHECK(strcmp(parse("{\"op\":\"links\",\"id\":11,\"captures\":[]}", &has_id, msg), "malformed-request") == 0);
    /* one device per key: two would both feed one engine source */
    CHECK(strcmp(parse("{\"op\":\"links\",\"id\":11,\"captures\":[{\"key\":\"source:m\",\"nodeSerial\":1,"
                       "\"nodeName\":\"x\"},{\"key\":\"source:m\",\"nodeSerial\":2,\"nodeName\":\"y\"}],"
                       "\"playbacks\":[]}", &has_id, msg), "malformed-request") == 0);
    /* ids and serials are exact 64-bit integers: no rounding through double */
    CHECK(parse("{\"op\":\"stop\",\"id\":9007199254740993}", &has_id, msg) == NULL && cmd->id == 9007199254740993ull);
    CHECK(parse("{\"op\":\"stop\",\"id\":18446744073709551615}", &has_id, msg) == NULL &&
          cmd->id == 18446744073709551615ull);
    CHECK(strcmp(parse("{\"op\":\"stop\",\"id\":18446744073709551616}", &has_id, msg), "malformed-request") == 0);
    CHECK(strcmp(parse("{\"op\":\"stop\",\"id\":1.0}", &has_id, msg), "malformed-request") == 0);
    CHECK(strcmp(parse("{\"op\":\"links\",\"id\":11,\"captures\":[],\"playbacks\":[{\"key\":\"source:x\","
                       "\"nodeSerial\":1,\"nodeName\":\"n\"}]}", &has_id, msg), "malformed-request") == 0);
}

/* Unknown fields and ops fail closed and still carry the id when readable, so
 * the runtime gets an answer for that request. */
static void test_fail_closed(void) {
    bool has_id;
    char msg[256];
    CHECK(strcmp(parse("{\"op\":\"apply\",\"id\":1,\"revision\":1,\"plan\":{},\"x\":1}", &has_id, msg),
                 "malformed-request") == 0);
    CHECK(has_id && cmd->id == 1);
    CHECK(strcmp(parse("{\"op\":\"reboot\",\"id\":2}", &has_id, msg), "unknown-op") == 0 && has_id);
    CHECK(strcmp(parse("{\"op\":\"stop\"}", &has_id, msg), "malformed-request") == 0 && !has_id);
    CHECK(strcmp(parse("{\"op\":\"stop\",\"id\":-1}", &has_id, msg), "malformed-request") == 0 && !has_id);
    CHECK(strcmp(parse("{\"op\":\"levels\",\"id\":3,\"verbose\":true}", &has_id, msg), "malformed-request") == 0);
    /* plan field and endpoint field typos */
    CHECK(strcmp(parse("{\"op\":\"apply\",\"id\":1,\"revision\":1,\"plan\":{\"virtualSinks\":[],\"virtualMics\":[],"
                       "\"host\":{},\"extra\":1}}", &has_id, msg),
                 "plan-invalid") == 0);
    CHECK(strcmp(parse("{\"op\":\"apply\",\"id\":1,\"revision\":1,\"plan\":{\"virtualSinks\":[{\"key\":\"source:a\","
                       "\"description\":\"A\",\"serial\":1}],\"virtualMics\":[],"
                       "\"host\":{}}}", &has_id, msg),
                 "plan-invalid") == 0);
    /* a sink key must name a source; real-device links never travel in a PLAN */
    CHECK(strcmp(parse("{\"op\":\"apply\",\"id\":1,\"revision\":1,\"plan\":{\"virtualSinks\":[{\"key\":\"output:a\","
                       "\"description\":\"A\"}],\"virtualMics\":[],\"host\":{}}}",
                       &has_id, msg),
                 "plan-invalid") == 0);
    CHECK(strcmp(parse("{\"op\":\"apply\",\"id\":1,\"revision\":1,\"plan\":{\"virtualSinks\":[],\"virtualMics\":[],"
                       "\"captures\":[{\"key\":\"source:m\",\"nodeSerial\":\"41\",\"nodeName\":\"x\"}],"
                       "\"playbacks\":[],\"host\":{}}}", &has_id, msg),
                 "plan-invalid") == 0);
    /* a missing list is not an empty list */
    CHECK(strcmp(parse("{\"op\":\"apply\",\"id\":1,\"revision\":1,\"plan\":{\"virtualSinks\":[],"
                       "\"host\":{}}}", &has_id, msg),
                 "plan-invalid") == 0);
}

/* The worker rejects non-finite or negative control values itself (contract);
 * JSON cannot carry NaN, so negative and wrong types are the reachable cases.
 * The engine gets exactly the three lists (W2: mx_host_control_v1). */
static void test_control_parse(void) {
    bool has_id;
    char msg[256];
    CHECK(parse("{\"op\":\"control\",\"id\":4,\"revision\":9,\"sends\":[{\"source\":\"a\",\"mix\":\"m\",\"gain\":0.5,"
                "\"mute\":false}],\"outputs\":[{\"output\":\"o\",\"gain\":0,\"mute\":true}]}",
                &has_id, msg) == NULL);
    CHECK(cmd->op == MXW_OP_CONTROL && cmd->revision == 9 && cmd->control.n_sends == 1);
    CHECK(cmd->control.sends[0].gain == 0.5 && strcmp(cmd->control.sends[0].b, "m") == 0);
    CHECK(cmd->control.n_outputs == 1 && cmd->control.outputs[0].mute);
    const char *payload = "{\"sends\":[{\"source\":\"a\",\"mix\":\"m\",\"gain\":0.5,\"mute\":false}],"
                          "\"outputs\":[{\"output\":\"o\",\"gain\":0,\"mute\":true}]}";
    CHECK(cmd->control.payload && strcmp(cmd->control.payload, payload) == 0);
    CHECK(strcmp(parse("{\"op\":\"control\",\"id\":4,\"revision\":9,\"outputs\":[{\"output\":\"o\",\"gain\":-0.1,"
                       "\"mute\":false}]}", &has_id, msg), "control-invalid") == 0);
    CHECK(strcmp(parse("{\"op\":\"control\",\"id\":4,\"revision\":9,\"mixes\":[{\"mix\":\"m\",\"gain\":1,\"mute\":1}]}",
                       &has_id, msg), "control-invalid") == 0);
    CHECK(strcmp(parse("{\"op\":\"control\",\"id\":4,\"revision\":9,\"sends\":[{\"source\":\"a\",\"gain\":1,"
                       "\"mute\":false}]}", &has_id, msg), "control-invalid") == 0); /* send without mix */
    CHECK(strcmp(parse("{\"op\":\"control\",\"id\":4,\"revision\":9,\"mixes\":[{\"mix\":\"m\",\"mute\":true}]}",
                       &has_id, msg), "control-invalid") == 0); /* gain is required */
    CHECK(strcmp(parse("{\"op\":\"control\",\"id\":4,\"revision\":9,\"mixes\":[]}", &has_id, msg),
                 "control-invalid") == 0); /* changes nothing */
}

/* Instance and node-name suffixes go into node.name unescaped. */
static void test_safe_ids(void) {
    CHECK(mxw_safe_id("Music_1-x") && mxw_safe_id("h0123456789abcdef"));
    CHECK(!mxw_safe_id("a.b") && !mxw_safe_id("") && !mxw_safe_id("a b"));
    char long_id[66];
    memset(long_id, 'a', 65);
    long_id[65] = 0;
    CHECK(!mxw_safe_id(long_id));
}

static void spec(struct mxw_port_spec *s, const char *key, uint32_t ch) {
    memset(s, 0, sizeof *s);
    strcpy(s->key, key);
    s->channels = ch;
    strcpy(s->labels[0], ch == 1 ? "MONO" : "FL");
    if (ch == 2) strcpy(s->labels[1], "FR");
}

/* Ports come from the engine host; endpoints may only name existing ports of
 * the right direction, and a port topology change must force a new filter. */
static void test_plan_against_host(void) {
    bool has_id;
    char msg[256];
    CHECK(parse(APPLY_OK, &has_id, msg) == NULL);
    struct mxw_port_spec src[2], out[1];
    spec(&src[0], "source:music", 2);
    spec(&src[1], "source:mic", 2);
    spec(&out[0], "output:call", 1);
    CHECK(mxw_check_plan(&cmd->plan, src, 2, out, 1) == NULL);
    /* a mic source has an engine source but no virtual endpoint */
    CHECK(mxw_check_plan(&cmd->plan, &src[0], 1, out, 1) == NULL);
    CHECK(mxw_check_plan(&cmd->plan, &src[1], 1, out, 1) != NULL); /* sink without source */
    CHECK(mxw_check_plan(&cmd->plan, src, 2, out, 0) != NULL);     /* mic without output */
    /* a sink key listed twice */
    cmd->plan.n_sinks = 2;
    cmd->plan.sinks[1] = cmd->plan.sinks[0];
    strcpy(cmd->plan.sinks[1].name, "music2");
    CHECK(mxw_check_plan(&cmd->plan, src, 2, out, 1) != NULL);
    cmd->plan.n_sinks = 1;
    /* virtual sinks are stereo FL/FR (contract: channel mapping) */
    spec(&src[0], "source:music", 1);
    CHECK(mxw_check_plan(&cmd->plan, src, 2, out, 1) != NULL);
    spec(&src[0], "source:music", 2);
    /* two virtual mics may not share a node name */
    cmd->plan.n_mics = 2;
    cmd->plan.mics[1] = cmd->plan.mics[0];
    strcpy(cmd->plan.mics[1].key, "output:other");
    struct mxw_port_spec out2[2];
    out2[0] = out[0];
    spec(&out2[1], "output:other", 2);
    CHECK(mxw_check_plan(&cmd->plan, src, 2, out2, 2) != NULL);
    cmd->plan.n_mics = 1;

    struct mxw_port_spec other[2];
    spec(&other[0], "source:music", 2);
    spec(&other[1], "source:mic", 1);
    CHECK(mxw_same_ports(src, 2, src, 2));
    CHECK(!mxw_same_ports(src, 2, other, 2));
    CHECK(!mxw_same_ports(src, 2, src, 1));

    struct mxw_port_spec p;
    const char *info = "{\"observedId\":\"source:music\",\"encoding\":\"f32-le\",\"sampleRateHz\":48000,"
                       "\"channels\":[\"FL\",\"FR\"],\"mapping\":[\"FL\",\"FR\"]}";
    CHECK(mxw_parse_port_info(info, strlen(info), true, 48000, &p, msg, sizeof msg) == 0);
    CHECK(p.channels == 2 && strcmp(p.labels[1], "FR") == 0);
    CHECK(mxw_parse_port_info(info, strlen(info), true, 44100, &p, msg, sizeof msg) == -1);
    CHECK(mxw_parse_port_info(info, strlen(info), false, 48000, &p, msg, sizeof msg) == -1); /* wrong prefix */
    const char *s16 = "{\"observedId\":\"source:x\",\"encoding\":\"s16-le\",\"sampleRateHz\":48000,"
                      "\"channels\":[\"FL\"],\"mapping\":[\"FL\"]}";
    CHECK(mxw_parse_port_info(s16, strlen(s16), true, 48000, &p, msg, sizeof msg) == -1);
}

/* R2: chunks seen on 1.0.5/1.4.x include EMPTY monitor chunks, 32 KiB chunks
 * larger than the cycle and missing buffers during link setup. None may read
 * outside [offset, maxsize) or beyond the cycle. */
static void test_chunk_clamp(void) {
    CHECK(mxw_chunk_frames(true, false, 0, 4096, 32768, 1024) == 1024);
    CHECK(mxw_chunk_frames(true, false, 0, 32768, 32768, 256) == 256);   /* oversized chunk */
    CHECK(mxw_chunk_frames(true, false, 0, 2048, 32768, 1024) == 512);   /* short chunk */
    CHECK(mxw_chunk_frames(true, false, 30000, 8192, 32768, 1024) == 692); /* clamp to maxsize-offset */
    CHECK(mxw_chunk_frames(true, false, 40000, 4096, 32768, 1024) == 0); /* offset past mapping */
    CHECK(mxw_chunk_frames(true, true, 0, 4096, 32768, 1024) == 0);      /* EMPTY/CORRUPTED */
    CHECK(mxw_chunk_frames(false, false, 0, 4096, 32768, 1024) == 0);    /* no data pointer */
    CHECK(mxw_chunk_frames(true, false, 0, 4095, 4096, 2048) == 1023);   /* partial float dropped */
}

static void test_versions(void) {
    uint32_t a[3], b[3];
    CHECK(mxw_parse_version("1.0.5", a) == 0 && a[0] == 1 && a[2] == 5);
    CHECK(mxw_parse_version("1.4.10", b) == 0);
    CHECK(mxw_version_cmp(a, b) < 0 && mxw_version_cmp(b, a) > 0 && mxw_version_cmp(a, a) == 0);
    CHECK(mxw_parse_version("1.4", a) == -1);
}

/* A quantum above the engine's maxFrames (quantum-limit 16384 vs maxFrames
 * 8192) is processed as consecutive blocks that cover the cycle exactly, each
 * within the engine cap, with capture times advancing by the block offset and
 * one deadline at the end of the cycle. */
static void test_blocks(void) {
    struct mxw_block b[8];
    CHECK(mxw_blocks(1024, 8192, b, 8) == 1 && b[0].offset == 0 && b[0].frames == 1024);
    CHECK(mxw_blocks(8192, 8192, b, 8) == 1 && b[0].frames == 8192);
    CHECK(mxw_blocks(16384, 8192, b, 8) == 2 && b[1].offset == 8192 && b[1].frames == 8192);
    size_t n = mxw_blocks(20000, 8192, b, 8);
    CHECK(n == 3 && b[2].offset == 16384 && b[2].frames == 3616);
    uint32_t covered = 0;
    for (size_t i = 0; i < n; i++) {
        CHECK(b[i].offset == covered && b[i].frames <= 8192 && b[i].frames > 0);
        covered += b[i].frames;
    }
    CHECK(covered == 20000);
    CHECK(mxw_blocks(0, 8192, b, 8) == 0);
    CHECK(mxw_blocks(65536, 1024, b, 8) == 0); /* would need 64 blocks */
    uint64_t last = 0, cap0, dl0, cap1, dl1, cap2, dl2;
    mxw_block_times(1000000000ull, 16384, 48000, 0, &last, &cap0, &dl0);
    mxw_block_times(1000000000ull, 16384, 48000, 8192, &last, &cap1, &dl1);
    CHECK(cap0 == 1000000000ull && cap1 == 1000000000ull + 170666666ull);
    CHECK(dl0 == dl1 && dl0 == 1000000000ull + 341333333ull);
    /* seen on PipeWire 1.0.5: the next cycle starts before the previous
     * second block's capture time; the engine would call that stale */
    mxw_block_times(1000000000ull + 100000000ull, 16384, 48000, 0, &last, &cap2, &dl2);
    CHECK(cap2 == cap1 && dl2 >= cap2 && last == cap1);
}

int main(void) {
    cmd = calloc(1, sizeof *cmd);
    if (!cmd) return 2;
    test_json_strictness();
    test_apply_parse();
    test_fail_closed();
    test_control_parse();
    test_safe_ids();
    test_links_parse();
    test_plan_against_host();
    test_chunk_clamp();
    test_versions();
    test_blocks();
    mxw_command_clear(cmd);
    free(cmd);
    if (failures) {
        fprintf(stderr, "%d check(s) failed\n", failures);
        return 1;
    }
    printf("unit: ok\n");
    return 0;
}
