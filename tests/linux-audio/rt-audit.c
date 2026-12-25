// rt-audit: an LD_PRELOAD library that records what must never happen on a
// PipeWire data (real-time) thread of the process it is loaded into:
//
//   alloc  malloc, calloc, realloc, free and the aligned variants
//   wait   a futex wait through syscall(2) (how Rust's std and parking_lot
//          block on a contended lock or a channel), sched_yield (parking_lot
//          spinning on a held lock), nanosleep/clock_nanosleep/usleep, a
//          pthread mutex, rwlock or semaphore another thread holds (tried
//          first; only a failed try counts), and any pthread condition wait
//   wake   a futex wake or requeue through syscall(2): how Rust's std and
//          parking_lot hand work to a thread waiting on a lock, condvar,
//          std channel or thread park, so such a send shows here even when
//          it neither allocates nor blocks. A tokio worker parked in its I/O
//          driver is woken through an eventfd write instead, which this does
//          not see.
//
// What it cannot see: glibc's own futex calls (made inside glibc, not through
// the hooked symbols, other than the pthread calls above), lock-free code that
// spins without yielding, other system calls (write, read, ioctl: PipeWire's
// own graph signalling uses them), and anything uncontended: a lock that is
// free when taken costs an atomic operation and leaves no trace. A lock the
// callback shares with the control side is therefore found by contention
// (case 17 forces it), not by its mere use.
//
// It does not know which code made the call: everything on the thread counts,
// PipeWire's own work included. It is a test instrument for the headless
// audio suite (run.sh); it is never built into or shipped with Mixyard.
//
// A data thread is one PipeWire names with pthread_setname_np: "pw-data-loop"
// in PipeWire 1.0, "data-loop.N" in later versions. It is audited from its
// loop's first epoll_wait until it exits; its start-up before that is not.
// Each event is one line in the file $MIXYARD_RT_AUDIT_LOG:
//
//   event KIND MONOTONIC_NS TID ADDR ADDR ...   (return addresses, at most 24)
//
// plus "ready PID" when the library loads (the suite checks it is the daemon's
// and the only one), "rt-thread SLOT NAME" when a data thread is named
// ("rt-overflow NAME" if more than 16 are alive at once, which fails), and
// every second per data thread "alive TID MONOTONIC_NS EPOLL_WAITS", so the
// suite can tell a running thread from one the audit cannot see. Only the
// first 200 events of a thread carry a backtrace; all are counted.
//
// Build: cc -O2 -shared -fPIC -o rt-audit.so rt-audit.c -ldl -lpthread
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <execinfo.h>
#include <fcntl.h>
#include <linux/futex.h>
#include <pthread.h>
#include <sched.h>
#include <semaphore.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

// glibc's own allocator entry points: calling them avoids dlsym (which can
// allocate) inside the allocation hooks.
extern void *__libc_malloc(size_t);
extern void *__libc_calloc(size_t, size_t);
extern void *__libc_realloc(void *, size_t);
extern void __libc_free(void *);
extern void *__libc_memalign(size_t, size_t);

#define MAX_RT_THREADS 16
#define MAX_TRACE 24
#define TRACED_EVENTS 200

// The data threads alive now; 0 is a free slot. A thread frees its slot when
// it exits (rt_exit), so a later thread that reuses its pthread_t is not taken
// for it, and a daemon that makes many PipeWire contexts never runs out.
static _Atomic(pthread_t) rt_threads[MAX_RT_THREADS];
static pthread_key_t rt_key;
static int log_fd = -1;

static long (*real_syscall)(long, ...);
static int (*real_sched_yield)(void);
static int (*real_nanosleep)(const struct timespec *, struct timespec *);
static int (*real_clock_nanosleep)(clockid_t, int, const struct timespec *, struct timespec *);
static int (*real_usleep)(useconds_t);
static int (*real_setname)(pthread_t, const char *);
static int (*real_epoll_wait)(int, struct epoll_event *, int, int);
static int (*real_mutex_lock)(pthread_mutex_t *);
static int (*real_mutex_trylock)(pthread_mutex_t *);
static int (*real_rdlock)(pthread_rwlock_t *);
static int (*real_tryrdlock)(pthread_rwlock_t *);
static int (*real_wrlock)(pthread_rwlock_t *);
static int (*real_trywrlock)(pthread_rwlock_t *);
static int (*real_cond_wait)(pthread_cond_t *, pthread_mutex_t *);
static int (*real_cond_timedwait)(pthread_cond_t *, pthread_mutex_t *, const struct timespec *);
static int (*real_sem_wait)(sem_t *);
static int (*real_sem_trywait)(sem_t *);

