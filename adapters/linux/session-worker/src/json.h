/* SPDX-License-Identifier: MIT */
/* Strict RFC 8259 JSON reader and a small writer for the worker protocol.
 * The reader rejects duplicate object keys, invalid UTF-8, lone surrogates,
 * trailing data and nesting deeper than MXJ_MAX_DEPTH. Every value records
 * its raw byte span so a sub-object (PLAN.host) can be passed on verbatim. */
#ifndef MXW_JSON_H
#define MXW_JSON_H
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#define MXJ_MAX_DEPTH 64

enum mxj_type { MXJ_NULL, MXJ_BOOL, MXJ_NUMBER, MXJ_STRING, MXJ_ARRAY, MXJ_OBJECT };

struct mxj_value {
    enum mxj_type type;
    size_t start, end;      /* raw span [start, end) in the parsed text */
    bool boolean;
    double number;
    bool is_integer;        /* number written without fraction/exponent */
    bool has_u64;           /* non-negative integer that fits uint64_t exactly */
    uint64_t u64;
    char *string;           /* decoded, NUL-terminated (may contain no NUL: rejected) */
    size_t string_len;
    char *key;              /* member name when this value is an object member */
    size_t key_len;
    size_t count;           /* children of an array/object */
    struct mxj_value *child, *next;
};

/* Returns NULL and fills err on failure. Free with mxj_free. */
struct mxj_value *mxj_parse(const char *text, size_t len, char *err, size_t errcap);
void mxj_free(struct mxj_value *v);

/* Object member lookup; NULL when absent or v is not an object. */
const struct mxj_value *mxj_get(const struct mxj_value *v, const char *key);
/* True when every member name of object v is in the NULL-terminated list. */
bool mxj_only_keys(const struct mxj_value *v, const char *const *allowed, const char **unknown);
/* Exact non-negative integer (parsed from the text, not via double). */
bool mxj_get_u64(const struct mxj_value *v, uint64_t *out);

/* Growable output buffer. On allocation failure the buffer is marked failed
 * and further appends are ignored. */
struct mxb {
    char *data;
    size_t len, cap;
    bool failed;
};
void mxb_init(struct mxb *b);
void mxb_free(struct mxb *b);
void mxb_raw(struct mxb *b, const char *s, size_t n);
void mxb_str(struct mxb *b, const char *s);       /* raw C string */
void mxb_json_string(struct mxb *b, const char *s, size_t n); /* quoted + escaped */
void mxb_u64(struct mxb *b, uint64_t v);
void mxb_double(struct mxb *b, double v);         /* exact round trip; non-finite writes null */
#endif
