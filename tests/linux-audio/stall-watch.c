/* stall-watch MS: prints when a CPU did not get to its most urgent work for MS or longer: "SECONDS
 * LATE_MS CPU", SECONDS being CLOCK_MONOTONIC when it went on.
 *
 * A thread on every CPU this process may use sleeps two milliseconds at a time, with a higher
 * real-time priority than PipeWire's and Mixyard's threads. When it wakes late, the machine under the
 * suite most likely stood still (a busy host under a virtual machine). That helps to read a failure;
 * it excuses none. Without that priority it ends with status 1. */
#define _GNU_SOURCE
#include <pthread.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#define PRIORITY 95 /* the most the suite's rtprio limit allows; PipeWire's is 88 at most */
#define PERIOD_NS 2000000

static double limit;

static double ms(struct timespec t)
{
	return t.tv_sec * 1e3 + t.tv_nsec / 1e6;
}

static void *watch(void *arg)
{
	struct timespec next, now;
	clock_gettime(CLOCK_MONOTONIC, &next);
	for (;;) {
		next.tv_nsec += PERIOD_NS;
		if (next.tv_nsec >= 1000000000) {
			next.tv_nsec -= 1000000000;
			next.tv_sec++;
		}
		clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &next, NULL);
		clock_gettime(CLOCK_MONOTONIC, &now);
		double late = ms(now) - ms(next);
		if (late < limit)
			continue;
		printf("%.3f %.1f %ld\n", ms(now) / 1e3, late, (long)arg);
		clock_gettime(CLOCK_MONOTONIC, &next); /* what printing took is not late */
	}
	return NULL;
}

int main(int argc, char *argv[])
{
	struct sched_param priority = { .sched_priority = PRIORITY };
	pthread_attr_t attr;
	pthread_t thread;
	cpu_set_t allowed, one;
	int res = 0;

	limit = argc == 2 ? atof(argv[1]) : 0;
	if (limit <= 0) {
		fprintf(stderr, "usage: stall-watch MS\n");
		return 2;
	}
	setvbuf(stdout, NULL, _IOLBF, 0);
	pthread_attr_init(&attr);
	pthread_attr_setinheritsched(&attr, PTHREAD_EXPLICIT_SCHED);
	pthread_attr_setschedpolicy(&attr, SCHED_FIFO);
	pthread_attr_setschedparam(&attr, &priority);
	if (sched_getaffinity(0, sizeof(allowed), &allowed) != 0) {
		perror("stall-watch");
		return 1;
	}
	for (long cpu = 0; cpu < CPU_SETSIZE && !res; cpu++) {
		if (!CPU_ISSET(cpu, &allowed))
			continue;
		CPU_ZERO(&one);
		CPU_SET(cpu, &one);
		pthread_attr_setaffinity_np(&attr, sizeof(one), &one);
		res = pthread_create(&thread, &attr, watch, (void *)cpu);
	}
	if (res) {
		fprintf(stderr, "stall-watch: no real-time priority %d: %s\n", PRIORITY, strerror(res));
		return 1;
	}
	pause();
	return 0;
}
