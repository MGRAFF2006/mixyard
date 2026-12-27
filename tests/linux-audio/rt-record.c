/* rt-record NODE_NAME RATE OUT.wav FRAMES_FILE: records its two inputs as Float32, for lib.sh.
 *
 * pw-record writes the file in the thread that also empties its few buffers. While a write waits for
 * a busy disk, it loses whole cycles without a word: the recording jumps, and a check blames Mixyard
 * (#222). Here PipeWire's data thread copies the samples into memory for a minute of audio, and a
 * thread that does nothing else writes them out. A filter gets the graph's own samples: nothing converts them.
 *
 * The recording starts with the first linked cycle and has a sample for each of the graph's from then
 * on: silence where a port has no buffer. A cycle that ran without this program is printed as "missed
 * FRAMES at FRAME". Then the graph was too slow, which can be Mixyard's fault, so lib.sh fails. When
 * the graph gets another driver, its clock is another one too: what is lost in between, if anything,
 * is not known, and "driver changed at FRAME" is printed.
 *
 * "started at NSEC" is the first cycle's time (CLOCK_MONOTONIC).
 *
 * FRAMES_FILE (in /dev/shm, so that it never waits for a disk) holds the number of frames recorded so
 * far, as a 64-bit integer. SIGINT ends the recording; the status is 3 if a cycle was missed and 1
 * after any other error. */
#include <fcntl.h>
#include <pipewire/filter.h>
#include <pipewire/pipewire.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

#define CHANNELS 2
#define SECONDS 60
#define GAPS 64

static struct {
	struct pw_main_loop *loop;
	void *ports[CHANNELS];
	uint32_t rate;
	FILE *out;
	float *ring;
	size_t size;             /* of the ring, in frames */
	_Atomic uint64_t *count; /* frames in the ring since the start; in FRAMES_FILE */
	_Atomic uint64_t read;   /* of these, written to the file */
	uint64_t started;        /* when the first cycle ran */
	uint32_t driver;         /* the clock of the last cycle */
	uint64_t next;           /* where it will be in the next one */
	struct {
		uint64_t frames, at;
	} gaps[GAPS];
	_Atomic int gap_count, overrun, wrong_rate, done;
	_Atomic uint64_t driver_changed; /* the frame of the last change */
} r;

static void die(const char *what)
{
	perror(what);
	exit(1);
}

static void missed(uint64_t frames, uint64_t at)
{
	int n = atomic_load_explicit(&r.gap_count, memory_order_relaxed);
	if (n < GAPS) {
		r.gaps[n].frames = frames;
		r.gaps[n].at = at;
		atomic_store_explicit(&r.gap_count, n + 1, memory_order_release);
	}
}

/* On the data thread: no allocation, no lock, no system call. */
static void on_process(void *data, struct spa_io_position *position)
{
	(void)data;
	/* Read once: if this thread is held up, the driver goes on writing it. */
	const volatile struct spa_io_clock *clock = &position->clock;
	uint64_t now = clock->position;
	uint32_t driver = clock->id, rate = clock->rate.denom;
	uint64_t at = atomic_load_explicit(r.count, memory_order_relaxed);
	uint64_t read = atomic_load_explicit(&r.read, memory_order_acquire);
	uint32_t frames = clock->duration;
	const float *in[CHANNELS];
	int linked = 0;

	for (int c = 0; c < CHANNELS; c++) {
		in[c] = pw_filter_get_dsp_buffer(r.ports[c], frames);
		linked |= in[c] != NULL;
	}
	if (!linked && at == 0)
		return;
	if (rate != r.rate)
		atomic_store(&r.wrong_rate, rate);
	if (at > 0 && driver != r.driver)
		atomic_store(&r.driver_changed, at);
	else if (at > 0 && now > r.next)
		missed(now - r.next, at);
	if (at == 0)
		r.started = clock->nsec;
	r.driver = driver;
	r.next = now + frames;
	if (at + frames - read > r.size) {
		atomic_store(&r.overrun, 1);
		return;
	}
	for (uint32_t i = 0; i < frames; i++)
		for (int c = 0; c < CHANNELS; c++)
			r.ring[(at + i) % r.size * CHANNELS + c] = in[c] ? in[c][i] : 0.0f;
	/* The next cycle began while this one was copied: its samples may be mixed in. */
	atomic_thread_fence(memory_order_acquire);
	if (clock->id == driver && clock->position != now)
		missed(clock->position - now, at);
	atomic_store_explicit(r.count, at + frames, memory_order_release);
}

static void drain(void)
{
	uint64_t read = atomic_load_explicit(&r.read, memory_order_relaxed);
	uint64_t count = atomic_load_explicit(r.count, memory_order_acquire);
	while (read < count) {
		size_t start = read % r.size, frames = SPA_MIN(count - read, r.size - start);
		if (fwrite(r.ring + start * CHANNELS, sizeof(float) * CHANNELS, frames, r.out) != frames)
			die("rt-record: write");
		read += frames;
		atomic_store_explicit(&r.read, read, memory_order_release);
	}
	if (fflush(r.out) != 0)
		die("rt-record: write");
}

/* Not on the main thread: that answers PipeWire (the buffers of a port linked later, say), and must
 * not wait for the disk either. */
static void *write_out(void *data)
{
	(void)data;
	const struct timespec pause = { 0, 20 * 1000 * 1000 };
	while (!atomic_load(&r.done)) {
		drain();
		nanosleep(&pause, NULL);
	}
	drain();
	return NULL;
}

static void on_signal(void *data, int signal)
{
	(void)data, (void)signal;
	pw_main_loop_quit(r.loop);
}

