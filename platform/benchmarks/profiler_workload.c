#define _POSIX_C_SOURCE 200809L
#include <errno.h>
#include <inttypes.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

struct worker {
    uint64_t iterations;
    uint64_t seed;
    uint64_t result;
};

static uint64_t now_ns(clockid_t clock)
{
    struct timespec value;
    if (clock_gettime(clock, &value))
        exit(2);
    return (uint64_t)value.tv_sec * 1000000000 + (uint64_t)value.tv_nsec;
}

__attribute__((noinline)) uint64_t artemis_bench_inner(uint64_t count, uint64_t seed)
{
    volatile uint64_t state = seed;
    for (uint64_t i = 0; i < count; i++)
        state = state * 1664525 + 1013904223;
    return state;
}

static void *run_worker(void *argument)
{
    struct worker *worker = argument;
    worker->result = artemis_bench_inner(worker->iterations, worker->seed);
    return 0;
}

static uint64_t peak_rss(void)
{
    FILE *file = fopen("/proc/self/status", "r");
    if (!file)
        exit(2);
    char line[256];
    uint64_t kib = 0;
    while (fgets(line, sizeof(line), file)) {
        if (sscanf(line, "VmHWM: %" SCNu64 " kB", &kib) == 1)
            break;
    }
    fclose(file);
    if (!kib)
        exit(2);
    return kib * 1024;
}

int main(int argc, char **argv)
{
    uint64_t iterations = 0;
    unsigned threads = 0;
    if (argc != 3)
        return 1;
    char *end;
    errno = 0;
    iterations = strtoull(argv[1], &end, 10);
    if (errno || *end || !iterations || iterations > 100000000000ULL)
        return 1;
    unsigned long parsed_threads = strtoul(argv[2], &end, 10);
    if (errno || *end || !parsed_threads || parsed_threads > 4)
        return 1;
    threads = (unsigned)parsed_threads;
    uint64_t warmup = artemis_bench_inner(10000000, 17);
    printf("{\"event\":\"workload_ready\",\"warmup_iterations\":10000000,\"warmup_state\":%" PRIu64 "}\n", warmup);
    fflush(stdout);
    char command[32];
    if (!fgets(command, sizeof(command), stdin) || strcmp(command, "GO\n"))
        return 1;
    struct worker workers[4];
    pthread_t ids[4];
    uint64_t wall_start = now_ns(CLOCK_MONOTONIC);
    uint64_t cpu_start = now_ns(CLOCK_PROCESS_CPUTIME_ID);
    for (unsigned i = 0; i < threads; i++) {
        workers[i] = (struct worker){.iterations=iterations, .seed=i+1, .result=0};
        if (pthread_create(&ids[i], 0, run_worker, &workers[i]))
            return 2;
    }
    for (unsigned i = 0; i < threads; i++) {
        if (pthread_join(ids[i], 0))
            return 2;
    }
    uint64_t cpu_ns = now_ns(CLOCK_PROCESS_CPUTIME_ID) - cpu_start;
    uint64_t wall_ns = now_ns(CLOCK_MONOTONIC) - wall_start;
    uint64_t rss = peak_rss();
    printf("{\"iterations_per_thread\":%" PRIu64 ",\"threads\":%u,\"wall_ns\":%" PRIu64 ",\"cpu_ns\":%" PRIu64 ",\"process_peak_rss_bytes\":%" PRIu64 ",\"states\":[", iterations, threads, wall_ns, cpu_ns, rss);
    for (unsigned i = 0; i < threads; i++)
        printf("%s%" PRIu64, i ? "," : "", workers[i].result);
    printf("]}\n");
    fflush(stdout);
    if (!fgets(command, sizeof(command), stdin) || strcmp(command, "QUIT\n"))
        return 1;
    return 0;
}
