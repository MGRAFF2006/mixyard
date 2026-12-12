// rt-audit-selftest: the audit's positive control. On a thread named like a
// PipeWire data thread it makes one call of each kind rt-audit.so must flag:
// an allocation and a free, a futex wake, a futex wait (it times out), and a
// pthread mutex another thread holds. run.sh runs it with rt-audit.so
// preloaded and requires every kind in the log (pwh.py rt-audit --expect).
//
// Build: cc -O2 -o rt-audit-selftest rt-audit-selftest.c -lpthread
#define _GNU_SOURCE
#include <linux/futex.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdlib.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

static pthread_mutex_t held = PTHREAD_MUTEX_INITIALIZER;
static uint32_t word;
static atomic_int locking;
static int named;

static void *data_thread(void *unused) {
    (void)unused;
    // PipeWire's names are like this; Linux allows 15 characters.
    named = pthread_setname_np(pthread_self(), "data-loop.0") == 0;
    volatile char *p = malloc(64);
    p[0] = 1;
    free((void *)p);
    syscall(SYS_futex, &word, FUTEX_WAKE_PRIVATE, 1, NULL, NULL, 0);
    struct timespec timeout = {0, 1000000};
    syscall(SYS_futex, &word, FUTEX_WAIT_PRIVATE, 0, &timeout, NULL, 0);
    atomic_store(&locking, 1);
    pthread_mutex_lock(&held); // main holds it until well after this: a contended lock
    pthread_mutex_unlock(&held);
    return NULL;
}

int main(void) {
    pthread_t thread;
    pthread_mutex_lock(&held);
    if (pthread_create(&thread, NULL, data_thread, NULL) != 0) return 1;
    while (!atomic_load(&locking)) usleep(1000);
    usleep(200000);
    pthread_mutex_unlock(&held);
    return pthread_join(thread, NULL) != 0 || !named;
}