static void on_state(void *data, enum pw_filter_state old, enum pw_filter_state state, const char *error)
{
	(void)data, (void)old;
	if (state == PW_FILTER_STATE_ERROR) {
		fprintf(stderr, "rt-record: %s\n", error);
		exit(1);
	}
}

static const struct pw_filter_events events = {
	PW_VERSION_FILTER_EVENTS,
	.state_changed = on_state,
	.process = on_process,
};

int main(int argc, char *argv[])
{
	if (argc != 5 || atoi(argv[2]) <= 0) {
		fprintf(stderr, "usage: rt-record NODE_NAME RATE OUT.wav FRAMES_FILE\n");
		return 2;
	}
	r.rate = atoi(argv[2]);
	r.size = (size_t)r.rate * SECONDS;
	r.ring = malloc(r.size * CHANNELS * sizeof(float));
	int fd = open(argv[4], O_RDWR | O_CREAT | O_TRUNC, 0600);
	if (!r.ring || fd < 0 || ftruncate(fd, sizeof(*r.count)) != 0)
		die("rt-record");
	r.count = mmap(NULL, sizeof(*r.count), PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
	if (r.count == MAP_FAILED)
		die("rt-record: mmap");
	memset(r.ring, 0, r.size * CHANNELS * sizeof(float)); /* no page fault later on */
	atomic_store(r.count, 0);

	pw_init(NULL, NULL);
	r.loop = pw_main_loop_new(NULL);
	struct pw_loop *loop = pw_main_loop_get_loop(r.loop);
	pw_loop_add_signal(loop, SIGINT, on_signal, NULL);
	pw_loop_add_signal(loop, SIGTERM, on_signal, NULL);

	/* client-rt.conf: PipeWire 1.0 to 1.2 give the data thread real-time priority only with it. */
	struct pw_context *context = pw_context_new(loop,
		pw_properties_new(PW_KEY_CONFIG_NAME, "client-rt.conf", NULL), 0);
	struct pw_core *core = context ? pw_context_connect(context, NULL, 0) : NULL;
	if (!core)
		die("rt-record: PipeWire");
	struct pw_filter *filter = pw_filter_new(core, argv[1],
		pw_properties_new(PW_KEY_MEDIA_TYPE, "Audio", PW_KEY_MEDIA_CATEGORY, "Capture",
			PW_KEY_MEDIA_CLASS, "Stream/Input/Audio", PW_KEY_NODE_NAME, argv[1],
			PW_KEY_NODE_AUTOCONNECT, "false", NULL));
	struct spa_hook listener = { 0 };
	pw_filter_add_listener(filter, &listener, &events, NULL);
	static const char *const channels[CHANNELS] = { "FL", "FR" };
	for (int c = 0; c < CHANNELS; c++) {
		r.ports[c] = pw_filter_add_port(filter, PW_DIRECTION_INPUT, PW_FILTER_PORT_FLAG_MAP_BUFFERS, 0,
			pw_properties_new(PW_KEY_FORMAT_DSP, "32 bit float mono audio",
				PW_KEY_PORT_NAME, c == 0 ? "input_FL" : "input_FR",
				PW_KEY_AUDIO_CHANNEL, channels[c], NULL), NULL, 0);
		if (!r.ports[c])
			die("rt-record: port");
	}

	/* The first linked cycle can come at any time from here on, so the file is open before. The sizes
	 * in its header stay open, as pw-record leaves them; pwh.py reads to the end. */
	r.out = fopen(argv[3], "wb");
	struct {
		char riff[4]; uint32_t riff_size; char wave[4], fmt[4]; uint32_t fmt_size;
		uint16_t format, channels; uint32_t rate, bytes_per_second; uint16_t align, bits;
		char data[4]; uint32_t data_size;
	} header = { "RIFF", 0xffffffff, "WAVE", "fmt ", 16, 3, CHANNELS, r.rate, r.rate * CHANNELS * 4,
		CHANNELS * 4, 32, "data", 0xffffffff };
	if (!r.out || fwrite(&header, sizeof(header), 1, r.out) != 1)
		die(argv[3]);

	int res = pw_filter_connect(filter, PW_FILTER_FLAG_RT_PROCESS, NULL, 0);
	if (res < 0) {
		fprintf(stderr, "rt-record: cannot connect: %s\n", strerror(-res));
		return 1;
	}
	pthread_t writer;
	if (pthread_create(&writer, NULL, write_out, NULL) != 0) {
		fprintf(stderr, "rt-record: no thread to write the file\n");
		return 1;
	}
	pw_main_loop_run(r.loop);

	pw_filter_destroy(filter); /* the data thread is done with all of this */
	atomic_store(&r.done, 1);
	pthread_join(writer, NULL);
	if (fclose(r.out) != 0)
		die("rt-record: close");
	if (atomic_load(&r.overrun)) {
		fprintf(stderr, "rt-record: the file could not be written for %d s\n", SECONDS);
		return 1;
	}
	if (atomic_load(&r.wrong_rate)) {
		fprintf(stderr, "rt-record: the graph ran at %d Hz\n", atomic_load(&r.wrong_rate));
		return 1;
	}
	printf("started at %lu\n", (unsigned long)r.started);
	if (atomic_load(&r.driver_changed))
		printf("driver changed at %lu\n", (unsigned long)atomic_load(&r.driver_changed));
	int gaps = atomic_load(&r.gap_count);
	for (int i = 0; i < gaps; i++)
		printf("missed %lu at %lu\n", (unsigned long)r.gaps[i].frames, (unsigned long)r.gaps[i].at);
	return gaps ? 3 : 0;
}
