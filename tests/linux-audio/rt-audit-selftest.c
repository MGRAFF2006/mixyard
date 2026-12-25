// rt-audit-selftest: the audit's positive control. On a thread named like a
// PipeWire data thread it makes one call of each kind rt-audit.so must flag:
// an allocation and a free, a futex wake, a futex wait (it times out), and a
// pthread mutex another thread holds. run.sh runs it with rt-audit.so
// preloaded and requires every kind in the log (pwh.py rt-audit --expect).
// What the thread does before its first epoll_wait must not be in it.
//
// Build: cc -O2 -o rt-audit-selftest rt-audit-selftest.c -lpthread
#define _GNU_SOURCE
#include <linux/futex.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

static pthread_mutex_t held = PTHREAD_MUTEX_INITIALIZER;
static uint32_t word;
static atomic_int locking; // the worker's thread id once it is about to lock
static int named;

static void *data_thread(void *unused) {
    (void)unused;
    // PipeWire's names are like this; Linux allows 15 characters.
    named = pthread_setname_np(pthread_self(), "data-loop.0") == 0;
    // Before the loop's first wait nothing counts: the log must hold two allocator calls, not four.
    volatile char *p = malloc(64);
    p[0] = 1;
    free((void *)p);
    struct epoll_event event;
    int loop = epoll_create1(0);
    epoll_wait(loop, &event, 1, 0);
    close(loop);
    p = malloc(64);
    p[0] = 1;
    free((void *)p);
    syscall(SYS_futex, &word, FUTEX_WAKE_PRIVATE, 1, NULL, NULL, 0);
    struct timespec timeout = {0, 1000000};
    syscall(SYS_futex, &word, FUTEX_WAIT_PRIVATE, 0, &timeout, NULL, 0);
    atomic_store(&locking, (int)syscall(SYS_gettid));
    pthread_mutex_lock(&held); // main holds it until this blocks: a contended lock
    pthread_mutex_unlock(&held);
    return NULL;
}

int main(void) {
    pthread_t thread;
    pthread_mutex_lock(&held);
    if (pthread_create(&thread, NULL, data_thread, NULL) != 0) return 1;
    int tid;
    while (!(tid = atomic_load(&locking))) usleep(1000);
    // After `locking` the worker can only sleep in the mutex: wait (at most
    // 5 s) until its state is S, so the lock is contended. Unseen: a failure.
    char path[64], stat[512];
    int asleep = 0;
    snprintf(path, sizeof path, "/proc/self/task/%d/stat", tid);
    for (int i = 0; i < 5000; i++) {
        FILE *f = fopen(path, "r");
        size_t n = f ? fread(stat, 1, sizeof stat - 1, f) : 0;
        if (f) fclose(f);
        stat[n] = 0;
        char *state = strrchr(stat, ')'); // the name may hold spaces
        if (state && state[1] == ' ' && state[2] == 'S') {
            asleep = 1;
            break;
        }
        usleep(1000);
    }
    pthread_mutex_unlock(&held);
    if (!asleep) fprintf(stderr, "rt-audit-selftest: the worker was not seen waiting for the mutex\n");
    return pthread_join(thread, NULL) != 0 || !named || !asleep;
}
