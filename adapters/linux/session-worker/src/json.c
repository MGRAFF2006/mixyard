/* SPDX-License-Identifier: MIT */
#include "json.h"

#include <errno.h>
#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

struct parser {
    const char *s;
    size_t len, pos;
    char *err;
    size_t errcap;
    bool failed;
};

static void fail(struct parser *p, const char *msg) {
    if (p->failed)
        return;
    p->failed = true;
    if (p->errcap)
        snprintf(p->err, p->errcap, "%s at byte %zu", msg, p->pos);
}

static void skip_ws(struct parser *p) {
    while (p->pos < p->len) {
        char c = p->s[p->pos];
        if (c != ' ' && c != '\t' && c != '\n' && c != '\r')
            break;
        p->pos++;
    }
}

static struct mxj_value *new_value(struct parser *p, enum mxj_type t) {
    struct mxj_value *v = calloc(1, sizeof *v);
    if (!v) {
        fail(p, "out of memory");
        return NULL;
    }
    v->type = t;
    v->start = p->pos;
    return v;
}

void mxj_free(struct mxj_value *v) {
    while (v) {
        struct mxj_value *next = v->next;
        mxj_free(v->child);
        free(v->string);
        free(v->key);
        free(v);
        v = next;
    }
}

static int hex4(struct parser *p, uint32_t *out) {
    if (p->len - p->pos < 4)
        return -1;
    uint32_t v = 0;
    for (int i = 0; i < 4; i++) {
        char c = p->s[p->pos + i];
        v <<= 4;
        if (c >= '0' && c <= '9') v |= (uint32_t)(c - '0');
        else if (c >= 'a' && c <= 'f') v |= (uint32_t)(c - 'a' + 10);
        else if (c >= 'A' && c <= 'F') v |= (uint32_t)(c - 'A' + 10);
        else return -1;
    }
    p->pos += 4;
    *out = v;
    return 0;
}

static size_t put_utf8(char *dst, uint32_t cp) {
    if (cp < 0x80) { dst[0] = (char)cp; return 1; }
    if (cp < 0x800) {
        dst[0] = (char)(0xC0 | (cp >> 6));
        dst[1] = (char)(0x80 | (cp & 0x3F));
        return 2;
    }
    if (cp < 0x10000) {
        dst[0] = (char)(0xE0 | (cp >> 12));
        dst[1] = (char)(0x80 | ((cp >> 6) & 0x3F));
        dst[2] = (char)(0x80 | (cp & 0x3F));
        return 3;
    }
    dst[0] = (char)(0xF0 | (cp >> 18));
    dst[1] = (char)(0x80 | ((cp >> 12) & 0x3F));
    dst[2] = (char)(0x80 | ((cp >> 6) & 0x3F));
    dst[3] = (char)(0x80 | (cp & 0x3F));
    return 4;
}

/* Length of one valid UTF-8 sequence at s (RFC 3629, no overlongs or
 * surrogates), or 0 when invalid. */
static size_t utf8_seq(const unsigned char *s, size_t avail) {
    unsigned char c = s[0];
    if (c < 0x80) return 1;
    size_t n;
    uint32_t cp;
    if (c >= 0xC2 && c <= 0xDF) { n = 2; cp = c & 0x1F; }
    else if (c >= 0xE0 && c <= 0xEF) { n = 3; cp = c & 0x0F; }
    else if (c >= 0xF0 && c <= 0xF4) { n = 4; cp = c & 0x07; }
    else return 0;
    if (avail < n) return 0;
    for (size_t i = 1; i < n; i++) {
        if ((s[i] & 0xC0) != 0x80) return 0;
        cp = (cp << 6) | (s[i] & 0x3F);
    }
    if ((n == 3 && cp < 0x800) || (n == 4 && (cp < 0x10000 || cp > 0x10FFFF)))
        return 0;
    if (cp >= 0xD800 && cp <= 0xDFFF) return 0;
    return n;
}