// The next definition of NAME, looked up on first use: a hook may run before
// the constructor (another library's constructor taking a lock).
#define REAL(var, name) \
    do { if (!var) var = dlsym(RTLD_NEXT, name); } while (0)

static __thread int in_hook;
static __thread int rt_cached; // 1 once this thread is known to be a data thread
static __thread unsigned long traced;
static __thread unsigned long epoll_waits;
static __thread uint64_t last_alive_ns;

static uint64_t now_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000000000u + (uint64_t)ts.tv_nsec;
}

static int is_rt(void) {
    if (rt_cached) return 1;
    pthread_t self = pthread_self();
    for (int i = 0; i < MAX_RT_THREADS; i++) {
        if (pthread_equal(atomic_load(&rt_threads[i]), self)) {
            rt_cached = 1;
            // rt_exit frees the slot when this thread exits (no allocation:
            // the key is one of the first 32).
            pthread_setspecific(rt_key, (void *)1);
            return 1;
        }
    }
    return 0;
}

// A data thread is exiting: free its slot. (Runs after the thread's C++ and
// Rust thread-local destructors, which are still audited.)
static void rt_exit(void *unused) {
    (void)unused;
    pthread_t self = pthread_self();
    for (int i = 0; i < MAX_RT_THREADS; i++) {
        pthread_t t = atomic_load(&rt_threads[i]);
        if (t && pthread_equal(t, self)) atomic_store(&rt_threads[i], (pthread_t)0);
    }
    rt_cached = 0;
}

// Minimal formatting without stdio (which may allocate).
static char *put_str(char *p, const char *s) {
    while (*s) *p++ = *s++;
    return p;
}
static char *put_u64(char *p, uint64_t v) {
    char tmp[24];
    int n = 0;
    do { tmp[n++] = (char)('0' + v % 10); v /= 10; } while (v);
    while (n) *p++ = tmp[--n];
    return p;
}
static char *put_hex(char *p, uintptr_t v) {
    static const char digits[] = "0123456789abcdef";
    char tmp[20];
    int n = 0;
    do { tmp[n++] = digits[v & 15]; v >>= 4; } while (v);
    p = put_str(p, "0x");
    while (n) *p++ = tmp[--n];
    return p;
}

static void write_line(const char *buf, size_t len) {
    if (log_fd < 0) return;
    while (len) {
        ssize_t w = write(log_fd, buf, len);
        if (w <= 0) return;
        buf += w;
        len -= (size_t)w;
    }
}

static void record(const char *kind) {
    in_hook = 1;
    char line[64 + MAX_TRACE * 20];
    char *p = line;
    p = put_str(p, "event ");
    p = put_str(p, kind);
    *p++ = ' ';
    p = put_u64(p, now_ns());
    *p++ = ' ';
    p = put_u64(p, (uint64_t)gettid());
    if (traced < TRACED_EVENTS) {
        traced++;
        void *frames[MAX_TRACE + 2];
        int n = backtrace(frames, MAX_TRACE + 2);
        // Skip record() and the hook itself.
        for (int i = 2; i < n; i++) {
            *p++ = ' ';
            p = put_hex(p, (uintptr_t)frames[i]);
        }
    }
    *p++ = '\n';
    write_line(line, (size_t)(p - line));
    in_hook = 0;
}

// A data thread counts from its loop's first wait on: before that it carries no audio, and
// PipeWire's module-rt has each new thread take a lock its creator holds, once.
static int is_audited(void) {
    return is_rt() && epoll_waits > 0;
}

#define CHECK(kind) \
    do { if (!in_hook && is_audited()) record(kind); } while (0)

void *malloc(size_t size) {
    CHECK("alloc");
    return __libc_malloc(size);
}

void *calloc(size_t n, size_t size) {
    CHECK("alloc");
    return __libc_calloc(n, size);
}

