/* rt-late MS: prints when this machine itself was late, for lib.sh.
 *
 * A thread on each processor, above PipeWire's and Mixyard's priority, asks to be woken every 2 ms.
 * One that is woken MS milliseconds late or more could not have been held up by either: the machine
 * stalled, as a hosted runner does when its host is busy. Each time is one line, "END LATE CPU": when
 * it was woken, in seconds of CLOCK_MONOTONIC, by how many milliseconds too late, and where.
 * SIGTERM ends it (a shell starts background programs deaf to SIGINT). The status is 1 if it may not have that priority. */
#define _GNU_SOURCE
#include <pthread.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#define PERIOD_NS 2000000L

static double limit;

static double since(const struct timespec *from, const struct timespec *to)
{
	return (to->tv_sec - from->tv_sec) * 1e3 + (to->tv_nsec - from->tv_nsec) / 1e6;
}

static void *watch(void *data)
{
	int cpu = (int)(long)data;
	struct timespec next, now;

	clock_gettime(CLOCK_MONOTONIC, &next);
	for (;;) {
		next.tv_nsec += PERIOD_NS;
		if (next.tv_nsec >= 1000000000L) {
			next.tv_nsec -= 1000000000L;
			next.tv_sec++;
		}
		clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &next, NULL);
		clock_gettime(CLOCK_MONOTONIC, &now);
		if (since(&next, &now) >= limit) {
			printf("%ld.%03ld %.1f %d\n", (long)now.tv_sec, now.tv_nsec / 1000000, since(&next, &now), cpu);
			next = now; /* once for each stall */
		}
	}
	return NULL;
}

int main(int argc, char **argv)
{
	cpu_set_t all;
	int cpu, started = 0;

	if (argc != 2 || (limit = atof(argv[1])) <= 0) {
		fprintf(stderr, "usage: rt-late MS\n");
		return 1;
	}
	setvbuf(stdout, NULL, _IOLBF, 0);
	sched_getaffinity(0, sizeof all, &all);
	for (cpu = 0; cpu < CPU_SETSIZE; cpu++) {
		struct sched_param priority = {.sched_priority = 94};
		pthread_attr_t how;
		pthread_t thread;
		cpu_set_t one;
		int error;

		if (!CPU_ISSET(cpu, &all))
			continue;
		CPU_ZERO(&one);
		CPU_SET(cpu, &one);
		pthread_attr_init(&how);
		pthread_attr_setinheritsched(&how, PTHREAD_EXPLICIT_SCHED);
		pthread_attr_setschedpolicy(&how, SCHED_FIFO);
		pthread_attr_setschedparam(&how, &priority);
		pthread_attr_setaffinity_np(&how, sizeof one, &one);
		error = pthread_create(&thread, &how, watch, (void *)(long)cpu);
		if (error) {
			fprintf(stderr, "rt-late: processor %d: %s\n", cpu, strerror(error));
			return 1;
		}
		started++;
	}
	fprintf(stderr, "watching %d processors\n", started);
	pause();
	return 0;
}