/* Parses a string at p->pos (which is '"'); returns malloc'd decoded text. */
static char *parse_string(struct parser *p, size_t *out_len) {
    p->pos++; /* opening quote */
    /* Decoded output is never longer than the raw text. */
    size_t start = p->pos;
    size_t raw_end = start;
    while (raw_end < p->len && p->s[raw_end] != '"') {
        if (p->s[raw_end] == '\\') raw_end++;
        raw_end++;
    }
    if (raw_end >= p->len) {
        fail(p, "unterminated string");
        return NULL;
    }
    char *out = malloc(raw_end - start + 1);
    if (!out) {
        fail(p, "out of memory");
        return NULL;
    }
    size_t n = 0;
    while (p->pos < p->len) {
        unsigned char c = (unsigned char)p->s[p->pos];
        if (c == '"') {
            p->pos++;
            out[n] = 0;
            *out_len = n;
            return out;
        }
        if (c < 0x20) {
            fail(p, "control character in string");
            break;
        }
        if (c == '\\') {
            p->pos++;
            if (p->pos >= p->len) { fail(p, "bad escape"); break; }
            char e = p->s[p->pos++];
            switch (e) {
            case '"': out[n++] = '"'; break;
            case '\\': out[n++] = '\\'; break;
            case '/': out[n++] = '/'; break;
            case 'b': out[n++] = '\b'; break;
            case 'f': out[n++] = '\f'; break;
            case 'n': out[n++] = '\n'; break;
            case 'r': out[n++] = '\r'; break;
            case 't': out[n++] = '\t'; break;
            case 'u': {
                uint32_t cp;
                if (hex4(p, &cp) < 0) { fail(p, "bad \\u escape"); goto error; }
                if (cp >= 0xD800 && cp <= 0xDBFF) {
                    uint32_t lo;
                    if (p->len - p->pos < 2 || p->s[p->pos] != '\\' || p->s[p->pos + 1] != 'u') {
                        fail(p, "lone surrogate");
                        goto error;
                    }
                    p->pos += 2;
                    if (hex4(p, &lo) < 0 || lo < 0xDC00 || lo > 0xDFFF) {
                        fail(p, "lone surrogate");
                        goto error;
                    }
                    cp = 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00);
                } else if (cp >= 0xDC00 && cp <= 0xDFFF) {
                    fail(p, "lone surrogate");
                    goto error;
                }
                if (cp == 0) { fail(p, "NUL in string"); goto error; }
                n += put_utf8(out + n, cp);
                break;
            }
            default:
                fail(p, "bad escape");
                goto error;
            }
            continue;
        }
        size_t k = utf8_seq((const unsigned char *)p->s + p->pos, p->len - p->pos);
        if (!k) { fail(p, "invalid UTF-8"); break; }
        memcpy(out + n, p->s + p->pos, k);
        n += k;
        p->pos += k;
    }
error:
    free(out);
    return NULL;
}

static bool is_digit(char c) { return c >= '0' && c <= '9'; }

static void parse_number(struct parser *p, struct mxj_value *v) {
    size_t s = p->pos;
    bool integer = true;
    if (p->s[p->pos] == '-') p->pos++;
    if (p->pos >= p->len) { fail(p, "bad number"); return; }
    if (p->s[p->pos] == '0') {
        p->pos++;
    } else if (is_digit(p->s[p->pos])) {
        while (p->pos < p->len && is_digit(p->s[p->pos])) p->pos++;
    } else {
        fail(p, "bad number");
        return;
    }
    if (p->pos < p->len && p->s[p->pos] == '.') {
        integer = false;
        p->pos++;
        if (p->pos >= p->len || !is_digit(p->s[p->pos])) { fail(p, "bad number"); return; }
        while (p->pos < p->len && is_digit(p->s[p->pos])) p->pos++;
    }
    if (p->pos < p->len && (p->s[p->pos] == 'e' || p->s[p->pos] == 'E')) {
        integer = false;
        p->pos++;
        if (p->pos < p->len && (p->s[p->pos] == '+' || p->s[p->pos] == '-')) p->pos++;
        if (p->pos >= p->len || !is_digit(p->s[p->pos])) { fail(p, "bad number"); return; }
        while (p->pos < p->len && is_digit(p->s[p->pos])) p->pos++;
    }
    char buf[64];
    size_t n = p->pos - s;
    if (n >= sizeof buf) { fail(p, "number too long"); return; }
    memcpy(buf, p->s + s, n);
    buf[n] = 0;
    v->number = strtod(buf, NULL);
    if (!isfinite(v->number)) { fail(p, "number out of range"); return; }
    v->is_integer = integer;
    if (integer && buf[0] != '-') {
        errno = 0;
        unsigned long long u = strtoull(buf, NULL, 10);
        if (errno == 0) {
            v->has_u64 = true;
            v->u64 = u;
        }
    }
}