void *realloc(void *ptr, size_t size) {
    CHECK("alloc");
    return __libc_realloc(ptr, size);
}

void free(void *ptr) {
    if (ptr) CHECK("alloc");
    __libc_free(ptr);
}

int posix_memalign(void **out, size_t align, size_t size) {
    CHECK("alloc");
    void *p = __libc_memalign(align, size);
    if (!p) return ENOMEM;
    *out = p;
    return 0;
}

void *aligned_alloc(size_t align, size_t size) {
    CHECK("alloc");
    return __libc_memalign(align, size);
}

void *memalign(size_t align, size_t size) {
    CHECK("alloc");
    return __libc_memalign(align, size);
}

// Forwards six arguments whatever the call passed, as glibc's own syscall()
// does: on the x86-64 and aarch64 ABIs the extra ones are unused register or
// stack values, which the kernel ignores for a call that takes fewer. (C
// leaves reading absent variadic arguments undefined; this is a test shim
// for those two ABIs.)
long syscall(long number, ...) {
    va_list ap;
    va_start(ap, number);
    long a[6];
    for (int i = 0; i < 6; i++) a[i] = va_arg(ap, long);
    va_end(ap);
    if (number == SYS_futex) {
        int op = (int)a[1] & FUTEX_CMD_MASK;
        if (op == FUTEX_WAIT || op == FUTEX_WAIT_BITSET || op == FUTEX_LOCK_PI ||
            op == FUTEX_WAIT_REQUEUE_PI)
            CHECK("wait");
        else if (op == FUTEX_WAKE || op == FUTEX_WAKE_BITSET || op == FUTEX_WAKE_OP ||
                 op == FUTEX_REQUEUE || op == FUTEX_CMP_REQUEUE || op == FUTEX_UNLOCK_PI ||
                 op == FUTEX_CMP_REQUEUE_PI)
            CHECK("wake");
    }
    return real_syscall(number, a[0], a[1], a[2], a[3], a[4], a[5]);
}

int sched_yield(void) {
    CHECK("wait");
    return real_sched_yield();
}

int nanosleep(const struct timespec *req, struct timespec *rem) {
    CHECK("wait");
    return real_nanosleep(req, rem);
}

int clock_nanosleep(clockid_t clock, int flags, const struct timespec *req, struct timespec *rem) {
    CHECK("wait");
    return real_clock_nanosleep(clock, flags, req, rem);
}

int usleep(useconds_t usec) {
    CHECK("wait");
    return real_usleep(usec);
}

// The pthread locks: try first, and count only a lock another thread holds.
int pthread_mutex_lock(pthread_mutex_t *m) {
    REAL(real_mutex_lock, "pthread_mutex_lock");
    if (!in_hook && is_audited()) {
        REAL(real_mutex_trylock, "pthread_mutex_trylock");
        int r = real_mutex_trylock(m);
        if (r != EBUSY) return r;
        record("wait");
    }
    return real_mutex_lock(m);
}

int pthread_rwlock_rdlock(pthread_rwlock_t *l) {
    REAL(real_rdlock, "pthread_rwlock_rdlock");
    if (!in_hook && is_audited()) {
        REAL(real_tryrdlock, "pthread_rwlock_tryrdlock");
        int r = real_tryrdlock(l);
        if (r != EBUSY) return r;
        record("wait");
    }
    return real_rdlock(l);
}

int pthread_rwlock_wrlock(pthread_rwlock_t *l) {
    REAL(real_wrlock, "pthread_rwlock_wrlock");
    if (!in_hook && is_audited()) {
        REAL(real_trywrlock, "pthread_rwlock_trywrlock");
        int r = real_trywrlock(l);
        if (r != EBUSY) return r;
        record("wait");
    }
    return real_wrlock(l);
}

int sem_wait(sem_t *sem) {
    REAL(real_sem_wait, "sem_wait");
    if (!in_hook && is_audited()) {
        REAL(real_sem_trywait, "sem_trywait");
        if (real_sem_trywait(sem) == 0) return 0;
        record("wait");
    }
    return real_sem_wait(sem);
}

// A condition wait always blocks.
int pthread_cond_wait(pthread_cond_t *c, pthread_mutex_t *m) {
    REAL(real_cond_wait, "pthread_cond_wait");
    CHECK("wait");
    return real_cond_wait(c, m);
}

