#include <stdint.h>
#include <pthread.h>
#include <string.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

static int syscall_mode;
static int sleep_mode;

#ifdef ARTEMIS_SHARED_FIXTURE
void artemis_shared_spin(volatile uint64_t *state);
void artemis_shared_wait(void);
#endif

__attribute__((noinline)) void artemis_cpu_inner(volatile uint64_t *state)
{
#ifdef ARTEMIS_SHARED_FIXTURE
    artemis_shared_spin(state);
    __asm__ volatile("" ::: "memory");
#else
    for (uint64_t i = 0; i < 10000000; i++)
        *state = *state * 1664525 + 1013904223;
#endif
}

__attribute__((noinline)) void artemis_cpu_outer(volatile uint64_t *state)
{
    artemis_cpu_inner(state);
    __asm__ volatile("" ::: "memory");
}

__attribute__((noinline)) void artemis_offcpu_wait(void)
{
#ifdef ARTEMIS_SHARED_FIXTURE
    artemis_shared_wait();
#else
    const struct timespec delay = { .tv_nsec = 5000000 };
    nanosleep(&delay, 0);
#endif
    __asm__ volatile("" ::: "memory");
}

static void *worker(void *unused)
{
    (void)unused;
    volatile uint64_t state = 1;
    for (;;) {
        if (sleep_mode)
            artemis_offcpu_wait();
        else if (syscall_mode)
            state ^= (uint64_t)syscall(SYS_gettid);
        else
            artemis_cpu_outer(&state);
    }
    return 0;
}

int main(int argc, char **argv)
{
    int threaded = 0;
    for (int i = 1; i < argc; i++) {
        if (!strcmp(argv[i], "--syscalls"))
            syscall_mode = 1;
        else if (!strcmp(argv[i], "--sleep"))
            sleep_mode = 1;
        else if (!strcmp(argv[i], "--threads"))
            threaded = 1;
        else
            return 1;
    }
    pthread_t thread;
    if (threaded && pthread_create(&thread, 0, worker, 0))
        return 1;
    worker(0);
    return 0;
}
