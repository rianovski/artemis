#include <stdint.h>
#include <time.h>

__attribute__((noinline)) void artemis_shared_spin(volatile uint64_t *state)
{
    for (uint64_t i = 0; i < 10000000; i++)
        *state = *state * 1664525 + 1013904223;
}

__attribute__((noinline)) void artemis_shared_wait(void)
{
    const struct timespec delay = { .tv_nsec = 5000000 };
    nanosleep(&delay, 0);
    __asm__ volatile("" ::: "memory");
}