static bool literal(struct parser *p, const char *word) {
    size_t n = strlen(word);
    if (p->len - p->pos < n || memcmp(p->s + p->pos, word, n) != 0)
        return false;
    p->pos += n;
    return true;
}

static struct mxj_value *parse_value(struct parser *p, int depth);

static struct mxj_value *parse_container(struct parser *p, int depth, bool object) {
    struct mxj_value *v = new_value(p, object ? MXJ_OBJECT : MXJ_ARRAY);
    if (!v) return NULL;
    char close = object ? '}' : ']';
    p->pos++;
    skip_ws(p);
    struct mxj_value **tail = &v->child;
    if (p->pos < p->len && p->s[p->pos] == close) {
        p->pos++;
        v->end = p->pos;
        return v;
    }
    for (;;) {
        char *key = NULL;
        size_t key_len = 0;
        if (object) {
            skip_ws(p);
            if (p->pos >= p->len || p->s[p->pos] != '"') { fail(p, "expected member name"); break; }
            key = parse_string(p, &key_len);
            if (!key) break;
            for (struct mxj_value *m = v->child; m; m = m->next) {
                if (m->key_len == key_len && memcmp(m->key, key, key_len) == 0) {
                    fail(p, "duplicate member name");
                    break;
                }
            }
            if (p->failed) { free(key); break; }
            skip_ws(p);
            if (p->pos >= p->len || p->s[p->pos] != ':') { free(key); fail(p, "expected ':'"); break; }
            p->pos++;
        }
        struct mxj_value *child = parse_value(p, depth + 1);
        if (!child) { free(key); break; }
        child->key = key;
        child->key_len = key_len;
        *tail = child;
        tail = &child->next;
        v->count++;
        skip_ws(p);
        if (p->pos >= p->len) { fail(p, "unterminated container"); break; }
        char c = p->s[p->pos++];
        if (c == close) {
            v->end = p->pos;
            return v;
        }
        if (c != ',') { p->pos--; fail(p, "expected ',' or close"); break; }
    }
    mxj_free(v);
    return NULL;
}

static struct mxj_value *parse_value(struct parser *p, int depth) {
    if (depth > MXJ_MAX_DEPTH) { fail(p, "nesting too deep"); return NULL; }
    skip_ws(p);
    if (p->pos >= p->len) { fail(p, "unexpected end"); return NULL; }
    char c = p->s[p->pos];
    struct mxj_value *v;
    switch (c) {
    case '{': return parse_container(p, depth, true);
    case '[': return parse_container(p, depth, false);
    case '"':
        v = new_value(p, MXJ_STRING);
        if (!v) return NULL;
        v->string = parse_string(p, &v->string_len);
        if (!v->string) { free(v); return NULL; }
        break;
    case 't': case 'f': case 'n':
        v = new_value(p, c == 'n' ? MXJ_NULL : MXJ_BOOL);
        if (!v) return NULL;
        if (literal(p, "true")) v->boolean = true;
        else if (literal(p, "false")) v->boolean = false;
        else if (!literal(p, "null")) { fail(p, "bad literal"); free(v); return NULL; }
        break;
    default:
        if (c != '-' && !is_digit(c)) { fail(p, "unexpected character"); return NULL; }
        v = new_value(p, MXJ_NUMBER);
        if (!v) return NULL;
        parse_number(p, v);
        if (p->failed) { free(v); return NULL; }
        break;
    }
    v->end = p->pos;
    return v;
}