int pthread_cond_timedwait(pthread_cond_t *c, pthread_mutex_t *m, const struct timespec *t) {
    REAL(real_cond_timedwait, "pthread_cond_timedwait");
    CHECK("wait");
    return real_cond_timedwait(c, m, t);
}

// The data loop waits here once per iteration: the "alive" lines prove the
// audit sees a running data thread.
int epoll_wait(int fd, struct epoll_event *events, int max, int timeout) {
    if (!in_hook && is_rt()) {
        epoll_waits++;
        uint64_t now = now_ns();
        if (now - last_alive_ns >= 1000000000u) {
            last_alive_ns = now;
            in_hook = 1;
            char line[96];
            char *p = line;
            p = put_str(p, "alive ");
            p = put_u64(p, (uint64_t)gettid());
            *p++ = ' ';
            p = put_u64(p, now);
            *p++ = ' ';
            p = put_u64(p, epoll_waits);
            *p++ = '\n';
            write_line(line, (size_t)(p - line));
            in_hook = 0;
        }
    }
    return real_epoll_wait(fd, events, max, timeout);
}

int pthread_setname_np(pthread_t thread, const char *name) {
    if (strstr(name, "data-loop")) {
        int slot = -1;
        for (int i = 0; i < MAX_RT_THREADS && slot < 0; i++) {
            pthread_t empty = (pthread_t)0;
            if (atomic_compare_exchange_strong(&rt_threads[i], &empty, thread)) slot = i;
        }
        in_hook = 1;
        char line[96];
        char *p = line;
        if (slot >= 0) {
            p = put_str(p, "rt-thread ");
            p = put_u64(p, (uint64_t)slot);
            *p++ = ' ';
            p = put_str(p, name);
        } else {
            // More live data threads than slots: this one goes unaudited,
            // and the suite fails the check rather than pass without it.
            p = put_str(p, "rt-overflow ");
            p = put_str(p, name);
        }
        *p++ = '\n';
        write_line(line, (size_t)(p - line));
        in_hook = 0;
    }
    return real_setname(thread, name);
}

__attribute__((constructor)) static void rt_audit_init(void) {
    in_hook = 1;
    pthread_key_create(&rt_key, rt_exit);
    real_syscall = dlsym(RTLD_NEXT, "syscall");
    real_sched_yield = dlsym(RTLD_NEXT, "sched_yield");
    real_nanosleep = dlsym(RTLD_NEXT, "nanosleep");
    real_clock_nanosleep = dlsym(RTLD_NEXT, "clock_nanosleep");
    real_usleep = dlsym(RTLD_NEXT, "usleep");
    real_setname = dlsym(RTLD_NEXT, "pthread_setname_np");
    real_epoll_wait = dlsym(RTLD_NEXT, "epoll_wait");
    // The pthread hooks also look theirs up on first use (a hook may run
    // before this constructor); resolving them here means no data thread,
    // which starts later, does it.
    REAL(real_mutex_lock, "pthread_mutex_lock");
    REAL(real_mutex_trylock, "pthread_mutex_trylock");
    REAL(real_rdlock, "pthread_rwlock_rdlock");
    REAL(real_tryrdlock, "pthread_rwlock_tryrdlock");
    REAL(real_wrlock, "pthread_rwlock_wrlock");
    REAL(real_trywrlock, "pthread_rwlock_trywrlock");
    REAL(real_cond_wait, "pthread_cond_wait");
    REAL(real_cond_timedwait, "pthread_cond_timedwait");
    REAL(real_sem_wait, "sem_wait");
    REAL(real_sem_trywait, "sem_trywait");
    // backtrace() loads libgcc_s on first use, which allocates: do it now.
    void *frames[4];
    backtrace(frames, 4);
    const char *path = getenv("MIXYARD_RT_AUDIT_LOG");
    if (path) log_fd = open(path, O_WRONLY | O_CREAT | O_APPEND | O_CLOEXEC, 0644);
    char line[64];
    char *p = put_str(line, "ready ");
    p = put_u64(p, (uint64_t)getpid());
    *p++ = '\n';
    write_line(line, (size_t)(p - line));
    in_hook = 0;
}
