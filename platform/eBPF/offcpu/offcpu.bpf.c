// SPDX-License-Identifier: BSD-2-Clause
#include <linux/bpf.h>
#include <bpf/bpf_core_read.h>
#include <bpf/bpf_helpers.h>

struct task_struct {
    int pid;
} __attribute__((preserve_access_index));

struct settings {
    __u64 namespace_tgid;
    __u64 namespace_dev;
    __u64 namespace_ino;
    __u64 kernel_stacks;
    __u64 sample_ppm;
};

struct sample_key {
    __u32 host_tgid;
    __u32 host_tid;
    __u32 namespace_tgid;
    __u32 namespace_tid;
    __s32 user_stack;
    __s32 kernel_stack;
    char comm[16];
    __u32 state;
};

struct pending {
    __u64 since_ns;
    struct sample_key key;
};

struct aggregate {
    __u64 intervals;
    __u64 nanos;
};

_Static_assert(sizeof(struct sample_key) == 44, "sample key ABI");
_Static_assert(sizeof(struct pending) == 56, "pending ABI");

enum counter {
    SWITCHES,
    ELIGIBLE,
    SAMPLED_OUT,
    RECORDED,
    START_DROPS,
    COMPLETED,
    AGGREGATION_DROPS,
    USER_STACK_FAILURES,
    KERNEL_STACK_FAILURES,
    NAMESPACE_MISSES,
    CORRELATION_DROPS,
    NEXT_PID_FAILURES,
    COUNTER_COUNT,
};

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(max_entries, 1);
    __type(key, __u32);
    __type(value, struct settings);
} SETTINGS SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_HASH);
    __uint(max_entries, 4096);
    __type(key, __u32);
    __type(value, struct pending);
} PENDING SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_HASH);
    __uint(max_entries, 4096);
    __type(key, struct sample_key);
    __type(value, struct aggregate);
} COUNTS SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_STACK_TRACE);
    __uint(max_entries, 8192);
    __type(key, __u32);
    __type(value, __u64[127]);
} STACKS SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_PERCPU_ARRAY);
    __uint(max_entries, COUNTER_COUNT);
    __type(key, __u32);
    __type(value, __u64);
} STATS SEC(".maps");

static __always_inline void increment(__u32 index)
{
    __u64 *value = bpf_map_lookup_elem(&STATS, &index);
    if (value)
        ++*value;
}

static __always_inline void complete(__u32 tid, __u64 now)
{
    struct pending *start = bpf_map_lookup_elem(&PENDING, &tid);
    if (!start)
        return;
    struct pending interval = *start;
    if (bpf_map_delete_elem(&PENDING, &tid))
        return;
    if (now <= interval.since_ns) {
        increment(CORRELATION_DROPS);
        return;
    }
    increment(COMPLETED);
    __u64 elapsed = now - interval.since_ns;
    struct aggregate *row = bpf_map_lookup_elem(&COUNTS, &interval.key);
    if (!row) {
        struct aggregate first = {.intervals = 1, .nanos = elapsed};
        if (!bpf_map_update_elem(&COUNTS, &interval.key, &first, BPF_NOEXIST))
            return;
        row = bpf_map_lookup_elem(&COUNTS, &interval.key);
    }
    if (row) {
        __sync_fetch_and_add(&row->intervals, 1);
        __sync_fetch_and_add(&row->nanos, elapsed);
    } else {
        increment(AGGREGATION_DROPS);
    }
}

SEC("tp_btf/sched_switch")
int offcpu_switch(__u64 *ctx)
{
    __u32 zero = 0;
    struct settings *config = bpf_map_lookup_elem(&SETTINGS, &zero);
    if (!config || !config->namespace_tgid)
        return 0;
    increment(SWITCHES);
    __u64 now = bpf_ktime_get_ns();
    struct task_struct *next = (void *)ctx[2];
    int next_pid = 0;
    if (bpf_core_read(&next_pid, sizeof(next_pid), &next->pid))
        increment(NEXT_PID_FAILURES);
    else if (next_pid > 0)
        complete((__u32)next_pid, now);

    /* Only sleeping and uninterruptible waits, including killable waits. */
    __u32 state = (__u32)ctx[3] & 3;
    if (ctx[0] || (state != 1 && state != 2))
        return 0;
    struct bpf_pidns_info identity = {};
    if (bpf_get_ns_current_pid_tgid(config->namespace_dev, config->namespace_ino,
                                   &identity, sizeof(identity))) {
        increment(NAMESPACE_MISSES);
        return 0;
    }
    if (identity.tgid != config->namespace_tgid)
        return 0;
    increment(ELIGIBLE);
    if (config->sample_ppm < 1000000 &&
        (__u64)bpf_get_prandom_u32() * 1000000 >= (config->sample_ppm << 32)) {
        increment(SAMPLED_OUT);
        return 0;
    }

    __u64 host = bpf_get_current_pid_tgid();
    __u32 tid = (__u32)host;
    struct pending interval = {};
    interval.since_ns = now;
    interval.key.host_tgid = host >> 32;
    interval.key.host_tid = tid;
    interval.key.namespace_tgid = identity.tgid;
    interval.key.namespace_tid = identity.pid;
    interval.key.state = state;
    bpf_get_current_comm(interval.key.comm, sizeof(interval.key.comm));
    interval.key.user_stack = bpf_get_stackid(ctx, &STACKS, BPF_F_USER_STACK);
    interval.key.kernel_stack = -1;
    if (interval.key.user_stack < 0)
        increment(USER_STACK_FAILURES);
    if (config->kernel_stacks) {
        interval.key.kernel_stack = bpf_get_stackid(ctx, &STACKS, 0);
        if (interval.key.kernel_stack < 0)
            increment(KERNEL_STACK_FAILURES);
    }
    if (bpf_map_update_elem(&PENDING, &tid, &interval, BPF_NOEXIST))
        increment(START_DROPS);
    else
        increment(RECORDED);
    return 0;
}

char LICENSE[] SEC("license") = "Dual BSD/GPL";
