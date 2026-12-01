/* Upstream regression test for PipeWire issue #4884 (fix 0b08468 / 08dcd3a,
 * first released in 1.4.8), run against the distro libpipewire. Prints
 * "memprobe buggy" when a reused mapping yields the wrong pointer. */
#include <stdio.h>
#include <unistd.h>
#include <pipewire/pipewire.h>
#include <pipewire/mem.h>

int main(int argc, char **argv) {
    pw_init(&argc, &argv);
    long page = sysconf(_SC_PAGESIZE);
    struct pw_mempool *p = pw_mempool_new(NULL);
    struct pw_memblock *b = pw_mempool_alloc(p, PW_MEMBLOCK_FLAG_READWRITE, SPA_DATA_MemFd, 2 * page);
    if (!p || !b) { printf("memprobe error: alloc\n"); return 2; }
    struct pw_memmap *m1 = pw_mempool_map_id(p, b->id, PW_MEMMAP_FLAG_READWRITE, page / 2, page, NULL);
    struct pw_memmap *m2 = pw_mempool_map_id(p, b->id, PW_MEMMAP_FLAG_READWRITE, 3 * page / 2, page / 2, NULL);
    if (!m1 || !m2) { printf("memprobe error: map\n"); return 2; }
    long diff = (long)((char *)m2->ptr - (char *)m1->ptr);
    printf("memprobe lib=%s page=%ld ptrdiff=%ld expected=%ld -> %s\n", pw_get_library_version(),
           page, diff, page, diff == page ? "fixed" : "buggy");
    pw_mempool_destroy(p);
    pw_deinit();
    return 0;
}
