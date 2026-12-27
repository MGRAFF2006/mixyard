/* stall-watch LIMIT_MS: one thread per CPU, at a higher real-time priority than PipeWire's, sleeps a
 * millisecond at a time. Prints when it woke LIMIT_MS or more too late: "TIME CPU LATE_MS" (wall clock). */
#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>
static double limit;
static void *watch(void *arg)
{
	long cpu = (long)arg;
	cpu_set_t set;
	CPU_ZERO(&set);
	CPU_SET(cpu, &set);
	pthread_setaffinity_np(pthread_self(), sizeof(set), &set);
	struct sched_param p = { .sched_priority = 95 };
	int res = pthread_setschedparam(pthread_self(), SCHED_FIFO, &p);
	if (res) printf("cpu %ld: no real-time priority: %s\n", cpu, strerror(res));
	struct timespec next, now, wall;
	clock_gettime(CLOCK_MONOTONIC, &next);
	for (;;) {
		next.tv_nsec += 1000000;
		if (next.tv_nsec >= 1000000000) next.tv_nsec -= 1000000000, next.tv_sec++;
		clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &next, NULL);
		clock_gettime(CLOCK_MONOTONIC, &now);
		double late = (now.tv_sec - next.tv_sec) * 1e3 + (now.tv_nsec - next.tv_nsec) / 1e6;
		if (late >= limit) {
			clock_gettime(CLOCK_REALTIME, &wall);
			printf("%.3f %ld %.1f\n", wall.tv_sec + wall.tv_nsec / 1e9, cpu, late);
			next = now;
		}
	}
	return NULL;
}
int main(int argc, char **argv)
{
	limit = argc > 1 ? atof(argv[1]) : 10;
	setvbuf(stdout, NULL, _IOLBF, 0);
	long n = sysconf(_SC_NPROCESSORS_ONLN);
	for (long i = 0; i < n; i++) { pthread_t t; pthread_create(&t, NULL, watch, (void *)i); }
	pause();
}