struct mxj_value *mxj_parse(const char *text, size_t len, char *err, size_t errcap) {
    struct parser p = { .s = text, .len = len, .err = err, .errcap = errcap };
    if (errcap) err[0] = 0;
    struct mxj_value *v = parse_value(&p, 0);
    if (!v) {
        if (!p.failed) fail(&p, "parse error");
        return NULL;
    }
    skip_ws(&p);
    if (p.pos != p.len) {
        fail(&p, "trailing data");
        mxj_free(v);
        return NULL;
    }
    return v;
}

const struct mxj_value *mxj_get(const struct mxj_value *v, const char *key) {
    if (!v || v->type != MXJ_OBJECT) return NULL;
    size_t n = strlen(key);
    for (const struct mxj_value *m = v->child; m; m = m->next)
        if (m->key_len == n && memcmp(m->key, key, n) == 0) return m;
    return NULL;
}

bool mxj_only_keys(const struct mxj_value *v, const char *const *allowed, const char **unknown) {
    for (const struct mxj_value *m = v->child; m; m = m->next) {
        bool ok = false;
        for (const char *const *a = allowed; *a; a++) {
            if (strlen(*a) == m->key_len && memcmp(*a, m->key, m->key_len) == 0) { ok = true; break; }
        }
        if (!ok) {
            if (unknown) *unknown = m->key;
            return false;
        }
    }
    return true;
}

bool mxj_get_u64(const struct mxj_value *v, uint64_t *out) {
    if (!v || v->type != MXJ_NUMBER || !v->has_u64) return false;
    *out = v->u64;
    return true;
}

void mxb_init(struct mxb *b) { memset(b, 0, sizeof *b); }

void mxb_free(struct mxb *b) {
    free(b->data);
    mxb_init(b);
}

void mxb_raw(struct mxb *b, const char *s, size_t n) {
    if (b->failed) return;
    if (b->len + n + 1 > b->cap) {
        size_t cap = b->cap ? b->cap : 256;
        while (cap < b->len + n + 1) cap *= 2;
        char *d = realloc(b->data, cap);
        if (!d) { b->failed = true; return; }
        b->data = d;
        b->cap = cap;
    }
    memcpy(b->data + b->len, s, n);
    b->len += n;
    b->data[b->len] = 0;
}

void mxb_str(struct mxb *b, const char *s) { mxb_raw(b, s, strlen(s)); }

void mxb_json_string(struct mxb *b, const char *s, size_t n) {
    mxb_raw(b, "\"", 1);
    for (size_t i = 0; i < n; i++) {
        unsigned char c = (unsigned char)s[i];
        char esc[8];
        if (c == '"') mxb_raw(b, "\\\"", 2);
        else if (c == '\\') mxb_raw(b, "\\\\", 2);
        else if (c == '\n') mxb_raw(b, "\\n", 2);
        else if (c == '\r') mxb_raw(b, "\\r", 2);
        else if (c == '\t') mxb_raw(b, "\\t", 2);
        else if (c < 0x20) {
            snprintf(esc, sizeof esc, "\\u%04x", c);
            mxb_raw(b, esc, 6);
        } else {
            mxb_raw(b, (const char *)&s[i], 1);
        }
    }
    mxb_raw(b, "\"", 1);
}

void mxb_u64(struct mxb *b, uint64_t v) {
    char t[32];
    int n = snprintf(t, sizeof t, "%llu", (unsigned long long)v);
    mxb_raw(b, t, (size_t)n);
}

void mxb_double(struct mxb *b, double v) {
    if (!isfinite(v)) { mxb_str(b, "null"); return; }
    char t[40];
    int n = snprintf(t, sizeof t, "%.17g", v); /* round-trips every double exactly */
    mxb_raw(b, t, (size_t)n);
}
