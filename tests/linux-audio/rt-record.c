/* rt-record NODE_NAME RATE OUT.wav: records its two inputs as Float32, for lib.sh.
 *
 * pw-record writes the file in the thread that also empties its few buffers. While a write waits for
 * a busy disk, it loses whole cycles without a word: the recording jumps, and a check blames Mixyard
 * (#222). Here PipeWire's data thread copies the samples into memory for a minute of audio, and the
 * main thread writes them out.
 *
 * It also follows the graph's clock: a cycle that ran without this program is printed as "missed
 * FRAMES at FRAME". Then the graph was too slow, which can be Mixyard's fault, so the check on the
 * recording must still fail. SIGINT ends it, with status 3 if any cycle was missed. */
#include <pipewire/pipewire.h>
#include <spa/param/audio/format-utils.h>
#include <spa/utils/result.h>
#include <stdatomic.h>
#include <stdio.h>
#include <string.h>

#define CHANNELS 2
#define SECONDS 60
#define GAPS 64

static struct {
	struct pw_main_loop *loop;
	struct pw_stream *stream;
	struct spa_io_position *position;
	FILE *out;
	float *ring;
	size_t size; /* frames */
	_Atomic size_t written, read;
	_Atomic int overrun;
	uint64_t next; /* the clock position expected for the next cycle */
	uint32_t driver;
	struct {
		uint64_t frames;
		size_t at;
	} gaps[GAPS];
	_Atomic int gap_count;
} r;

static void on_io_changed(void *data, uint32_t id, void *area, uint32_t size)
{
	(void)data, (void)size;
	if (id == SPA_IO_Position)
		r.position = area;
}

/* On the data thread: no allocation, no lock, no system call. */
static void on_process(void *data)
{
	(void)data;
	size_t at = atomic_load_explicit(&r.written, memory_order_relaxed);
	struct spa_io_position *position = r.position;
	if (position) {
		struct spa_io_clock *clock = &position->clock;
		if (r.next && clock->id == r.driver && clock->position > r.next) {
			int n = atomic_load_explicit(&r.gap_count, memory_order_relaxed);
			if (n < GAPS) {
				r.gaps[n].frames = clock->position - r.next;
				r.gaps[n].at = at;
				atomic_store_explicit(&r.gap_count, n + 1, memory_order_release);
			}
		}
		r.driver = clock->id;
		r.next = clock->position + clock->duration;
	}
	struct pw_buffer *b;
	while ((b = pw_stream_dequeue_buffer(r.stream)) != NULL) {
		struct spa_data *d = &b->buffer->datas[0];
		if (d->data) {
			const float *in = SPA_PTROFF(d->data, d->chunk->offset, const float);
			size_t frames = d->chunk->size / (sizeof(float) * CHANNELS);
			size_t read = atomic_load_explicit(&r.read, memory_order_acquire);
			if (at + frames - read > r.size) {
				atomic_store(&r.overrun, 1);
			} else {
				size_t start = at % r.size, first = SPA_MIN(frames, r.size - start);
				memcpy(r.ring + start * CHANNELS, in, first * CHANNELS * sizeof(float));
				memcpy(r.ring, in + first * CHANNELS, (frames - first) * CHANNELS * sizeof(float));
				at += frames;
				atomic_store_explicit(&r.written, at, memory_order_release);
			}
		}
		pw_stream_queue_buffer(r.stream, b);
	}
}

static void drain(void)
{
	size_t read = atomic_load_explicit(&r.read, memory_order_relaxed);
	size_t written = atomic_load_explicit(&r.written, memory_order_acquire);
	while (read < written) {
		size_t start = read % r.size, frames = SPA_MIN(written - read, r.size - start);
		if (fwrite(r.ring + start * CHANNELS, sizeof(float) * CHANNELS, frames, r.out) != frames) {
			perror("rt-record: write");
			exit(1);
		}
		read += frames;
		atomic_store_explicit(&r.read, read, memory_order_release);
	}
	fflush(r.out);
}

static void on_timer(void *data, uint64_t expirations)
{
	(void)data, (void)expirations;
	drain();
}

static void on_signal(void *data, int signal)
{
	(void)data, (void)signal;
	pw_main_loop_quit(r.loop);
}

