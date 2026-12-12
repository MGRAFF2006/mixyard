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
#include <stdint.h>
#include <stdlib.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

static pthread_mutex_t held = PTHREAD_MUTEX_INITIALIZER;
static uint32_t word;

static void *data_thread(void *unused) {
    (void)unused;
    pthread_setname_np(pthread_self(), "data-loop.selftest");
    volatile char *p = malloc(64);
    p[0] = 1;
    free((void *)p);
    syscall(SYS_futex, &word, FUTEX_WAKE_PRIVATE, 1, NULL, NULL, 0);
    struct timespec timeout = {0, 1000000};
    syscall(SYS_futex, &word, FUTEX_WAIT_PRIVATE, 0, &timeout, NULL, 0);
    pthread_mutex_lock(&held); // main holds it: a contended lock
    pthread_mutex_unlock(&held);
    return NULL;
}

int main(void) {
    pthread_t thread;
    pthread_mutex_lock(&held);
    if (pthread_create(&thread, NULL, data_thread, NULL) != 0) return 1;
    usleep(200000);
    pthread_mutex_unlock(&held);
    return pthread_join(thread, NULL) != 0;
}