static void on_state(void *data, enum pw_stream_state old, enum pw_stream_state state, const char *error)
{
	(void)data, (void)old;
	if (state == PW_STREAM_STATE_ERROR) {
		fprintf(stderr, "rt-record: %s\n", error);
		exit(1);
	}
}

static const struct pw_stream_events events = {
	PW_VERSION_STREAM_EVENTS,
	.state_changed = on_state,
	.io_changed = on_io_changed,
	.process = on_process,
};

int main(int argc, char *argv[])
{
	if (argc != 4 || atoi(argv[2]) <= 0) {
		fprintf(stderr, "usage: rt-record NODE_NAME RATE OUT.wav\n");
		return 2;
	}
	uint32_t rate = atoi(argv[2]);
	pw_init(NULL, NULL);
	r.size = (size_t)rate * SECONDS;
	r.ring = malloc(r.size * CHANNELS * sizeof(float));
	r.out = fopen(argv[3], "wb");
	if (!r.ring || !r.out) {
		perror("rt-record");
		return 1;
	}
	memset(r.ring, 0, r.size * CHANNELS * sizeof(float)); /* no page fault later on */

	/* The sizes stay open, as pw-record leaves them; pwh.py reads to the end of the file. */
	struct {
		char riff[4]; uint32_t riff_size; char wave[4], fmt[4]; uint32_t fmt_size;
		uint16_t format, channels; uint32_t rate, bytes_per_second; uint16_t align, bits;
		char data[4]; uint32_t data_size;
	} header = { "RIFF", 0xffffffff, "WAVE", "fmt ", 16, 3, CHANNELS, rate, rate * CHANNELS * 4,
		CHANNELS * 4, 32, "data", 0xffffffff };
	fwrite(&header, sizeof(header), 1, r.out);

	r.loop = pw_main_loop_new(NULL);
	struct pw_loop *loop = pw_main_loop_get_loop(r.loop);
	pw_loop_add_signal(loop, SIGINT, on_signal, NULL);
	pw_loop_add_signal(loop, SIGTERM, on_signal, NULL);
	struct timespec every = { 0, 20 * 1000 * 1000 };
	pw_loop_update_timer(loop, pw_loop_add_timer(loop, on_timer, NULL), &every, &every, false);

	r.stream = pw_stream_new_simple(loop, argv[1],
		pw_properties_new(PW_KEY_MEDIA_TYPE, "Audio", PW_KEY_MEDIA_CATEGORY, "Capture",
			PW_KEY_NODE_NAME, argv[1], PW_KEY_NODE_AUTOCONNECT, "false", PW_KEY_TARGET_OBJECT, "0", NULL),
		&events, NULL);
	uint8_t buffer[1024];
	struct spa_pod_builder b = SPA_POD_BUILDER_INIT(buffer, sizeof(buffer));
	const struct spa_pod *params[] = { spa_format_audio_raw_build(&b, SPA_PARAM_EnumFormat,
		&SPA_AUDIO_INFO_RAW_INIT(.format = SPA_AUDIO_FORMAT_F32, .channels = CHANNELS, .rate = rate,
			.position = { SPA_AUDIO_CHANNEL_FL, SPA_AUDIO_CHANNEL_FR })) };
	int res = pw_stream_connect(r.stream, PW_DIRECTION_INPUT, PW_ID_ANY,
		PW_STREAM_FLAG_MAP_BUFFERS | PW_STREAM_FLAG_RT_PROCESS, params, 1);
	if (res < 0) {
		fprintf(stderr, "rt-record: %s\n", spa_strerror(res));
		return 1;
	}
	pw_main_loop_run(r.loop);
	pw_stream_destroy(r.stream);
	drain();
	fclose(r.out);
	int gaps = atomic_load(&r.gap_count);
	for (int i = 0; i < gaps; i++)
		printf("missed %lu at %zu\n", (unsigned long)r.gaps[i].frames, r.gaps[i].at);
	if (atomic_load(&r.overrun)) {
		fprintf(stderr, "rt-record: the file could not be written for %d s\n", SECONDS);
		return 1;
	}
	return gaps ? 3 : 0;
}
